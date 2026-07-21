//! Platform-independent models and persistence for display and window layouts.

pub mod matching;
pub mod model;
pub mod store;

pub use matching::{match_monitors, MonitorMatch, MonitorMatchError};
pub use model::*;
pub use store::LayoutProfileStore;
