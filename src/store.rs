use crate::bundle::{self, native_bundle_name, native_manifest_name, NativeBundle};
use crate::download::{self, CancelToken, DownloadPolicy, Progress, ProgressFn};
use crate::{file_sha256, inspect, validate_path, Build, FileRecord, Registry, MAX_PACKAGE_BYTES};
use anyhow::{anyhow, bail, ensure, Context, Result};
use rustix::fs::{
    flock, open, openat, renameat_with, statat, AtFlags, FlockOperation, Mode, OFlags, RenameFlags,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Seek, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::{NamedTempFile, TempDir};
use ureq::OrAnyStatus;
use url::Url;

const MAX_INDEX_BYTES: u64 = 64 << 20;

/// User-owned cache and versioned installations. Use the same store as the CLI
/// with [`Store::for_user`] or an application-specific one with [`Store::open`].
pub struct Store {
    root: PathBuf,
}

/// How much of the unpacked package cache to keep after an installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retention {
    /// Keep the complete unpacked tree and original DEB.
    FullTree,
    /// Keep the original DEB for offline extraction, but remove the tree.
    Archive,
    /// Keep only installed profiles and their manifests.
    Selected,
}

impl Retention {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "full" | "full-tree" => Ok(Self::FullTree),
            "archive" => Ok(Self::Archive),
            "selected" => Ok(Self::Selected),
            _ => bail!("expected retention: full, archive or selected"),
        }
    }
}

/// Persistent metadata for one installed profile. It lives next to the tree so
/// installations remain usable without the package cache or a remote registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallManifest {
    pub schema: u32,
    pub build: Build,
    pub profile: String,
    pub files: Vec<FileRecord>,
}

/// One installed profile reported by [`Store::installed`].
#[derive(Debug, Clone, Serialize)]
pub struct Installed {
    pub version: String,
    pub sha256: String,
    pub profile: String,
    pub files: usize,
    pub path: PathBuf,
    pub app_dir: PathBuf,
}

/// A non-fatal problem found while scanning the store.
#[derive(Debug, Clone, Serialize)]
pub struct StoreIssue {
    pub path: PathBuf,
    pub message: String,
}

/// Estimated bytes to transfer and install for a selection.
#[derive(Debug, Serialize)]
pub struct Plan {
    pub version: String,
    pub sha256: String,
    pub source: &'static str,
    pub files: usize,
    pub install_bytes: u64,
    pub download_bytes: Option<u64>,
    pub cache_bytes: Option<u64>,
    pub peak_bytes: Option<u64>,
    pub selected: Vec<String>,
}

/// Space usage and counts for one store.
#[derive(Debug, Clone, Serialize)]
pub struct StoreStats {
    pub root: PathBuf,
    pub packages: usize,
    pub installed_builds: usize,
    pub installed_profiles: usize,
    pub cache_bytes: u64,
    pub install_bytes: u64,
    pub partial_bytes: u64,
    pub corrupt_bytes: u64,
    pub reclaimable_bytes: u64,
}

/// One cached package directory.
#[derive(Debug, Clone, Serialize)]
pub struct CacheEntry {
    pub version: Option<String>,
    pub sha256: String,
    pub tree: bool,
    pub deb: bool,
    pub tree_bytes: u64,
    pub deb_bytes: u64,
    pub total_bytes: u64,
    pub installed_profiles: usize,
}

/// One path removed or planned for removal.
#[derive(Debug, Clone, Serialize)]
pub struct RemovedEntry {
    pub path: PathBuf,
    pub kind: &'static str,
    pub bytes: u64,
}

/// Result of `cache clean`.
#[derive(Debug, Clone, Serialize)]
pub struct CleanReport {
    pub dry_run: bool,
    pub entries: Vec<RemovedEntry>,
    pub freed_bytes: u64,
}

/// Result of `gc`.
#[derive(Debug, Clone, Serialize)]
pub struct GcReport {
    pub dry_run: bool,
    pub entries: Vec<RemovedEntry>,
    pub freed_bytes: u64,
}

/// State of the local registry snapshot.
#[derive(Debug, Clone, Serialize)]
pub struct RegistryStatus {
    pub exists: bool,
    pub path: PathBuf,
    pub checked_at: Option<u64>,
    pub age_seconds: Option<u64>,
    pub source: Option<String>,
    pub builds: usize,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryMeta {
    schema: u32,
    checked_at: u64,
    source: String,
}

struct BuildLock {
    _file: File,
}

fn https_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw)?;
    ensure!(
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
        "expected an HTTPS URL without credentials"
    );
    Ok(url)
}

fn request(url: &Url) -> Result<ureq::Response> {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(20))
        .timeout(Duration::from_secs(600))
        .build()
        .get(url.as_str())
        .set("Accept-Encoding", "identity")
        .call()
        .or_any_status()
        // Transport errors can contain the full signed release-asset URL.
        .map_err(|e| anyhow!("{}: {}", url.origin().ascii_serialization(), e.kind()))
}

fn require_ok(response: ureq::Response) -> Result<ureq::Response> {
    ensure!(
        response.status() == 200,
        "unexpected HTTP status {}",
        response.status()
    );
    Ok(response)
}

fn path_bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_dir() {
        fs::read_dir(path)
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .map(|entry| path_bytes(&entry.path()))
                    .sum()
            })
            .unwrap_or(0)
    } else if meta.file_type().is_file() {
        meta.len()
    } else {
        0
    }
}

fn write_json_atomic(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("missing parent directory")?;
    fs::create_dir_all(parent)?;
    let mut temp = NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temp, value)?;
    writeln!(temp)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Read and validate a trusted JSON catalog from disk or HTTPS (no redirects).
/// Set `offline` to reject all URLs. To list the cache, use [`Store::registry`].
pub fn read_registry(location: &str, offline: bool) -> Result<Registry> {
    let reader: Box<dyn Read> = if location.contains("://") {
        ensure!(!offline, "OFFLINE_MISS: registry requires network access");
        let url = https_url(location)?;
        require_ok(request(&url)?)?.into_reader()
    } else {
        Box::new(File::open(location).with_context(|| format!("open registry {location}"))?)
    };
    let mut bytes = Vec::new();
    reader.take(MAX_INDEX_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_INDEX_BYTES,
        "index exceeds size limit"
    );
    let registry: Registry = serde_json::from_slice(&bytes)?;
    registry.validate()?;
    Ok(registry)
}

impl Store {
    /// Default user store directory: `LQPM_HOME`, then `$XDG_DATA_HOME/lqpm`,
    /// falling back to `$HOME/.local/share/lqpm`.
    pub fn user_root() -> Result<PathBuf> {
        if let Some(root) = env::var_os("LQPM_HOME") {
            return Ok(PathBuf::from(root));
        }
        let data = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share")))
            .context("set LQPM_HOME or HOME")?;
        Ok(data.join("lqpm"))
    }

    /// Share the CLI's store: `LQPM_HOME`, then `$XDG_DATA_HOME/lqpm`,
    /// falling back to `$HOME/.local/share/lqpm`. Does not access the network.
    pub fn for_user() -> Result<Self> {
        Self::open(&Self::user_root()?)
    }

    /// Open or create a store under a trusted directory.
    pub fn open(root: &Path) -> Result<Self> {
        ensure!(!root.as_os_str().is_empty(), "empty package store path");
        fs::create_dir_all(root)?;
        Ok(Self {
            root: root.canonicalize()?,
        })
    }

    /// Open an existing store without creating it. Useful for read-only mounts.
    pub fn open_existing(root: &Path) -> Result<Self> {
        ensure!(!root.as_os_str().is_empty(), "empty package store path");
        ensure!(
            root.is_dir(),
            "package store does not exist: {}",
            root.display()
        );
        Ok(Self {
            root: root.canonicalize()?,
        })
    }

    /// Open a store for read-only inspection. Writes will fail with an I/O error.
    pub fn open_read_only(root: &Path) -> Result<Self> {
        Self::open_existing(root)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Disk usage and counts for cache, installations and temporary data.
    pub fn stats(&self) -> Result<StoreStats> {
        let entries = self.cache_entries()?;
        let packages = self.root.join("packages");
        let reclaimable = entries
            .iter()
            .map(|entry| entry.tree_bytes + entry.deb_bytes)
            .sum::<u64>()
            + path_bytes(&self.root.join("partial"))
            + path_bytes(&self.root.join("corrupt"));
        Ok(StoreStats {
            root: self.root.clone(),
            packages: entries.len(),
            installed_builds: self.installed_builds()?.len(),
            installed_profiles: self.installed()?.len(),
            cache_bytes: path_bytes(&packages),
            install_bytes: path_bytes(&self.root.join("installs")),
            partial_bytes: path_bytes(&self.root.join("partial")),
            corrupt_bytes: path_bytes(&self.root.join("corrupt")),
            reclaimable_bytes: reclaimable,
        })
    }

    /// List cached package directories with their unpacked and archived sizes.
    pub fn cache_entries(&self) -> Result<Vec<CacheEntry>> {
        let packages = self.root.join("packages");
        if !packages.is_dir() {
            return Ok(Vec::new());
        }
        let mut entries = Vec::new();
        for entry in fs::read_dir(&packages)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let sha = entry.file_name().to_string_lossy().into_owned();
            let dir = entry.path();
            let build = File::open(dir.join("build.json"))
                .ok()
                .and_then(|file| serde_json::from_reader::<_, Build>(file).ok())
                .filter(|build| build.sha256 == sha);
            let tree = dir.join("tree");
            let deb = dir.join("package.deb");
            let tree_bytes = if tree.is_dir() { path_bytes(&tree) } else { 0 };
            let deb_bytes = if deb.is_file() {
                fs::metadata(&deb).map(|meta| meta.len()).unwrap_or(0)
            } else {
                0
            };
            let installed_profiles = build
                .as_ref()
                .map(|build| {
                    self.installed_manifests(build)
                        .map(|m| m.len())
                        .unwrap_or(0)
                })
                .unwrap_or(0);
            entries.push(CacheEntry {
                version: build.as_ref().map(|build| build.version.clone()),
                sha256: sha,
                tree: tree.is_dir(),
                deb: deb.is_file(),
                tree_bytes,
                deb_bytes,
                total_bytes: path_bytes(&dir),
                installed_profiles,
            });
        }
        entries.sort_by(|a, b| (&a.version, &a.sha256).cmp(&(&b.version, &b.sha256)));
        Ok(entries)
    }

    /// Remove unpacked trees and retained DEBs. Packages with no installed
    /// profile are removed entirely; installed profiles keep their metadata.
    pub fn clean_cache(&self, dry_run: bool) -> Result<CleanReport> {
        let packages = self.root.join("packages");
        let mut entries = Vec::new();
        let mut freed_bytes = 0u64;
        for entry in self.cache_entries()? {
            let dir = packages.join(&entry.sha256);
            if entry.installed_profiles == 0 {
                let bytes = path_bytes(&dir);
                if bytes > 0 {
                    entries.push(RemovedEntry {
                        path: dir.clone(),
                        kind: "package",
                        bytes,
                    });
                    freed_bytes += bytes;
                }
                if !dry_run && dir.try_exists()? {
                    fs::remove_dir_all(&dir)?;
                }
                continue;
            }
            let tree = dir.join("tree");
            if tree.is_dir() {
                entries.push(RemovedEntry {
                    path: tree.clone(),
                    kind: "tree",
                    bytes: entry.tree_bytes,
                });
                freed_bytes += entry.tree_bytes;
                if !dry_run {
                    fs::remove_dir_all(&tree)?;
                }
            }
            let deb = dir.join("package.deb");
            if deb.is_file() {
                entries.push(RemovedEntry {
                    path: deb.clone(),
                    kind: "deb",
                    bytes: entry.deb_bytes,
                });
                freed_bytes += entry.deb_bytes;
                if !dry_run {
                    fs::remove_file(&deb)?;
                }
            }
        }
        Ok(CleanReport {
            dry_run,
            entries,
            freed_bytes,
        })
    }

