//! High-level application API: resolve, fetch, install and repair one resource.
use crate::download::{self, CancelToken, DownloadPolicy, Progress, ProgressFn};
use crate::{Build, Installed, Registry, Retention, Store, DEFAULT_INDEX};
use anyhow::{anyhow, bail, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where version metadata and missing files may come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SourcePolicy {
    /// Prefer installed and cached data, then consult the registry.
    Auto,
    /// Never touch the network.
    Offline,
    /// Always consult the registry and allow downloads.
    Remote,
}

impl SourcePolicy {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "auto" => Ok(Self::Auto),
            "offline" => Ok(Self::Offline),
            "remote" => Ok(Self::Remote),
            _ => bail!("expected auto, offline or remote"),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Offline => "offline",
            Self::Remote => "remote",
        }
    }

    pub const fn is_offline(self) -> bool {
        matches!(self, Self::Offline)
    }
}

/// The result of ensuring one installed profile.
#[derive(Debug, Clone, Serialize)]
pub struct Installation {
    pub version: String,
    pub sha256: String,
    pub profile: String,
    pub root: PathBuf,
    pub app_dir: PathBuf,
    pub source: &'static str,
    pub downloaded_bytes: u64,
    pub reused: bool,
}

impl Installation {
    pub fn version(&self) -> &str {
        &self.version
    }
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
    pub fn profile(&self) -> &str {
        &self.profile
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn app_dir(&self) -> &Path {
        &self.app_dir
    }
    pub fn source(&self) -> &'static str {
        self.source
    }
    pub fn downloaded_bytes(&self) -> u64 {
        self.downloaded_bytes
    }
    pub fn reused(&self) -> bool {
        self.reused
    }
}

/// Shared entry point for applications embedding LQPM.
pub struct Manager {
    store: Store,
    registry_url: String,
    source: SourcePolicy,
    download: DownloadPolicy,
    cancel: CancelToken,
    progress: Option<ProgressFn>,
}

impl Manager {
    /// Open the user store (`LQPM_HOME`, then the XDG data directory).
    pub fn for_user() -> Result<Self> {
        Ok(Self::from_store(Store::for_user()?))
    }

    /// Open a manager on a specific store directory.
    pub fn open(root: &Path) -> Result<Self> {
        Ok(Self::from_store(Store::open(root)?))
    }

    /// Open an existing store without creating it (for read-only mounts).
    pub fn open_existing(root: &Path) -> Result<Self> {
        Ok(Self::from_store(Store::open_existing(root)?))
    }

