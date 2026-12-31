//! Full text search for MariaDB: the functions of `mariadb/sql/functions.sql` over indexes kept in files of their own.

#[cfg(feature = "plugin")]
use old_engine as _;

mod bridge;
mod build;
#[cfg(feature = "plugin")]
mod cli;
pub mod definition;
pub mod documents;
mod feed;
mod files;
pub mod functions;
mod index;
mod live;
pub mod manifest;
mod merge;
mod places;
mod query;
mod registry;
mod rewrite;
pub mod server;
mod store;
mod table;

/// The server whose headers this library was built with, and the release: the build gives both.
const SERVER_VERSION: &str = match option_env!("SIFT_MDB_SERVER_VERSION") {
    Some(version) => version,
    None => "0.0",
};
const RELEASE: &str = match option_env!("SIFT_MDB_RELEASE") {
    Some(release) => release,
    None => env!("CARGO_PKG_VERSION"),
};

fn version() -> String {
    let (format, layout) = (manifest::FORMAT, manifest::PAGE_LAYOUT);
    let pages = manifest::pages_version();
    format!(
        "sift-mariadb {RELEASE} (format {format}, pages {pages} layout {layout}, built for MariaDB {SERVER_VERSION})"
    )
}
