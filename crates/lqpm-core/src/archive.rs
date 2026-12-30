use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

const MAX_UNPACKED: u64 = 4 * 1024 * 1024 * 1024;
const MAX_FILE: u64 = 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;
const MAX_METADATA: u64 = 1024 * 1024;

struct Limited<R> {
    inner: R,
    left: u64,
}
impl<R: Read> Read for Limited<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            let mut probe = [0];
            return match self.inner.read(&mut probe)? {
                0 => Ok(0),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "decompressed archive exceeds limit",
                )),
            };
        }
        let cap = buf.len().min(self.left.min(usize::MAX as u64) as usize);
        let n = self.inner.read(&mut buf[..cap])?;
        self.left -= n as u64;
        Ok(n)
    }
}

fn decoder<'a>(name: &str, reader: impl Read + 'a) -> Result<Box<dyn Read + 'a>> {
    if name.ends_with(".tar") {
        Ok(Box::new(reader))
    } else if name.ends_with(".tar.xz") {
        let stream = xz2::stream::Stream::new_stream_decoder(256 << 20, 0)?;
        Ok(Box::new(xz2::read::XzDecoder::new_stream(reader, stream)))
    } else if name.ends_with(".tar.gz") {
        Ok(Box::new(flate2::read::MultiGzDecoder::new(reader)))
    } else if name.ends_with(".tar.zst") {
        let mut decoder = zstd::stream::read::Decoder::new(reader)?;
        decoder.window_log_max(27)?;
        Ok(Box::new(decoder))
    } else {
        bail!("unsupported archive compression: {name}")
    }
}

// Tar paths are POSIX paths; reject ambiguous names before passing them to the OS.
fn clean_path(raw: &[u8]) -> Result<String> {
    let s = std::str::from_utf8(raw).context("non-UTF-8 tar path")?;
    if s.starts_with('/') || s.contains('\\') || s.contains('\0') {
        bail!("unsafe tar path");
    }
    let mut parts = Vec::new();
    for part in s.split('/') {
        match part {
            "" | "." => {}
            ".." => bail!("tar path traversal"),
            _ => parts.push(part),
        }
    }
    Ok(parts.join("/"))
}

fn control<R: Read>(reader: R) -> Result<()> {
    let mut archive = tar::Archive::new(Limited {
        inner: reader,
        left: 64 << 20,
    });
    let mut found = false;
    for (index, entry) in archive.entries()?.enumerate() {
        if index >= MAX_ENTRIES {
            bail!("too many control entries");
        }
        let mut entry = entry?;
        let path = clean_path(&entry.path_bytes())?;
        if path != "control" {
            continue;
        }
        if found || !entry.header().entry_type().is_file() {
            bail!("invalid or duplicate control file");
        }
        found = true;
        if entry.size() > MAX_METADATA {
            bail!("control file too large");
        }
        let mut text = String::new();
        entry.read_to_string(&mut text)?;
        let mut architecture = None;
        let mut architecture_continuation = false;
        for line in text.lines() {
            if line.starts_with(' ') || line.starts_with('\t') {
                if architecture_continuation {
                    bail!("continued Architecture field");
                }
                continue;
            }
            architecture_continuation = false;
            if let Some((key, value)) = line.split_once(':') {
                if key.eq_ignore_ascii_case("Architecture") {
                    if architecture.replace(value.trim()).is_some() {
                        bail!("duplicate Architecture field");
                    }
                    architecture_continuation = true;
                }
            }
        }
        if architecture != Some("amd64") {
            bail!("DEB Architecture must be amd64");
        }
    }
    // A tar end marker can precede the compression stream's integrity check.
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    if !found {
        bail!("missing control file");
    }
    Ok(())
}

