use super::{https_url, version_matches};
use anyhow::{bail, ensure, Context, Result};
use lqpm_core::{file_sha256, validate_version, Build, MAX_PACKAGE_BYTES};
use serde_json::Value;
use std::path::Path;

const HOST: &str = "qqdl.gtimg.cn";
pub const RELEASES: &str =
    "https://api.github.com/repos/a1515333102/QQ-Releases/releases?per_page=3";
const HISTORY: &str =
    "https://api.github.com/repos/flathub/com.qq.QQ/commits?path=com.qq.QQ.yaml&per_page=20";

#[derive(Debug, PartialEq, Eq)]
pub struct Release {
    pub url: String,
    pub version: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Observation {
    pub release: Release,
    pub pin: Option<(String, u64)>,
}

impl Observation {
    pub fn matches(&self, build: &Build) -> bool {
        self.release.matches(build)
            && self
                .pin
                .as_ref()
                .is_none_or(|(sha, size)| *sha == build.sha256 && *size == build.size)
    }

    pub fn corroborate(&self, alternate: &Download) -> Result<()> {
        ensure!(
            self.pin.is_none() || self.pin == alternate.pin,
            "release digest or size differs from the independent manifest"
        );
        Ok(())
    }
}

// A regional feed can lag. A release record is a hint, not a download source.
pub fn select(feed: Release, releases: &[Value]) -> Result<Observation> {
    let mut best = Observation {
        release: feed,
        pin: None,
    };
    for record in releases {
        if record["draft"] != false || record["prerelease"] != false {
            continue;
        }
        let Some(body) = record["body"].as_str() else {
            continue;
        };
        let Some(assets) = record["assets"].as_array() else {
            continue;
        };
        for url in body
            .split_ascii_whitespace()
            .filter(|s| s.starts_with("https://qqdl.gtimg.cn/qqfile/"))
        {
            let Some(filename) = url.rsplit('/').next() else {
                continue;
            };
            let Some((series, date)) = filename
                .strip_prefix("QQ_")
                .and_then(|s| s.strip_suffix("_amd64_01.deb"))
                .and_then(|s| s.split_once('_'))
            else {
                continue;
            };
            if date.len() != 6 || !date.bytes().all(|b| b.is_ascii_digit()) || series.contains('-')
            {
                continue;
            }
            let Ok(key) = super::version_key(&format!("{series}-0")) else {
                continue;
            };
            let previous = best.release.version.split('-').next().unwrap_or_default();
            let previous_key = super::version_key(&format!("{previous}-0"))?;
            let previous_date = best
                .release
                .url
                .rsplit('/')
                .next()
                .and_then(|s| s.strip_suffix("_amd64_01.deb"))
                .and_then(|s| s.rsplit_once('_'))
                .map(|(_, d)| d);
            if key < previous_key
                || (key == previous_key && !previous_date.is_some_and(|d| date > d))
            {
                continue;
            }
            let release = Release {
                url: url.into(),
                version: series.into(),
            };
            if release.alternate_prefix().is_none() {
                continue;
            }
            let Some(asset) = assets
                .iter()
                .find(|a| a["name"] == filename && a["state"] == "uploaded")
            else {
                continue;
            };
            let Some(hash) = asset["digest"]
                .as_str()
                .and_then(|s| s.strip_prefix("sha256:"))
            else {
                continue;
            };
            let Some(size) = asset["size"].as_u64() else {
                continue;
            };
            if hash.len() == 64
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && (1..=MAX_PACKAGE_BYTES).contains(&size)
            {
                best = Observation {
                    release,
                    pin: Some((hash.to_ascii_lowercase(), size)),
                };
            }
        }
    }
    Ok(best)
}

#[derive(Debug)]
pub struct Download {
    pub url: String,
    pub version: String,
    pub pin: Option<(String, u64)>,
}

impl Download {
    pub fn verify(&self, path: &Path) -> Result<()> {
        if let Some((hash, size)) = &self.pin {
            ensure!(path.metadata()?.len() == *size, "unexpected DEB size");
            ensure!(file_sha256(path)? == *hash, "DEB SHA-256 mismatch");
        }
        Ok(())
    }
}

impl Release {
    pub fn parse(value: &Value) -> Result<Self> {
        let url = value
            .pointer("/Linux/x64DownloadUrl/deb")
            .and_then(Value::as_str)
            .context("missing Linux.x64DownloadUrl.deb")?;
        let parsed = https_url(url, Some(HOST))?;
        ensure!(
            parsed.path().ends_with("_amd64.deb") || parsed.path().ends_with("_amd64_01.deb"),
            "expected an amd64 DEB"
        );
        ensure!(parsed.query().is_none(), "unexpected download query");
        let version = value
            .pointer("/Linux/version")
            .and_then(Value::as_str)
            .context("missing Linux.version")?;
        if version.contains('-') {
            validate_version(version)?;
        } else {
            validate_version(&format!("{version}-0"))?;
        }
        Ok(Self {
            url: url.into(),
            version: version.into(),
        })
    }