    /// Remove quarantined data, aborted partial downloads and orphan package
    /// directories that have neither a valid manifest nor an installation.
    pub fn gc(&self, dry_run: bool) -> Result<GcReport> {
        let mut entries = Vec::new();
        let mut freed_bytes = 0u64;
        for (subdir, kind) in [("corrupt", "corrupt"), ("partial", "partial")] {
            let dir = self.root.join(subdir);
            if !dir.is_dir() {
                continue;
            }
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let path = entry.path();
                if kind == "partial" && !self.partial_is_idle(&entry.file_name()) {
                    continue;
                }
                let bytes = path_bytes(&path);
                entries.push(RemovedEntry {
                    path: path.clone(),
                    kind,
                    bytes,
                });
                freed_bytes += bytes;
                if !dry_run {
                    let meta = fs::symlink_metadata(&path)?;
                    if meta.file_type().is_dir() {
                        fs::remove_dir_all(&path)?;
                    } else {
                        fs::remove_file(&path)?;
                    }
                }
            }
        }
        let packages = self.root.join("packages");
        if packages.is_dir() {
            for entry in fs::read_dir(&packages)? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let sha = entry.file_name().to_string_lossy().into_owned();
                let dir = entry.path();
                let valid = File::open(dir.join("build.json"))
                    .ok()
                    .and_then(|file| serde_json::from_reader::<_, Build>(file).ok())
                    .is_some_and(|build| build.sha256 == sha);
                let installed = self.root.join("installs").join(&sha).is_dir();
                if valid || installed {
                    continue;
                }
                let bytes = path_bytes(&dir);
                entries.push(RemovedEntry {
                    path: dir.clone(),
                    kind: "orphan-package",
                    bytes,
                });
                freed_bytes += bytes;
                if !dry_run {
                    fs::remove_dir_all(&dir)?;
                }
            }
        }
        Ok(GcReport {
            dry_run,
            entries,
            freed_bytes,
        })
    }

    fn partial_is_idle(&self, name: &std::ffi::OsStr) -> bool {
        let Some(name) = name.to_str() else {
            return true;
        };
        let Some(base) = name.strip_suffix(".part") else {
            return true;
        };
        let sha = base.strip_suffix(".native").unwrap_or(base);
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return true;
        }
        let lock_path = self.root.join("locks").join(format!("{sha}.lock"));
        if !lock_path.is_file() {
            return true;
        }
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&lock_path) else {
            return true;
        };
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {
                let _ = flock(&file, FlockOperation::Unlock);
                true
            }
            Err(_) => false,
        }
    }

    fn registry_index_path(&self) -> PathBuf {
        self.root.join("registry").join("index.json")
    }

    fn registry_meta_path(&self) -> PathBuf {
        self.root.join("registry").join("meta.json")
    }

    /// Load the last successfully saved registry snapshot, if any.
    pub fn cached_registry(&self) -> Result<Option<Registry>> {
        let path = self.registry_index_path();
        if !path.is_file() {
            return Ok(None);
        }
        let location = path.to_str().context("registry path must be UTF-8")?;
        Ok(Some(read_registry(location, true)?))
    }

    /// Persist a validated registry snapshot for offline resolution.
    pub fn save_registry(&self, registry: &Registry, source: &str) -> Result<()> {
        registry.validate()?;
        write_json_atomic(&self.registry_index_path(), registry)?;
        write_json_atomic(
            &self.registry_meta_path(),
            &RegistryMeta {
                schema: crate::SCHEMA,
                checked_at: now_seconds(),
                source: source.to_owned(),
            },
        )?;
        Ok(())
    }

    /// Describe the local registry snapshot without network access.
    pub fn registry_status(&self) -> Result<RegistryStatus> {
        let path = self.registry_index_path();
        let registry = self.cached_registry()?;
        let meta = File::open(self.registry_meta_path())
            .ok()
            .and_then(|file| serde_json::from_reader::<_, RegistryMeta>(file).ok())
            .filter(|meta| meta.schema == crate::SCHEMA);
        let checked_at = meta.as_ref().map(|meta| meta.checked_at);
        Ok(RegistryStatus {
            exists: registry.is_some(),
            path,
            checked_at,
            age_seconds: checked_at.map(|value| now_seconds().saturating_sub(value)),
            source: meta.map(|meta| meta.source),
            builds: registry.map(|registry| registry.builds.len()).unwrap_or(0),
        })
    }

    /// Fetch a registry and save it as the local snapshot.
    pub fn refresh_registry(&self, location: &str, offline: bool) -> Result<Registry> {
        ensure!(
            !offline,
            "OFFLINE_MISS: registry refresh requires network access"
        );
        let registry = read_registry(location, offline)?;
        self.save_registry(&registry, location)?;
        Ok(registry)
    }

    /// Validate and save a local registry file as the snapshot.
    pub fn import_registry(&self, path: &Path) -> Result<Registry> {
        let location = path.to_str().context("registry path must be UTF-8")?;
        let registry = read_registry(location, true)?;
        self.save_registry(&registry, location)?;
        Ok(registry)
    }

    /// Write the current snapshot to a new file without overwriting.
    pub fn export_registry(&self, path: &Path) -> Result<Registry> {
        let registry = self
            .cached_registry()?
            .context("no registry snapshot; run lqpm registry refresh")?;
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        serde_json::to_writer_pretty(&mut file, &registry)?;
        writeln!(file)?;
        Ok(registry)
    }

    fn cache(&self, build: &Build) -> PathBuf {
        self.root.join("packages").join(&build.sha256)
    }

    /// True when an unpacked tree or retained DEB is present locally.
    pub fn has_local_package(&self, build: &Build) -> bool {
        let cache = self.cache(build);
        cache.join("tree").is_dir() || cache.join("package.deb").is_file()
    }

    /// Quarantine corrupt cache artifacts so a repair or install can restore
    /// them from a valid DEB or a fresh download. Read-only exports never call
    /// this; they report corruption instead of changing the store.
    pub fn prepare_cache_for_fetch(&self, build: &Build) -> Result<()> {
        build.validate()?;
        let tree = self.cache(build).join("tree");
        if tree.is_dir() && !self.tree_valid(build)? {
            self.quarantine(&tree)?;
        }
        let deb = self.cache(build).join("package.deb");
        if deb.is_file() && file_sha256(&deb)? != build.sha256 {
            self.quarantine(&deb)?;
        }
        Ok(())
    }

    /// Move a damaged installation aside so an explicit install or repair can
    /// rebuild it. Healthy installations are left untouched.
    pub fn quarantine_corrupt_install(&self, build: &Build, profile: &str) -> Result<()> {
        let dir = self.target(build, profile)?;
        if dir.try_exists()? && self.verify(build, profile).is_err() {
            let _lock = self.lock_build(&build.sha256)?;
            if dir.try_exists()? && self.verify(build, profile).is_err() {
                self.quarantine(&dir)?;
            }
        }
        Ok(())
    }

    fn lock_build(&self, sha256: &str) -> Result<BuildLock> {
        let dir = self.root.join("locks");
        fs::create_dir_all(&dir)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(format!("{sha256}.lock")))?;
        flock(&file, FlockOperation::LockExclusive)?;
        Ok(BuildLock { _file: file })
    }

    /// Wait until another process finishes modifying this build's cache or
    /// installation. The lock is released before returning.
    pub fn wait_for_build(&self, build: &Build) -> Result<()> {
        let _lock = self.lock_build(&build.sha256)?;
        Ok(())
    }

    fn quarantine(&self, path: &Path) -> Result<()> {
        let dir = self.root.join("corrupt");
        fs::create_dir_all(&dir)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("entry");
        let target = dir.join(format!("{name}-{}-{stamp}", std::process::id()));
        if path.try_exists()? {
            fs::rename(path, &target).with_context(|| format!("quarantine {}", path.display()))?;
        }
        Ok(())
    }

    /// Enumerate healthy cached builds without consulting a remote registry.
    /// Corrupt entries are skipped; use [`Store::issues`] or `doctor` for details.
    pub fn registry(&self) -> Result<Registry> {
        Ok(self.scan()?.0)
    }

    /// Scan cached builds and report corrupt or incomplete entries separately.
    pub fn scan(&self) -> Result<(Registry, Vec<StoreIssue>)> {
        let mut registry = Registry::default();
        let mut issues = Vec::new();
        let packages = self.root.join("packages");
        if !packages.try_exists()? {
            return Ok((registry, issues));
        }
        for entry in fs::read_dir(packages)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let manifest = entry.path().join("build.json");
            let build: Build = match File::open(&manifest)
                .map_err(anyhow::Error::from)
                .and_then(|file| serde_json::from_reader(file).map_err(anyhow::Error::from))
            {
                Ok(build) => build,
                Err(error) => {
                    issues.push(StoreIssue {
                        path: manifest,
                        message: format!("unreadable build manifest: {error:#}"),
                    });
                    continue;
                }
            };
            if entry.file_name() != build.sha256.as_str() {
                issues.push(StoreIssue {
                    path: manifest,
                    message: "package directory digest mismatch".into(),
                });
                continue;
            }
            if let Err(error) = build.validate() {
                issues.push(StoreIssue {
                    path: manifest,
                    message: format!("invalid build manifest: {error:#}"),
                });
                continue;
            }
            if !registry.builds.iter().any(|b| b.sha256 == build.sha256) {
                registry.builds.push(build);
            }
        }
        registry
            .builds
            .sort_by(|a, b| (&a.version, &a.sha256).cmp(&(&b.version, &b.sha256)));
        Ok((registry, issues))
    }

    /// Return non-fatal cache issues without failing healthy builds.
    pub fn issues(&self) -> Result<Vec<StoreIssue>> {
        Ok(self.scan()?.1)
    }

    fn cache_valid(&self, build: &Build) -> Result<bool> {
        let dir = self.cache(build);
        let manifest = dir.join("build.json");
        let stored: Build = match File::open(&manifest)
            .map_err(anyhow::Error::from)
            .and_then(|file| serde_json::from_reader(file).map_err(anyhow::Error::from))
        {
            Ok(build) => build,
            Err(_) => return Ok(false),
        };
        if stored != *build {
            return Ok(false);
        }
        for file in &build.files {
            if verified(&dir.join("tree"), file, false).is_err() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn restore_tree_from_deb(&self, build: &Build) -> Result<bool> {
        let deb = self.cache(build).join("package.deb");
        if !deb.is_file() {
            return Ok(false);
        }
        let stage = TempDir::new_in(&self.root)?;
        let tree = stage.path().join("tree");
        fs::create_dir(&tree)?;
        let restored = inspect(&deb, &tree)?;
        ensure!(
            restored.sha256 == build.sha256 && restored.files == build.files,
            "INTEGRITY_MISMATCH: archived DEB differs from manifest"
        );
        let dest = self.cache(build).join("tree");
        if dest.try_exists()? {
            self.quarantine(&dest)?;
        }
        fs::rename(&tree, &dest)?;
        Ok(true)
    }

    /// Ensure the unpacked tree exists, restoring it from the retained DEB if
    /// necessary. No network access is performed.
    fn ensure_tree(&self, build: &Build) -> Result<()> {
        build.validate()?;
        let tree = self.cache(build).join("tree");
        if tree.is_dir() {
            if self.tree_valid(build)? {
                return Ok(());
            }
            self.quarantine(&tree)?;
        }
        let _lock = self.lock_build(&build.sha256)?;
        if tree.is_dir() {
            if self.tree_valid(build)? {
                return Ok(());
            }
            self.quarantine(&tree)?;
        }
        ensure!(
            self.restore_tree_from_deb(build)?,
            "CACHE_MISS: {} has no unpacked tree or retained DEB",
            build.version
        );
        Ok(())
    }

    /// Inspect a local DEB and populate the cache without any network access.
    pub fn import(&self, deb: &Path) -> Result<Build> {
        let meta = fs::metadata(deb).with_context(|| format!("open {}", deb.display()))?;
        ensure!(
            meta.is_file() && meta.len() <= MAX_PACKAGE_BYTES,
            "expected a regular DEB of at most 1 GiB"
        );
        let mut snapshot = NamedTempFile::new_in(&self.root)?;
        io::copy(
            &mut File::open(deb)?.take(MAX_PACKAGE_BYTES + 1),
            &mut snapshot,
        )?;
        let sha = file_sha256(snapshot.path())?;
        let _lock = self.lock_build(&sha)?;
        if let Ok(file) = File::open(self.root.join("packages").join(&sha).join("build.json")) {
            if let Ok(build) = serde_json::from_reader::<_, Build>(file) {
                if build.sha256 == sha && self.cache_valid(&build)? {
                    return Ok(build);
                }
            }
        }
        self.ingest_locked(snapshot.path(), None)
    }

    #[cfg(test)]
    fn ingest(&self, deb: &Path, expected: Option<&Build>) -> Result<Build> {
        let sha = file_sha256(deb)?;
        let _lock = self.lock_build(&sha)?;
        self.ingest_locked(deb, expected)
    }

    fn ingest_locked(&self, deb: &Path, expected: Option<&Build>) -> Result<Build> {
        let stage = TempDir::new_in(&self.root)?;
        let tree = stage.path().join("tree");
        fs::create_dir(&tree)?;
        let build = inspect(deb, &tree)?;
        if let Some(expected) = expected {
            ensure!(
                build.sha256 == expected.sha256
                    && build.version == expected.version
                    && build.files == expected.files,
                "INTEGRITY_MISMATCH: package contents differ from manifest"
            );
        }
        serde_json::to_writer(File::create(stage.path().join("build.json"))?, &build)?;
        fs::copy(deb, stage.path().join("package.deb"))?;
        let dest = self.cache(&build);
        fs::create_dir_all(self.root.join("packages"))?;
        if dest.try_exists()? {
            if self.cache_valid(&build)? {
                return Ok(build);
            }
            self.quarantine(&dest)?;
        }
        let staged = stage.keep();
        fs::rename(staged, dest)?;
        Ok(build)
    }

    /// Estimate costs without downloading or writing any files.
    pub fn plan(&self, build: &Build, files: &[&FileRecord]) -> Result<Plan> {
        build.validate()?;
        let install_bytes = files
            .iter()
            .try_fold(0u64, |n, f| n.checked_add(f.size))
            .context("invalid total size")?;
        let tree = self.cache(build).join("tree").is_dir();
        let installed = !self.installed_manifests(build)?.is_empty();
        let archived = self.cache(build).join("package.deb").is_file();
        let (source, download_bytes) = if tree {
            ("cache", Some(0))
        } else if installed {
            ("installed", Some(0))
        } else if archived {
            ("archive", Some(0))
        } else if !build.demo && allowed_package_source(build).is_ok() {
            ("deb", Some(build.size))
        } else {
            ("import_required", None)
        };
        let cache_bytes = if tree {
            build
                .files
                .iter()
                .try_fold(0u64, |n, f| n.checked_add(f.size))
        } else if archived {
            Some(build.size)
        } else {
            None
        };
        let peak_bytes = download_bytes
            .and_then(|download| install_bytes.checked_add(download))
            .and_then(|total| total.checked_add(cache_bytes.unwrap_or(0)));
        Ok(Plan {
            version: build.version.clone(),
            sha256: build.sha256.clone(),
            source,
            files: files.len(),
            install_bytes,
            download_bytes,
            cache_bytes,
            peak_bytes,
            selected: files.iter().map(|f| f.path.clone()).collect(),
        })
    }

    /// Populate a missing cache entry from the official source or its backup.
    /// `budget` caps the DEB transfer in bytes. `offline` rejects cache misses.
    /// Cached files are checked when they are exported or installed.
    pub fn fetch(&self, build: &Build, offline: bool, budget: Option<u64>) -> Result<()> {
        let policy = if offline {
            DownloadPolicy::offline(budget)
        } else {
            DownloadPolicy::online(budget)
        };
        self.fetch_with_policy(build, &policy, None, None).map(drop)
    }

    /// Fetch a DEB with an explicit retry/resume policy, optional cancellation
    /// and progress callback. Returns the number of downloaded DEB bytes.
    pub fn fetch_with_policy(
        &self,
        build: &Build,
        policy: &DownloadPolicy,
        cancel: Option<&CancelToken>,
        progress: Option<&ProgressFn>,
    ) -> Result<u64> {
        build.validate()?;
        if let Some(token) = cancel {
            token.check()?;
        }
        let tree = self.cache(build).join("tree");
        if tree.is_dir() {
            return Ok(0);
        }
        if self.cache(build).join("package.deb").is_file() {
            self.ensure_tree(build)?;
            return Ok(0);
        }
        ensure!(
            !policy.offline,
            "OFFLINE_MISS: import {} first",
            build.version
        );
        ensure!(!build.demo, "demo packages require local import");
        ensure!(
            policy.max_bytes.is_none_or(|n| n >= build.size),
            "DOWNLOAD_LIMIT: DEB requires {} bytes",
            build.size
        );
        let _lock = self.lock_build(&build.sha256)?;
        if tree.is_dir() {
            return Ok(0);
        }
        if self.cache(build).join("package.deb").is_file() {
            self.ensure_tree(build)?;
            return Ok(0);
        }
        download::emit(progress, Progress::Resolving);
        let source = allowed_package_source(build).ok();
        let mut candidates: Vec<(&'static str, Url)> = Vec::new();
        if let Some(source) = &source {
            candidates.push(("Tencent", source.clone()));
        }
        if let Some(mirror) = &policy.mirror {
            candidates.push((
                "mirror",
                mirror_url(
                    mirror,
                    &format!(
                        "linuxqq_{version}_{arch}.deb",
                        version = build.version,
                        arch = build.arch
                    ),
                )?,
            ));
        }
        if let Some(source) = &source {
            if source.path().starts_with("/qqfile/") {
                candidates.push((
                    "GitHub backup",
                    release_asset_url(
                        build,
                        &format!(
                            "linuxqq_{version}_{arch}.deb",
                            version = build.version,
                            arch = build.arch
                        ),
                    )?,
                ));
            }
        }
        ensure!(
            !candidates.is_empty(),
            "no package URL; import the DEB first or configure a mirror"
        );
        let partial = self
            .root
            .join("partial")
            .join(format!("{}.part", build.sha256));
        let mut last_error = None;
        for (index, (label, url)) in candidates.iter().enumerate() {
            let mut get = |target: &Url, range: Option<u64>| -> Result<ureq::Response> {
                let response = download::http_get(target, range, policy)?;
                if target.host_str() == Some("github.com")
                    && matches!(response.status(), 301 | 302 | 303 | 307 | 308)
                {
                    let locations = response.all("Location");
                    let [location] = locations.as_slice() else {
                        bail!("expected one GitHub release Location");
                    };
                    let redirect = https_url(location)?;
                    ensure!(
                        redirect.host_str() == Some("release-assets.githubusercontent.com")
                            && redirect.port().is_none()
                            && redirect
                                .path()
                                .starts_with("/github-production-release-asset/")
                            && redirect.fragment().is_none(),
                        "unsupported GitHub release redirect"
                    );
                    download::http_get(&redirect, range, policy)
                } else {
                    Ok(response)
                }
            };
            match download::download_to_file(
                url,
                &partial,
                build.size,
                &build.sha256,
                policy,
                cancel,
                progress,
                &mut get,
            ) {
                Ok(()) => {
                    download::emit(progress, Progress::Verifying);
                    self.ingest_locked(&partial, Some(build))?;
                    let _ = fs::remove_file(&partial);
                    download::emit(progress, Progress::Installing);
                    download::emit(progress, Progress::Ready);
                    return Ok(build.size);
                }
                Err(error) => {
                    let text = format!("{error:#}");
                    if text.contains("INTEGRITY_MISMATCH") || text.contains("CANCELLED") {
                        return Err(error);
                    }
                    last_error = Some(error);
                    if index + 1 < candidates.len() {
                        continue;
                    }
                    return Err(last_error
                        .take()
                        .unwrap()
                        .context(format!("{label} download failed")));
                }
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow!("no package source available")))
    }

    fn github_get(
        &self,
        url: &Url,
        policy: &DownloadPolicy,
        cancel: Option<&CancelToken>,
    ) -> Result<ureq::Response> {
        if let Some(token) = cancel {
            token.check()?;
        }
        let response = download::http_get(url, None, policy)?;
        if url.host_str() == Some("github.com")
            && matches!(response.status(), 301 | 302 | 303 | 307 | 308)
        {
            let locations = response.all("Location");
            let [location] = locations.as_slice() else {
                bail!("expected one GitHub release Location");
            };
            let redirect = https_url(location)?;
            ensure!(
                redirect.host_str() == Some("release-assets.githubusercontent.com")
                    && redirect.port().is_none()
                    && redirect
                        .path()
                        .starts_with("/github-production-release-asset/")
                    && redirect.fragment().is_none(),
                "unsupported GitHub release redirect"
            );
            return download::http_get(&redirect, None, policy);
        }
        Ok(response)
    }

    /// Download the native runtime bundle from the fixed GitHub Release and
    /// install it as the `native` profile. Returns the bundle transfer size.
    /// The catalog's file list, not the bundle's own metadata, is the trust root.
    pub fn fetch_native_bundle(
        &self,
        build: &Build,
        policy: &DownloadPolicy,
        cancel: Option<&CancelToken>,
        progress: Option<&ProgressFn>,
        retention: Retention,
    ) -> Result<u64> {
        build.validate()?;
        if let Some(token) = cancel {
            token.check()?;
        }
        if self.verify(build, "native").is_ok() {
            return Ok(0);
        }
        ensure!(
            !policy.offline,
            "OFFLINE_MISS: native bundle requires network access"
        );
        ensure!(!build.demo, "demo packages require local import");
        download::emit(progress, Progress::Resolving);
        let _lock = self.lock_build(&build.sha256)?;
        if self.verify(build, "native").is_ok() {
            return Ok(0);
        }
        let mut pairs: Vec<(&'static str, Url, Url)> = Vec::new();
        if let Some(mirror) = &policy.mirror {
            pairs.push((
                "mirror",
                mirror_url(mirror, &native_manifest_name(build))?,
                mirror_url(mirror, &native_bundle_name(build))?,
            ));
        }
        pairs.push((
            "GitHub backup",
            release_asset_url(build, &native_manifest_name(build))?,
            release_asset_url(build, &native_bundle_name(build))?,
        ));
        let partial = self
            .root
            .join("partial")
            .join(format!("{}.native.part", build.sha256));
        let mut chosen: Option<NativeBundle> = None;
        let mut last_error: Option<anyhow::Error> = None;
        for (index, (label, manifest_url, bundle_url)) in pairs.iter().enumerate() {
            if let Some(token) = cancel {
                token.check()?;
            }
            let response = match self.github_get(manifest_url, policy, cancel) {
                Ok(response) => response,
                Err(error) => {
                    last_error = Some(error);
                    if index + 1 < pairs.len() {
                        continue;
                    }
                    return Err(last_error
                        .take()
                        .unwrap()
                        .context(format!("{label} native manifest failed")));
                }
            };
            if response.status() != 200 {
                last_error = Some(anyhow!(
                    "unexpected HTTP status {} for native bundle manifest",
                    response.status()
                ));
                if index + 1 < pairs.len() {
                    continue;
                }
                return Err(last_error
                    .take()
                    .unwrap()
                    .context(format!("{label} native manifest failed")));
            }
            let mut bytes = Vec::new();
            response
                .into_reader()
                .take((1 << 20) + 1)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() <= 1 << 20,
                "native bundle manifest is too large"
            );
            let manifest: NativeBundle = match serde_json::from_slice(&bytes) {
                Ok(manifest) => manifest,
                Err(error) => {
                    last_error = Some(error.into());
                    if index + 1 < pairs.len() {
                        continue;
                    }
                    return Err(last_error
                        .take()
                        .unwrap()
                        .context(format!("{label} native manifest failed")));
                }
            };
            if let Err(error) = manifest.validate(build) {
                last_error = Some(error);
                if index + 1 < pairs.len() {
                    continue;
                }
                return Err(last_error
                    .take()
                    .unwrap()
                    .context(format!("{label} native manifest failed")));
            }
            ensure!(
                policy.max_bytes.is_none_or(|n| n >= manifest.bundle.size),
                "DOWNLOAD_LIMIT: native bundle requires {} bytes",
                manifest.bundle.size
            );
            let mut get = |target: &Url, range: Option<u64>| -> Result<ureq::Response> {
                let response = download::http_get(target, range, policy)?;
                if target.host_str() == Some("github.com")
                    && matches!(response.status(), 301 | 302 | 303 | 307 | 308)
                {
                    let locations = response.all("Location");
                    let [location] = locations.as_slice() else {
                        bail!("expected one GitHub release Location");
                    };
                    let redirect = https_url(location)?;
                    ensure!(
                        redirect.host_str() == Some("release-assets.githubusercontent.com")
                            && redirect.port().is_none()
                            && redirect
                                .path()
                                .starts_with("/github-production-release-asset/")
                            && redirect.fragment().is_none(),
                        "unsupported GitHub release redirect"
                    );
                    download::http_get(&redirect, range, policy)
                } else {
                    Ok(response)
                }
            };
            match download::download_to_file(
                bundle_url,
                &partial,
                manifest.bundle.size,
                &manifest.bundle.sha256,
                policy,
                cancel,
                progress,
                &mut get,
            ) {
                Ok(()) => {
                    chosen = Some(manifest);
                    break;
                }
                Err(error) => {
                    let text = format!("{error:#}");
                    if text.contains("INTEGRITY_MISMATCH") || text.contains("CANCELLED") {
                        return Err(error);
                    }
                    last_error = Some(error);
                    if index + 1 < pairs.len() {
                        continue;
                    }
                    return Err(last_error
                        .take()
                        .unwrap()
                        .context(format!("{label} native bundle failed")));
                }
            }
        }
        let manifest = chosen.ok_or_else(|| {
            last_error
                .take()
                .unwrap_or_else(|| anyhow!("no native bundle source available"))
        })?;
        download::emit(progress, Progress::Extracting);
        let stage = TempDir::new_in(&self.root)?;
        let app = stage.path().join("app");
        if let Err(error) = bundle::extract_native(&partial, &app, build) {
            let _ = fs::remove_file(&partial);
            return Err(error);
        }
        if let Some(token) = cancel {
            token.check()?;
        }
        download::emit(progress, Progress::Installing);
        let installed = self.install_from_locked(
            build,
            "native",
            |file| {
                let rel = file
                    .path
                    .strip_prefix("resources/app/")
                    .with_context(|| format!("native file outside resources/app: {}", file.path))?;
                Ok(app.join(rel))
            },
            retention,
        );
        if installed.is_ok() {
            let _ = fs::remove_file(&partial);
            download::emit(progress, Progress::Ready);
        }
        installed.map(|_| manifest.bundle.size)
    }

    #[cfg(test)]
    fn fetch_with(
        &self,
        build: &Build,
        offline: bool,
        budget: Option<u64>,
        get: impl FnMut(&Url) -> Result<ureq::Response>,
    ) -> Result<()> {
        build.validate()?;
        if self.cache(build).is_dir() {
            return Ok(());
        }
        ensure!(!offline, "OFFLINE_MISS: import {} first", build.version);
        ensure!(!build.demo, "demo packages require local import");
        ensure!(
            budget.is_none_or(|n| n >= build.size),
            "DOWNLOAD_LIMIT: DEB requires {} bytes",
            build.size
        );
        let mut file = NamedTempFile::new_in(&self.root)?;
        // Select the source before reading any DEB bytes. Never retry a partial
        // transfer or a failed verification, even with a larger download budget.
        let response = package_response(build, get)?;
        if let Some(length) = response.header("Content-Length") {
            ensure!(
                length.parse::<u64>().ok() == Some(build.size),
                "INTEGRITY_MISMATCH: DEB size"
            );
        }
        let read = io::copy(&mut response.into_reader().take(build.size), &mut file)?;
        ensure!(
            read == build.size && file_sha256(file.path())? == build.sha256,
            "INTEGRITY_MISMATCH: DEB size or SHA-256"
        );
        self.ingest(file.path(), Some(build))?;
        Ok(())
    }

    /// Check all names and the output location before fetching a DEB. Export
    /// repeats the checks because another process can claim the name meanwhile.
    pub fn check_export(build: &Build, paths: &[String], dest: &Path) -> Result<()> {
        export_records(build, paths)?;
        Output::new(dest)?;
        Ok(())
    }

    /// True when every selected file is already available from a cache tree or
    /// an installed profile. No download is needed in that case.
    pub fn has_export_source(&self, build: &Build, paths: &[String]) -> Result<bool> {
        let files = export_records(build, paths)?;
        let roots = self.source_roots(build)?;
        for file in files {
            if self.find_source(&roots, file).is_err() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Like [`Store::has_export_source`], but never restores a missing tree
    /// from a retained DEB. Suitable for read-only mounts.
    pub fn has_export_source_without_restore(
        &self,
        build: &Build,
        paths: &[String],
    ) -> Result<bool> {
        let files = export_records(build, paths)?;
        let mut roots = Vec::new();
        let tree = self.cache(build).join("tree");
        if tree.is_dir() {
            roots.push(tree);
        }
        for manifest in self.installed_manifests(build)? {
            let root = self.install_root(&manifest.build, &manifest.files);
            if root.is_dir() {
                roots.push(root);
            }
        }
        for file in files {
            if self.find_source(&roots, file).is_err() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Return the verified local path of one file from cache or an installation.
    pub fn source_path(&self, build: &Build, path: &str) -> Result<PathBuf> {
        let file = build.file(path)?;
        let roots = self.source_roots(build)?;
        let root = self.find_source(&roots, file)?;
        Ok(root.join(&file.path))
    }

    fn source_roots(&self, build: &Build) -> Result<Vec<PathBuf>> {
        let mut roots = Vec::new();
        let tree = self.cache(build).join("tree");
        if tree.is_dir() {
            roots.push(tree);
        } else if self.cache(build).join("package.deb").is_file() {
            self.ensure_tree(build)?;
            roots.push(self.cache(build).join("tree"));
        }
        for manifest in self.installed_manifests(build)? {
            let root = self.install_root(&manifest.build, &manifest.files);
            if root.is_dir() {
                roots.push(root);
            }
        }
        Ok(roots)
    }

    fn find_source(&self, roots: &[PathBuf], file: &FileRecord) -> Result<PathBuf> {
        for root in roots {
            let path = root.join(&file.path);
            if path.is_file() {
                return Ok(root.clone());
            }
        }
        bail!(
            "CACHE_MISS: {} is not available in the local store",
            file.path
        )
    }

    /// Verify and export one cached or installed file without overwriting.
    pub fn export(&self, build: &Build, path: &str, output: &Path) -> Result<()> {
        build.validate()?;
        let file = build.file(path)?;
        ensure!(
            !output.as_os_str().as_encoded_bytes().ends_with(b"/"),
            "expected an output file, not a directory"
        );
        let roots = self.source_roots(build)?;
        let source = self.find_source(&roots, file)?;
        let out = Output::new(output)?;
        let parent = fd_path(&out.parent);
        let mut temp = NamedTempFile::new_in(&parent)?;
        copy_record(&source, file, temp.as_file_mut())?;
        temp.persist_noclobber(parent.join(out.name))
            .map_err(|e| e.error)
            .with_context(|| format!("write {}", output.display()))?;
        Ok(())
    }

    /// Atomically export cached or installed files to a new directory,
    /// preserving paths relative to `/opt/QQ`. The parent must exist and may
    /// not contain symlinks. Requires Linux `/proc/self/fd` and `renameat2`.
    pub fn export_many(&self, build: &Build, paths: &[String], dest: &Path) -> Result<()> {
        let files = export_records(build, paths)?;
        let roots = self.source_roots(build)?;
        let out = Output::new(dest)?;
        let stage = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(fd_path(&out.parent))?;
        let stage_dir = open(stage.path(), dir_flags(), Mode::empty())?;
        let tree = fd_path(&stage_dir).join("tree");
        fs::create_dir(&tree)?;
        for file in files {
            let source = self.find_source(&roots, file)?;
            let path = tree.join(&file.path);
            fs::create_dir_all(path.parent().context("missing parent")?)?;
            copy_record(&source, file, &mut File::create_new(path)?)?;
        }
        out.publish(&stage_dir)
            .with_context(|| format!("publish {}", dest.display()))
    }

    fn tree_valid(&self, build: &Build) -> Result<bool> {
        let tree = self.cache(build).join("tree");
        for file in &build.files {
            if verified(&tree, file, false).is_err() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn profile_id(files: &[FileRecord]) -> Result<String> {
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(files)?)))
    }

    fn install_root(&self, build: &Build, files: &[FileRecord]) -> PathBuf {
        self.root
            .join("installs")
            .join(&build.sha256)
            .join(Self::profile_id(files).unwrap_or_default())
    }

    fn manifest_path(&self, build: &Build, profile: &str) -> Result<PathBuf> {
        let files: Vec<FileRecord> = build.select(profile)?.into_iter().cloned().collect();
        Ok(self.manifest_path_for_files(build, &files))
    }

    fn manifest_path_for_files(&self, build: &Build, files: &[FileRecord]) -> PathBuf {
        self.root.join("installs").join(&build.sha256).join(format!(
            "{}.json",
            Self::profile_id(files).unwrap_or_default()
        ))
    }

    fn target(&self, build: &Build, profile: &str) -> Result<PathBuf> {
        build.validate()?;
        let files: Vec<FileRecord> = build.select(profile)?.into_iter().cloned().collect();
        Ok(self.install_root(build, &files))
    }

    fn write_manifest(&self, manifest: &InstallManifest) -> Result<()> {
        let id = Self::profile_id(&manifest.files)?;
        let path = self
            .root
            .join("installs")
            .join(&manifest.build.sha256)
            .join(format!("{id}.json"));
        fs::create_dir_all(path.parent().context("missing install directory")?)?;
        let mut temp = NamedTempFile::new_in(path.parent().context("missing manifest parent")?)?;
        serde_json::to_writer(&mut temp, manifest)?;
        writeln!(temp)?;
        temp.as_file().sync_all()?;
        temp.persist(&path)?;
        Ok(())
    }

    fn read_manifest(&self, path: &Path) -> Result<InstallManifest> {
        let manifest: InstallManifest = serde_json::from_reader(File::open(path)?)?;
        ensure!(
            manifest.schema == crate::SCHEMA
                && manifest.build.validate().is_ok()
                && manifest
                    .files
                    .iter()
                    .all(|f| manifest.build.files.contains(f)),
            "invalid install manifest: {}",
            path.display()
        );
        Ok(manifest)
    }

    fn installed_manifests(&self, build: &Build) -> Result<Vec<InstallManifest>> {
        let dir = self.root.join("installs").join(&build.sha256);
        let mut manifests = Vec::new();
        if dir.is_dir() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                if entry.path().extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(manifest) = self.read_manifest(&entry.path()) {
                    if manifest.build.sha256 == build.sha256 {
                        manifests.push(manifest);
                    }
                }
            }
        }
        // 0.1 installations predate manifests. Infer them from the cache
        // metadata when the profile directory exists at its content address.
        for profile in build.profiles.keys() {
            if manifests.iter().any(|m| &m.profile == profile) {
                continue;
            }
            let files: Vec<FileRecord> = build.select(profile)?.into_iter().cloned().collect();
            if self.install_root(build, &files).is_dir() {
                manifests.push(InstallManifest {
                    schema: crate::SCHEMA,
                    build: build.clone(),
                    profile: profile.clone(),
                    files,
                });
            }
        }
        Ok(manifests)
    }

    /// Enumerate installed profiles, including stores without package caches.
    pub fn installed(&self) -> Result<Vec<Installed>> {
        let mut result = Vec::new();
        for build in self.installed_builds()? {
            for manifest in self.installed_manifests(&build)? {
                let root = self.install_root(&manifest.build, &manifest.files);
                if !root.is_dir() {
                    continue;
                }
                let app_dir = root.join("resources/app");
                result.push(Installed {
                    version: manifest.build.version.clone(),
                    sha256: manifest.build.sha256.clone(),
                    profile: manifest.profile.clone(),
                    files: manifest.files.len(),
                    path: root,
                    app_dir,
                });
            }
        }
        result.sort_by(|a, b| {
            (&a.version, &a.sha256, &a.profile).cmp(&(&b.version, &b.sha256, &b.profile))
        });
        Ok(result)
    }

    /// Resolve a selector against installed profiles only.
    pub fn resolve_installed(&self, selector: &str, profile: &str) -> Result<Build> {
        let mut builds: Vec<Build> = Vec::new();
        for build in self.installed_builds()? {
            if self
                .installed_manifests(&build)?
                .iter()
                .any(|manifest| manifest.profile == profile)
            {
                builds.push(build);
            }
        }
        Registry {
            schema: crate::SCHEMA,
            builds,
        }
        .resolve(selector)
        .context(format!("no matching installed build: {selector}"))
        .cloned()
    }

    /// Build identities that have at least one installation directory.
    pub fn installed_builds(&self) -> Result<Vec<Build>> {
        let base = self.root.join("installs");
        let mut builds: Vec<Build> = Vec::new();
        if base.is_dir() {
            for build_dir in fs::read_dir(&base)? {
                let build_dir = build_dir?;
                if !build_dir.file_type()?.is_dir() {
                    continue;
                }
                for entry in fs::read_dir(build_dir.path())? {
                    let entry = entry?;
                    if entry.path().extension().and_then(|s| s.to_str()) != Some("json") {
                        continue;
                    }
                    let Ok(manifest) = self.read_manifest(&entry.path()) else {
                        continue;
                    };
                    if self.install_root(&manifest.build, &manifest.files).is_dir()
                        && !builds.iter().any(|b| b.sha256 == manifest.build.sha256)
                    {
                        builds.push(manifest.build);
                    }
                }
            }
        }
        for build in self.registry()?.builds {
            if !builds.iter().any(|b| b.sha256 == build.sha256)
                && !self.installed_manifests(&build)?.is_empty()
            {
                builds.push(build);
            }
        }
        builds.sort_by(|a, b| (&a.version, &a.sha256).cmp(&(&b.version, &b.sha256)));
        Ok(builds)
    }

    fn copy_file(source: &Path, file: &FileRecord, dest: &mut File) -> Result<()> {
        let src = File::open(source).with_context(|| format!("open {}", file.path))?;
        ensure!(
            src.metadata()?.len() == file.size
                && io::copy(&mut src.take(file.size), dest)? == file.size,
            "INTEGRITY_MISMATCH: {}",
            file.path
        );
        dest.rewind()?;
        verify_contents(dest, file, false)?;
        dest.set_permissions(Permissions::from_mode(permissions(file)))?;
        Ok(())
    }

    fn install_from<F>(
        &self,
        build: &Build,
        profile: &str,
        source: F,
        retention: Retention,
    ) -> Result<PathBuf>
    where
        F: Fn(&FileRecord) -> Result<PathBuf>,
    {
        let files: Vec<FileRecord> = build.select(profile)?.into_iter().cloned().collect();
        self.install_files(build, profile, files, source, retention)
    }

    fn install_from_locked<F>(
        &self,
        build: &Build,
        profile: &str,
        source: F,
        retention: Retention,
    ) -> Result<PathBuf>
    where
        F: Fn(&FileRecord) -> Result<PathBuf>,
    {
        let files: Vec<FileRecord> = build.select(profile)?.into_iter().cloned().collect();
        self.install_files_locked(build, profile, files, source, retention)
    }

    fn install_files<F>(
        &self,
        build: &Build,
        profile: &str,
        files: Vec<FileRecord>,
        source: F,
        retention: Retention,
    ) -> Result<PathBuf>
    where
        F: Fn(&FileRecord) -> Result<PathBuf>,
    {
        let _lock = self.lock_build(&build.sha256)?;
        self.install_files_locked(build, profile, files, source, retention)
    }

    fn install_files_locked<F>(
        &self,
        build: &Build,
        profile: &str,
        files: Vec<FileRecord>,
        source: F,
        retention: Retention,
    ) -> Result<PathBuf>
    where
        F: Fn(&FileRecord) -> Result<PathBuf>,
    {
        build.validate()?;
        ensure!(!files.is_empty(), "no files selected");
        let mut selected = HashSet::new();
        for file in &files {
            ensure!(
                build.files.contains(file) && selected.insert(file.path.as_str()),
                "invalid or duplicate file: {}",
                file.path
            );
        }
        let dir = self.install_root(build, &files);
        if dir.try_exists()? {
            return self.verify_files(&files, &dir).map(|()| dir);
        }
        let stage = TempDir::new_in(&self.root)?;
        for file in &files {
            let source = source(file)?;
            let dest = stage.path().join(&file.path);
            fs::create_dir_all(dest.parent().context("missing parent")?)?;
            let mut output = File::create_new(&dest)?;
            Self::copy_file(&source, file, &mut output)?;
        }
        fs::create_dir_all(dir.parent().context("missing installation directory")?)?;
        let manifest = InstallManifest {
            schema: crate::SCHEMA,
            build: build.clone(),
            profile: profile.to_owned(),
            files: files.clone(),
        };
        self.write_manifest(&manifest)?;
        let staged = stage.keep();
        if let Err(error) = fs::rename(&staged, &dir) {
            if dir.try_exists()? {
                let _ = fs::remove_dir_all(&staged);
                return self.verify_files(&files, &dir).map(|()| dir);
            }
            return Err(error.into());
        }
        self.prune_cache(build, retention)?;
        Ok(dir)
    }

    /// Fetch and install the native profile, or verify the existing
    /// installation. Returns its `resources/app` directory. The default
    /// retention keeps only the installed native files.
    pub fn ensure_native(
        &self,
        build: &Build,
        offline: bool,
        budget: Option<u64>,
    ) -> Result<PathBuf> {
        self.ensure_native_with_retention(build, offline, budget, Retention::Selected)
    }

    pub fn ensure_native_with_retention(
        &self,
        build: &Build,
        offline: bool,
        budget: Option<u64>,
        retention: Retention,
    ) -> Result<PathBuf> {
        let native = build.select("native")?;
        for path in crate::model::native_paths() {
            ensure!(
                native.iter().any(|f| f.path == path),
                "native profile lacks {path}"
            );
        }
        if let Ok(root) = self.verify(build, "native") {
            return Ok(root.join("resources/app"));
        }
        self.fetch(build, offline, budget)?;
        Ok(self
            .install_with_retention(build, "native", retention)?
            .join("resources/app"))
    }

    /// Materialize a cached profile (`full` or `native`) and return its root.
    /// Existing installations are verified rather than overwritten.
    pub fn install(&self, build: &Build, profile: &str) -> Result<PathBuf> {
        self.install_with_retention(build, profile, Retention::FullTree)
    }

    /// Install a profile, then apply the requested cache retention policy.
    pub fn install_with_retention(
        &self,
        build: &Build,
        profile: &str,
        retention: Retention,
    ) -> Result<PathBuf> {
        let dir = self.target(build, profile)?;
        if !dir.try_exists()? {
            if let Err(error) = self.ensure_tree(build) {
                // Another process may have completed the installation and
                // applied its retention policy before we acquired the lock.
                if dir.try_exists()? {
                    return self.verify(build, profile);
                }
                return Err(error);
            }
        }
        let tree = self.cache(build).join("tree");
        self.install_from(
            build,
            profile,
            |file| {
                let path = tree.join(&file.path);
                ensure!(
                    path.is_file(),
                    "CACHE_MISS: {} is not unpacked; restore or fetch the package first",
                    file.path
                );
                Ok(path)
            },
            retention,
        )
    }

    /// Install a profile from an already extracted tree laid out like `/opt/QQ`.
    /// Every selected file is re-verified against the catalog before publishing.
    pub fn install_from_tree(
        &self,
        build: &Build,
        profile: &str,
        tree: &Path,
        retention: Retention,
    ) -> Result<PathBuf> {
        self.install_from(build, profile, |file| Ok(tree.join(&file.path)), retention)
    }

    /// Install an arbitrary subset of a build's files as a `custom` profile.
    /// The selection is content-addressed, so equal selections share a directory.
    pub fn install_selection(
        &self,
        build: &Build,
        files: Vec<FileRecord>,
        retention: Retention,
    ) -> Result<PathBuf> {
        let dir = self.install_root(build, &files);
        if !dir.try_exists()? {
            if let Err(error) = self.ensure_tree(build) {
                if dir.try_exists()? {
                    return self.verify_files(&files, &dir).map(|()| dir);
                }
                return Err(error);
            }
        }
        let tree = self.cache(build).join("tree");
        self.install_files(
            build,
            "custom",
            files,
            |file| {
                let path = tree.join(&file.path);
                ensure!(
                    path.is_file(),
                    "CACHE_MISS: {} is not unpacked; restore or fetch the package first",
                    file.path
                );
                Ok(path)
            },
            retention,
        )
    }

    /// Verify an arbitrary selection previously installed as a `custom` profile.
    pub fn verify_selection(&self, build: &Build, files: &[FileRecord]) -> Result<PathBuf> {
        build.validate()?;
        let root = self.install_root(build, files);
        ensure!(root.is_dir(), "{} (custom) is not installed", build.version);
        self.verify_files(files, &root)?;
        Ok(root)
    }

    /// Rebuild an arbitrary selection from local cache or a retained DEB.
    pub fn repair_selection(
        &self,
        build: &Build,
        files: Vec<FileRecord>,
        retention: Retention,
    ) -> Result<PathBuf> {
        let dir = self.install_root(build, &files);
        if dir.try_exists()? && self.verify_files(&files, &dir).is_ok() {
            return Ok(dir);
        }
        {
            let _lock = self.lock_build(&build.sha256)?;
            if dir.try_exists()? && self.verify_files(&files, &dir).is_err() {
                self.quarantine(&dir)?;
            }
            let tree = self.cache(build).join("tree");
            if tree.try_exists()? && !self.tree_valid(build)? {
                self.quarantine(&tree)?;
            }
        }
        self.ensure_tree(build)?;
        self.install_selection(build, files, retention)
    }

    /// Remove one content-addressed custom selection.
    pub fn uninstall_selection(&self, build: &Build, files: &[FileRecord]) -> Result<()> {
        let dir = self.install_root(build, files);
        let manifest = self.manifest_path_for_files(build, files);
        let _lock = self.lock_build(&build.sha256)?;
        if dir.try_exists()? {
            fs::remove_dir_all(&dir)?;
        }
        if manifest.try_exists()? {
            fs::remove_file(&manifest)?;
        }
        Ok(())
    }

    /// Rebuild an installed profile from local cache or retained DEB.
    pub fn repair(&self, build: &Build, profile: &str) -> Result<PathBuf> {
        self.repair_with_retention(build, profile, Retention::FullTree)
    }

    /// Rebuild an installed profile and apply the requested cache retention.
    pub fn repair_with_retention(
        &self,
        build: &Build,
        profile: &str,
        retention: Retention,
    ) -> Result<PathBuf> {
        let dir = self.target(build, profile)?;
        if dir.try_exists()? && self.verify(build, profile).is_ok() {
            return Ok(dir);
        }
        {
            let _lock = self.lock_build(&build.sha256)?;
            if dir.try_exists()? && self.verify(build, profile).is_err() {
                self.quarantine(&dir)?;
            }
            let tree = self.cache(build).join("tree");
            if tree.try_exists()? && !self.tree_valid(build)? {
                self.quarantine(&tree)?;
            }
        }
        self.ensure_tree(build)?;
        self.install_with_retention(build, profile, retention)
    }

    /// Remove an installed profile and its manifest. The package cache is kept.
    pub fn uninstall(&self, build: &Build, profile: &str) -> Result<()> {
        let dir = self.target(build, profile)?;
        let manifest = self.manifest_path(build, profile)?;
        let _lock = self.lock_build(&build.sha256)?;
        if dir.try_exists()? {
            fs::remove_dir_all(&dir)?;
        }
        if manifest.try_exists()? {
            fs::remove_file(&manifest)?;
        }
        Ok(())
    }

    /// Remove unpacked and/or archived cache data for one build.
    pub fn prune_cache(&self, build: &Build, retention: Retention) -> Result<()> {
        if retention == Retention::FullTree {
            return Ok(());
        }
        let tree = self.cache(build).join("tree");
        if tree.try_exists()? {
            fs::remove_dir_all(&tree)?;
        }
        if retention == Retention::Selected {
            let deb = self.cache(build).join("package.deb");
            if deb.try_exists()? {
                fs::remove_file(&deb)?;
            }
        }
        Ok(())
    }

    fn verify_files(&self, files: &[FileRecord], root: &Path) -> Result<()> {
        let mut expected = HashSet::new();
        for file in files {
            verified(root, file, true)?;
            expected.insert(root.join(&file.path));
        }
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    pending.push(entry.path());
                } else {
                    ensure!(
                        kind.is_file() && expected.remove(&entry.path()),
                        "INTEGRITY_MISMATCH: unexpected entry {}",
                        entry.path().display()
                    );
                }
            }
        }
        ensure!(expected.is_empty(), "INTEGRITY_MISMATCH: missing entries");
        Ok(())
    }

    /// Check installed paths, modes, sizes and digests and return the profile root.
    pub fn verify(&self, build: &Build, profile: &str) -> Result<PathBuf> {
        let files: Vec<FileRecord> = build.select(profile)?.into_iter().cloned().collect();
        let root = self.install_root(build, &files);
        ensure!(
            root.is_dir(),
            "{} ({profile}) is not installed",
            build.version
        );
        self.verify_files(&files, &root)?;
        Ok(root)
    }

    /// Verify one installed profile or custom selection using its manifest.
    pub fn verify_installed(&self, installed: &Installed) -> Result<()> {
        let dir = self.root.join("installs").join(&installed.sha256);
        if dir.is_dir() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                if entry.path().extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(manifest) = self.read_manifest(&entry.path()) {
                    let root = self.install_root(&manifest.build, &manifest.files);
                    if root == installed.path {
                        ensure!(
                            root.is_dir(),
                            "{} ({}) is not installed",
                            installed.version,
                            installed.profile
                        );
                        return self.verify_files(&manifest.files, &root);
                    }
                }
            }
        }
        if let Some(build) = self
            .installed_builds()?
            .into_iter()
            .find(|build| build.sha256 == installed.sha256)
        {
            if build.profiles.contains_key(&installed.profile) {
                self.verify(&build, &installed.profile)?;
                return Ok(());
            }
        }
        bail!("missing install manifest for {}", installed.path.display())
    }
}

