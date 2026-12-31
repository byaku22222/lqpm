use crate::{compare_versions, Build, Registry, SCHEMA};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::Path;
use tempfile::NamedTempFile;

/// Version selector, architecture and profile from the `[linuxqq]` project table.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: String,
    pub arch: String,
    pub profile: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    linuxqq: Request,
}

/// A project request pinned to its complete build manifest, without source URLs.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lock {
    pub schema: u32,
    pub request: Request,
    pub build: Build,
}

fn request(dir: &Path) -> Result<Request> {
    let text = fs::read_to_string(dir.join("lqpm.toml")).context("read lqpm.toml")?;
    let manifest: Manifest = toml::from_str(&text).context("parse lqpm.toml")?;
    ensure!(manifest.linuxqq.arch == "amd64", "only amd64 is supported");
    Ok(manifest.linuxqq)
}

impl Lock {
    fn read(dir: &Path) -> Result<Self> {
        let lock: Self = serde_json::from_reader(
            fs::File::open(dir.join("lqpm.lock")).context("read lqpm.lock; run lqpm lock first")?,
        )?;
        ensure!(lock.schema == SCHEMA, "unsupported lock schema");
        lock.build.validate()?;
        ensure!(
            lock.build.source_url.is_none(),
            "a lock cannot specify a download URL"
        );
        lock.build.select(&lock.request.profile)?;
        Registry {
            schema: SCHEMA,
            builds: vec![lock.build.clone()],
        }
        .resolve(&lock.request.version)?;
        Ok(lock)
    }