    fn from_store(store: Store) -> Self {
        Self {
            store,
            registry_url: DEFAULT_INDEX.to_owned(),
            source: SourcePolicy::Auto,
            download: DownloadPolicy::default(),
            cancel: CancelToken::new(),
            progress: None,
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn source_policy(&self) -> SourcePolicy {
        self.source
    }

    pub fn with_registry(mut self, url: impl Into<String>) -> Self {
        self.registry_url = url.into();
        self
    }

    pub fn with_source_policy(mut self, policy: SourcePolicy) -> Self {
        self.source = policy;
        self
    }

    pub fn with_download_policy(mut self, policy: DownloadPolicy) -> Self {
        self.download = policy;
        self
    }

    pub fn with_progress<F>(mut self, callback: F) -> Self
    where
        F: Fn(Progress) + Send + Sync + 'static,
    {
        self.progress = Some(Arc::new(callback));
        self
    }

    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// Builds that have at least one installed profile.
    pub fn installed(&self) -> Result<Vec<Installed>> {
        self.store.installed()
    }

    fn local_registry(&self) -> Result<Registry> {
        let mut builds = self.store.registry()?.builds;
        if let Ok(Some(snapshot)) = self.store.cached_registry() {
            for build in snapshot.builds {
                if !builds.iter().any(|b| b.sha256 == build.sha256) {
                    builds.push(build);
                }
            }
        }
        for build in self.store.installed_builds()? {
            if !builds.iter().any(|b| b.sha256 == build.sha256) {
                builds.push(build);
            }
        }
        builds.sort_by(|a, b| (&a.version, &a.sha256).cmp(&(&b.version, &b.sha256)));
        let registry = Registry {
            schema: crate::SCHEMA,
            builds,
        };
        registry.validate()?;
        Ok(registry)
    }

    fn remote_registry(&self) -> Result<Registry> {
        match crate::read_registry(&self.registry_url, false) {
            Ok(registry) => {
                let _ = self.store.save_registry(&registry, &self.registry_url);
                Ok(registry)
            }
            Err(error) => {
                if self.source == SourcePolicy::Auto {
                    if let Ok(Some(snapshot)) = self.store.cached_registry() {
                        return Ok(snapshot);
                    }
                }
                Err(error)
            }
        }
    }

    /// Resolve a selector according to the configured source policy.
    pub fn resolve(&self, selector: &str) -> Result<Build> {
        match self.source {
            SourcePolicy::Remote => self.remote_registry()?.resolve(selector).cloned(),
            SourcePolicy::Offline => self
                .local_registry()?
                .resolve(selector)
                .cloned()
                .map_err(|e| anyhow!("OFFLINE_MISS: {e}")),
            SourcePolicy::Auto => {
                if let Ok(build) = self.local_registry()?.resolve(selector) {
                    return Ok(build.clone());
                }
                self.remote_registry()?.resolve(selector).cloned()
            }
        }
    }

    /// Resolve a selector against installed profiles only.
    pub fn resolve_installed(&self, selector: &str, profile: &str) -> Result<Build> {
        self.store.resolve_installed(selector, profile)
    }

    /// Verify an installed profile.
    pub fn verify(&self, selector: &str, profile: &str) -> Result<PathBuf> {
        let build = self.resolve_installed(selector, profile)?;
        self.store.verify(&build, profile)
    }

    /// Repair an installed profile from local data, downloading only when the
    /// source policy allows it.
    pub fn repair(&self, selector: &str, profile: &str) -> Result<PathBuf> {
        let build = match self.resolve_installed(selector, profile) {
            Ok(build) => build,
            Err(_) => self.resolve(selector)?,
        };
        self.ensure_build(build)
            .profile(profile)
            .retention(Retention::FullTree)
            .bundle(false)
            .run()
            .map(|installed| installed.root)
    }

    /// Remove an installed profile. The package cache is kept.
    pub fn remove(&self, selector: &str, profile: &str) -> Result<()> {
        let build = self.resolve_installed(selector, profile)?;
        self.store.uninstall(&build, profile)
    }

    /// Prepare an installation for `selector` with the default native profile.
    pub fn ensure(&self, selector: &str) -> EnsureRequest<'_> {
        EnsureRequest {
            manager: self,
            target: Target::Selector(selector.to_owned()),
            profile: "native".to_owned(),
            retention: Retention::Selected,
            bundle: true,
        }
    }

    /// Prepare an installation for an exact, already resolved build.
    pub fn ensure_build(&self, build: Build) -> EnsureRequest<'_> {
        EnsureRequest {
            manager: self,
            target: Target::Build(build),
            profile: "native".to_owned(),
            retention: Retention::Selected,
            bundle: true,
        }
    }
}

enum Target {
    Selector(String),
    Build(Build),
}

/// Builder for [`Manager::ensure`].
pub struct EnsureRequest<'a> {
    manager: &'a Manager,
    target: Target,
    profile: String,
    retention: Retention,
    bundle: bool,
}

impl<'a> EnsureRequest<'a> {
    pub fn profile(mut self, profile: &str) -> Self {
        self.profile = profile.to_owned();
        self
    }

    pub fn retention(mut self, retention: Retention) -> Self {
        self.retention = retention;
        self
    }

    pub fn bundle(mut self, enabled: bool) -> Self {
        self.bundle = enabled;
        self
    }

