#!/usr/bin/env bash
# Signs, and if possible notarizes, everything in a macOS release folder.
#
#   ci/sign-macos.sh <folder with Fortnight.app, Fortnight and fortnight-cli>
#
# With a Developer ID certificate in the environment, signs with it, has Apple
# notarize the lot and staples the ticket to the .app:
#   MACOS_CERTIFICATE_P12       base64 of the exported .p12 (certificate + key)
#   MACOS_CERTIFICATE_PASSWORD  the password chosen when exporting it
#   APPLE_API_KEY_P8            contents of the App Store Connect API key (.p8)
#   APPLE_API_KEY_ID            its key ID
#   APPLE_API_ISSUER_ID         its issuer ID
#
# With no certificate, signs ad hoc. That still matters: a downloaded .app whose
# bundle is not sealed is reported as "damaged", with no way to open it from
# System Settings.
set -euo pipefail

dir="$1"
app="$dir/Fortnight.app"
items=("$dir/fortnight-cli" "$dir/Fortnight" "$app")

if [ -z "${MACOS_CERTIFICATE_P12:-}" ]; then
  echo "::warning::No Developer ID certificate; signing ad hoc. macOS will warn people who download this build."
  for item in "${items[@]}"; do codesign --force --sign - "$item"; done
  codesign --verify --strict --verbose=2 "$app"
  exit 0
fi

for name in MACOS_CERTIFICATE_PASSWORD APPLE_API_KEY_P8 APPLE_API_KEY_ID APPLE_API_ISSUER_ID; do
  if [ -z "${!name:-}" ]; then
    echo "sign-macos: MACOS_CERTIFICATE_P12 is set but $name is not" >&2
    exit 1
  fi
done

work=$(mktemp -d)
keychain="$work/signing.keychain-db"
trap 'security delete-keychain "$keychain" 2>/dev/null || true; rm -rf "$work"' EXIT

# A throwaway keychain holds the certificate for this run only.
keychain_password=$(openssl rand -hex 16)
printf '%s' "$MACOS_CERTIFICATE_P12" | base64 --decode > "$work/certificate.p12"
security create-keychain -p "$keychain_password" "$keychain"
security set-keychain-settings -lut 3600 "$keychain"
security unlock-keychain -p "$keychain_password" "$keychain"
security import "$work/certificate.p12" -k "$keychain" -f pkcs12 \
  -P "$MACOS_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
security set-key-partition-list -S apple-tool:,apple:,codesign: \
  -s -k "$keychain_password" "$keychain" > /dev/null
# codesign only finds identities in keychains on the search list.
security list-keychains -d user -s "$keychain" login.keychain-db

identity=$(security find-identity -v -p codesigning "$keychain" \
  | awk '/Developer ID Application/ { print $2; exit }')
if [ -z "$identity" ]; then
  echo "sign-macos: the certificate is not a valid \"Developer ID Application\" one" >&2
  exit 1
fi

for item in "${items[@]}"; do
  codesign --force --options runtime --timestamp --sign "$identity" "$item"
done
codesign --verify --strict --verbose=2 "$app"

printf '%s\n' "$APPLE_API_KEY_P8" > "$work/key.p8"
ditto -c -k --keepParent "$dir" "$work/notarize.zip"
notary=(--key "$work/key.p8" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER_ID")
# notarytool can exit 0 for a rejected upload, so read the status.
xcrun notarytool submit "$work/notarize.zip" "${notary[@]}" \
  --wait --timeout 30m --output-format json > "$work/result.json"
cat "$work/result.json"
status=$(plutil -extract status raw -o - "$work/result.json")
if [ "$status" != "Accepted" ]; then
  xcrun notarytool log "$(plutil -extract id raw -o - "$work/result.json")" "${notary[@]}" || true
  echo "sign-macos: notarization ended as $status" >&2
  exit 1
fi
xcrun stapler staple "$app"
spctl --assess --type execute --verbose=2 "$app"