    /// Resolve `lqpm.toml` in `dir`, keeping an existing `lqpm.lock` unless updating.
    pub fn create(dir: &Path, registry: &Registry, update: bool) -> Result<Self> {
        let path = dir.join("lqpm.lock");
        if !update && path.try_exists()? {
            return Self::load(dir);
        }
        let request = request(dir)?;
        let mut build = registry.resolve(&request.version)?.clone();
        build.validate()?;
        build.select(&request.profile)?;
        build.source_url = None;
        let lock = Self {
            schema: SCHEMA,
            request,
            build,
        };
        let mut temp = NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut temp, &lock)?;
        writeln!(temp)?;
        temp.as_file().sync_all()?;
        if update {
            temp.persist(path)?;
        } else {
            temp.persist_noclobber(path)?;
        }
        Ok(lock)
    }

    /// Resolve `lqpm.toml` again, refusing silent downgrades and same-version
    /// reissues unless `allow_downgrade` is explicitly requested.
    pub fn update(dir: &Path, registry: &Registry, allow_downgrade: bool) -> Result<Self> {
        let lock = Self::preview_update(dir, registry, allow_downgrade)?;
        let path = dir.join("lqpm.lock");
        let mut temp = NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut temp, &lock)?;
        writeln!(temp)?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        Ok(lock)
    }

    /// Compute the result of [`Lock::update`] without writing `lqpm.lock`.
    pub fn preview_update(dir: &Path, registry: &Registry, allow_downgrade: bool) -> Result<Self> {
        let path = dir.join("lqpm.lock");
        let previous = if path.try_exists()? {
            Some(Self::read(dir)?)
        } else {
            None
        };
        let request = request(dir)?;
        let mut build = registry.resolve(&request.version)?.clone();
        build.validate()?;
        build.select(&request.profile)?;
        if let Some(old) = &previous {
            let ordering = compare_versions(&build.version, &old.build.version)?;
            ensure!(
                ordering != std::cmp::Ordering::Less || allow_downgrade,
                "DOWNGRADE_REFUSED: {} -> {}; pass --allow-downgrade to accept",
                old.build.version,
                build.version
            );
            ensure!(
                ordering != std::cmp::Ordering::Equal
                    || old.build.sha256 == build.sha256
                    || allow_downgrade,
                "REISSUE_REFUSED: {} changed package digest; pass --allow-downgrade to accept",
                build.version
            );
        }
        build.source_url = None;
        let lock = Self {
            schema: SCHEMA,
            request,
            build,
        };
        Ok(lock)
    }

    /// Validate `lqpm.lock` against `lqpm.toml` without network access.
    pub fn load(dir: &Path) -> Result<Self> {
        let lock = Self::read(dir)?;
        ensure!(
            request(dir)? == lock.request,
            "lqpm.toml and lqpm.lock differ; run lqpm update"
        );
        Ok(lock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Build, FileRecord, Registry, SCHEMA};
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    fn build(version: &str, digest: char) -> Build {
        let file = FileRecord {
            path: "resources/app/package.json".into(),
            size: 2,
            sha256: "b".repeat(64),
            executable: false,
        };
        let mut profiles = BTreeMap::new();
        profiles.insert("full".into(), vec![file.path.clone()]);
        Build {
            version: version.into(),
            arch: "amd64".into(),
            sha256: digest.to_string().repeat(64),
            size: 10,
            source_url: None,
            demo: false,
            files: vec![file],
            profiles,
        }
    }

    fn registry(builds: Vec<Build>) -> Registry {
        Registry {
            schema: SCHEMA,
            builds,
        }
    }

    fn project(version: &str) -> TempDir {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("lqpm.toml"),
            format!("[linuxqq]\nversion=\"{version}\"\narch=\"amd64\"\nprofile=\"full\"\n"),
        )
        .unwrap();
        dir
    }

    #[test]
    fn update_previews_then_writes() {
        let dir = project("3.2.35");
        Lock::create(dir.path(), &registry(vec![build("3.2.35-1", 'a')]), false).unwrap();
        let before = fs::read(dir.path().join("lqpm.lock")).unwrap();
        let next = registry(vec![build("3.2.36-2", 'c')]);
        fs::write(
            dir.path().join("lqpm.toml"),
            "[linuxqq]\nversion=\"3.2.36\"\narch=\"amd64\"\nprofile=\"full\"\n",
        )
        .unwrap();
        let preview = Lock::preview_update(dir.path(), &next, false).unwrap();
        assert_eq!(preview.build.version, "3.2.36-2");
        assert_eq!(fs::read(dir.path().join("lqpm.lock")).unwrap(), before);
        let updated = Lock::update(dir.path(), &next, false).unwrap();
        assert_eq!(updated.build.version, "3.2.36-2");
        assert_eq!(Lock::load(dir.path()).unwrap().build.version, "3.2.36-2");
    }

    #[test]
    fn update_refuses_downgrade_unless_allowed() {
        let dir = project("3.2.36");
        Lock::create(dir.path(), &registry(vec![build("3.2.36-2", 'c')]), false).unwrap();
        let older = registry(vec![build("3.2.35-1", 'a')]);
        fs::write(
            dir.path().join("lqpm.toml"),
            "[linuxqq]\nversion=\"3.2.35\"\narch=\"amd64\"\nprofile=\"full\"\n",
        )
        .unwrap();
        let error = Lock::update(dir.path(), &older, false).unwrap_err();
        assert!(error.to_string().contains("DOWNGRADE_REFUSED"));
        assert_eq!(Lock::read(dir.path()).unwrap().build.version, "3.2.36-2");
        let lock = Lock::update(dir.path(), &older, true).unwrap();
        assert_eq!(lock.build.version, "3.2.35-1");
    }

    #[test]
    fn update_refuses_same_version_reissue_unless_allowed() {
        let dir = project("3.2.35");
        Lock::create(dir.path(), &registry(vec![build("3.2.35-1", 'a')]), false).unwrap();
        let reissued = registry(vec![build("3.2.35-1", 'd')]);
        let error = Lock::update(dir.path(), &reissued, false).unwrap_err();
        assert!(error.to_string().contains("REISSUE_REFUSED"));
        assert_eq!(Lock::load(dir.path()).unwrap().build.sha256, "a".repeat(64));
        let lock = Lock::update(dir.path(), &reissued, true).unwrap();
        assert_eq!(lock.build.sha256, "d".repeat(64));
    }

    #[test]
    fn load_detects_project_changes() {
        let dir = project("3.2.35");
        Lock::create(dir.path(), &registry(vec![build("3.2.35-1", 'a')]), false).unwrap();
        fs::write(
            dir.path().join("lqpm.toml"),
            "[linuxqq]\nversion=\"3.2.36\"\narch=\"amd64\"\nprofile=\"full\"\n",
        )
        .unwrap();
        assert!(Lock::load(dir.path())
            .unwrap_err()
            .to_string()
            .contains("differ"));
    }
}
