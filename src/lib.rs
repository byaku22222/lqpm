//! Resolve, download and verify Linux QQ amd64 DEBs without running package
//! scripts or executables. Operations are blocking; use a worker thread in
//! asynchronous applications. Disable the default `cli` feature for library use.
//!
//! # Install native components
//!
//! ```no_run
//! use lqpm::{read_registry, Store, DEFAULT_INDEX};
//!
//! let store = Store::for_user()?;
//! let registry = read_registry(DEFAULT_INDEX, false)?;
//! let build = registry.resolve("3.2.36-55723@68da7d61a079")?;
//! let app = store.ensure_native(build, false, Some(256 << 20))?;
//! println!("{}", app.display());
//! # Ok::<(), lqpm::Error>(())
//! ```
//!
//! # Work offline
//!
//! ```no_run
//! use lqpm::Store;
//! use std::path::Path;
//!
//! let store = Store::open(Path::new("./packages"))?;
//! let build = store.import(Path::new("./linuxqq.deb"))?;
//! let paths = ["resources/app/package.json".into(), "resources/app/libbugly.so".into()];
//! store.export_many(&build, &paths, Path::new("./selected"))?;
//! // Later, resolve installed or imported packages using store.registry()?.
//! # Ok::<(), lqpm::Error>(())
//! ```
//!
//! Only use trusted registries and local packages. A SHA-256 digest identifies
//! content; it does not authenticate its publisher.

mod archive;
mod model;
mod project;
mod store;

pub use anyhow::{Error, Result};
pub use model::{
    file_sha256, inspect, validate_path, validate_version, Build, FileRecord, Registry,
    MAX_PACKAGE_BYTES, SCHEMA,
};
pub use project::{Lock, Request};
pub use store::{read_registry, Plan, Store};

/// Published catalog used by `lqpm --remote`.
pub const DEFAULT_INDEX: &str =
    "https://raw.githubusercontent.com/byaku22222/lqpm/catalog/index.json";
