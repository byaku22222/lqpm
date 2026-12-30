use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use lqpm_core::{inspect, Build, Registry};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use url::Url;

const CONFIG_URL: &str = "https://cdn-go.cn/qq-web/im.qq.com_new/latest/rainbow/pcConfig.json";
const MAX_CONFIG: u64 = 1024 * 1024;
const MAX_DEB: u64 = 1024 * 1024 * 1024;

#[derive(Parser)]
#[command(version, about = "Build a static Linux QQ package index")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Append a local DEB's metadata, keyed by its SHA-256.
    Add {
        file: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        demo: bool,
        #[arg(long)]
        source_url: Option<String>,
    },
    /// Validate an existing index.
    Check { path: PathBuf },
    /// Fetch the upstream amd64 DEB and record its manifest.
    Discover {
        #[arg(long)]
        output: PathBuf,
    },
}

fn https_url(raw: &str, required_host: Option<&str>) -> Result<Url> {
    let url = Url::parse(raw).context("invalid source URL")?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        bail!("source URL must be HTTPS without credentials or fragment");
    }
    if let Some(host) = required_host {
        if url.host_str() != Some(host) || url.port_or_known_default() != Some(443) {
            bail!("download URL must use HTTPS on {host}:443");
        }
    }
    Ok(url)
}

fn load(path: &Path) -> Result<Registry> {
    match File::open(path) {
        Ok(file) => {
            let registry: Registry = serde_json::from_reader(file).context("invalid index JSON")?;
            registry.validate().context("invalid index")?;
            Ok(registry)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Registry::default()),
        Err(e) => Err(e).context("opening index"),
    }
}

fn merge(registry: &mut Registry, build: Build) -> Result<()> {
    if let Some(existing) = registry.builds.iter().find(|b| b.sha256 == build.sha256) {
        if existing.version != build.version
            || existing.arch != build.arch
            || existing.size != build.size
        {
            bail!("existing digest has conflicting package metadata");
        }
        // The same bytes are already indexed. Preserve the existing provenance and demo flag.
    } else {
        registry.builds.push(build);
    }
    registry
        .builds
        .sort_by(|a, b| (&a.version, &a.arch, &a.sha256).cmp(&(&b.version, &b.arch, &b.sha256)));
    Ok(())
}

fn save(path: &Path, registry: &Registry) -> Result<()> {
    registry
        .validate()
        .context("refusing to write invalid index")?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).context("creating index directory")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temp, registry)?;
    writeln!(temp)?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|e| e.error)
        .context("replacing index")?;
    Ok(())
}

fn add(file: &Path, output: &Path, demo: bool, source_url: Option<String>) -> Result<()> {
    if let Some(ref source) = source_url {
        https_url(source, None)?;
    }
    let temp = tempfile::tempdir()?;
    let mut build = inspect(file, temp.path()).context("inspecting package")?;
    build.demo = demo;
    build.source_url = source_url;
    let mut registry = load(output)?;
    merge(&mut registry, build)?;
    save(output, &registry)
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(90))
        .timeout_write(Duration::from_secs(30))
        .build()
}

fn response(agent: &ureq::Agent, url: &str, limit: u64) -> Result<ureq::Response> {
    let response = agent
        .get(url)
        .call()
        .map_err(|e| anyhow!("download failed: {e}"))?;
    if response.status() != 200 {
        bail!("unexpected HTTP status {}", response.status());
    }
    if let Some(length) = response.header("Content-Length") {
        let length: u64 = length.parse().context("invalid Content-Length")?;
        if length > limit {
            bail!("download exceeds size limit");
        }
    }
    Ok(response)
}

fn read_bounded(mut reader: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bail!("response exceeds size limit");
    }
    Ok(bytes)
}

fn config(agent: &ureq::Agent) -> Result<(String, String)> {
    let response = response(agent, CONFIG_URL, MAX_CONFIG)?;
    let value: Value = serde_json::from_slice(&read_bounded(response.into_reader(), MAX_CONFIG)?)
        .context("invalid upstream JSON")?;
    let linux = value
        .get("Linux")
        .ok_or_else(|| anyhow!("missing Linux configuration"))?;
    let download = linux
        .pointer("/x64DownloadUrl/deb")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing Linux.x64DownloadUrl.deb"))?;
    https_url(download, Some("qqdl.gtimg.cn"))?;
    let version = linux
        .get("version")
        .and_then(Value::as_str)
        .filter(|version| !version.is_empty())
        .ok_or_else(|| anyhow!("missing Linux.version"))?
        .to_owned();
    Ok((download.to_owned(), version))
}