    pub fn run(self) -> Result<Installation> {
        let manager = self.manager;
        let progress = manager.progress.as_ref();
        download::emit(progress, Progress::Resolving);
        manager.cancel.check()?;
        let build = match self.target {
            Target::Selector(selector) => manager.resolve(&selector)?,
            Target::Build(build) => build,
        };
        manager.cancel.check()?;
        let profile = self.profile;
        if let Ok(root) = manager.store.verify(&build, &profile) {
            return Ok(Installation {
                version: build.version,
                sha256: build.sha256,
                profile,
                app_dir: root.join("resources/app"),
                root,
                source: "installed",
                downloaded_bytes: 0,
                reused: true,
            });
        }
        manager.store.quarantine_corrupt_install(&build, &profile)?;
        let mut downloaded = 0u64;
        let mut source = "cache";
        let local = manager.store.has_local_package(&build);
        if !manager.source.is_offline() && profile == "native" && self.bundle && !local {
            match manager.store.fetch_native_bundle(
                &build,
                &manager.download,
                Some(&manager.cancel),
                progress,
                self.retention,
            ) {
                Ok(bytes) => {
                    let root = manager.store.verify(&build, "native")?;
                    return Ok(Installation {
                        version: build.version,
                        sha256: build.sha256,
                        profile,
                        app_dir: root.join("resources/app"),
                        root,
                        source: if bytes > 0 {
                            "native-bundle"
                        } else {
                            "installed"
                        },
                        downloaded_bytes: bytes,
                        reused: bytes == 0,
                    });
                }
                Err(error) => {
                    let text = format!("{error:#}");
                    if text.contains("CANCELLED")
                        || text.contains("INTEGRITY_MISMATCH")
                        || text.contains("DOWNLOAD_LIMIT")
                        || text.contains("OFFLINE_MISS")
                    {
                        return Err(error);
                    }
                }
            }
        }
        let mut build = build;
        let retention = self.retention;
        let mut last_error = None;
        for attempt in 0..3 {
            if attempt > 0 {
                manager.store.wait_for_build(&build)?;
                if let Ok(root) = manager.store.verify(&build, &profile) {
                    return Ok(Installation {
                        version: build.version,
                        sha256: build.sha256,
                        profile,
                        app_dir: root.join("resources/app"),
                        root,
                        source: "installed",
                        downloaded_bytes: downloaded,
                        reused: true,
                    });
                }
            }
            manager.store.prepare_cache_for_fetch(&build)?;
            let result: Result<PathBuf> = (|| {
                let mut fetched = manager.store.fetch_with_policy(
                    &build,
                    &manager.download,
                    Some(&manager.cancel),
                    progress,
                );
                if let Err(error) = fetched {
                    let text = format!("{error:#}");
                    if !manager.source.is_offline()
                        && build.source_url.is_none()
                        && text.contains("no package URL")
                    {
                        let registry = manager.remote_registry()?;
                        let record = registry
                            .builds
                            .iter()
                            .find(|b| b.sha256 == build.sha256)
                            .ok_or(error)?;
                        build.source_url = record.source_url.clone();
                        fetched = manager.store.fetch_with_policy(
                            &build,
                            &manager.download,
                            Some(&manager.cancel),
                            progress,
                        );
                    } else {
                        return Err(error);
                    }
                }
                let bytes = fetched?;
                downloaded += bytes;
                if bytes > 0 {
                    source = "download";
                }
                manager
                    .store
                    .repair_with_retention(&build, &profile, retention)
            })();
            match result {
                Ok(root) => {
                    download::emit(progress, Progress::Ready);
                    return Ok(Installation {
                        version: build.version,
                        sha256: build.sha256,
                        profile,
                        app_dir: root.join("resources/app"),
                        root,
                        source,
                        downloaded_bytes: downloaded,
                        reused: false,
                    });
                }
                Err(error) if attempt + 1 < 3 && concurrent_retry(&error) => {
                    last_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow!("installation failed")))
    }
}

fn concurrent_retry(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}");
    text.contains("CACHE_MISS") || text.contains("OFFLINE_MISS")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{inspect, Progress};
    use std::fs;
    use std::sync::Mutex;
    use tempfile::{NamedTempFile, TempDir};