fn export_records<'a>(build: &'a Build, paths: &[String]) -> Result<Vec<&'a FileRecord>> {
    build.validate()?;
    ensure!(!paths.is_empty(), "no files selected");
    let index: HashMap<_, _> = build.files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut selected = HashSet::new();
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        validate_path(path)?;
        ensure!(selected.insert(path.as_str()), "duplicate file: {path}");
        files.push(
            *index
                .get(path.as_str())
                .with_context(|| format!("file not found: {path}"))?,
        );
    }
    for path in paths {
        for (slash, _) in path.match_indices('/') {
            ensure!(
                !selected.contains(&path[..slash]),
                "file/directory conflict: {path}"
            );
        }
    }
    Ok(files)
}

fn dir_flags() -> OFlags {
    OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

// Pin each directory rather than checking a path and resolving it again later.
fn directory(path: &Path) -> Result<OwnedFd> {
    let mut dir = open(".", dir_flags(), Mode::empty())?;
    for part in path.components() {
        dir = openat(&dir, part.as_os_str(), dir_flags(), Mode::empty())?;
    }
    Ok(dir)
}

// Let path-based APIs operate relative to an already-open Linux directory.
fn fd_path(dir: &OwnedFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

struct Output<'a> {
    parent: OwnedFd,
    name: &'a OsStr,
}

impl<'a> Output<'a> {
    fn new(dest: &'a Path) -> Result<Self> {
        ensure!(
            !dest.as_os_str().as_encoded_bytes().ends_with(b"/."),
            "expected a new output name"
        );
        let name = dest.file_name().context("expected a new output name")?;
        let parent = directory(dest.parent().context("missing output parent")?)
            .with_context(|| format!("open output parent without symlinks: {}", dest.display()))?;
        match statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Err(rustix::io::Errno::NOENT) => Ok(Self { parent, name }),
            Err(e) => Err(e.into()),
            Ok(_) => bail!("output already exists: {}", dest.display()),
        }
    }

    fn publish(&self, stage: &OwnedFd) -> Result<()> {
        // A plain rename can replace an empty directory created during the copy.
        renameat_with(
            stage,
            "tree",
            &self.parent,
            self.name,
            RenameFlags::NOREPLACE,
        )?;
        Ok(())
    }
}

