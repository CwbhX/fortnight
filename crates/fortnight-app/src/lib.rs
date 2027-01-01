//! Fortnight GUI: theme and views. `main.rs` owns the application state and
//! carries out the actions views return.
//!
//! Views never call the store or the LLM. Each view has its own `Message`
//! (internal: add variants freely), an `Action` enum and `*Data` struct
//! (the FROZEN contract with `main.rs`), `update` that
//! returns an `Action`, and `view`.

pub mod app_icon;
pub mod calendar;
pub mod follow;
pub mod inert;
pub mod motion;
pub mod open_below;
pub mod theme;
pub mod top_bar;
pub mod views;

/// iced's unit renderer is only available with debug assertions enabled.
/// Use the software backend so widget tests also run in release builds.
#[cfg(test)]
fn test_renderer() -> iced::Renderer {
    iced::Renderer::Secondary(iced_tiny_skia::Renderer::new(
        theme::FONT,
        iced::Pixels(theme::TEXT_BODY),
    ))
}
