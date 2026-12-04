//! Kiteline core: shared types, data paths, config and small on-disk stores.

pub mod config;
pub mod model;
pub mod paths;
pub mod store;

pub use config::Config;
pub use model::{Harness, LiveState, Message, Permissions, Role, Session};
pub use paths::Paths;

/// The version as one marked record, `KITELINE_VERSION=<version>;`. [`VERSION`] is a slice of it, so a
/// release binary holds the version exactly where this record is: the packaging tests find it there and
/// make an "older release" by replacing it (tests/packaging/make-old-release.sh, tests/e2e/release-lib.sh).
pub const VERSION_RECORD: &str = concat!("KITELINE_VERSION=", env!("CARGO_PKG_VERSION"), ";");

/// Version string shown by the CLI and sent as `X-Kiteline-Version`.
pub const VERSION: &str = version_in_record(VERSION_RECORD);

const fn version_in_record(record: &'static str) -> &'static str {
    let (_, rest) = record.as_bytes().split_at("KITELINE_VERSION=".len());
    let (version, _) = rest.split_at(rest.len() - 1);
    match core::str::from_utf8(version) {
        Ok(v) => v,
        Err(_) => panic!("version record is not UTF-8"),
    }
}

#[cfg(test)]
mod version_tests {
    #[test]
    fn version_is_the_package_version_inside_the_record() {
        assert_eq!(super::VERSION, env!("CARGO_PKG_VERSION"));
        assert_eq!(super::VERSION_RECORD, format!("KITELINE_VERSION={};", super::VERSION));
    }
}
