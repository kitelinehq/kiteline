//! Kiteline core: shared types, data paths, config and small on-disk stores.

pub mod config;
pub mod model;
pub mod paths;
pub mod store;

pub use config::Config;
pub use model::{Harness, LiveState, Message, Permissions, Role, Session};
pub use paths::Paths;

/// Version string shown by the CLI and sent as `X-Kiteline-Version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