fn payload<R: Read>(reader: R, dest: &Path) -> Result<(String, Vec<crate::FileRecord>)> {
    let mut archive = tar::Archive::new(Limited {
        inner: reader,
        left: MAX_UNPACKED,
    });
    let mut paths = HashSet::new();
    let mut files = Vec::new();
    let mut version = None;
    let mut total = 0u64;
    for (index, entry) in archive.entries()?.enumerate() {
        if index >= MAX_ENTRIES {
            bail!("too many data entries");
        }
        let mut entry = entry?;
        let path = clean_path(&entry.path_bytes())?;
        let Some(relative) = path.strip_prefix("opt/QQ/") else {
            continue;
        };
        if relative.is_empty() {
            continue;
        }
        crate::validate_path(relative)?;
        if !paths.insert(relative.to_owned()) {
            bail!("duplicate payload path: {relative}");
        }
        let kind = entry.header().entry_type();
        if !kind.is_file() {
            continue;
        }
        let size = entry.size();
        if size > MAX_FILE {
            bail!("payload file too large: {relative}");
        }
        total = total
            .checked_add(size)
            .ok_or_else(|| anyhow!("payload size overflow"))?;
        if total > MAX_UNPACKED {
            bail!("payload too large");
        }
        if relative == "resources/app/package.json" && size > MAX_METADATA {
            bail!("package.json too large");
        }
        let target = dest.join(relative);
        fs::create_dir_all(target.parent().ok_or_else(|| anyhow!("missing parent"))?)?;
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .with_context(|| format!("creating payload file {relative}"))?;
        let executable = entry.header().mode()? & 0o111 != 0;
        let mut hash = Sha256::new();
        let mut metadata = Vec::new();
        let mut written = 0u64;
        let mut buf = [0u8; 65536];
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > size {
                bail!("payload size mismatch");
            }
            out.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
            if relative == "resources/app/package.json" {
                metadata.extend_from_slice(&buf[..n]);
            }
        }
        if written != size {
            bail!("truncated payload file");
        }
        if relative == "resources/app/package.json" {
            let json: serde_json::Value =
                serde_json::from_slice(&metadata).context("invalid package.json")?;
            let value = json
                .get("version")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("missing package version"))?;
            crate::validate_version(value)?;
            version = Some(value.to_owned());
        }
        files.push(crate::FileRecord {
            path: relative.to_owned(),
            size,
            sha256: hex::encode(hash.finalize()),
            executable,
        });
    }
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    Ok((
        version.ok_or_else(|| anyhow!("missing package.json"))?,
        files,
    ))
}

