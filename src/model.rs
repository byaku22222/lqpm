use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::Path;

/// Supported registry and lock file schema version.
pub const SCHEMA: u32 = 1;
/// Maximum compressed DEB size accepted by the store.
pub const MAX_PACKAGE_BYTES: u64 = 1 << 30;

/// A regular file, identified by its path and SHA-256 digest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FileRecord {
    /// POSIX path relative to opt/QQ.
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub executable: bool,
}

/// One exact package. Reissues of the same version have distinct `sha256` values.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub version: String,
    pub arch: String,
    pub sha256: String,
    pub size: u64,
    pub source_url: Option<String>,
    pub demo: bool,
    pub files: Vec<FileRecord>,
    pub profiles: BTreeMap<String, Vec<String>>,
}

/// A versioned catalog returned by [`crate::read_registry`] or [`crate::Store::registry`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registry {
    pub schema: u32,
    pub builds: Vec<Build>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            builds: Vec::new(),
        }
    }
}

/// Reject absolute paths, empty or dot segments, backslashes and control characters.
pub fn validate_path(path: &str) -> Result<()> {
    ensure!(
        path.len() <= 4096
            && !path.contains('\\')
            && !path.chars().any(char::is_control)
            && path
                .split('/')
                .all(|part| !matches!(part, "" | "." | "..") && part.len() <= 255),
        "invalid package path: {path:?}"
    );
    Ok(())
}

fn components(text: &str, count: usize) -> Result<Vec<u32>> {
    let parts: Vec<_> = text.split(['.', '-']).collect();
    ensure!(
        parts.len() == count
            && text.matches('.').count() == 2
            && (count == 3 && !text.contains('-')
                || count == 4 && text.rsplit_once('-').is_some_and(|(_, b)| !b.contains('.'))),
        "expected a numerical version, got {text:?}"
    );
    parts
        .iter()
        .map(|s| {
            let n = s.parse::<u32>().context("invalid version component")?;
            ensure!(n.to_string() == *s, "invalid version component {s:?}");
            Ok(n)
        })
        .collect()
}

/// Require a complete numeric version including the build number.
pub fn validate_version(version: &str) -> Result<()> {
    components(version, 4).map(drop)
}

/// Numeric version key used to compare full build versions.
pub fn version_key(version: &str) -> Result<Vec<u32>> {
    components(version, 4)
}

/// Compare two full build versions numerically.
pub fn compare_versions(left: &str, right: &str) -> Result<Ordering> {
    Ok(version_key(left)?.cmp(&version_key(right)?))
}

/// File-level differences between two builds, computed from catalog digests.
#[derive(Debug, Clone, Serialize)]
pub struct FileDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub modified: Vec<String>,
    pub unchanged: usize,
}

/// Profile membership change between two builds.
#[derive(Debug, Clone, Serialize)]
pub struct ProfileDiff {
    pub status: &'static str,
    pub added: usize,
    pub removed: usize,
}

/// Result of comparing two builds without downloading either package.
#[derive(Debug, Clone, Serialize)]
pub struct BuildDiff {
    pub old: String,
    pub new: String,
    pub old_sha256: String,
    pub new_sha256: String,
    pub files: FileDiff,
    pub profiles: BTreeMap<String, ProfileDiff>,
}