fn allowed_package_source(build: &Build) -> Result<Url> {
    let raw = build
        .source_url
        .as_deref()
        .context("no package URL; import the DEB first")?;
    let url = https_url(raw)?;
    if url.host_str() != Some("qqdl.gtimg.cn")
        || url.port().is_some()
        || !url.path().ends_with(".deb")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("unsupported package source; import the DEB first");
    }
    Ok(url)
}

fn release_asset_url(build: &Build, filename: &str) -> Result<Url> {
    https_url(&format!(
        "https://github.com/byaku22222/lqpm/releases/download/linuxqq-{version}-{arch}-{digest}/{filename}",
        version = build.version,
        arch = build.arch,
        digest = &build.sha256[..12],
    ))
}

fn mirror_url(base: &str, filename: &str) -> Result<Url> {
    ensure!(
        !filename.is_empty() && !filename.contains('/'),
        "invalid mirror file name"
    );
    let mut url = https_url(base)?;
    ensure!(
        url.query().is_none() && url.fragment().is_none(),
        "mirror URL cannot have a query or fragment"
    );
    let prefix = url.path().trim_end_matches('/').to_owned();
    url.set_path(&format!("{prefix}/{filename}"));
    Ok(url)
}

#[cfg(test)]
fn package_response(
    build: &Build,
    mut get: impl FnMut(&Url) -> Result<ureq::Response>,
) -> Result<ureq::Response> {
    let source = allowed_package_source(build)?;
    let failure = match get(&source) {
        Ok(r) if matches!(r.status(), 403 | 404 | 408 | 410 | 429 | 500..=599) => {
            format!("HTTP {}", r.status())
        }
        Ok(r) => return require_ok(r),
        Err(e) => e.to_string(),
    };
    // Only catalog-style Tencent sources have a corresponding release.
    ensure!(
        source.path().starts_with("/qqfile/"),
        "Tencent download failed: {failure}"
    );
    release_response(build, get)
        .with_context(|| format!("Tencent unavailable ({failure}); GitHub backup failed"))
}