    pub fn primary(&self) -> Download {
        Download {
            url: self.url.clone(),
            version: self.version.clone(),
            pin: None,
        }
    }

    // The desktop release and Linux build ID must both come from the current feed.
    fn alternate_prefix(&self) -> Option<String> {
        let url = https_url(&self.url, Some(HOST)).ok()?;
        let parts: Vec<_> = url.path_segments()?.collect();
        let ["qqfile", "QQNTV2" | "QQNT", desktop, "release", id, _] = parts.as_slice() else {
            return None;
        };
        if id.len() != 8 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(format!(
            "https://{HOST}/qqfile/QQNT/{desktop}/beta/{id}/linuxqq_"
        ))
    }

    fn alternate_version<'a>(&self, raw: &'a str) -> Option<&'a str> {
        let version = raw
            .strip_prefix(&self.alternate_prefix()?)?
            .strip_suffix("_amd64.deb")?;
        validate_version(version).ok()?;
        version_matches(&self.version, version).then_some(version)
    }

    pub fn matches(&self, build: &Build) -> bool {
        let Some(url) = &build.source_url else {
            return false;
        };
        !build.demo
            && build.arch == "amd64"
            && version_matches(&self.version, &build.version)
            && (url == &self.url || self.alternate_version(url) == Some(build.version.as_str()))
    }

    fn match_manifest(&self, bytes: &[u8]) -> Result<Option<Download>> {
        let manifest: Value = serde_yaml_ng::from_slice(bytes)?;
        let modules = manifest["modules"]
            .as_array()
            .context("missing Flatpak modules")?;
        for source in modules
            .iter()
            .filter_map(|m| m.get("sources")?.as_array())
            .flatten()
        {
            if source["type"] != "extra-data"
                || source["filename"] != "qq.deb"
                || source["only-arches"] != serde_json::json!(["x86_64"])
            {
                continue;
            }
            let Some(raw) = source["url"].as_str() else {
                continue;
            };
            let Some(version) = self.alternate_version(raw) else {
                continue;
            };
            https_url(raw, Some(HOST))?;
            let hash = source["sha256"].as_str().context("missing DEB SHA-256")?;
            let size = source["size"].as_u64().context("missing DEB size")?;
            ensure!(
                hash.len() == 64
                    && hash.bytes().all(|b| b.is_ascii_hexdigit())
                    && (1..=MAX_PACKAGE_BYTES).contains(&size),
                "invalid DEB pin"
            );
            return Ok(Some(Download {
                url: raw.into(),
                version: version.into(),
                pin: Some((hash.to_ascii_lowercase(), size)),
            }));
        }
        Ok(None)
    }

    /// The manifest provides a checksum and a Tencent URL, never executable instructions.
    pub fn alternate(&self, mut get: impl FnMut(&str) -> Result<Vec<u8>>) -> Result<Download> {
        self.alternate_prefix()
            .context("unsupported Tencent URL layout")?;
        let history: Vec<Value> = serde_json::from_slice(&get(HISTORY)?)?;
        for commit in history.iter().take(20) {
            let sha = commit["sha"].as_str().context("missing commit ID")?;
            ensure!(
                matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid commit ID"
            );
            let url =
                format!("https://raw.githubusercontent.com/flathub/com.qq.QQ/{sha}/com.qq.QQ.yaml");
            if let Some(download) = self.match_manifest(&get(&url)?)? {
                eprintln!(
                    "Matched Flathub manifest {sha} to Tencent release {}",
                    self.version
                );
                return Ok(download);
            }
        }
        bail!("no matching amd64 DEB in recent Flathub manifests")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn release() -> Release {
        Release::parse(&json!({"Linux":{"version":"3.2.36","x64DownloadUrl":{
            "deb":"https://qqdl.gtimg.cn/qqfile/QQNTV2/9.9.38/release/1f13231a/QQ_3.2.36_261216_amd64_01.deb"}}})).unwrap()
    }
    const MANIFEST: &str = "modules:
  - sources:
      - type: extra-data
        filename: qq.deb
        only-arches: [x86_64]
        url: https://qqdl.gtimg.cn/qqfile/QQNT/9.9.38/beta/1f13231a/linuxqq_3.2.36-55723_amd64.deb
        size: 5
        sha256: 2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    #[test]
    fn match_exact_release_and_pin_before_unpacking() {
        let mut responses = [
            json!([{"sha":"a".repeat(40)},{"sha":"b".repeat(40)}]).to_string(),
            MANIFEST.replace("1f13231a", "11111111"),
            MANIFEST.into(),
        ]
        .into_iter();
        let candidate = release()
            .alternate(|_| Ok(responses.next().unwrap().into_bytes()))
            .unwrap();
        assert_eq!(candidate.version, "3.2.36-55723");
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"hello").unwrap();
        candidate.verify(file.path()).unwrap();
        std::fs::write(file.path(), b"HELLO").unwrap();
        assert!(candidate.verify(file.path()).is_err());
    }

    #[test]
    fn reject_unrelated_or_unpinned_sources() {
        for (from, to) in [
            ("9.9.38", "9.9.39"),
            ("1f13231a", "1f13231b"),
            ("3.2.36", "3.2.360"),
            ("x86_64", "aarch64"),
            ("qqdl.gtimg.cn", "example.org"),
            ("amd64", "arm64"),
        ] {
            assert!(release()
                .match_manifest(MANIFEST.replace(from, to).as_bytes())
                .unwrap()
                .is_none());
        }
        for key in ["sha256:", "size:"] {
            assert!(release()
                .match_manifest(MANIFEST.replace(key, "missing:").as_bytes())
                .is_err());
        }
    }

    #[test]
    fn stale_feed_requires_two_matching_public_records() {
        let stale = || {
            Release { version: "3.2.34".into(), url: "https://qqdl.gtimg.cn/qqfile/QQNTV2/9.9.36/release/9ee04bef/QQ_3.2.34_260924_amd64_01.deb".into() }
        };
        let alternate = release()
            .match_manifest(MANIFEST.as_bytes())
            .unwrap()
            .unwrap();
        let hash = &alternate.pin.as_ref().unwrap().0;
        let mut record = json!({"body":format!("| {} |",release().url), "draft":false, "prerelease":false,
            "assets":[{"state":"uploaded","name":"QQ_3.2.36_261216_amd64_01.deb","size":5,"digest":format!("sha256:{hash}")}]});
        let observe = |v: &Value| select(stale(), std::slice::from_ref(v)).unwrap();
        let current = observe(&record);
        assert_eq!(current.release, release());
        current.corroborate(&alternate).unwrap();
        assert!(select(release(), std::slice::from_ref(&record))
            .unwrap()
            .pin
            .is_none());
        record["assets"][0]["size"] = json!(6);
        assert!(observe(&record).corroborate(&alternate).is_err());
        record["assets"][0]["digest"] = Value::Null;
        assert_eq!(observe(&record).release, stale());
    }
}