/// Compare two validated builds by path, digest and profile membership.
pub fn diff_builds(old: &Build, new: &Build) -> BuildDiff {
    let old_files: std::collections::HashMap<&str, &FileRecord> =
        old.files.iter().map(|f| (f.path.as_str(), f)).collect();
    let new_files: std::collections::HashMap<&str, &FileRecord> =
        new.files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();
    let mut unchanged = 0usize;
    for (path, file) in &new_files {
        match old_files.get(path) {
            None => added.push((*path).to_owned()),
            Some(previous)
                if previous.sha256 != file.sha256 || previous.executable != file.executable =>
            {
                modified.push((*path).to_owned());
            }
            Some(_) => unchanged += 1,
        }
    }
    for path in old_files.keys() {
        if !new_files.contains_key(path) {
            removed.push((*path).to_owned());
        }
    }
    added.sort();
    removed.sort();
    modified.sort();
    let mut profiles = BTreeMap::new();
    let mut names: HashSet<&str> = old.profiles.keys().map(String::as_str).collect();
    names.extend(new.profiles.keys().map(String::as_str));
    for name in names {
        let before: HashSet<&str> = old
            .profiles
            .get(name)
            .map(|v| v.iter().map(String::as_str).collect())
            .unwrap_or_default();
        let after: HashSet<&str> = new
            .profiles
            .get(name)
            .map(|v| v.iter().map(String::as_str).collect())
            .unwrap_or_default();
        let added_count = after.difference(&before).count();
        let removed_count = before.difference(&after).count();
        let status = if !old.profiles.contains_key(name) {
            "added"
        } else if !new.profiles.contains_key(name) {
            "removed"
        } else if added_count == 0 && removed_count == 0 {
            "unchanged"
        } else {
            "changed"
        };
        profiles.insert(
            name.to_owned(),
            ProfileDiff {
                status,
                added: added_count,
                removed: removed_count,
            },
        );
    }
    BuildDiff {
        old: old.version.clone(),
        new: new.version.clone(),
        old_sha256: old.sha256.clone(),
        new_sha256: new.sha256.clone(),
        files: FileDiff {
            added,
            removed,
            modified,
            unchanged,
        },
        profiles,
    }
}

fn lower_hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn digest_ok(s: &str) -> bool {
    s.len() == 64 && lower_hex(s)
}

/// Return the lowercase hexadecimal SHA-256 of a file.
pub fn file_sha256(path: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
}

impl Build {
    /// Validate the identity, paths and profile membership, without doing I/O.
    pub fn validate(&self) -> Result<()> {
        validate_version(&self.version)?;
        ensure!(
            self.arch == "amd64"
                && digest_ok(&self.sha256)
                && (1..=MAX_PACKAGE_BYTES).contains(&self.size),
            "invalid package identity"
        );
        if let Some(source) = &self.source_url {
            let url = url::Url::parse(source)?;
            ensure!(
                url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
                "expected an HTTPS source"
            );
        }
        let mut paths = HashSet::new();
        for file in &self.files {
            validate_path(&file.path)?;
            ensure!(
                digest_ok(&file.sha256) && paths.insert(file.path.as_str()),
                "invalid or duplicate file: {}",
                file.path
            );
        }
        ensure!(
            paths.contains("resources/app/package.json"),
            "missing package metadata"
        );
        for (name, members) in &self.profiles {
            ensure!(
                matches!(name.as_str(), "full" | "native"),
                "unknown profile: {name}"
            );
            let unique: HashSet<_> = members.iter().map(String::as_str).collect();
            ensure!(
                !members.is_empty() && unique.len() == members.len() && unique.is_subset(&paths),
                "invalid profile: {name}"
            );
        }
        ensure!(
            self.profiles
                .get("full")
                .is_some_and(|v| v.len() == paths.len()),
            "incomplete full profile"
        );
        Ok(())
    }

    /// List a profile's records in manifest order.
    pub fn select(&self, profile: &str) -> Result<Vec<&FileRecord>> {
        let files = self
            .profiles
            .get(profile)
            .with_context(|| format!("profile {profile:?} unavailable for {}", self.version))?;
        let members: HashSet<_> = files.iter().collect();
        Ok(self
            .files
            .iter()
            .filter(|f| members.contains(&f.path))
            .collect())
    }

    /// Look up a path relative to `/opt/QQ`.
    pub fn file(&self, path: &str) -> Result<&FileRecord> {
        validate_path(path)?;
        self.files
            .iter()
            .find(|f| f.path == path)
            .with_context(|| format!("file not found: {path}"))
    }
}

