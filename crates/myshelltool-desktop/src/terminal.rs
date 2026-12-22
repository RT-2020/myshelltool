#[cfg(any(feature = "desktop", test))]
mod input;
#[cfg(any(feature = "desktop", test))]
mod model;
#[cfg(any(feature = "desktop", test))]
mod palette;

#[cfg(feature = "desktop")]
mod overlays;
#[cfg(feature = "desktop")]
mod paint;
#[cfg(feature = "desktop")]
mod view;
#[cfg(feature = "desktop")]
mod web_links;

#[cfg(feature = "desktop")]
pub(crate) use palette::{BACKGROUND as DEFAULT_TERMINAL_BG, FOREGROUND as DEFAULT_TERMINAL_FG};
#[cfg(feature = "desktop")]
pub use view::{TerminalAction, TerminalEvent, TerminalPreferences, TerminalView};

pub mod osc;
#[cfg(test)]
mod tests;
