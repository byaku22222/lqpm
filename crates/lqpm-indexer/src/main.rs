mod upstream;

use anyhow::{bail, ensure, Context, Result};
use clap::{Parser, Subcommand};
use lqpm_core::{inspect, Build, Registry, MAX_PACKAGE_BYTES};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use upstream::{Download, Observation, Release};
use url::Url;

const CONFIG_URL: &str = "https://cdn-go.cn/qq-web/im.qq.com_new/latest/rainbow/pcConfig.json";
const MAX_CONFIG: u64 = 1024 * 1024;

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
        /// Re-download and verify even when the published build matches the feed.
        #[arg(long)]
        refresh: bool,
        /// Retain the original, admitted DEB for release archival.
        #[arg(long)]
        keep_deb: Option<PathBuf>,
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
        .timeout(Duration::from_secs(300))
        .user_agent(concat!("lqpm-indexer/", env!("CARGO_PKG_VERSION")))
        .build()
}

fn transient(error: &anyhow::Error) -> bool {
    match error.downcast_ref::<ureq::Error>() {
        Some(ureq::Error::Transport(_) | ureq::Error::Status(408 | 429 | 500..=599, _)) => true,
        Some(_) => false,
        None => error.downcast_ref::<io::Error>().is_some_and(|e| {
            matches!(
                e.kind(),
                io::ErrorKind::TimedOut
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::UnexpectedEof
            )
        }),
    }
}

fn retry<T>(mut run: impl FnMut() -> Result<T>) -> Result<T> {
    for delay in [2, 8] {
        match run() {
            Err(e) if transient(&e) => {
                eprintln!("Transient failure ({e}); retrying in {delay}s");
                std::thread::sleep(Duration::from_secs(delay));
            }
            result => return result,
        }
    }
    run()
}

