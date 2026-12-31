//! Resolve, download, verify and install Linux QQ amd64 packages and native
//! runtime bundles without running package scripts or executables. Operations
//! are blocking; use a worker thread in asynchronous applications. Disable the
//! default `cli` feature for library use.
//!
//! # Install native components with the application API
//!
//! ```no_run
//! use lqpm::{Manager, Retention, SourcePolicy};
//!
//! let manager = Manager::for_user()?.with_source_policy(SourcePolicy::Auto);
//! let installation = manager
//!     .ensure("3.2.35")
//!     .profile("native")
//!     .retention(Retention::Selected)
//!     .run()?;
//! println!("{}", installation.app_dir().display());
//! # Ok::<(), lqpm::Error>(())
//! ```
//!
//! The manager prefers installed and cached data, then the public catalog and
//! the native runtime bundle published on GitHub Releases. If the bundle is
//! unavailable it falls back to the complete DEB. Use [`Manager::with_progress`]
//! for progress events and [`Manager::cancel_token`] for cooperative
//! cancellation.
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
//! # Offline deployment and maintenance
//!
//! [`Store::save_registry`] and [`Manager`] keep a local catalog snapshot for
//! offline resolution. [`create_bundle`] writes a deterministic tar.xz for one
//! profile; [`verify_bundle`] checks it and [`extract_bundle`] prepares a tree
//! for [`Store::install_from_tree`]. [`Store::open_existing`] and
//! [`Manager::open_existing`] support read-only mounts, while [`Store::stats`],
//! [`Store::clean_cache`] and [`Store::gc`] report and reclaim space.
//!
//! Arbitrary file subsets can be installed with [`Store::install_selection`]
//! and managed with [`Store::verify_selection`], [`Store::repair_selection`]
//! and [`Store::uninstall_selection`]. [`DownloadPolicy::mirror`] adds an HTTPS
//! mirror between the upstream source and the GitHub backup; every candidate
//! is still checked against the catalog's size and SHA-256.
//!
//! Only use trusted registries and local packages. A SHA-256 digest identifies
//! content; it does not authenticate its publisher.

mod archive;
mod bundle;
mod download;
mod error;
mod manager;
mod model;
mod portable;
mod project;
mod store;

pub use anyhow::{Error, Result};
pub use bundle::{extract_native, BundleFile, NativeBundle};
pub use download::{CancelToken, DownloadPolicy, Progress, ProgressFn};
pub use error::{classify, error_json, ErrorCode};
pub use manager::{EnsureRequest, Installation, Manager, SourcePolicy};
pub use model::{
    compare_versions, diff_builds, file_sha256, inspect, validate_path, validate_version,
    version_key, Build, BuildDiff, FileDiff, FileRecord, ProfileDiff, Registry, MAX_PACKAGE_BYTES,
    SCHEMA,
};
pub use portable::{
    create_bundle, extract_bundle, read_bundle_manifest, verify_bundle, PortableManifest,
};
pub use project::{Lock, Request};
pub use store::{
    read_registry, CacheEntry, CleanReport, GcReport, InstallManifest, Installed, Plan,
    RegistryStatus, RemovedEntry, Retention, Store, StoreIssue, StoreStats,
};

/// Published catalog used by `lqpm --remote`.
pub const DEFAULT_INDEX: &str =
    "https://raw.githubusercontent.com/byaku22222/lqpm/catalog/index.json";
