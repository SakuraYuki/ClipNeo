pub mod history;
pub mod panel;
#[cfg_attr(target_os = "macos", path = "platform/macos.rs")]
#[cfg_attr(target_os = "windows", path = "platform/windows.rs")]
pub mod platform;

use std::sync::{Arc, Mutex};
pub type Store = Arc<Mutex<history::History>>;
pub mod connection;
pub mod organizer;
pub mod shortcut;
pub mod sync;
pub mod updates;