#[cfg(test)]
fn release_response(
    build: &Build,
    mut get: impl FnMut(&Url) -> Result<ureq::Response>,
) -> Result<ureq::Response> {
    let url = Url::parse(&format!(
        "https://github.com/byaku22222/lqpm/releases/download/linuxqq-{version}-{arch}-{digest}/linuxqq_{version}_{arch}.deb",
        version = build.version,
        arch = build.arch,
        digest = &build.sha256[..12],
    ))?;
    let response = get(&url)?;
    if !matches!(response.status(), 301 | 302 | 303 | 307 | 308) {
        return require_ok(response);
    }
    // Follow a single signed asset redirect, never a redirect from the
    // registry, Tencent or the asset host itself.
    let locations = response.all("Location");
    let [location] = locations.as_slice() else {
        bail!("expected one GitHub release Location");
    };
    let target = https_url(location)?;
    ensure!(
        target.host_str() == Some("release-assets.githubusercontent.com")
            && target.port().is_none()
            && target
                .path()
                .starts_with("/github-production-release-asset/")
            && target.fragment().is_none(),
        "unsupported GitHub release redirect"
    );
    require_ok(get(&target)?)
}

fn regular(root: &Path, file: &FileRecord) -> Result<File> {
    let path = root.join(&file.path);
    let dir = directory(path.parent().context("missing parent")?)?;
    let src = File::from(
        openat(
            &dir,
            path.file_name().context("missing file name")?,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY,
            Mode::empty(),
        )
        .with_context(|| format!("open regular file: {}", file.path))?,
    );
    ensure!(
        src.metadata()?.is_file(),
        "expected a regular file: {}",
        file.path
    );
    Ok(src)
}