/// Extract only regular files under opt/QQ from an amd64 Debian package.
/// `dest` must be an existing, empty, private temporary directory. On error it
/// may contain partial output, and the caller must discard it.
pub fn extract_deb(deb: &Path, dest: &Path) -> Result<(String, Vec<crate::FileRecord>)> {
    if !dest.is_dir() || fs::read_dir(dest)?.next().transpose()?.is_some() {
        bail!("destination must be an existing empty directory");
    }
    let mut archive = ar::Archive::new(File::open(deb)?);
    let mut binary = false;
    let mut control_seen = false;
    let mut data_seen = false;
    let mut result = None;
    let mut members = 0usize;
    while let Some(entry) = archive.next_entry() {
        members += 1;
        if members > MAX_ENTRIES {
            bail!("too many DEB members");
        }
        let mut entry = entry?;
        if entry.header().size() > crate::MAX_PACKAGE_BYTES {
            bail!("DEB member too large");
        }
        let name = std::str::from_utf8(entry.header().identifier())?
            .trim_end_matches('/')
            .to_owned();
        if name == "debian-binary" {
            if binary || entry.header().size() != 4 {
                bail!("invalid debian-binary");
            }
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            if bytes != b"2.0\n" {
                bail!("unsupported Debian format");
            }
            binary = true;
        } else if name.starts_with("control.tar") {
            if control_seen {
                bail!("duplicate control archive");
            }
            control_seen = true;
            control(decoder(&name, &mut entry)?)?;
        } else if name.starts_with("data.tar") {
            if data_seen {
                bail!("duplicate data archive");
            }
            data_seen = true;
            result = Some(payload(decoder(&name, &mut entry)?, dest)?);
        }
    }
    if !binary || !control_seen || !data_seen {
        bail!("missing required DEB member");
    }
    Ok(result.expect("data member checked"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn tar_bytes(items: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, content, mode) in items {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(*mode);
            header.set_cksum();
            builder.append_data(&mut header, *path, *content).unwrap();
        }
        builder.finish().unwrap();
        builder.into_inner().unwrap()
    }

    fn deb(control_bytes: &[u8], data: &[u8], suffix: &str) -> Vec<u8> {
        let mut builder = ar::Builder::new(Vec::new());
        for (name, bytes) in [
            ("debian-binary".to_owned(), b"2.0\n".as_slice()),
            (format!("control.tar{suffix}"), control_bytes),
            (format!("data.tar{suffix}"), data),
        ] {
            let header = ar::Header::new(name.into_bytes(), bytes.len() as u64);
            builder.append(&header, bytes).unwrap();
        }
        builder.into_inner().unwrap()
    }

    fn compressed(data: &[u8], suffix: &str) -> Vec<u8> {
        match suffix {
            "" => data.to_vec(),
            ".gz" => {
                let mut encoder =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                encoder.write_all(data).unwrap();
                encoder.finish().unwrap()
            }
            ".xz" => {
                let mut encoder = xz2::write::XzEncoder::new(Vec::new(), 1);
                encoder.write_all(data).unwrap();
                encoder.finish().unwrap()
            }
            ".zst" => zstd::stream::encode_all(Cursor::new(data), 1).unwrap(),
            _ => unreachable!(),
        }
    }

    #[test]
    fn extracts_supported_formats() {
        let control = tar_bytes(&[("control", b"Package: qq\nArchitecture: amd64\n", 0o644)]);
        let data = tar_bytes(&[
            ("usr/share/irrelevant", b"ignored", 0o644),
            (
                "opt/QQ/resources/app/package.json",
                br#"{"version":"1.2.3-4"}"#,
                0o644,
            ),
            ("opt/QQ/qq", b"hello", 0o755),
        ]);
        for suffix in ["", ".gz", ".xz", ".zst"] {
            let temp = tempfile::tempdir().unwrap();
            let input = temp.path().join("input.deb");
            let dest = temp.path().join("out");
            fs::create_dir(&dest).unwrap();
            fs::write(
                &input,
                deb(
                    &compressed(&control, suffix),
                    &compressed(&data, suffix),
                    suffix,
                ),
            )
            .unwrap();
            let (version, records) = extract_deb(&input, &dest).unwrap();
            assert_eq!(version, "1.2.3-4");
            assert_eq!(records.len(), 2);
            let file = records.iter().find(|r| r.path == "qq").unwrap();
            assert_eq!(file.size, 5);
            assert!(file.executable);
            assert_eq!(
                file.sha256,
                "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
            );
            assert_eq!(fs::read(dest.join("qq")).unwrap(), b"hello");
            assert!(!dest.join("usr").exists());
        }
    }

    #[test]
    fn rejects_wrong_architecture_and_duplicates() {
        let bad_control = tar_bytes(&[("control", b"Architecture: arm64\n", 0o644)]);
        assert!(control(Cursor::new(bad_control)).is_err());
        let data = tar_bytes(&[
            (
                "opt/QQ/resources/app/package.json",
                br#"{"version":"1.2.3-4"}"#,
                0o644,
            ),
            ("opt/QQ/qq", b"one", 0o644),
            ("opt/QQ/qq", b"two", 0o644),
        ]);
        let dest = tempfile::tempdir().unwrap();
        assert!(payload(Cursor::new(data), dest.path()).is_err());
        assert!(clean_path(b"opt/QQ/../../escape").is_err());
        assert!(clean_path(b"/opt/QQ/file").is_err());
    }

    #[test]
    fn ignores_links_and_bounds_decompression() {
        let mut builder = tar::Builder::new(Vec::new());
        let body = br#"{"version":"1.2.3-4"}"#;
        let mut regular = tar::Header::new_gnu();
        regular.set_size(body.len() as u64);
        regular.set_mode(0o644);
        regular.set_cksum();
        builder
            .append_data(
                &mut regular,
                "opt/QQ/resources/app/package.json",
                body.as_slice(),
            )
            .unwrap();
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Symlink);
        link.set_size(0);
        link.set_mode(0o777);
        link.set_link_name("../../outside").unwrap();
        link.set_cksum();
        builder
            .append_data(&mut link, "opt/QQ/link", io::empty())
            .unwrap();
        let data = builder.into_inner().unwrap();
        let dest = tempfile::tempdir().unwrap();
        let (_, records) = payload(Cursor::new(data), dest.path()).unwrap();
        assert_eq!(records.len(), 1);
        assert!(!dest.path().join("link").exists());
        let mut limited = Limited {
            inner: Cursor::new(b"12345"),
            left: 4,
        };
        assert!(io::copy(&mut limited, &mut io::sink()).is_err());
    }
}
