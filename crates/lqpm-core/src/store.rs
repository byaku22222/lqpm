use crate::{file_sha256, inspect, Build, FileRecord, Registry, MAX_PACKAGE_BYTES};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File, Permissions};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::{NamedTempFile, TempDir};
use ureq::OrAnyStatus;
use url::Url;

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

#[cfg(test)]
mod tests {
    use super::*;
    use ureq::Response;

    const SOURCE: &str = "https://qqdl.gtimg.cn/qqfile/QQNT/linuxqq_1.2.3-4_amd64.deb";
    const ASSET: &str = "https://release-assets.githubusercontent.com/github-production-release-asset/12/34?sig=abc%2Fxyz";

    // An uncompressed synthetic DEB can be passed to ureq's string-based mock.
    fn package() -> (Build, String) {
        fn tar(path: &str, contents: &[u8]) -> Vec<u8> {
            let mut builder = tar::Builder::new(Vec::new());
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o644);
            builder.append_data(&mut header, path, contents).unwrap();
            builder.into_inner().unwrap()
        }
        let mut deb = ar::Builder::new(Vec::new());
        for (name, body) in [
            ("debian-binary", b"2.0\n".to_vec()),
            (
                "control.tar",
                tar("control", b"Package: qq\nArchitecture: amd64\n"),
            ),
            (
                "data.tar",
                tar(
                    "opt/QQ/resources/app/package.json",
                    br#"{"version":"1.2.3-4"}"#,
                ),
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
