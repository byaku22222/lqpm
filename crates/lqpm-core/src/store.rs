use crate::{file_sha256, inspect, Build, FileRecord, Registry, MAX_PACKAGE_BYTES};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File, Permissions};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::{NamedTempFile, TempDir};

const MAX_INDEX_BYTES: u64 = 64 << 20;

pub struct Store {
    root: PathBuf,
}

#[derive(Serialize)]
pub struct Plan {
    pub version: String,
    pub sha256: String,
    pub source: &'static str,
    pub files: usize,
    pub install_bytes: u64,
    pub download_bytes: Option<u64>,
}

fn response(url: &str) -> Result<ureq::Response> {
    let url = url::Url::parse(url)?;
    ensure!(
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
        "expected an HTTPS URL without credentials"
    );
    let response = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(600))
        .build()
        .get(url.as_str())
        .set("Accept-Encoding", "identity")
        .call()?;
    ensure!(
        response.status() == 200,
        "unexpected HTTP status {}",
        response.status()
    );
    Ok(response)
}

pub fn read_registry(location: &str, offline: bool) -> Result<Registry> {
    let reader: Box<dyn Read> = if location.contains("://") {
        ensure!(!offline, "OFFLINE_MISS: registry requires network access");
        Box::new(response(location)?.into_reader())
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

    pub fn fetch(&self, build: &Build, offline: bool, budget: Option<u64>) -> Result<()> {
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
        let url = allowed_package_source(build)?;
        let mut file = NamedTempFile::new_in(&self.root)?;
        let read = io::copy(
            &mut response(url)?.into_reader().take(build.size),
            &mut file,
        )?;
        ensure!(
            read == build.size && file_sha256(file.path())? == build.sha256,
            "INTEGRITY_MISMATCH: DEB size or SHA-256"
        );
        self.ingest(file.path(), Some(build))?;
        Ok(())
    }

    pub fn export(&self, build: &Build, path: &str, output: &Path) -> Result<()> {
        build.validate()?;
        let file = build.file(path)?;
        let parent = output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let temp = NamedTempFile::new_in(parent)?;
        copy_record(&self.cache(build).join("tree"), file, temp.path())?;
        temp.persist_noclobber(output)
            .map_err(|e| e.error)
            .with_context(|| format!("write {}", output.display()))?;
        Ok(())
    }

    fn target(&self, build: &Build, profile: &str) -> Result<PathBuf> {
        build.validate()?;
        let selection = serde_json::to_vec(&build.select(profile)?)?;
        let id = hex::encode(Sha256::digest(selection));
        Ok(self.root.join("installs").join(&build.sha256).join(id))
    }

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
            copy_record(&cache, file, &dest)?;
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

fn allowed_package_source(build: &Build) -> Result<&str> {
    let raw = build
        .source_url
        .as_deref()
        .context("no package URL; import the DEB first")?;
    let url = url::Url::parse(raw)?;
    if url.scheme() != "https"
        || url.host_str() != Some("qqdl.gtimg.cn")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("unsupported package source; import the DEB first");
    }
    Ok(raw)
}

fn regular(root: &Path, file: &FileRecord) -> Result<PathBuf> {
    let path = root.join(&file.path);
    ensure!(
        path.canonicalize()
            .with_context(|| format!("missing file: {}", file.path))?
            == path
            && fs::symlink_metadata(&path)?.is_file(),
        "expected a regular file: {}",
        file.path
    );
    Ok(path)
}

fn verified(root: &Path, file: &FileRecord, mode: bool) -> Result<()> {
    let path = regular(root, file)?;
    let meta = fs::metadata(&path)?;
    ensure!(
        meta.len() == file.size
            && file_sha256(&path)? == file.sha256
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

fn copy_record(root: &Path, file: &FileRecord, dest: &Path) -> Result<()> {
    let src = regular(root, file)?;
    ensure!(
        fs::copy(src, dest)? == file.size && file_sha256(dest)? == file.sha256,
        "INTEGRITY_MISMATCH: {}",
        file.path
    );
    fs::set_permissions(dest, Permissions::from_mode(permissions(file)))?;
    Ok(())
}