impl Registry {
    /// Check the schema, validate each build and reject duplicate digests.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == SCHEMA,
            "unsupported registry schema: {}",
            self.schema
        );
        let mut known = HashSet::new();
        for build in &self.builds {
            build.validate()?;
            ensure!(
                known.insert(&build.sha256),
                "duplicate package: {}",
                build.sha256
            );
        }
        Ok(())
    }

    /// Match a series, exact build or `latest`, optionally pinned with `@sha256-prefix`.
    pub fn resolve(&self, selector: &str) -> Result<&Build> {
        let (version, prefix) = match selector.split_once('@') {
            Some((v, p)) if (8..=64).contains(&p.len()) && lower_hex(p) => (v, p),
            Some(_) => bail!("expected 8–64 lowercase hex digits after @"),
            None => (selector, ""),
        };
        let requested = match version {
            "latest" => vec![],
            s if s.contains('-') => components(s, 4)?,
            s => components(s, 3)?,
        };
        let mut matches = Vec::new();
        for build in &self.builds {
            let key = components(&build.version, 4)?;
            if key.starts_with(&requested) && build.sha256.starts_with(prefix) {
                matches.push((key, build));
            }
        }
        matches.sort_by(|a, b| a.0.cmp(&b.0));
        let (key, found) = matches
            .pop()
            .with_context(|| format!("no matching build: {selector}"))?;
        ensure!(
            !matches.last().is_some_and(|(other, _)| *other == key),
            "AMBIGUOUS_BUILD: {} has multiple packages; specify VERSION@SHA256",
            found.version
        );
        Ok(found)
    }
}

pub(crate) fn native_paths() -> [String; 4] {
    [
        "libbugly.so",
        "libcrbase.so",
        "sharp-lib/libvips-cpp.so.42",
        "wrapper.node",
    ]
    .map(|name| format!("resources/app/{name}"))
}

/// Extract regular files into an empty staging directory and describe that snapshot.
pub fn inspect(deb: &Path, dest: &Path) -> Result<Build> {
    let size = fs::metadata(deb)?.len();
    ensure!(
        (1..=MAX_PACKAGE_BYTES).contains(&size),
        "invalid DEB size: {size}"
    );
    let sha256 = file_sha256(deb)?;
    let (version, mut files) = crate::archive::extract_deb(deb, dest)?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let full: Vec<_> = files.iter().map(|f| f.path.clone()).collect();
    let mut profiles = BTreeMap::new();
    let native = native_paths();
    if native.iter().all(|p| full.contains(p)) {
        profiles.insert("native".into(), native.to_vec());
    }
    profiles.insert("full".into(), full);
    let build = Build {
        version,
        arch: "amd64".into(),
        sha256,
        size,
        source_url: None,
        demo: false,
        files,
        profiles,
    };
    build.validate()?;
    Ok(build)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_canonical() {
        for bad in [
            "", "../../x", "/root", "a//b", "a/b/..", "x\\y", "./lib", "a\nb",
        ] {
            assert!(validate_path(bad).is_err(), "{bad:?}");
        }
        validate_path("resources/app/中文 file").unwrap();
    }

    #[test]
    fn reject_malformed_versions() {
        for bad in [
            "",
            "3.2.35",
            "3.2.35-01",
            "3.2.35-1/..",
            "3-2.35.1",
            "3.2.35-+1",
        ] {
            assert!(validate_version(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn resolution_orders_numbers_and_preserves_reissues() {
        let mut r = Registry::default();
        for (v, h) in [
            ("3.2.3-9", "a"),
            ("3.2.3-10", "b"),
            ("3.2.35-2", "c"),
            ("3.2.35-2", "d"),
        ] {
            r.builds.push(Build {
                version: v.into(),
                sha256: h.repeat(64),
                size: 1,
                arch: "amd64".into(),
                files: vec![],
                profiles: BTreeMap::new(),
                source_url: None,
                demo: false,
            });
        }
        assert_eq!(r.resolve("3.2.3").unwrap().version, "3.2.3-10");
        assert!(r.resolve("latest").is_err());
        assert!(r.resolve("3.2.35-2").is_err());
        assert_eq!(r.resolve("3.2.35@dddddddd").unwrap().sha256, "d".repeat(64));
        assert!(r.resolve("3.2.3-1").is_err());
    }
}
