use crate::{file_sha256, inspect, validate_path, Build, FileRecord, Registry, MAX_PACKAGE_BYTES};
use anyhow::{anyhow, bail, ensure, Context, Result};
use rustix::fs::{open, openat, renameat_with, statat, AtFlags, Mode, OFlags, RenameFlags};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::io::{self, Read, Seek};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::{NamedTempFile, TempDir};
use ureq::OrAnyStatus;
use url::Url;

const MAX_INDEX_BYTES: u64 = 64 << 20;

/// User-owned cache and versioned installations. Use the same store as the CLI
/// with [`Store::for_user`] or an application-specific one with [`Store::open`].
pub struct Store {
    root: PathBuf,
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
    /// Share the CLI's store: `LQPM_HOME`, then `$XDG_DATA_HOME/lqpm`,
    /// falling back to `$HOME/.local/share/lqpm`. Does not access the network.
    pub fn for_user() -> Result<Self> {
        if let Some(root) = env::var_os("LQPM_HOME") {
            return Self::open(Path::new(&root));
        }
        let data = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share")))
            .context("set LQPM_HOME or HOME")?;
        Self::open(&data.join("lqpm"))
    }

    /// Open or create a store under a trusted directory.
    pub fn open(root: &Path) -> Result<Self> {
        ensure!(!root.as_os_str().is_empty(), "empty package store path");
        fs::create_dir_all(root)?;
        Ok(Self {
            root: root.canonicalize()?,
        })
    }

    fn cache(&self, build: &Build) -> PathBuf {
        self.root.join("packages").join(&build.sha256)
    }