fn verified(root: &Path, file: &FileRecord, mode: bool) -> Result<()> {
    verify_contents(&mut regular(root, file)?, file, mode)
}

fn verify_contents(reader: &mut File, file: &FileRecord, mode: bool) -> Result<()> {
    let meta = reader.metadata()?;
    let mut hash = Sha256::new();
    ensure!(
        meta.len() == file.size
            && io::copy(&mut reader.take(file.size), &mut hash)? == file.size
            && hex::encode(hash.finalize()) == file.sha256
            && (!mode || meta.permissions().mode() & 0o7777 == permissions(file)),
        "INTEGRITY_MISMATCH: {}",
        file.path
    );
    Ok(())
}

fn permissions(file: &FileRecord) -> u32 {
    if file.executable {
        0o755
    } else {
        0o644
    }
}

fn copy_record(root: &Path, file: &FileRecord, dest: &mut File) -> Result<()> {
    let src = regular(root, file)?;
    ensure!(
        src.metadata()?.len() == file.size
            && io::copy(&mut src.take(file.size), dest)? == file.size,
        "INTEGRITY_MISMATCH: {}",
        file.path
    );
    dest.rewind()?;
    verify_contents(dest, file, false)?;
    dest.set_permissions(Permissions::from_mode(permissions(file)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ureq::Response;

    const SOURCE: &str = "https://qqdl.gtimg.cn/qqfile/QQNT/linuxqq_1.2.3-4_amd64.deb";
    const ASSET: &str = "https://release-assets.githubusercontent.com/github-production-release-asset/12/34?sig=abc%2Fxyz";

    // An uncompressed synthetic DEB can be passed to ureq's string-based mock.
    fn package() -> (Build, String) {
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
                    ("opt/QQ/package.json", b"{}"),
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
        let body = String::from_utf8(deb.into_inner().unwrap()).unwrap();
        let tmp = NamedTempFile::new().unwrap();
        fs::write(tmp.path(), &body).unwrap();
        let mut build = inspect(tmp.path(), TempDir::new().unwrap().path()).unwrap();
        build.source_url = Some(SOURCE.into());
        (build, body)
    }

    fn reply(status: u16, body: &str) -> Response {
        Response::new(status, "test", body).unwrap()
    }

    fn redirect(location: &str) -> Response {
        format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\n\r\n")
            .parse()
            .unwrap()
    }

    #[test]
    fn native_api_reuses_verified_local_packages() -> Result<()> {
        let (mut build, body) = package();
        let root = TempDir::new()?;
        let store = Store::open(root.path())?;
        assert!(store.ensure_native(&build, true, None).is_err());
        let file = root.path().join("package.deb");
        fs::write(&file, body)?;
        store.import(&file)?;
        let app = store.ensure_native(&build, true, Some(0))?;
        assert_eq!(app, store.verify(&build, "native")?.join("resources/app"));
        assert_eq!(fs::read(app.join("wrapper.node"))?, b"fixture");
        assert!(!app.join("package.json").exists());
        fs::write(app.join("wrapper.node"), b"changed")?;
        assert!(store.ensure_native(&build, true, None).is_err());
        build.profiles.get_mut("native").unwrap().pop();
        assert!(store.ensure_native(&build, true, None).is_err());
        Ok(())
    }

    #[test]
    fn export_many_keeps_identical_basenames_in_separate_directories() -> Result<()> {
        let (build, body) = package();
        let root = TempDir::new()?;
        let store = Store::open(root.path())?;
        let dest = root.path().join("batch");
        let paths = [
            "package.json".to_owned(),
            "resources/app/package.json".to_owned(),
        ];
        Store::check_export(&build, &paths, &dest)?;
        let mut response = Some(reply(200, &body));
        store.fetch_with(&build, false, None, |_| Ok(response.take().unwrap()))?;
        store.export_many(&build, &paths, &dest)?;
        assert_eq!(fs::read(dest.join(&paths[0]))?, b"{}");
        assert_eq!(fs::read(dest.join(&paths[1]))?, br#"{"version":"1.2.3-4"}"#);
        assert!(store.export_many(&build, &paths, &dest).is_err());
        Ok(())
    }

    #[test]
    fn export_rejects_empty_and_conflicting_selections_before_cache_access() -> Result<()> {
        let (mut build, _) = package();
        let root = TempDir::new()?;
        let store = Store::open(root.path())?;
        let dest = root.path().join("batch");
        assert!(store
            .export_many(&build, &[], &dest)
            .unwrap_err()
            .to_string()
            .contains("no files"));
        build.files[0].path = "resources".into();
        let paths = [
            "resources/app/package.json".to_owned(),
            "resources".to_owned(),
        ];
        build.profiles.insert(
            "full".into(),
            build.files.iter().map(|f| f.path.clone()).collect(),
        );
        assert!(store
            .export_many(&build, &paths, &dest)
            .unwrap_err()
            .to_string()
            .contains("conflict"));
        assert!(!dest.exists());
        Ok(())
    }

    #[test]
    fn publish_refuses_a_directory_created_after_preflight() -> Result<()> {
        let root = TempDir::new()?;
        let dest = root.path().join("batch");
        let out = Output::new(&dest)?;
        let stage = directory(root.path())?;
        fs::create_dir(root.path().join("tree"))?;
        fs::write(root.path().join("tree/file"), "verified")?;
        fs::create_dir(&dest)?;
        assert!(out.publish(&stage).is_err());
        assert_eq!(fs::read_dir(&dest)?.count(), 0);
        assert!(root.path().join("tree/file").is_file());
        Ok(())
    }

    #[test]
    fn exact_release_and_signed_asset_are_verified_and_cached() {
        let (build, body) = package();
        let root = TempDir::new().unwrap();
        let store = Store::open(root.path()).unwrap();
        let release = format!(
            "https://github.com/byaku22222/lqpm/releases/download/linuxqq-1.2.3-4-amd64-{}/linuxqq_1.2.3-4_amd64.deb",
            &build.sha256[..12]
        );
        let mut requests = [
            (SOURCE, reply(404, "missing")),
            (release.as_str(), redirect(ASSET)),
            (ASSET, reply(200, &body)),
        ]
        .into_iter();
        store
            .fetch_with(&build, false, Some(build.size), |url| {
                let (expected, response) = requests.next().unwrap();
                assert_eq!(url.as_str(), expected);
                Ok(response)
            })
            .unwrap();
        assert_eq!(requests.len(), 0);
        assert_eq!(store.registry().unwrap().builds[0].sha256, build.sha256);
        store
            .fetch_with(&build, true, Some(0), |_| panic!("cached"))
            .unwrap();
    }

    #[test]
    fn only_unavailable_sources_trigger_fallback() {
        let (mut build, _) = package();
        for status in [403, 404, 408, 410, 429, 500, 503, 599] {
            let mut replies = [reply(status, ""), reply(200, "")].into_iter();
            package_response(&build, |_| Ok(replies.next().unwrap())).unwrap();
            assert_eq!(replies.len(), 0);
        }
        let mut replies = [Err(anyhow!("timeout")), Ok(reply(200, ""))].into_iter();
        package_response(&build, |_| replies.next().unwrap()).unwrap();
        assert_eq!(replies.len(), 0);
        let mut replies = [reply(403, ""), reply(404, "")].into_iter();
        let error = package_response(&build, |_| Ok(replies.next().unwrap())).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("403") && message.contains("404"));
        for status in [200, 206, 302, 400, 401] {
            let mut only = Some(reply(status, ""));
            let result = package_response(&build, |_| Ok(only.take().unwrap()));
            assert_eq!(result.is_ok(), status == 200);
        }
        build.source_url = Some("https://qqdl.gtimg.cn/fixture.deb".into());
        let mut only = Some(reply(404, ""));
        assert!(package_response(&build, |_| Ok(only.take().unwrap())).is_err());
    }

    #[test]
    fn no_requests_for_offline_demo_over_budget_or_untrusted_builds() {
        let (mut build, _) = package();
        let root = TempDir::new().unwrap();
        let store = Store::open(root.path()).unwrap();
        let never = |url: &Url| panic!("unexpected request to {url}");
        assert!(store.fetch_with(&build, true, None, never).is_err());
        assert!(store
            .fetch_with(&build, false, Some(build.size - 1), never)
            .is_err());
        build.demo = true;
        assert!(store.fetch_with(&build, false, None, never).is_err());
        build.demo = false;
        build.arch = "arm64".into();
        assert!(store.fetch_with(&build, false, None, never).is_err());
        build.arch = "amd64".into();
        build.source_url = None;
        assert!(store.fetch_with(&build, false, None, never).is_err());
        for url in [
            "http://qqdl.gtimg.cn/qqfile/a.deb",
            "https://qqdl.gtimg.cn:8443/qqfile/a.deb",
            "https://user@qqdl.gtimg.cn/qqfile/a.deb",
            "https://qqdl.gtimg.cn.invalid/qqfile/a.deb",
            "https://qqdl.gtimg.cn/qqfile/a.deb?x",
            "https://qqdl.gtimg.cn/qqfile/a.deb#x",
            "https://github.com/byaku22222/lqpm/releases/download/a/b.deb",
            ASSET,
        ] {
            build.source_url = Some(url.into());
            assert!(store.fetch_with(&build, false, None, never).is_err());
        }
    }

    #[test]
    fn rejects_untrusted_or_chained_redirects() {
        let (build, _) = package();
        let mut primary = Some(redirect(ASSET));
        assert!(package_response(&build, |_| Ok(primary.take().unwrap())).is_err());
        for bad in [
            ASSET.replace("https:", "http:"),
            ASSET.replace("https://", "https://user:pass@"),
            ASSET.replace(".com/", ".com:8443/"),
            ASSET.replace(".com/", ".com.invalid/"),
            ASSET.replace("github-production-release-asset", "other"),
            format!("{ASSET}#extra"),
            "/relative".into(),
            SOURCE.into(),
        ] {
            let mut replies = [reply(404, ""), redirect(&bad)].into_iter();
            assert!(package_response(&build, |_| Ok(replies.next().unwrap())).is_err());
            assert_eq!(replies.len(), 0);
        }
        for bad in [
            reply(302, ""),
            redirect(&format!("{ASSET}\r\nLocation: {SOURCE}")),
        ] {
            let mut replies = [reply(404, ""), bad].into_iter();
            assert!(package_response(&build, |_| Ok(replies.next().unwrap())).is_err());
        }
        let mut replies = [reply(404, ""), redirect(ASSET), redirect(ASSET)].into_iter();
        assert!(package_response(&build, |_| Ok(replies.next().unwrap())).is_err());
        assert_eq!(replies.len(), 0);
    }

    #[test]
    fn no_second_transfer_on_size_hash_or_manifest_mismatch() {
        let (mut build, body) = package();
        let root = TempDir::new().unwrap();
        let store = Store::open(root.path()).unwrap();
        let corrupt = body.replacen("1.2.3-4", "1.2.3-5", 1);
        for bad in [
            reply(200, "short"),
            reply(200, &corrupt),
            "HTTP/1.1 200 OK\r\nContent-Length: 999999\r\n\r\n"
                .parse()
                .unwrap(),
        ] {
            let mut only = Some(bad);
            let error = store
                .fetch_with(&build, false, None, |_| Ok(only.take().unwrap()))
                .unwrap_err();
            assert!(error.to_string().contains("INTEGRITY_MISMATCH"));
        }
        build.files[0].sha256 = "0".repeat(64);
        for (payload, reason) in [
            (corrupt, "DEB size or SHA-256"),
            (body, "differ from manifest"),
        ] {
            let mut replies = [reply(410, ""), reply(200, &payload)].into_iter();
            let error = store
                .fetch_with(&build, false, Some(build.size), |_| {
                    Ok(replies.next().unwrap())
                })
                .unwrap_err();
            assert!(error.to_string().contains(reason));
            assert_eq!(replies.len(), 0);
        }
        assert!(!store.cache(&build).exists());
    }

    #[test]
    fn installed_only_store_resolves_and_exports() -> Result<()> {
        let (build, body) = package();
        let root = TempDir::new()?;
        let store = Store::open(root.path())?;
        let deb = root.path().join("package.deb");
        fs::write(&deb, body)?;
        store.import(&deb)?;
        store.install_with_retention(&build, "native", Retention::Selected)?;
        fs::remove_dir_all(root.path().join("packages"))?;
        assert!(store.registry()?.builds.is_empty());
        assert_eq!(
            store.resolve_installed(&build.version, "native")?.sha256,
            build.sha256
        );
        store.verify(&build, "native")?;
        let dest = root.path().join("out");
        store.export_many(&build, &["resources/app/wrapper.node".into()], &dest)?;
        assert_eq!(
            fs::read(dest.join("resources/app/wrapper.node"))?,
            b"fixture"
        );
        assert_eq!(store.installed()?.len(), 1);
        assert_eq!(store.installed_builds()?.len(), 1);
        Ok(())
    }

    #[test]
    fn legacy_installations_without_manifests_still_resolve() -> Result<()> {
        let (build, body) = package();
        let root = TempDir::new()?;
        let store = Store::open(root.path())?;
        let deb = root.path().join("package.deb");
        fs::write(&deb, body)?;
        store.import(&deb)?;
        let installed = store.install_with_retention(&build, "native", Retention::Selected)?;
        let manifest = store
            .root
            .join("installs")
            .join(&build.sha256)
            .join(format!(
                "{}.json",
                Store::profile_id(
                    &build
                        .select("native")?
                        .into_iter()
                        .cloned()
                        .collect::<Vec<_>>()
                )?
            ));
        assert!(manifest.is_file());
        fs::remove_file(&manifest)?;
        assert_eq!(
            store.resolve_installed(&build.version, "native")?.sha256,
            build.sha256
        );
        assert_eq!(store.installed()?.len(), 1);
        assert_eq!(store.installed_builds()?.len(), 1);
        store.verify(&build, "native")?;
        assert_eq!(store.verify(&build, "native")?, installed);
        Ok(())
    }

    #[test]
    fn retention_modes_control_cache() -> Result<()> {
        let (build, body) = package();
        for (retention, tree, deb) in [
            (Retention::FullTree, true, true),
            (Retention::Archive, false, true),
            (Retention::Selected, false, false),
        ] {
            let root = TempDir::new()?;
            let store = Store::open(root.path())?;
            let file = root.path().join("package.deb");
            fs::write(&file, &body)?;
            store.import(&file)?;
            store.install_with_retention(&build, "native", retention)?;
            let cache = store.cache(&build);
            assert_eq!(cache.join("tree").is_dir(), tree, "{retention:?}");
            assert_eq!(cache.join("package.deb").is_file(), deb, "{retention:?}");
            assert!(cache.join("build.json").is_file(), "{retention:?}");
            store.verify(&build, "native")?;
        }
        Ok(())
    }

    #[test]
    fn archive_retention_restores_tree_for_export_and_repair() -> Result<()> {
        let (build, body) = package();
        let root = TempDir::new()?;
        let store = Store::open(root.path())?;
        let deb = root.path().join("package.deb");
        fs::write(&deb, body)?;
        store.import(&deb)?;
        let installed = store.install_with_retention(&build, "native", Retention::Archive)?;
        assert!(!store.cache(&build).join("tree").exists());
        let out = root.path().join("notes");
        store.export(&build, "resources/app/package.json", &out)?;
        assert_eq!(fs::read(&out)?, br#"{"version":"1.2.3-4"}"#);
        fs::write(installed.join("resources/app/wrapper.node"), b"changed")?;
        assert!(store.verify(&build, "native").is_err());
        store.repair(&build, "native")?;
        store.verify(&build, "native")?;
        assert!(root.path().join("corrupt").is_dir());
        Ok(())
    }

    #[test]
    fn corrupt_build_manifest_is_isolated_from_healthy_entries() -> Result<()> {
        let (build, body) = package();
        let root = TempDir::new()?;
        let store = Store::open(root.path())?;
        let deb = root.path().join("package.deb");
        fs::write(&deb, body)?;
        store.import(&deb)?;
        let broken = store.cache(&build).join("build.json");
        fs::write(&broken, b"not json")?;
        let (registry, issues) = store.scan()?;
        assert!(registry.builds.is_empty());
        assert_eq!(issues.len(), 1);
        assert!(issues[0].message.contains("unreadable"));
        fs::write(&broken, b"{}")?;
        let (registry, issues) = store.scan()?;
        assert!(registry.builds.is_empty());
        assert!(!issues.is_empty());
        Ok(())
    }

    #[test]
    fn concurrent_imports_and_installs_share_one_store() -> Result<()> {
        use std::sync::Arc;
        use std::thread;
        let (build, body) = package();
        let root = TempDir::new()?;
        let store = Arc::new(Store::open(root.path())?);
        let body = Arc::new(body);
        let mut handles = Vec::new();
        for index in 0..8 {
            let store = Arc::clone(&store);
            let body = Arc::clone(&body);
            handles.push(thread::spawn(move || -> Result<()> {
                let tmp = TempDir::new()?;
                let file = tmp.path().join(format!("{index}.deb"));
                fs::write(&file, body.as_bytes())?;
                store.import(&file)?;
                Ok(())
            }));
        }
        for handle in handles {
            handle.join().unwrap()?;
        }
        assert_eq!(store.registry()?.builds.len(), 1);
        let mut handles = Vec::new();
        for _ in 0..8 {
            let store = Arc::clone(&store);
            let build = build.clone();
            handles.push(thread::spawn(move || {
                store.install_with_retention(&build, "native", Retention::Selected)
            }));
        }
        for handle in handles {
            handle.join().unwrap()?;
        }
        store.verify(&build, "native")?;
        Ok(())
    }

    #[test]
    fn registry_snapshot_roundtrip() -> Result<()> {
        let (build, _) = package();
        let root = TempDir::new()?;
        let store = Store::open(root.path())?;
        assert!(store.cached_registry()?.is_none());
        assert!(!store.registry_status()?.exists);
        let registry = Registry {
            schema: crate::SCHEMA,
            builds: vec![build.clone()],
        };
        store.save_registry(&registry, "file:test")?;
        let cached = store.cached_registry()?.unwrap();
        assert_eq!(cached.builds.len(), 1);
        let status = store.registry_status()?;
        assert!(status.exists);
        assert_eq!(status.builds, 1);
        assert_eq!(status.source.as_deref(), Some("file:test"));
        assert!(status.checked_at.is_some());
        let out = root.path().join("export.json");
        assert_eq!(store.export_registry(&out)?.builds.len(), 1);
        assert!(store.export_registry(&out).is_err());
        Ok(())
    }

    #[test]
    fn stats_and_cache_clean_preserve_installations() -> Result<()> {
        let (build, body) = package();
        let root = TempDir::new()?;
        let store = Store::open(root.path())?;
        let deb = root.path().join("package.deb");
        fs::write(&deb, body)?;
        store.import(&deb)?;
        store.install_with_retention(&build, "native", Retention::Archive)?;
        let stats = store.stats()?;
        assert_eq!(stats.packages, 1);
        assert_eq!(stats.installed_profiles, 1);
        assert!(stats.cache_bytes > 0 && stats.install_bytes > 0);
        let entries = store.cache_entries()?;
        assert_eq!(entries.len(), 1);
        assert!(entries[0].deb && !entries[0].tree);
        assert_eq!(entries[0].installed_profiles, 1);
        let preview = store.clean_cache(true)?;
        assert!(preview.freed_bytes > 0);
        assert!(store.cache(&build).join("package.deb").is_file());
        let report = store.clean_cache(false)?;
        assert_eq!(report.freed_bytes, preview.freed_bytes);
        assert!(!store.cache(&build).join("package.deb").exists());
        assert!(store.cache(&build).join("build.json").is_file());
        store.verify(&build, "native")?;
        Ok(())
    }

    #[test]
    fn gc_removes_only_reclaimable_entries() -> Result<()> {
        let root = TempDir::new()?;
        let store = Store::open(root.path())?;
        let corrupt = root.path().join("corrupt/junk");
        fs::create_dir_all(&corrupt)?;
        fs::write(corrupt.join("data"), b"junk")?;
        let partial = root.path().join("partial/a.part");
        fs::create_dir_all(partial.parent().unwrap())?;
        fs::write(&partial, b"part")?;
        let orphan = root.path().join("packages").join("0".repeat(64));
        fs::create_dir_all(&orphan)?;
        fs::write(orphan.join("build.json"), b"bad")?;
        let preview = store.gc(true)?;
        assert_eq!(preview.entries.len(), 3);
        assert!(preview.freed_bytes > 0);
        assert!(corrupt.exists() && partial.exists() && orphan.exists());
        let report = store.gc(false)?;
        assert_eq!(report.freed_bytes, preview.freed_bytes);
        assert!(!corrupt.exists());
        assert!(!partial.exists());
        assert!(!orphan.exists());
        assert!(root.path().join("corrupt").is_dir());
        Ok(())
    }

    #[test]
    fn mirror_urls_require_https_and_join_names() {
        let url = mirror_url("https://mirror.example/lqpm/", "linuxqq_1.2.3-4_amd64.deb").unwrap();
        assert_eq!(
            url.as_str(),
            "https://mirror.example/lqpm/linuxqq_1.2.3-4_amd64.deb"
        );
        assert!(mirror_url("http://mirror.example", "a.deb").is_err());
        assert!(mirror_url("https://mirror.example/?x=1", "a.deb").is_err());
        assert!(mirror_url("https://mirror.example#frag", "a.deb").is_err());
        assert!(mirror_url("https://mirror.example", "sub/a.deb").is_err());
        assert!(mirror_url("https://mirror.example", "").is_err());
        assert!(mirror_url("https://user:pass@mirror.example", "a.deb").is_err());
    }
}
