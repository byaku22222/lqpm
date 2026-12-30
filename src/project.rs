use crate::{Build, Registry, SCHEMA};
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

    /// Validate `lqpm.lock` against `lqpm.toml` without network access.
    pub fn load(dir: &Path) -> Result<Self> {
        let lock: Self = serde_json::from_reader(
            fs::File::open(dir.join("lqpm.lock")).context("read lqpm.lock; run lqpm lock first")?,
        )?;
        ensure!(
            lock.schema == SCHEMA && request(dir)? == lock.request,
            "lqpm.toml and lqpm.lock differ; run lqpm update"
        );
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
}
