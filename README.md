<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/icon-dark.svg">
  <img src="assets/icon-light.svg" width="96" height="96" alt="Fortnight">
</picture>

# Fortnight

A desktop task manager that helps you plan your day and writes your weekly summary.

Fortnight is written in Rust and stores all data in one portable SQLite folder on your machine. It works with local [Ollama](https://ollama.com) models, OpenAI-compatible endpoints, and Anthropic. Private tasks are never sent to a model, and the app works offline when you don't need AI.

*Built and tested on macOS; also builds on Windows and Linux.*

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/week-dark.png">
  <img src="assets/screenshots/week.png" alt="Week tab: a column per working day with load bars, priority marks, repeating and private badges, and the Weekly Summary below">
</picture>

<table>
  <tr>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/today-dark.png">
        <img src="assets/screenshots/today.png" alt="Today tab: three numbered recommended tasks, repeating and private tasks, quick add, overdue task in red, and Today's Notes">
      </picture>
    </td>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/month-dark.png">
        <img src="assets/screenshots/month.png" alt="Month tab: November as a calendar with daily completion percentages and weekly summary dots">
      </picture>
    </td>
  </tr>
  <tr>
    <td><strong>Today</strong>: recommended tasks, quick add, overdue tasks, and daily notes.</td>
    <td><strong>Month</strong>: calendar with daily completion rates and weekly summary markers.</td>
  </tr>
</table>

## Highlights

- **Today, Week, and Month views.** Manage today's tasks and formatted daily notes, plan your week with daily load bars and drag-and-drop, or view the month on a calendar.
- **Recommended tasks.** Fortnight picks up to three tasks to do first based on priority, deadlines, and your schedule, and updates the list when tasks change.
- **Weekly summaries from your history.** Every task change and daily note is logged locally, so your weekly summary covers what you finished, moved, or missed. You can edit it in place or copy it as Markdown.
- **Local and private.** All data is stored in one portable `fortnight-data/` folder. API keys are encrypted on disk with Argon2id + XChaCha20-Poly1305 (not needed for local Ollama), and private tasks are never sent to a model.
- **Keyboard shortcuts and CLI.** Quick-add syntax, search (`/` or `Cmd/Ctrl+F`), single-key navigation, undo and redo, and a CLI that uses the same database.

## Quick add & search

Type a task with inline tokens anywhere in the quick-add bar:

```text
Write Q4 report wed due:fri #work ~2h ! every:weekly
```

| Token | Sets | Examples |
|---|---|---|
| `<date>` | Planned day | `fri`, `tomorrow`, `nov 20`, `+3d` |
| `due:<date>` | Deadline | `due:fri`, `due:+5d`, `due:2026-11-20` |
| `#name` | Project | `#work` |
| `~time` | Time estimate | `~30m`, `~2h`, `~1h30m` |
| `!`, `!!`, `!!!` | Priority: `!` is medium, `!!` or `!!!` is high | `!` |
| `every:<period>` | Repeat when completed | `every:daily`, `every:weekdays`, `every:weekly`, `every:monthly` |

Tasks also support subtasks, notes, a private flag, and priority suggestions as you type. Press `/` or `Cmd/Ctrl+F` to search tasks and daily notes, or filter by `#project`.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/search-dark.png">
  <img src="assets/screenshots/search.png" alt="Quick search overlay with project filter chips, Open/All toggle, and matching tasks">
</picture>

<details>
<summary>Keyboard shortcuts (press <code>?</code> in a main view)</summary>

| Key | Action |
|---|---|
| `1` `2` `3` | Today, Week, Month |
| `←` `→` | Previous / next day, week, or month |
| `T` | Jump to today |
| `N` or `Cmd/Ctrl+N` | In Week, open a new task for the selected day. In Today or Month, focus Today’s quick-add bar. |
| `/` or `Cmd/Ctrl+F` | Search and filter by project |
| `↑` `↓` | Move selection in Today or Search |
| `Space` | Toggle task complete |
| `Enter` | Edit selected task |
| `Cmd/Ctrl+Z` / `Shift+Cmd/Ctrl+Z` | Undo / redo |
| `Cmd/Ctrl+,` | Open Settings |
| `?` | Shortcut sheet |

</details>

## Install

Build from source with [Rust](https://rustup.rs) (`rust-toolchain.toml` pins the toolchain automatically):

- **macOS:** Xcode Command Line Tools (`xcode-select --install`)
- **Windows:** [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with "Desktop development with C++"
- **Linux:** a C compiler

```sh
git clone https://github.com/CwbhX/fortnight.git
cd fortnight
cargo build --release --locked
./target/release/Fortnight        # Windows: target\release\Fortnight.exe
```

To package a macOS `.app` bundle at `target/bundle/Fortnight.app`:

```sh
cargo xtask bundle                # native architecture
cargo xtask bundle --universal    # Apple Silicon + Intel (requires both rustup targets)
```

## Model setup

Open **Settings** (`Cmd/Ctrl+,`) to pick an endpoint:

- **Ollama (local, no setup):** Fortnight detects a running Ollama server on `localhost:11434` (or `OLLAMA_HOST`) automatically, with no API key or password needed. Ollama 0.35+ decision models (`/v1/systemone`) are also supported for recommendations and priority suggestions.
- **OpenAI-compatible & Anthropic:** Enter your URL and API key, then set a password to encrypt the key on disk. Use the lock icon in the top bar to unlock keys or clear them from memory.
- **Separate recommendations model:** You can pick a faster or local model for Today's recommended tasks under **Recommendations**.

Settings also lets you set the theme, accent color, working days, daily hours (for Week load bars), and custom prompts, and export your data as Markdown or JSON.

## Data & privacy

All app data is stored in one `fortnight-data/` folder next to the binary or `.app` bundle (override with `--data-dir <path>` or `FORTNIGHT_DATA_DIR`):

```text
fortnight-data/
├── fortnight.db        # SQLite database: tasks, history, summaries, settings
├── llm-key             # Encrypted API key (created only when needed)
├── llm-key-decision    # Encrypted Recommendations key (optional)
└── fortnight.lock      # Active-instance lock for the desktop app
```

To move or back up Fortnight, copy that folder. If you place it in iCloud or Dropbox, keep the desktop app open on only one machine at a time. API keys are encrypted with XChaCha20-Poly1305 (the encryption key is made from your password with Argon2id) and sent only over HTTPS or to localhost; if you forget your password, remove and re-enter them in Settings.

Each key belongs to the host you saved it for and is never sent to another host. Enter the URL first, then save the key; if you change the URL to another host, save a new key. A key saved by an older version is tied to the endpoint in Settings the next time you unlock it; older versions can't open the key file after that.

## CLI

`fortnight-cli` works directly on the same database without opening a window. The desktop app picks up changes automatically. When another process writes to the database, the app clears its undo and redo history to protect those changes.

After building from source, run `./target/release/fortnight-cli` from the repository root (`.\target\release\fortnight-cli.exe` on Windows). Quote quick-add text so your shell passes tokens like `#work`, `~2h`, and `!` through unchanged.

```sh
./target/release/fortnight-cli add 'Write Q4 report today due:+2d #work ~2h ! every:weekly'
./target/release/fortnight-cli list --today
```

The command reference assumes `fortnight-cli` is on your `PATH`.

```text
fortnight-cli add [--private] <quick-add text...>
fortnight-cli list [--all] [--today | --week] [--project <name>]
fortnight-cli done <id>... [--undo]
fortnight-cli edit <id> [options]        # see `fortnight-cli edit --help`
fortnight-cli delete <id>... [--forever]
fortnight-cli log [--task <id>] <text...>
fortnight-cli summary [--week this|last|YYYY-MM-DD] [--facts]
fortnight-cli plan [--facts]
fortnight-cli run-due
fortnight-cli export [--format md|json] [--out <path>]
```

Pass `--data-dir <path>` anywhere to use another folder (useful alongside `Fortnight.app`). Use either `list --today` or `list --week` to filter by date.

Only `summary` and `plan` support `--facts`. It prints a Markdown overview without calling a model. The model request can include additional details such as task notes that the overview omits.

For `summary`, `plan`, and `run-due`, you can override endpoint settings with flags (`--protocol`, `--base-url`, `--model`, `--keyless`, `--password-stdin`) or environment variables. If you switch hosts, pass the new host's key in `FORTNIGHT_LLM_API_KEY`. Fortnight keeps the saved key tied to its original host. `run-due` regenerates a summary if its tasks have changed, but never replaces one you edited.

<details>
<summary>Environment variables</summary>

**CLI overrides** (flags override env vars, which override saved settings):

| Variable | Purpose |
|---|---|
| `FORTNIGHT_DATA_DIR` | Data folder path (`--data-dir` overrides) |
| `FORTNIGHT_LLM_PROTOCOL` | `openai` or `anthropic` |
| `FORTNIGHT_LLM_BASE_URL` | Endpoint URL (e.g. `http://localhost:11434/v1`) |
| `FORTNIGHT_LLM_MODEL` | Model name |
| `FORTNIGHT_LLM_KEYLESS` | Set to `1` if no API key is required |
| `FORTNIGHT_LLM_API_KEY` | One-off API key (never written to disk) |
| `FORTNIGHT_DECISION_API_KEY` | One-off Recommendations API key |

**Development helpers** (desktop app):

| Variable | Purpose |
|---|---|
| `FORTNIGHT_PAGE` | Start on `today`, `week`, `month`, `settings`, or `search` |
| `FORTNIGHT_OPEN_SUMMARY` | `1` to expand Weekly Summary on launch |
| `FORTNIGHT_THEME` | Force `light` or `dark` |
| `FORTNIGHT_SCREENSHOT` | Save a raw RGBA window capture after delay and quit (`python3 -I tools/raw2png.py <raw> out.png`) |
| `FORTNIGHT_SCREENSHOT_DELAY` | Capture delay in seconds (default `2`) |
| `FORTNIGHT_MOTION` | Hold animations at progress `0`..`1` |

</details>

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Workspace crates: `crates/fortnight-core` (storage, task logic, summaries, LLM clients), `crates/fortnight-app` (`iced` GUI), `crates/fortnight-cli`, and `xtask` (macOS bundling). To try the UI with sample data, copy `crates/fortnight-core/tests/fixtures/round1.db` into a scratch directory as `fortnight.db` and launch with `--data-dir`.

## License

MIT ([LICENSE](LICENSE)). Built by [Clement Hathaway](https://github.com/CwbhX) with [T3 Code](https://t3.codes).