    /// Enumerate cached builds without consulting a remote registry.
    pub fn registry(&self) -> Result<Registry> {
        let mut registry = Registry::default();
        let packages = self.root.join("packages");
        if !packages.try_exists()? {
            return Ok(registry);
        }
        for entry in fs::read_dir(packages)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let manifest = entry.path().join("build.json");
            let build: Build = serde_json::from_reader(File::open(&manifest)?)
                .with_context(|| format!("read {}", manifest.display()))?;
            ensure!(
                entry.file_name() == build.sha256.as_str(),
                "package directory digest mismatch"
            );
            registry.builds.push(build);
        }
        registry.validate()?;
        registry
            .builds
            .sort_by(|a, b| (&a.version, &a.sha256).cmp(&(&b.version, &b.sha256)));
        Ok(registry)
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
        self.ingest(snapshot.path(), None)
    }

    fn ingest(&self, deb: &Path, expected: Option<&Build>) -> Result<Build> {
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
        let dest = self.cache(&build);
        fs::create_dir_all(self.root.join("packages"))?;
        if dest.try_exists()? {
            for file in &build.files {
                verified(&dest.join("tree"), file, false)?;
            }
        } else {
            fs::rename(stage.path(), dest)?;
        }
        Ok(build)
    }

    /// Estimate costs without downloading or writing any files.
    pub fn plan(&self, build: &Build, files: &[&FileRecord]) -> Result<Plan> {
        build.validate()?;
        let (source, download_bytes) = if self.cache(build).is_dir() {
            ("cache", Some(0))
        } else if !build.demo && allowed_package_source(build).is_ok() {
            ("deb", Some(build.size))
        } else {
            ("import_required", None)
        };
        Ok(Plan {
            version: build.version.clone(),
            sha256: build.sha256.clone(),
            source,
            files: files.len(),
            install_bytes: files
                .iter()
                .try_fold(0u64, |n, f| n.checked_add(f.size))
                .context("invalid total size")?,
            download_bytes,
        })
    }

    /// Populate a missing cache entry from the official source or its backup.
    /// `budget` caps the DEB transfer in bytes. `offline` rejects cache misses.
    /// Cached files are checked when they are exported or installed.
    pub fn fetch(&self, build: &Build, offline: bool, budget: Option<u64>) -> Result<()> {
        self.fetch_with(build, offline, budget, request)
    }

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

    /// Verify and export one cached file to a new path without overwriting.
    pub fn export(&self, build: &Build, path: &str, output: &Path) -> Result<()> {
        build.validate()?;
        let file = build.file(path)?;
        ensure!(
            !output.as_os_str().as_encoded_bytes().ends_with(b"/"),
            "expected an output file, not a directory"
        );
        let out = Output::new(output)?;
        let parent = fd_path(&out.parent);
        let mut temp = NamedTempFile::new_in(&parent)?;
        copy_record(&self.cache(build).join("tree"), file, temp.as_file_mut())?;
        temp.persist_noclobber(parent.join(out.name))
            .map_err(|e| e.error)
            .with_context(|| format!("write {}", output.display()))?;
        Ok(())
    }

    /// Atomically export cached files to a new directory, preserving paths
    /// relative to `/opt/QQ`. The parent must exist and may not contain symlinks.
    /// Requires Linux `/proc/self/fd` and `renameat2` with `RENAME_NOREPLACE`.
    pub fn export_many(&self, build: &Build, paths: &[String], dest: &Path) -> Result<()> {
        let files = export_records(build, paths)?;
        let out = Output::new(dest)?;
        let stage = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(fd_path(&out.parent))?;
        let stage_dir = open(stage.path(), dir_flags(), Mode::empty())?;
        let tree = fd_path(&stage_dir).join("tree");
        fs::create_dir(&tree)?;
        let cache = self.cache(build).join("tree");
        for file in files {
            let path = tree.join(&file.path);
            fs::create_dir_all(path.parent().context("missing parent")?)?;
            copy_record(&cache, file, &mut File::create_new(path)?)?;
        }
        out.publish(&stage_dir)
            .with_context(|| format!("publish {}", dest.display()))
    }

    fn target(&self, build: &Build, profile: &str) -> Result<PathBuf> {
        build.validate()?;
        let selection = serde_json::to_vec(&build.select(profile)?)?;
        let id = hex::encode(Sha256::digest(selection));
        Ok(self.root.join("installs").join(&build.sha256).join(id))
    }

    /// Fetch and install the native profile, or verify the existing installation.
    /// Returns its `resources/app` directory, not the package root. Network
    /// policy and transfer limits work as in [`Store::fetch`].
    pub fn ensure_native(
        &self,
        build: &Build,
        offline: bool,
        budget: Option<u64>,
    ) -> Result<PathBuf> {
        let native = build.select("native")?;
        for path in crate::model::native_paths() {
            ensure!(
                native.iter().any(|f| f.path == path),
                "native profile lacks {path}"
            );
        }
        self.fetch(build, offline, budget)?;
        Ok(self.install(build, "native")?.join("resources/app"))
    }

    /// Materialize a cached profile (`full` or `native`) and return its root.
    /// Existing installations are verified rather than overwritten.
    pub fn install(&self, build: &Build, profile: &str) -> Result<PathBuf> {
        let dir = self.target(build, profile)?;
        if dir.try_exists()? {
            return self.verify(build, profile);
        }
        let stage = TempDir::new_in(&self.root)?;
        let cache = self.cache(build).join("tree");
        for file in build.select(profile)? {
            let dest = stage.path().join(&file.path);
            fs::create_dir_all(dest.parent().context("missing parent")?)?;
            copy_record(&cache, file, &mut File::create_new(dest)?)?;
        }
        fs::create_dir_all(dir.parent().context("missing installation directory")?)?;
        if let Err(e) = fs::rename(stage.path(), &dir) {
            if dir.try_exists()? {
                return self.verify(build, profile);
            }
            return Err(e.into());
        }
        Ok(dir)
    }

    /// Check installed paths, modes, sizes and digests and return the profile root.
    pub fn verify(&self, build: &Build, profile: &str) -> Result<PathBuf> {
        let root = self.target(build, profile)?;
        ensure!(
            root.is_dir(),
            "{} ({profile}) is not installed",
            build.version
        );
        let files = build.select(profile)?;
        let mut expected = HashSet::new();
        for file in files {
            verified(&root, file, true)?;
            expected.insert(root.join(&file.path));
        }
        let mut pending = vec![root.clone()];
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
        Ok(root)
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
}