fn version_matches(expected: &str, actual: &str) -> bool {
    !expected.is_empty()
        && (expected == actual
            || actual
                .split_once('-')
                .is_some_and(|(series, _)| expected == series))
}

fn discover(output: &Path) -> Result<()> {
    let agent = agent();
    let (url, expected_version) = config(&agent)?;
    let response = response(&agent, &url, MAX_DEB)?;
    let mut reader = response.into_reader().take(MAX_DEB + 1);
    let mut package = tempfile::NamedTempFile::new()?;
    let copied = io::copy(&mut reader, &mut package).context("downloading package")?;
    if copied > MAX_DEB {
        bail!("package exceeds size limit");
    }
    package.flush()?;
    let unpack = tempfile::tempdir()?;
    let mut build =
        inspect(package.path(), unpack.path()).context("inspecting downloaded package")?;
    if build.arch != "amd64" {
        bail!("upstream package is not amd64");
    }
    if !version_matches(&expected_version, &build.version) {
        bail!("package version differs from upstream configuration");
    }
    if config(&agent)? != (url.clone(), expected_version) {
        bail!("upstream configuration changed during discovery");
    }
    build.source_url = Some(url);
    build.demo = false;
    let mut registry = load(output)?;
    merge(&mut registry, build)?;
    save(output, &registry)?;
    eprintln!("Observed upstream package metadata; this is not official authentication.");
    Ok(())
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Add {
            file,
            output,
            demo,
            source_url,
        } => add(&file, &output, demo, source_url),
        Command::Check { path } => {
            let registry: Registry =
                serde_json::from_reader(File::open(&path).context("opening index")?)?;
            registry.validate().context("invalid index")?;
            println!("valid: {} builds", registry.builds.len());
            Ok(())
        }
        Command::Discover { output } => discover(&output),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_restrictions() {
        assert!(https_url("https://qqdl.gtimg.cn/package.deb", Some("qqdl.gtimg.cn")).is_ok());
        for url in [
            "http://qqdl.gtimg.cn/a",
            "https://qqdl.gtimg.cn.evil.test/a",
            "https://user@qqdl.gtimg.cn/a",
            "https://qqdl.gtimg.cn:444/a",
            "https://qqdl.gtimg.cn/a#x",
        ] {
            assert!(https_url(url, Some("qqdl.gtimg.cn")).is_err(), "{url}");
        }
    }

    #[test]
    fn bounded_reads_reject_excess() {
        assert_eq!(read_bounded(&b"abc"[..], 3).unwrap(), b"abc");
        assert!(read_bounded(&b"abcd"[..], 3).is_err());
    }

    #[test]
    fn upstream_versions_require_exact_series_or_build() {
        assert!(version_matches("3.2.35", "3.2.35-54395"));
        assert!(version_matches("3.2.35-54395", "3.2.35-54395"));
        for expected in ["", "3.2.3", "3.2.35-543", "3.2.350"] {
            assert!(!version_matches(expected, "3.2.35-54395"));
        }
    }

    #[test]
    fn merge_retains_reissues_and_is_idempotent() {
        let make = |digest: char| Build {
            version: "3.2.35-1".into(),
            arch: "amd64".into(),
            sha256: digest.to_string().repeat(64),
            size: 1,
            source_url: None,
            demo: false,
            files: vec![],
            profiles: Default::default(),
        };
        let mut registry = Registry::default();
        merge(&mut registry, make('b')).unwrap();
        merge(&mut registry, make('a')).unwrap();
        merge(&mut registry, make('b')).unwrap();
        assert_eq!(registry.builds.len(), 2);
        assert_eq!(registry.builds[0].sha256, "a".repeat(64));
        assert_eq!(registry.builds[1].sha256, "b".repeat(64));
    }
}
