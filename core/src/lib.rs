pub mod index;
pub mod scan;
pub mod volume;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
