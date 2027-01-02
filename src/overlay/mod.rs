//! The layer over Discord (prototype): cinder's own button, tags and panel
//! drawn over Phoenix's window, placed with what Phoenix tells Windows'
//! accessibility about its interface. Windows only for now.

use std::sync::Arc;

use crate::state::App;

#[cfg(all(windows, debug_assertions))]
mod demo;
pub mod layout;
#[cfg(windows)]
mod win;

/// Starts the layer (it follows the `[overlay]` settings while it runs).
pub fn start(app: Arc<App>) {
    #[cfg(windows)]
    win::start(app);
    #[cfg(not(windows))]
    let _ = app;
}