fn response(agent: &ureq::Agent, url: &str, limit: u64) -> Result<ureq::Response> {
    let mut request = agent.get(url).set("Accept-Encoding", "identity");
    if url.starts_with("https://api.github.com/") {
        if let Ok(token) = std::env::var("LQPM_GITHUB_TOKEN") {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
    }
    let response = request.call()?;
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

fn metadata(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>> {
    retry(|| read_bounded(response(agent, url, MAX_CONFIG)?.into_reader(), MAX_CONFIG))
}

fn config(agent: &ureq::Agent) -> Result<Observation> {
    let feed = Release::parse(&serde_json::from_slice(&metadata(agent, CONFIG_URL)?)?)?;
    let records = metadata(agent, upstream::RELEASES)
        .and_then(|bytes| Ok(serde_json::from_slice(&bytes)?))
        .unwrap_or_else(|error| {
            eprintln!("Release history unavailable: {error}");
            Vec::new()
        });
    upstream::select(feed, &records)
}

fn version_matches(expected: &str, actual: &str) -> bool {
    !expected.is_empty()
        && (expected == actual
            || actual
                .split_once('-')
                .is_some_and(|(series, _)| expected == series))
}

fn download(agent: &ureq::Agent, source: &Download) -> Result<(Build, tempfile::NamedTempFile)> {
    let limit = source
        .pin
        .as_ref()
        .map_or(MAX_PACKAGE_BYTES, |(_, size)| *size);
    let package = retry(|| {
        let response = response(agent, &source.url, limit)?;
        let length = response
            .header("Content-Length")
            .map(str::parse::<u64>)
            .transpose()?;
        let mut reader = response.into_reader().take(limit + 1);
        let mut package = tempfile::NamedTempFile::new()?;
        let copied = io::copy(&mut reader, &mut package).context("downloading package")?;
        ensure!(copied <= limit, "package exceeds size limit");
        if length.is_some_and(|n| n != copied) {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "incomplete DEB").into());
        }
        package.flush()?;
        Ok(package)
    })?;
    source.verify(package.path())?;
    let unpack = tempfile::tempdir()?;
    let mut build =
        inspect(package.path(), unpack.path()).context("inspecting downloaded package")?;
    ensure!(
        build.arch == "amd64" && version_matches(&source.version, &build.version),
        "package does not match upstream version or architecture"
    );
    build.source_url = Some(source.url.clone());
    Ok((build, package))
}

fn admit(registry: &mut Registry, build: Build) -> Result<()> {
    ensure!(
        build.profiles.contains_key("native"),
        "native profile changed; review the new file layout"
    );
    ensure!(
        !registry
            .builds
            .iter()
            .any(|b| b.version == build.version && b.sha256 != build.sha256),
        "upstream reissued {} with a different digest; review required",
        build.version
    );
    if let Some(old) = registry
        .builds
        .iter_mut()
        .find(|b| b.sha256 == build.sha256)
    {
        let mut candidate = build;
        let source = candidate.source_url.take();
        candidate.source_url.clone_from(&old.source_url);
        ensure!(
            candidate == *old,
            "indexed metadata changed for an existing digest"
        );
        old.source_url = source;
        return Ok(());
    }
    if !registry.builds.is_empty() {
        let current = &registry.resolve("latest")?.version;
        ensure!(
            version_key(&build.version)? > version_key(current)?,
            "upstream version regressed"
        );
    }
    merge(registry, build)
}

fn version_key(version: &str) -> Result<Vec<u32>> {
    lqpm_core::validate_version(version)?;
    Ok(version
        .split(['.', '-'])
        .map(str::parse)
        .collect::<Result<_, _>>()?)
}

fn discover(output: &Path, refresh: bool, keep_deb: Option<&Path>) -> Result<()> {
    let mut registry = load(output)?;
    let agent = agent();
    let observed = config(&agent)?;
    let release = &observed.release;
    if !refresh && registry.builds.iter().any(|b| observed.matches(b)) {
        eprintln!("{} already indexed", release.version);
        return Ok(());
    }
    let alternate = || {
        let source = release.alternate(|url| metadata(&agent, url))?;
        observed.corroborate(&source)?;
        download(&agent, &source)
    };
    let (build, package) = if observed.pin.is_some() {
        eprintln!("Checking newer release {} against Flathub", release.version);
        alternate()?
    } else {
        match download(&agent, &release.primary()) {
            Err(e)
                if matches!(
                    e.downcast_ref::<ureq::Error>(),
                    Some(ureq::Error::Status(403 | 404, _))
                ) =>
            {
                eprintln!("Primary URL unavailable ({e}); looking up the same Tencent build");
                alternate()?
            }
            result => result?,
        }
    };
    ensure!(
        config(&agent)? == observed,
        "upstream configuration changed during discovery"
    );
    let hash = build.sha256.clone();
    admit(&mut registry, build)?;
    save(output, &registry)?;
    if let Some(path) = keep_deb {
        let mut dest = File::create_new(path).context("creating archive copy")?;
        io::copy(&mut package.reopen()?, &mut dest).context("retaining verified DEB")?;
        dest.sync_all()?;
    }
    println!("{hash}");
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
        Command::Discover {
            output,
            refresh,
            keep_deb,
        } => discover(&output, refresh, keep_deb.as_deref()),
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
    fn scheduled_import_preserves_published_builds() {
        let make = |version: &str, hash: &str| Build {
            version: version.into(),
            arch: "amd64".into(),
            sha256: hash.repeat(64),
            size: 1,
            source_url: None,
            demo: false,
            files: vec![],
            profiles: [("native".into(), vec!["a".into()])].into(),
        };
        let mut registry = Registry::default();
        admit(&mut registry, make("3.2.35-9", "a")).unwrap();
        admit(&mut registry, make("3.2.35-10", "b")).unwrap();
        admit(&mut registry, make("3.2.35-10", "b")).unwrap();
        let saved = registry.builds.clone();
        let mut missing = make("3.2.36-11", "d");
        missing.profiles.clear();
        for bad in [make("3.2.35-10", "c"), make("3.2.35-8", "e"), missing] {
            assert!(admit(&mut registry, bad).is_err());
            assert_eq!(registry.builds, saved);
        }
    }

    #[test]
    fn retry_only_transient_responses() {
        for code in [403, 404, 408, 429, 500, 503] {
            let error = ureq::Error::Status(code, ureq::Response::new(code, "test", "").unwrap());
            assert_eq!(transient(&error.into()), code >= 408);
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
