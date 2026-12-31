//! Deterministic offline bundles for moving an installed profile between stores.
use crate::{validate_path, Build, FileRecord, SCHEMA};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const MAX_BUNDLE_BYTES: u64 = 4 << 30;
const MAX_MANIFEST_BYTES: u64 = 1 << 20;
const MAX_ENTRIES: usize = 100_000;
const MANIFEST_NAME: &str = "manifest.json";
const PAYLOAD_PREFIX: &str = "payload/";

/// Manifest stored as the first entry of an offline bundle.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableManifest {
    pub schema: u32,
    pub build: Build,
    pub profile: String,
    pub files: Vec<FileRecord>,
}

impl PortableManifest {
    /// Check internal consistency: the build, profile and file list must agree.
    pub fn validate(&self) -> Result<()> {
        ensure!(self.schema == SCHEMA, "unsupported bundle schema");
        self.build.validate()?;
        ensure!(
            matches!(self.profile.as_str(), "native" | "full"),
            "unsupported bundle profile: {}",
            self.profile
        );
        let expected: BTreeMap<&str, &FileRecord> = self
            .build
            .select(&self.profile)?
            .into_iter()
            .map(|file| (file.path.as_str(), file))
            .collect();
        ensure!(
            self.files.len() == expected.len(),
            "bundle file list does not match the build profile"
        );
        let mut seen = HashSet::new();
        for file in &self.files {
            validate_path(&file.path)?;
            ensure!(
                seen.insert(file.path.as_str()),
                "duplicate bundle file: {}",
                file.path
            );
            let record = expected
                .get(file.path.as_str())
                .with_context(|| format!("bundle file is not in the profile: {}", file.path))?;
            ensure!(
                record.size == file.size
                    && record.sha256 == file.sha256
                    && record.executable == file.executable,
                "bundle file differs from the build profile: {}",
                file.path
            );
        }
        Ok(())
    }
}

fn add_entry(tar: &mut tar::Builder<impl Write>, path: &str, data: &[u8]) -> Result<()> {
    let mut header = tar::Header::new_ustar();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_cksum();
    tar.append_data(&mut header, path, data)?;
    Ok(())
}

/// Write a deterministic tar.xz bundle for one profile. The output path must
/// not exist. Every source file is verified against the catalog before it is
/// written.
pub fn create_bundle(
    build: &Build,
    profile: &str,
    mut source: impl FnMut(&FileRecord) -> Result<PathBuf>,
    output: &Path,
) -> Result<PortableManifest> {
    build.validate()?;
    let mut files: Vec<FileRecord> = build.select(profile)?.into_iter().cloned().collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut bundle_build = build.clone();
    bundle_build.source_url = None;
    let manifest = PortableManifest {
        schema: SCHEMA,
        build: bundle_build,
        profile: profile.to_owned(),
        files,
    };
    manifest.validate()?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .with_context(|| format!("create {}", output.display()))?;
    let stream = xz2::stream::Stream::new_easy_encoder(6, xz2::stream::Check::Crc64)?;
    let encoder = xz2::write::XzEncoder::new_stream(file, stream);
    let mut tar = tar::Builder::new(encoder);
    let mut bytes = serde_json::to_vec_pretty(&manifest)?;
    bytes.push(b'\n');
    add_entry(&mut tar, MANIFEST_NAME, &bytes)?;
    for record in &manifest.files {
        let path = source(record)?;
        let meta = fs::metadata(&path).with_context(|| format!("open {}", path.display()))?;
        ensure!(
            meta.is_file() && meta.len() == record.size,
            "INTEGRITY_MISMATCH: {}",
            record.path
        );
        ensure!(
            crate::file_sha256(&path)? == record.sha256,
            "INTEGRITY_MISMATCH: {}",
            record.path
        );
        let mut input = File::open(&path)?;
        let mut header = tar::Header::new_ustar();
        header.set_size(record.size);
        header.set_mode(if record.executable { 0o755 } else { 0o644 });
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        tar.append_data(
            &mut header,
            format!("{PAYLOAD_PREFIX}{}", record.path),
            &mut input,
        )?;
    }
    let encoder = tar.into_inner()?;
    encoder.finish()?;
    Ok(manifest)
}

/// Read and validate only the manifest of an offline bundle.
pub fn read_bundle_manifest(archive: &Path) -> Result<PortableManifest> {
    let file = File::open(archive).with_context(|| format!("open {}", archive.display()))?;
    let stream = xz2::stream::Stream::new_stream_decoder(256 << 20, 0)?;
    let decoder = xz2::read::XzDecoder::new_stream(file, stream);
    let mut tar = tar::Archive::new(decoder);
    let mut entries = tar.entries()?;
    let Some(first) = entries.next() else {
        bail!("empty bundle");
    };
    let mut first = first?;
    ensure!(
        first.header().entry_type().is_file(),
        "bundle manifest is not a regular file"
    );
    let path = first
        .header()
        .path()?
        .to_str()
        .context("non-UTF-8 bundle path")?
        .to_owned();
    ensure!(
        path == MANIFEST_NAME,
        "bundle must start with manifest.json"
    );
    ensure!(
        first.size() <= MAX_MANIFEST_BYTES,
        "bundle manifest is too large"
    );
    let mut bytes = Vec::new();
    first.read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_MANIFEST_BYTES,
        "bundle manifest is too large"
    );
    let manifest: PortableManifest =
        serde_json::from_slice(&bytes).context("parse bundle manifest")?;
    manifest.validate()?;
    Ok(manifest)
}

