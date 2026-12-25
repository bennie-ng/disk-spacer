pub mod cleanup;
#[cfg(target_os = "macos")]
pub mod fsevents;
pub mod index;
pub mod scan;
#[cfg(target_os = "macos")]
mod update;
pub mod volume;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
