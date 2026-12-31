//! Native runtime bundle manifest and deterministic tar.xz extraction.
use crate::{validate_path, Build, FileRecord, SCHEMA};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const MAX_BUNDLE_BYTES: u64 = 1 << 30;
const MAX_BUNDLE_FILES: usize = 4096;

/// Metadata published next to a native runtime bundle.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeBundle {
    pub schema: u32,
    pub version: String,
    pub arch: String,
    pub deb_sha256: String,
    pub bundle: BundleFile,
    pub files: Vec<FileRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

fn digest_ok(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn native_bundle_name(build: &Build) -> String {
    format!(
        "linuxqq_{version}_{arch}_native.tar.xz",
        version = build.version,
        arch = build.arch
    )
}

pub fn native_manifest_name(build: &Build) -> String {
    format!(
        "linuxqq_{version}_{arch}_native.json",
        version = build.version,
        arch = build.arch
    )
}

fn app_relative(file: &FileRecord) -> Result<String> {
    let rel = file
        .path
        .strip_prefix("resources/app/")
        .with_context(|| format!("native file is outside resources/app: {}", file.path))?;
    validate_path(rel)?;
    Ok(rel.to_owned())
}

fn expected(build: &Build) -> Result<BTreeMap<String, FileRecord>> {
    let mut map = BTreeMap::new();
    for file in build.select("native")? {
        map.insert(app_relative(file)?, file.clone());
    }
    Ok(map)
}

impl NativeBundle {
    /// Check that the manifest describes exactly the catalog's native profile
    /// for this build. The catalog remains the trust root for file digests.
    pub fn validate(&self, build: &Build) -> Result<()> {
        ensure!(self.schema == SCHEMA, "unsupported native bundle schema");
        ensure!(
            self.version == build.version
                && self.arch == build.arch
                && self.deb_sha256 == build.sha256,
            "native bundle does not match the build"
        );
        ensure!(
            self.bundle.name == native_bundle_name(build)
                && (1..=MAX_BUNDLE_BYTES).contains(&self.bundle.size)
                && digest_ok(&self.bundle.sha256),
            "invalid native bundle descriptor"
        );
        let expected = expected(build)?;
        ensure!(
            self.files.len() == expected.len(),
            "native bundle file list does not match the catalog"
        );
        let mut seen = HashSet::new();
        for file in &self.files {
            validate_path(&file.path)?;
            ensure!(
                seen.insert(file.path.as_str()),
                "duplicate native bundle file: {}",
                file.path
            );
            let catalog = expected.get(&file.path).with_context(|| {
                format!("native bundle file is not in the catalog: {}", file.path)
            })?;
            ensure!(
                catalog.size == file.size
                    && catalog.sha256 == file.sha256
                    && catalog.executable == file.executable,
                "native bundle file differs from the catalog: {}",
                file.path
            );
        }
        Ok(())
    }
}

/// Extract a native tar.xz into `dest` and verify every file against the
/// catalog's native profile. Only regular files with exact expected paths,
/// sizes, digests and modes are accepted.
pub fn extract_native(archive: &Path, dest: &Path, build: &Build) -> Result<()> {
    let expected = expected(build)?;
    ensure!(!expected.is_empty(), "native profile is empty");
    fs::create_dir_all(dest)?;
    let file = File::open(archive).with_context(|| format!("open {}", archive.display()))?;
    let stream = xz2::stream::Stream::new_stream_decoder(256 << 20, 0)?;
    let decoder = xz2::read::XzDecoder::new_stream(file, stream);
    let mut tar = tar::Archive::new(decoder);
    let mut seen = HashSet::new();
    let mut entries = 0usize;
    for entry in tar.entries()? {
        let mut entry = entry?;
        entries += 1;
        ensure!(
            entries <= MAX_BUNDLE_FILES,
            "native bundle has too many entries"
        );
        let header = entry.header();
        ensure!(
            header.entry_type().is_file(),
            "native bundle contains a non-regular entry"
        );
        let raw = header.path()?;
        let rel = raw
            .to_str()
            .context("non-UTF-8 native bundle path")?
            .to_owned();
        validate_path(&rel)?;
        let record = expected
            .get(&rel)
            .with_context(|| format!("unexpected native bundle entry: {rel}"))?;
        ensure!(
            seen.insert(rel.clone()),
            "duplicate native bundle entry: {rel}"
        );
        ensure!(
            entry.size() == record.size,
            "INTEGRITY_MISMATCH: {}",
            record.path
        );
        let mode = header.mode()? & 0o777;
        let expected_mode = if record.executable { 0o755 } else { 0o644 };
        ensure!(
            mode == expected_mode,
            "INTEGRITY_MISMATCH: mode of {}",
            record.path
        );
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create_new(&target)?;
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut written = 0u64;
        loop {
            let n = entry.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            ensure!(
                written <= record.size,
                "INTEGRITY_MISMATCH: {}",
                record.path
            );
            out.write_all(&buffer[..n])?;
            hasher.update(&buffer[..n]);
        }
        ensure!(
            written == record.size && hex::encode(hasher.finalize()) == record.sha256,
            "INTEGRITY_MISMATCH: {}",
            record.path
        );
        out.set_permissions(Permissions::from_mode(expected_mode))?;
    }
    ensure!(
        seen.len() == expected.len(),
        "native bundle is missing required files"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    const NATIVE: [(&str, &[u8], bool); 4] = [
        ("libbugly.so", b"bugly", false),
        ("libcrbase.so", b"crbase", false),
        ("sharp-lib/libvips-cpp.so.42", b"vips", false),
        ("wrapper.node", b"wrapper", true),
    ];

    fn record(path: &str, content: &[u8], executable: bool) -> FileRecord {
        FileRecord {
            path: path.to_owned(),
            size: content.len() as u64,
            sha256: hex::encode(Sha256::digest(content)),
            executable,
        }
    }

    fn build() -> Build {
        let mut files = vec![record(
            "resources/app/package.json",
            br#"{"version":"1.2.3-4"}"#,
            false,
        )];
        for (name, content, executable) in NATIVE {
            files.push(record(
                &format!("resources/app/{name}"),
                content,
                executable,
            ));
        }
        let full = files.iter().map(|f| f.path.clone()).collect();
        let native = NATIVE
            .iter()
            .map(|(name, _, _)| format!("resources/app/{name}"))
            .collect();
        let mut profiles = BTreeMap::new();
        profiles.insert("full".to_owned(), full);
        profiles.insert("native".to_owned(), native);
        Build {
            version: "1.2.3-4".to_owned(),
            arch: "amd64".to_owned(),
            sha256: "a".repeat(64),
            size: 100,
            source_url: None,
            demo: false,
            files,
            profiles,
        }
    }

    fn archive(entries: &[(&str, &[u8], u32, tar::EntryType)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, content, mode, kind) in entries {
            let mut header = tar::Header::new_ustar();
            header.set_size(content.len() as u64);
            header.set_mode(*mode);
            header.set_mtime(0);
            header.set_uid(0);
            header.set_gid(0);
            header.set_entry_type(*kind);
            if *kind == tar::EntryType::Symlink {
                header.set_link_name("wrapper.node").unwrap();
                header.set_size(0);
            }
            header.set_cksum();
            builder.append_data(&mut header, path, *content).unwrap();
        }
        let tar_bytes = builder.into_inner().unwrap();
        let stream = xz2::stream::Stream::new_easy_encoder(1, xz2::stream::Check::Crc64).unwrap();
        let mut encoder = xz2::write::XzEncoder::new_stream(Vec::new(), stream);
        encoder.write_all(&tar_bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn entries() -> Vec<(&'static str, &'static [u8], u32, tar::EntryType)> {
        NATIVE
            .iter()
            .map(|(name, content, executable)| {
                (
                    *name,
                    *content,
                    if *executable { 0o755 } else { 0o644 },
                    tar::EntryType::Regular,
                )
            })
            .collect()
    }

    fn extract(bytes: &[u8]) -> Result<()> {
        let root = TempDir::new().unwrap();
        let archive = root.path().join("bundle.tar.xz");
        fs::write(&archive, bytes).unwrap();
        let dest = root.path().join("app");
        extract_native(&archive, &dest, &build())?;
        let wrapper = fs::metadata(dest.join("wrapper.node"))?;
        assert_eq!(wrapper.permissions().mode() & 0o777, 0o755);
        Ok(())
    }

    #[test]
    fn extracts_and_verifies_a_valid_bundle() {
        extract(&archive(&entries())).unwrap();
    }

    #[test]
    fn rejects_extra_missing_duplicate_or_non_regular_entries() {
        let mut extra = entries();
        extra.push(("extra.txt", b"x", 0o644, tar::EntryType::Regular));
        assert!(extract(&archive(&extra))
            .unwrap_err()
            .to_string()
            .contains("unexpected native bundle entry"));

        let mut missing = entries();
        missing.pop();
        assert!(extract(&archive(&missing))
            .unwrap_err()
            .to_string()
            .contains("missing required files"));

        let mut duplicate = entries();
        duplicate.push(("libbugly.so", b"bugly", 0o644, tar::EntryType::Regular));
        assert!(extract(&archive(&duplicate))
            .unwrap_err()
            .to_string()
            .contains("duplicate native bundle entry"));

        let mut link = entries();
        link.pop();
        link.push(("wrapper.node", b"", 0o777, tar::EntryType::Symlink));
        assert!(extract(&archive(&link))
            .unwrap_err()
            .to_string()
            .contains("non-regular entry"));
    }

    #[test]
    fn rejects_wrong_digest_or_mode() {
        let mut bad_hash = entries();
        bad_hash[0] = ("libbugly.so", b"BUGLY", 0o644, tar::EntryType::Regular);
        assert!(extract(&archive(&bad_hash))
            .unwrap_err()
            .to_string()
            .contains("INTEGRITY_MISMATCH"));

        let mut bad_mode = entries();
        bad_mode[3] = ("wrapper.node", b"wrapper", 0o600, tar::EntryType::Regular);
        assert!(extract(&archive(&bad_mode))
            .unwrap_err()
            .to_string()
            .contains("INTEGRITY_MISMATCH: mode"));
    }

    #[test]
    fn validates_manifest_against_catalog() {
        let build = build();
        let files = build
            .select("native")
            .unwrap()
            .into_iter()
            .map(|file| FileRecord {
                path: file.path.trim_start_matches("resources/app/").to_owned(),
                ..file.clone()
            })
            .collect::<Vec<_>>();
        let manifest = NativeBundle {
            schema: 1,
            version: build.version.clone(),
            arch: build.arch.clone(),
            deb_sha256: build.sha256.clone(),
            bundle: BundleFile {
                name: native_bundle_name(&build),
                size: 42,
                sha256: "b".repeat(64),
            },
            files,
        };
        manifest.validate(&build).unwrap();
        let mut wrong = manifest.clone();
        wrong.files[0].sha256 = "c".repeat(64);
        assert!(wrong.validate(&build).is_err());
        let mut extra = manifest;
        extra.files.push(record("extra.txt", b"x", false));
        assert!(extra.validate(&build).is_err());
    }
}