fn walk_bundle(archive: &Path, manifest: &PortableManifest, dest: Option<&Path>) -> Result<()> {
    let expected: BTreeMap<&str, &FileRecord> = manifest
        .files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    let file = File::open(archive).with_context(|| format!("open {}", archive.display()))?;
    let stream = xz2::stream::Stream::new_stream_decoder(256 << 20, 0)?;
    let decoder = xz2::read::XzDecoder::new_stream(file, stream);
    let mut tar = tar::Archive::new(decoder);
    let mut seen = HashSet::new();
    let mut seen_manifest = false;
    let mut count = 0usize;
    let mut total = 0u64;
    for entry in tar.entries()? {
        let mut entry = entry?;
        count += 1;
        ensure!(count <= MAX_ENTRIES, "bundle has too many entries");
        let header = entry.header();
        ensure!(
            header.entry_type().is_file(),
            "bundle contains a non-regular entry"
        );
        let rel = header
            .path()?
            .to_str()
            .context("non-UTF-8 bundle path")?
            .to_owned();
        if rel == MANIFEST_NAME {
            ensure!(!seen_manifest, "duplicate bundle manifest");
            ensure!(
                entry.size() <= MAX_MANIFEST_BYTES,
                "bundle manifest is too large"
            );
            seen_manifest = true;
            continue;
        }
        let path = rel
            .strip_prefix(PAYLOAD_PREFIX)
            .with_context(|| format!("unexpected bundle entry: {rel}"))?;
        validate_path(path)?;
        let record = expected
            .get(path)
            .with_context(|| format!("unexpected bundle file: {path}"))?;
        ensure!(
            seen.insert(path.to_owned()),
            "duplicate bundle file: {path}"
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
        total += record.size;
        ensure!(total <= MAX_BUNDLE_BYTES, "bundle exceeds the size limit");
        let mut output = match dest {
            Some(root) => {
                let target = root.join(&record.path);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                Some(File::create_new(&target)?)
            }
            None => None,
        };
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
            if let Some(output) = output.as_mut() {
                output.write_all(&buffer[..n])?;
            }
            hasher.update(&buffer[..n]);
        }
        ensure!(
            written == record.size && hex::encode(hasher.finalize()) == record.sha256,
            "INTEGRITY_MISMATCH: {}",
            record.path
        );
        if let Some(output) = output.as_mut() {
            output.set_permissions(Permissions::from_mode(expected_mode))?;
        }
    }
    ensure!(seen_manifest, "bundle manifest is missing");
    ensure!(seen.len() == expected.len(), "bundle is missing files");
    Ok(())
}

/// Verify every file in an offline bundle against its own manifest.
pub fn verify_bundle(archive: &Path) -> Result<PortableManifest> {
    let manifest = read_bundle_manifest(archive)?;
    walk_bundle(archive, &manifest, None)?;
    Ok(manifest)
}

/// Extract and verify an offline bundle into a tree laid out like `/opt/QQ`.
pub fn extract_bundle(archive: &Path, dest: &Path) -> Result<PortableManifest> {
    let manifest = read_bundle_manifest(archive)?;
    fs::create_dir_all(dest)?;
    walk_bundle(archive, &manifest, Some(dest))?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let full = files.iter().map(|file| file.path.clone()).collect();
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
            source_url: Some("https://example.invalid/a.deb".to_owned()),
            demo: false,
            files,
            profiles,
        }
    }

    fn tree(root: &TempDir) -> PathBuf {
        let tree = root.path().join("tree");
        for (name, content, executable) in NATIVE {
            let path = tree.join("resources/app").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            fs::set_permissions(
                &path,
                Permissions::from_mode(if executable { 0o755 } else { 0o644 }),
            )
            .unwrap();
        }
        let metadata = tree.join("resources/app/package.json");
        fs::write(&metadata, br#"{"version":"1.2.3-4"}"#).unwrap();
        tree
    }

    #[test]
    fn creates_verifies_and_extracts_a_deterministic_bundle() -> Result<()> {
        let root = TempDir::new()?;
        let source = tree(&root);
        let build = build();
        let first = root.path().join("first.lqpm");
        let second = root.path().join("second.lqpm");
        let manifest = create_bundle(&build, "native", |file| Ok(source.join(&file.path)), &first)?;
        create_bundle(
            &build,
            "native",
            |file| Ok(source.join(&file.path)),
            &second,
        )?;
        assert_eq!(fs::read(&first)?, fs::read(&second)?);
        assert_eq!(manifest.files.len(), 4);
        assert!(manifest.build.source_url.is_none());
        let verified = verify_bundle(&first)?;
        assert_eq!(verified.build.sha256, build.sha256);
        let dest = root.path().join("dest");
        let extracted = extract_bundle(&first, &dest)?;
        assert_eq!(extracted.files.len(), 4);
        assert_eq!(
            fs::read(dest.join("resources/app/wrapper.node"))?,
            b"wrapper"
        );
        assert_eq!(
            fs::metadata(dest.join("resources/app/wrapper.node"))?
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        assert!(
            fs::metadata(dest.join("resources/app/libbugly.so"))?
                .permissions()
                .mode()
                & 0o777
                == 0o644
        );
        Ok(())
    }

    #[test]
    fn rejects_tampered_or_truncated_bundles() -> Result<()> {
        let root = TempDir::new()?;
        let source = tree(&root);
        let build = build();
        let bundle = root.path().join("bundle.lqpm");
        create_bundle(
            &build,
            "native",
            |file| Ok(source.join(&file.path)),
            &bundle,
        )?;
        let mut bytes = fs::read(&bundle)?;
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0xff;
        let broken = root.path().join("broken.lqpm");
        fs::write(&broken, &bytes)?;
        assert!(verify_bundle(&broken).is_err());
        fs::write(&broken, &fs::read(&bundle)?[..20])?;
        assert!(verify_bundle(&broken).is_err());
        assert!(read_bundle_manifest(&root.path().join("missing.lqpm")).is_err());
        Ok(())
    }
}