    fn package() -> (Build, Vec<u8>) {
        fn tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
            let mut builder = tar::Builder::new(Vec::new());
            for &(path, contents) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_size(contents.len() as u64);
                header.set_mode(0o644);
                builder.append_data(&mut header, path, contents).unwrap();
            }
            builder.into_inner().unwrap()
        }
        let mut deb = ar::Builder::new(Vec::new());
        for (name, body) in [
            ("debian-binary", b"2.0\n".to_vec()),
            (
                "control.tar",
                tar(&[("control", b"Package: qq\nArchitecture: amd64\n")]),
            ),
            (
                "data.tar",
                tar(&[
                    (
                        "opt/QQ/resources/app/package.json",
                        br#"{"version":"1.2.3-4"}"#,
                    ),
                    ("opt/QQ/resources/app/libbugly.so", b"fixture"),
                    ("opt/QQ/resources/app/libcrbase.so", b"fixture"),
                    (
                        "opt/QQ/resources/app/sharp-lib/libvips-cpp.so.42",
                        b"fixture",
                    ),
                    ("opt/QQ/resources/app/wrapper.node", b"fixture"),
                ]),
            ),
        ] {
            let header = ar::Header::new(name.as_bytes().to_vec(), body.len() as u64);
            deb.append(&header, body.as_slice()).unwrap();
        }
        let body = deb.into_inner().unwrap();
        let tmp = NamedTempFile::new().unwrap();
        fs::write(tmp.path(), &body).unwrap();
        let mut build = inspect(tmp.path(), TempDir::new().unwrap().path()).unwrap();
        build.source_url = None;
        (build, body)
    }

    fn imported(root: &TempDir) -> (Store, Build) {
        let (build, body) = package();
        let store = Store::open(root.path()).unwrap();
        let deb = root.path().join("package.deb");
        fs::write(&deb, body).unwrap();
        store.import(&deb).unwrap();
        (store, build)
    }

    #[test]
    fn offline_ensure_reuses_installed_profile_and_reports_progress() {
        let root = TempDir::new().unwrap();
        let (store, build) = imported(&root);
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let manager = Manager::from_store(store)
            .with_source_policy(SourcePolicy::Offline)
            .with_progress(move |event| sink.lock().unwrap().push(event));
        let installed = manager
            .ensure(&build.version)
            .profile("native")
            .retention(Retention::Selected)
            .run()
            .unwrap();
        assert_eq!(installed.version(), build.version);
        assert_eq!(installed.source(), "cache");
        assert!(!installed.reused());
        assert_eq!(installed.app_dir(), installed.root().join("resources/app"));
        assert!(installed.app_dir().join("wrapper.node").is_file());
        assert!(matches!(
            events.lock().unwrap().last(),
            Some(Progress::Ready)
        ));
        let again = manager
            .ensure(&build.version)
            .profile("native")
            .run()
            .unwrap();
        assert!(again.reused());
        assert_eq!(again.source(), "installed");
        assert_eq!(manager.installed().unwrap().len(), 1);
        assert_eq!(
            manager
                .resolve_installed(&build.version, "native")
                .unwrap()
                .sha256,
            build.sha256
        );
        manager.remove(&build.version, "native").unwrap();
        assert!(manager.installed().unwrap().is_empty());
        assert!(manager.verify(&build.version, "native").is_err());
    }

    #[test]
    fn offline_miss_and_cancellation_are_reported() {
        let root = TempDir::new().unwrap();
        let (store, build) = imported(&root);
        let manager = Manager::from_store(store).with_source_policy(SourcePolicy::Offline);
        let token = manager.cancel_token();
        token.cancel();
        let error = manager.ensure(&build.version).run().unwrap_err();
        assert!(error.to_string().contains("CANCELLED"));

        let empty = TempDir::new().unwrap();
        let manager = Manager::open(empty.path())
            .unwrap()
            .with_source_policy(SourcePolicy::Offline);
        let error = manager.ensure(&build.version).run().unwrap_err();
        assert!(error.to_string().contains("OFFLINE_MISS"));
    }

    #[test]
    fn ensure_recovers_a_damaged_archive_installation() {
        let root = TempDir::new().unwrap();
        let (store, build) = imported(&root);
        let manager = Manager::from_store(store).with_source_policy(SourcePolicy::Offline);
        let installed = manager
            .ensure(&build.version)
            .profile("native")
            .retention(Retention::Archive)
            .run()
            .unwrap();
        fs::write(installed.app_dir().join("wrapper.node"), b"changed").unwrap();
        assert!(manager.verify(&build.version, "native").is_err());
        let repaired = manager
            .ensure(&build.version)
            .profile("native")
            .retention(Retention::Archive)
            .run()
            .unwrap();
        assert_eq!(repaired.root(), installed.root());
        assert!(!repaired.reused());
        manager.verify(&build.version, "native").unwrap();
        assert!(root.path().join("corrupt").is_dir());
    }
}
