//! Dioxus fullstack page components.
//!
//! These pages use Dioxus signals and server functions instead of inline JavaScript.

mod assistant;
mod devices;
mod hqplayer;
mod knobs;
mod knobs_model;
pub mod library;
mod lms;
mod settings;
mod spotify;
mod zones;

pub use assistant::ChatAssistant;
pub use devices::Devices;
pub use hqplayer::HqPlayer;
pub use knobs::Knobs;
pub use library::{LibraryHome, LibraryLocation, LibrarySource, LibraryView};
pub use lms::Lms;
pub use settings::Settings;
pub use spotify::Spotify;
pub use zones::Zones;
