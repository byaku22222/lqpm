use anyhow::{ensure, Context, Result};
use clap::{Args, Parser, Subcommand};
use lqpm::{
    compare_versions, diff_builds, error_json, read_registry, Build, DownloadPolicy, Lock, Manager,
    Progress, Registry, Retention, SourcePolicy, Store, DEFAULT_INDEX,
};
use serde::Serialize;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

mod protocol;

#[derive(Parser)]
#[command(
    name = "lqpm",
    version,
    about = "Manage Linux QQ packages in a user-owned store"
)]
struct Cli {
    #[arg(long, global = true, env = "LQPM_HOME", value_name = "DIR")]
    home: Option<PathBuf>,
    /// Select a trusted schema-1 index (file or HTTPS URL).
    #[arg(long, global = true, env = "LQPM_REGISTRY", value_name = "INDEX")]
    registry: Option<String>,
    /// Force a registry lookup instead of preferring local data.
    #[arg(long, global = true)]
    remote: bool,
    /// Prohibit network requests.
    #[arg(long, global=true, env="LQPM_OFFLINE", value_parser=clap::builder::BoolishValueParser::new())]
    offline: bool,
    /// Limit the transfer, e.g. 128MiB.
    #[arg(long, global=true, value_parser=parse_budget, value_name="SIZE")]
    max_download: Option<u64>,
    /// Optional HTTPS mirror base URL for DEB and native assets.
    #[arg(long, global = true, env = "LQPM_MIRROR", value_name = "URL")]
    mirror: Option<String>,
    /// Number of download attempts per source.
    #[arg(long, global=true, default_value_t=2, value_parser=clap::value_parser!(u32).range(1..=10))]
    retry: u32,
    /// Total download timeout in seconds.
    #[arg(long, global = true, default_value_t = 600, value_name = "SECONDS")]
    timeout: u64,
    /// Do not resume an existing partial download.
    #[arg(long, global = true)]
    no_resume: bool,
    /// Emit machine-readable output.
    #[arg(long, global = true)]
    json: bool,
    /// Open an existing store without creating or modifying it.
    #[arg(long, global = true)]
    read_only: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Target {
    /// Series, full build or VERSION@SHA256.
    #[arg(required_unless_present = "locked", conflicts_with = "locked")]
    version: Option<String>,
    #[arg(long, conflicts_with = "profile")]
    locked: bool,
    #[arg(long, value_parser=["native","full"])]
    profile: Option<String>,
    /// Install or inspect a custom subset of files (repeatable).
    #[arg(long = "file", action = clap::ArgAction::Append, conflicts_with = "profile")]
    files: Vec<String>,
}

#[derive(Subcommand)]
enum StoreCommand {
    /// Show store location, counts and space usage.
    Info,
    /// Show store location, counts and space usage.
    Stats,
}

#[derive(Subcommand)]
enum CacheCommand {
    /// List cached packages and their unpacked/archived sizes.
    List,
    /// Remove unpacked trees and retained DEBs.
    Clean {
        #[arg(long)]
        dry_run: bool,
    },
    /// Alias for `cache clean`.
    Prune {
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum RegistryCommand {
    /// Fetch the registry and save a local snapshot.
    Refresh,
    /// Show the local registry snapshot status.
    Status,
    /// Validate and save a local registry file as the snapshot.
    Import { file: PathBuf },
    /// Write the local snapshot to a new file.
    Export { file: PathBuf },
}

#[derive(Subcommand)]
enum BundleCommand {
    /// Create a deterministic offline bundle for one profile.
    Create {
        version: String,
        #[arg(long, default_value = "native", value_parser = ["native", "full"])]
        profile: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Verify an offline bundle against its own manifest.
    Verify { file: PathBuf },
    /// Import an offline bundle after checking it against a trusted build.
    Import {
        file: PathBuf,
        #[arg(long)]
        locked: bool,
        #[arg(long, value_parser = ["full", "archive", "selected"])]
        retain: Option<String>,
    },
}

#[derive(Subcommand)]
enum Command {
    /// Inspect and cache a local amd64 DEB.
    Import { file: PathBuf },
    /// List imported or indexed packages.
    List {
        #[arg(long, conflicts_with = "remote")]
        local: bool,
    },
    /// Show the package identity and profiles.
    Info { version: String },
    /// List paths relative to opt/QQ.
    Files { version: String },
    /// Estimate transfer and output sizes without fetching a DEB.
    Plan {
        version: String,
        #[arg(long, conflicts_with = "profile", action = clap::ArgAction::Append)]
        file: Vec<String>,
        #[arg(long, value_parser=["native", "full"])]
        profile: Option<String>,
    },
    /// Export one file, or preserve paths in a new linuxqq-<version> directory.
    Get {
        version: String,
        #[arg(required = true, value_name = "PATH")]
        paths: Vec<String>,
        /// Save a single file at this path instead of its basename.
        #[arg(short, long, value_name = "FILE", conflicts_with = "output_dir")]
        output: Option<PathBuf>,
        /// Preserve package paths in this new directory, even for one file.
        #[arg(long, value_name = "DIR")]
        output_dir: Option<PathBuf>,
    },
    /// Confirm an lqpm:// link in an interactive terminal.
    Open { uri: String },
    /// Register the lqpm:// link handler for the current desktop user.
    RegisterProtocol,
    /// Materialize a selected profile in the package store.
    Install {
        version: String,
        #[arg(long, value_parser=["native", "full"])]
        profile: Option<String>,
        /// Install a custom subset of files (repeatable).
        #[arg(long = "file", action = clap::ArgAction::Append, conflicts_with = "profile")]
        files: Vec<String>,
        /// Keep only installed files (`selected`), the DEB (`archive`) or both.
        #[arg(long, value_parser=["full", "archive", "selected"])]
        retain: Option<String>,
    },
    /// Verify and print the installation directory.
    Path {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        app_dir: bool,
    },
    /// Verify every file of an installed profile.
    Verify(Target),
    /// Rebuild a damaged installation from local data or a download.
    Repair {
        #[command(flatten)]
        target: Target,
    },
    /// Report cache problems and installation health.
    Doctor,
    /// Compare two builds using catalog digests.
    Diff { old: String, new: String },
    /// Remove an installed profile while keeping the package cache.
    Uninstall {
        #[command(flatten)]
        target: Target,
    },
    /// Resolve lqpm.toml and create lqpm.lock if absent.
    Lock,
    /// Resolve lqpm.toml again and replace the lock atomically.
    Update {
        /// Accept a downgrade or a same-version reissue.
        #[arg(long)]
        allow_downgrade: bool,
        /// Report the new resolution without writing lqpm.lock.
        #[arg(long)]
        dry_run: bool,
    },
    /// Report whether the locked build is behind the registry.
    Outdated,
    /// Install exactly the build and profile recorded in lqpm.lock.
    Sync {
        #[arg(long, required = true)]
        locked: bool,
    },
    /// Show store counts and space usage.
    Store {
        #[command(subcommand)]
        command: StoreCommand,
    },
    /// Inspect or clean the package cache.
    Cache {
        #[command(subcommand)]
        command: CacheCommand,
    },
    /// Remove quarantined data, partial downloads and orphan caches.
    Gc {
        #[arg(long)]
        dry_run: bool,
    },
    /// Manage the local registry snapshot.
    Registry {
        #[command(subcommand)]
        command: RegistryCommand,
    },
    /// Create, verify or import an offline bundle.
    Bundle {
        #[command(subcommand)]
        command: BundleCommand,
    },
}

fn parse_budget(text: &str) -> Result<u64, String> {
    let (digits, multiplier) = [
        ("GiB", 1 << 30),
        ("MiB", 1 << 20),
        ("KiB", 1 << 10),
        ("B", 1),
    ]
    .into_iter()
    .find_map(|(suffix, factor)| text.strip_suffix(suffix).map(|n| (n, factor)))
    .unwrap_or((text, 1));
    digits
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(multiplier))
        .ok_or_else(|| "expected bytes, KiB, MiB or GiB".into())
}

fn json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

fn mib(bytes: u64) -> String {
    format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
}

fn describe(build: &Build) {
    println!(
        "{}\t{}\t{}\t{}{}",
        build.version,
        build.arch,
        build.size,
        build.sha256,
        if build.demo { "\tdemo" } else { "" }
    );
}

fn retention_for(profile: &str, requested: Option<&str>) -> Result<Retention> {
    match requested {
        Some(value) => Retention::parse(value),
        None if profile == "native" || profile == "custom" => Ok(Retention::Selected),
        None => Ok(Retention::FullTree),
    }
}

fn select_records(build: &Build, paths: &[String]) -> Result<Vec<lqpm::FileRecord>> {
    ensure!(!paths.is_empty(), "no files selected");
    let mut records = Vec::with_capacity(paths.len());
    let mut seen = HashSet::new();
    for path in paths {
        let file = build.file(path)?.clone();
        ensure!(seen.insert(file.path.clone()), "duplicate file: {path}");
        records.push(file);
    }
    Ok(records)
}

impl Cli {
    fn source_policy(&self) -> SourcePolicy {
        if self.offline {
            SourcePolicy::Offline
        } else if self.remote {
            SourcePolicy::Remote
        } else {
            SourcePolicy::Auto
        }
    }

    fn download_policy(&self) -> DownloadPolicy {
        DownloadPolicy {
            offline: self.offline,
            max_bytes: self.max_download,
            mirror: self.mirror.clone(),
            max_attempts: self.retry,
            total_timeout: Duration::from_secs(self.timeout),
            resume: !self.no_resume,
            ..DownloadPolicy::default()
        }
    }

    fn manager(&self, store: &Store) -> Result<Manager> {
        let mut manager = Manager::open(store.root())?
            .with_registry(
                self.registry
                    .clone()
                    .unwrap_or_else(|| DEFAULT_INDEX.to_owned()),
            )
            .with_source_policy(self.source_policy())
            .with_download_policy(self.download_policy());
        if !self.json {
            let last = Arc::new(AtomicU64::new(0));
            manager = manager.with_progress(move |event| match event {
                Progress::Downloading { done, total } => {
                    let Some(total) = total.filter(|n| *n > 0) else {
                        return;
                    };
                    let percent = done.saturating_mul(100) / total;
                    let bucket = percent / 10;
                    if bucket > last.load(AtomicOrdering::Relaxed) {
                        last.store(bucket, AtomicOrdering::Relaxed);
                        eprintln!("lqpm: downloading {percent}%");
                    }
                }
                Progress::Verifying => eprintln!("lqpm: verifying"),
                Progress::Extracting => eprintln!("lqpm: extracting"),
                Progress::Installing => eprintln!("lqpm: installing"),
                Progress::Resolving | Progress::Ready => {}
            });
        }
        Ok(manager)
    }

    fn catalog(&self, store: &Store) -> Result<Registry> {
        if self.remote {
            return read_registry(
                self.registry.as_deref().unwrap_or(DEFAULT_INDEX),
                self.offline,
            );
        }
        if self.offline {
            if let Some(index) = &self.registry {
                if !index.contains("://") {
                    return read_registry(index, true);
                }
            }
            if let Some(snapshot) = store.cached_registry()? {
                return Ok(snapshot);
            }
            return store.registry();
        }
        if let Some(index) = &self.registry {
            return read_registry(index, false);
        }
        read_registry(DEFAULT_INDEX, false)
    }

    fn local_registry(&self, store: &Store) -> Result<Registry> {
        let mut builds = store.registry()?.builds;
        if let Ok(Some(snapshot)) = store.cached_registry() {
            for build in snapshot.builds {
                if !builds.iter().any(|b| b.sha256 == build.sha256) {
                    builds.push(build);
                }
            }
        }
        for build in store.installed_builds()? {
            if !builds.iter().any(|b| b.sha256 == build.sha256) {
                builds.push(build);
            }
        }
        builds.sort_by(|a, b| (&a.version, &a.sha256).cmp(&(&b.version, &b.sha256)));
        let registry = Registry {
            schema: lqpm::SCHEMA,
            builds,
        };
        registry.validate()?;
        Ok(registry)
    }

    fn resolve_build(&self, store: &Store, selector: &str) -> Result<Build> {
        if self.remote {
            return self.catalog(store)?.resolve(selector).cloned();
        }
        if let Ok(build) = self.local_registry(store)?.resolve(selector) {
            return Ok(build.clone());
        }
        if self.offline {
            if let Some(index) = &self.registry {
                if !index.contains("://") {
                    return read_registry(index, true)?.resolve(selector).cloned();
                }
            }
            return self.local_registry(store)?.resolve(selector).cloned();
        }
        self.catalog(store)?.resolve(selector).cloned()
    }

    fn installed_target(&self, store: &Store, target: &Target) -> Result<(Build, String)> {
        if target.locked {
            let lock = Lock::load(&env::current_dir()?)?;
            return Ok((lock.build, lock.request.profile));
        }
        let version = target.version.as_deref().context("missing version")?;
        let profile = target.profile.clone().unwrap_or_else(|| "full".into());
        let build = store.resolve_installed(version, &profile)?;
        Ok((build, profile))
    }

    fn target_selection(
        &self,
        store: &Store,
        target: &Target,
    ) -> Result<(Build, Vec<lqpm::FileRecord>)> {
        let build = if target.locked {
            Lock::load(&env::current_dir()?)?.build
        } else {
            let version = target.version.as_deref().context("missing version")?;
            self.resolve_build(store, version)?
        };
        Ok((build.clone(), select_records(&build, &target.files)?))
    }

    fn path(&self, path: &Path) -> Result<()> {
        if self.json {
            json(&path)
        } else {
            println!("{}", path.display());
            Ok(())
        }
    }

    fn writable(&self, operation: &str) -> Result<()> {
        ensure!(
            !self.read_only,
            "READ_ONLY: cannot {operation} while the store is read-only"
        );
        Ok(())
    }

    fn run(&self) -> Result<()> {
        if matches!(
            self.command,
            Command::Open { .. } | Command::RegisterProtocol
        ) {
            ensure!(
                !self.json,
                "--json is not supported for desktop protocol commands"
            );
        }
        if matches!(self.command, Command::RegisterProtocol) {
            return protocol::register();
        }
        // A rejected desktop request must not even create the package store.
        let open_store = || -> Result<Store> {
            if self.read_only {
                let root = match &self.home {
                    Some(path) => path.clone(),
                    None => Store::user_root()?,
                };
                Store::open_existing(&root)
            } else {
                self.home
                    .as_deref()
                    .map_or_else(Store::for_user, Store::open)
            }
        };
        if let Command::Open { uri } = &self.command {
            self.writable("open a link")?;
            return protocol::open(uri, open_store, self.offline, self.max_download);
        }
        let store = open_store()?;
        let cwd = env::current_dir()?;
        let report = |b: &Build| {
            if self.json {
                json(b)
            } else {
                describe(b);
                Ok(())
            }
        };
        match &self.command {
            Command::Import { file } => {
                self.writable("import a package")?;
                report(&store.import(file)?)?;
            }
            Command::List { local } => {
                let r = if *local {
                    store.registry()?
                } else {
                    self.catalog(&store)?
                };
                if self.json {
                    json(&r)?;
                } else {
                    for b in &r.builds {
                        describe(b);
                    }
                }
            }
            Command::Info { version } => {
                let b = self.resolve_build(&store, version)?;
                report(&b)?;
                if !self.json {
                    for (name, files) in &b.profiles {
                        println!("{name}\t{} files", files.len());
                    }
                }
            }
            Command::Files { version } => {
                let b = self.resolve_build(&store, version)?;
                if self.json {
                    json(&b.files)?;
                } else {
                    for f in &b.files {
                        println!("{}\t{}\t{}", f.sha256, f.size, f.path);
                    }
                }
            }
            Command::Plan {
                version,
                file,
                profile,
            } => {
                let b = self.resolve_build(&store, version)?;
                let files = if file.is_empty() {
                    b.select(profile.as_deref().unwrap_or("full"))?
                } else {
                    let mut selected = Vec::with_capacity(file.len());
                    for name in file {
                        selected.push(b.file(name)?);
                    }
                    selected
                };
                let plan = store.plan(&b, &files)?;
                if self.json {
                    json(&plan)?;
                } else {
                    let transfer = plan
                        .download_bytes
                        .map_or_else(|| "unavailable".into(), |n| format!("{n} B"));
                    println!(
                        "{} ({})\nDownload: {}\nOutput: {} B in {} files",
                        plan.version, plan.source, transfer, plan.install_bytes, plan.files
                    );
                }
            }
            Command::Get {
                version,
                paths,
                output,
                output_dir,
            } => {
                ensure!(
                    output.is_none() || paths.len() == 1,
                    "-o/--output requires exactly one file; use --output-dir for multiple files"
                );
                let b = self.resolve_build(&store, version)?;
                let batch = output_dir.is_some() || paths.len() > 1;
                let dest = if batch {
                    output_dir
                        .clone()
                        .unwrap_or_else(|| PathBuf::from(format!("linuxqq-{}", b.version)))
                } else {
                    let path = &paths[0];
                    output
                        .clone()
                        .unwrap_or_else(|| PathBuf::from(path.rsplit('/').next().unwrap_or(path)))
                };
                ensure!(
                    !self.json || dest.to_str().is_some(),
                    "--json requires a UTF-8 output path"
                );
                ensure!(
                    batch || !dest.as_os_str().as_encoded_bytes().ends_with(b"/"),
                    "expected an output file, not a directory"
                );
                Store::check_export(&b, paths, &dest)?;
                if self.read_only {
                    ensure!(
                        store.has_export_source_without_restore(&b, paths)?,
                        "READ_ONLY: selected files are not available in the mounted store"
                    );
                } else if !store.has_export_source(&b, paths)? {
                    store.fetch_with_policy(&b, &self.download_policy(), None, None)?;
                }
                if batch {
                    store.export_many(&b, paths, &dest)?;
                } else {
                    store.export(&b, &paths[0], &dest)?;
                }
                if batch && self.json {
                    json(&serde_json::json!({
                        "version": b.version,
                        "sha256": b.sha256,
                        "output_dir": dest,
                        "files": paths,
                    }))?;
                } else {
                    self.path(&dest)?;
                }
            }
            Command::Open { .. } | Command::RegisterProtocol => unreachable!(),
            Command::Install {
                version,
                profile,
                files,
                retain,
            } => {
                self.writable("install a profile")?;
                if !files.is_empty() {
                    let manager = self.manager(&store)?;
                    let build = manager.resolve(version)?;
                    let records = select_records(&build, files)?;
                    if !store.has_export_source(&build, files)? {
                        store.fetch_with_policy(&build, &self.download_policy(), None, None)?;
                    }
                    let retention = retention_for("custom", retain.as_deref())?;
                    let root = store.install_selection(&build, records, retention)?;
                    if self.json {
                        json(&serde_json::json!({
                            "version": build.version,
                            "sha256": build.sha256,
                            "profile": "custom",
                            "root": root,
                            "files": files,
                        }))?;
                    } else {
                        self.path(&root)?;
                    }
                } else {
                    let profile = profile.as_deref().unwrap_or("full");
                    let manager = self.manager(&store)?;
                    let retention = retention_for(profile, retain.as_deref())?;
                    let installed = manager
                        .ensure(version)
                        .profile(profile)
                        .retention(retention)
                        .run()?;
                    if self.json {
                        json(&installed)?;
                    } else {
                        self.path(installed.root())?;
                    }
                }
            }
            Command::Lock => {
                self.writable("write lqpm.lock")?;
                let lock = if cwd.join("lqpm.lock").try_exists()? {
                    Lock::load(&cwd)?
                } else {
                    Lock::create(&cwd, &self.catalog(&store)?, false)?
                };
                report(&lock.build)?;
            }
            Command::Update {
                allow_downgrade,
                dry_run,
            } => {
                self.writable("update lqpm.lock")?;
                let registry = self.catalog(&store)?;
                let lock = if *dry_run {
                    Lock::preview_update(&cwd, &registry, *allow_downgrade)?
                } else {
                    Lock::update(&cwd, &registry, *allow_downgrade)?
                };
                report(&lock.build)?;
            }
            Command::Outdated => {
                let lock = Lock::load(&cwd)?;
                let registry = self.catalog(&store)?;
                let available = registry.resolve(&lock.request.version)?;
                let outdated =
                    compare_versions(&available.version, &lock.build.version)? == Ordering::Greater;
                if self.json {
                    json(&serde_json::json!({
                        "locked": lock.build.version,
                        "available": available.version,
                        "outdated": outdated,
                    }))?;
                } else {
                    println!("locked\t{}", lock.build.version);
                    println!("available\t{}", available.version);
                    println!("outdated\t{outdated}");
                }
            }
            Command::Sync { .. } => {
                self.writable("sync an installation")?;
                let lock = Lock::load(&cwd)?;
                let manager = self.manager(&store)?;
                let retention = retention_for(&lock.request.profile, None)?;
                let installed = manager
                    .ensure_build(lock.build)
                    .profile(&lock.request.profile)
                    .retention(retention)
                    .run()?;
                self.path(installed.root())?;
            }
            Command::Path { target, .. } | Command::Verify(target) => {
                let (build, profile, dir) = if target.files.is_empty() {
                    let (build, profile) = self.installed_target(&store, target)?;
                    let dir = store.verify(&build, &profile)?;
                    (build, profile, dir)
                } else {
                    let (build, files) = self.target_selection(&store, target)?;
                    let dir = store.verify_selection(&build, &files)?;
                    (build, "custom".to_owned(), dir)
                };
                match self.command {
                    Command::Path { app_dir: true, .. } => self.path(&dir.join("resources/app"))?,
                    Command::Path { .. } => self.path(&dir)?,
                    _ if self.json => json(
                        &serde_json::json!({"version":build.version,"profile":profile,"verified":true}),
                    )?,
                    _ => println!("{} {profile}: OK", build.version),
                }
            }
            Command::Repair { target } => {
                self.writable("repair an installation")?;
                if !target.files.is_empty() {
                    let (build, files) = self.target_selection(&store, target)?;
                    let paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
                    if !store.has_export_source(&build, &paths)? {
                        store.fetch_with_policy(&build, &self.download_policy(), None, None)?;
                    }
                    let dir = store.repair_selection(&build, files, Retention::FullTree)?;
                    self.path(&dir)?;
                } else {
                    let (build, profile) = match self.installed_target(&store, target) {
                        Ok(value) => value,
                        Err(error) => {
                            if target.locked {
                                return Err(error);
                            }
                            let version = target.version.as_deref().context("missing version")?;
                            let profile = target.profile.clone().unwrap_or_else(|| "full".into());
                            (self.resolve_build(&store, version)?, profile)
                        }
                    };
                    let manager = self.manager(&store)?;
                    let installed = manager
                        .ensure_build(build)
                        .profile(&profile)
                        .retention(Retention::FullTree)
                        .bundle(false)
                        .run()?;
                    self.path(installed.root())?;
                }
            }
            Command::Doctor => {
                let (_, issues) = store.scan()?;
                let mut rows = Vec::new();
                for installed in store.installed()? {
                    let (ok, message) = match store.verify_installed(&installed) {
                        Ok(()) => (true, None),
                        Err(error) => (false, Some(format!("{error:#}"))),
                    };
                    rows.push(serde_json::json!({
                        "version": installed.version,
                        "sha256": installed.sha256,
                        "profile": installed.profile,
                        "path": installed.path,
                        "ok": ok,
                        "message": message,
                    }));
                }
                if self.json {
                    json(&serde_json::json!({
                        "store": store.root(),
                        "issues": issues,
                        "installed": rows,
                    }))?;
                } else {
                    println!("Store: {}", store.root().display());
                    println!("cache issues: {}", issues.len());
                    for issue in &issues {
                        println!("[FAIL] {}\t{}", issue.path.display(), issue.message);
                    }
                    for row in &rows {
                        let ok = row["ok"].as_bool().unwrap_or(false);
                        println!(
                            "[{}] {} {}",
                            if ok { "OK" } else { "FAIL" },
                            row["version"].as_str().unwrap_or(""),
                            row["profile"].as_str().unwrap_or("")
                        );
                        if let Some(message) = row["message"].as_str() {
                            println!("       {message}");
                        }
                    }
                }
            }
            Command::Diff { old, new } => {
                let old = self.resolve_build(&store, old)?;
                let new = self.resolve_build(&store, new)?;
                let diff = diff_builds(&old, &new);
                if self.json {
                    json(&diff)?;
                } else {
                    println!("Old: {} ({})", diff.old, diff.old_sha256);
                    println!("New: {} ({})", diff.new, diff.new_sha256);
                    println!("Added: {}", diff.files.added.len());
                    println!("Removed: {}", diff.files.removed.len());
                    println!("Modified: {}", diff.files.modified.len());
                    println!("Unchanged: {}", diff.files.unchanged);
                    for (name, profile) in &diff.profiles {
                        println!(
                            "{name}\t{}\t+{}\t-{}",
                            profile.status, profile.added, profile.removed
                        );
                    }
                }
            }
            Command::Uninstall { target } => {
                self.writable("uninstall a profile")?;
                if !target.files.is_empty() {
                    let (build, files) = self.target_selection(&store, target)?;
                    store.uninstall_selection(&build, &files)?;
                    if self.json {
                        json(&serde_json::json!({
                            "version": build.version,
                            "profile": "custom",
                            "removed": true,
                            "files": target.files,
                        }))?;
                    } else {
                        println!("removed {} (custom)", build.version);
                    }
                } else {
                    let (build, profile) = self.installed_target(&store, target)?;
                    store.uninstall(&build, &profile)?;
                    if self.json {
                        json(&serde_json::json!({
                            "version": build.version,
                            "profile": profile,
                            "removed": true,
                        }))?;
                    } else {
                        println!("removed {} ({profile})", build.version);
                    }
                }
            }
            Command::Store { command } => {
                let stats = store.stats()?;
                match command {
                    StoreCommand::Info | StoreCommand::Stats => {}
                }
                if self.json {
                    json(&stats)?;
                } else {
                    println!("Store: {}", stats.root.display());
                    println!("Packages: {}", stats.packages);
                    println!(
                        "Installed: {} builds, {} profiles",
                        stats.installed_builds, stats.installed_profiles
                    );
                    println!("Cache: {}", mib(stats.cache_bytes));
                    println!("Installations: {}", mib(stats.install_bytes));
                    println!("Partial: {}", mib(stats.partial_bytes));
                    println!("Corrupt: {}", mib(stats.corrupt_bytes));
                    println!("Reclaimable: {}", mib(stats.reclaimable_bytes));
                }
            }
            Command::Cache { command } => match command {
                CacheCommand::List => {
                    let entries = store.cache_entries()?;
                    if self.json {
                        json(&entries)?;
                    } else {
                        for entry in &entries {
                            println!(
                                "{}\t{}\ttree={}\tdeb={}\t{}\tinstalled={}",
                                entry.version.as_deref().unwrap_or("-"),
                                entry.sha256,
                                entry.tree,
                                entry.deb,
                                mib(entry.total_bytes),
                                entry.installed_profiles
                            );
                        }
                    }
                }
                CacheCommand::Clean { dry_run } | CacheCommand::Prune { dry_run } => {
                    self.writable("clean the cache")?;
                    let report = store.clean_cache(*dry_run)?;
                    if self.json {
                        json(&report)?;
                    } else {
                        for entry in &report.entries {
                            println!(
                                "{}\t{}\t{}",
                                if report.dry_run {
                                    "would remove"
                                } else {
                                    "removed"
                                },
                                entry.kind,
                                entry.path.display()
                            );
                        }
                        println!(
                            "{} {}",
                            if report.dry_run {
                                "Reclaimable:"
                            } else {
                                "Freed:"
                            },
                            mib(report.freed_bytes)
                        );
                    }
                }
            },
            Command::Gc { dry_run } => {
                self.writable("run garbage collection")?;
                let report = store.gc(*dry_run)?;
                if self.json {
                    json(&report)?;
                } else {
                    for entry in &report.entries {
                        println!(
                            "{}\t{}\t{}\t{}",
                            if report.dry_run {
                                "would remove"
                            } else {
                                "removed"
                            },
                            entry.kind,
                            mib(entry.bytes),
                            entry.path.display()
                        );
                    }
                    println!(
                        "{} {}",
                        if report.dry_run {
                            "Reclaimable:"
                        } else {
                            "Freed:"
                        },
                        mib(report.freed_bytes)
                    );
                }
            }
            Command::Registry { command } => match command {
                RegistryCommand::Refresh => {
                    self.writable("refresh the registry snapshot")?;
                    let location = self.registry.as_deref().unwrap_or(DEFAULT_INDEX);
                    let registry = store.refresh_registry(location, self.offline)?;
                    if self.json {
                        json(&registry)?;
                    } else {
                        println!(
                            "saved {} builds to {}",
                            registry.builds.len(),
                            store.root().join("registry/index.json").display()
                        );
                    }
                }
                RegistryCommand::Status => {
                    let status = store.registry_status()?;
                    if self.json {
                        json(&status)?;
                    } else {
                        println!("Path: {}", status.path.display());
                        println!("Exists: {}", status.exists);
                        println!("Builds: {}", status.builds);
                        if let Some(checked) = status.checked_at {
                            println!(
                                "Checked: {} ({} seconds ago)",
                                checked,
                                status.age_seconds.unwrap_or(0)
                            );
                        }
                        if let Some(source) = &status.source {
                            println!("Source: {source}");
                        }
                    }
                }
                RegistryCommand::Import { file } => {
                    self.writable("import a registry snapshot")?;
                    let registry = store.import_registry(file)?;
                    if self.json {
                        json(&serde_json::json!({
                            "builds": registry.builds.len(),
                            "path": store.root().join("registry/index.json"),
                        }))?;
                    } else {
                        println!(
                            "imported {} builds into {}",
                            registry.builds.len(),
                            store.root().join("registry/index.json").display()
                        );
                    }
                }
                RegistryCommand::Export { file } => {
                    let registry = store.export_registry(file)?;
                    if self.json {
                        json(&serde_json::json!({"path": file, "builds": registry.builds.len()}))?;
                    } else {
                        self.path(file)?;
                    }
                }
            },
            Command::Bundle { command } => match command {
                BundleCommand::Create {
                    version,
                    profile,
                    output,
                } => {
                    self.writable("create an offline bundle")?;
                    let build = self.resolve_build(&store, version)?;
                    let files = build.select(profile)?;
                    let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
                    if !store.has_export_source(&build, &paths)? {
                        store.fetch_with_policy(&build, &self.download_policy(), None, None)?;
                    }
                    let output = output.clone().unwrap_or_else(|| {
                        PathBuf::from(format!("linuxqq-{}-{profile}.lqpm", build.version))
                    });
                    let manifest = lqpm::create_bundle(
                        &build,
                        profile,
                        |file| store.source_path(&build, &file.path),
                        &output,
                    )?;
                    if self.json {
                        json(&serde_json::json!({
                            "path": output,
                            "version": manifest.build.version,
                            "profile": manifest.profile,
                            "files": manifest.files.len(),
                        }))?;
                    } else {
                        self.path(&output)?;
                    }
                }
                BundleCommand::Verify { file } => {
                    let manifest = lqpm::verify_bundle(file)?;
                    if self.json {
                        json(&manifest)?;
                    } else {
                        println!(
                            "{} {}: OK ({} files)",
                            manifest.build.version,
                            manifest.profile,
                            manifest.files.len()
                        );
                    }
                }
                BundleCommand::Import {
                    file,
                    locked,
                    retain,
                } => {
                    self.writable("import an offline bundle")?;
                    let manifest = lqpm::read_bundle_manifest(file)?;
                    let (build, profile) = if *locked {
                        let lock = Lock::load(&cwd)?;
                        ensure!(
                            lock.build.sha256 == manifest.build.sha256
                                && lock.build.version == manifest.build.version,
                            "bundle does not match lqpm.lock"
                        );
                        ensure!(
                            lock.request.profile == manifest.profile,
                            "bundle profile does not match lqpm.lock"
                        );
                        (lock.build, lock.request.profile)
                    } else {
                        let selector = format!(
                            "{}@{}",
                            manifest.build.version,
                            &manifest.build.sha256[..12]
                        );
                        let build = self.resolve_build(&store, &selector)?;
                        ensure!(
                            build.sha256 == manifest.build.sha256
                                && build.version == manifest.build.version,
                            "bundle does not match the trusted registry"
                        );
                        (build, manifest.profile.clone())
                    };
                    ensure!(
                        build.arch == manifest.build.arch,
                        "bundle architecture does not match"
                    );
                    let expected: Vec<lqpm::FileRecord> =
                        build.select(&profile)?.into_iter().cloned().collect();
                    ensure!(
                        expected.len() == manifest.files.len()
                            && expected
                                .iter()
                                .all(|file| manifest.files.iter().any(|entry| {
                                    entry.path == file.path
                                        && entry.sha256 == file.sha256
                                        && entry.size == file.size
                                        && entry.executable == file.executable
                                })),
                        "bundle files do not match the trusted build"
                    );
                    let temp = TempDir::new_in(store.root())?;
                    let tree = temp.path().join("tree");
                    let extracted = lqpm::extract_bundle(file, &tree)?;
                    ensure!(
                        extracted.build.sha256 == build.sha256 && extracted.profile == profile,
                        "bundle changed during import"
                    );
                    let retention = retention_for(&profile, retain.as_deref())?;
                    let root = store.install_from_tree(&build, &profile, &tree, retention)?;
                    if self.json {
                        json(&serde_json::json!({
                            "version": build.version,
                            "sha256": build.sha256,
                            "profile": profile,
                            "root": root,
                            "source": "bundle",
                        }))?;
                    } else {
                        self.path(&root)?;
                    }
                }
            },
        }
        Ok(())
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(e) = cli.run() {
        if cli.json {
            eprintln!("{}", error_json(&e));
        } else {
            eprintln!("lqpm: {e:#}");
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    #[test]
    fn command_contract() {
        Cli::command().debug_assert();
        assert!(Cli::try_parse_from(["lqpm", "sync"]).is_err());
        assert!(Cli::try_parse_from(["lqpm", "path", "--locked", "3.2.35"]).is_err());
        assert!(Cli::try_parse_from(["lqpm", "get", "latest"]).is_err());
        assert!(Cli::try_parse_from([
            "lqpm",
            "get",
            "latest",
            "qq",
            "-o",
            "out",
            "--output-dir",
            "dir"
        ])
        .is_err());
        let cli =
            Cli::try_parse_from(["lqpm", "get", "latest", "--remote", "--", "-o", "a b"]).unwrap();
        assert!(cli.remote);
        assert!(
            matches!(cli.command, Command::Get { paths, output: None, .. } if paths == ["-o", "a b"])
        );
        let cli = Cli::try_parse_from(["lqpm", "open", "--", "--json"]).unwrap();
        assert!(!cli.json);
        assert!(matches!(cli.command, Command::Open { uri } if uri == "--json"));
        let cli = Cli::try_parse_from([
            "lqpm",
            "plan",
            "latest",
            "--file",
            "qq",
            "--file",
            "resources/app/package.json",
        ])
        .unwrap();
        assert!(matches!(cli.command, Command::Plan { file, .. } if file.len() == 2));
    }
    #[test]
    fn transfer_limits() {
        assert_eq!(parse_budget("5MiB").unwrap(), 5 << 20);
        assert!(parse_budget("10000000000000GiB").is_err());
        assert!(parse_budget("3MB").is_err());
    }
}
