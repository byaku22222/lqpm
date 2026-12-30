use anyhow::{ensure, Context, Result};
use clap::{Args, Parser, Subcommand};
use lqpm_core::{read_registry, Build, Lock, Registry, Store};
use serde::Serialize;
use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod protocol;

const DEFAULT_INDEX: &str = "https://raw.githubusercontent.com/byaku22222/lqpm/catalog/index.json";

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
    /// Use the published index unless a custom registry is configured.
    #[arg(long, global = true)]
    remote: bool,
    /// Prohibit network requests.
    #[arg(long, global=true, env="LQPM_OFFLINE", value_parser=clap::builder::BoolishValueParser::new())]
    offline: bool,
    /// Limit the DEB transfer, e.g. 128MiB.
    #[arg(long, global=true, value_parser=parse_budget, value_name="SIZE")]
    max_download: Option<u64>,
    /// Emit machine-readable output.
    #[arg(long, global = true)]
    json: bool,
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
        #[arg(long, conflicts_with = "profile")]
        file: Option<String>,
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
        #[arg(long, default_value="full", value_parser=["native", "full"])]
        profile: String,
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
    /// Resolve lqpm.toml and create lqpm.lock if absent.
    Lock,
    /// Resolve lqpm.toml again and replace the lock atomically.
    Update,
    /// Install exactly the build and profile recorded in lqpm.lock.
    Sync {
        #[arg(long, required = true)]
        locked: bool,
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

fn default_home() -> Result<PathBuf> {
    let data = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share")))
        .context("set LQPM_HOME or HOME")?;
    Ok(data.join("lqpm"))
}

fn json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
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

impl Cli {
    fn catalog(&self, store: &Store) -> Result<Registry> {
        match &self.registry {
            _ if self.remote => read_registry(
                self.registry.as_deref().unwrap_or(DEFAULT_INDEX),
                self.offline,
            ),
            Some(index) if !(self.offline && index.contains("://")) => {
                read_registry(index, self.offline)
            }
            _ => store.registry(),
        }
    }

    fn path(&self, path: &Path) -> Result<()> {
        if self.json {
            json(&path)
        } else {
            println!("{}", path.display());
            Ok(())
        }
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
        let root = self.home.clone().map(Ok).unwrap_or_else(default_home)?;
        let store = Store::open(&root)?;
        let cwd = env::current_dir()?;
        let fetch = |b: &Build| store.fetch(b, self.offline, self.max_download);
        let report = |b: &Build| {
            if self.json {
                json(b)
            } else {
                describe(b);
                Ok(())
            }
        };
        match &self.command {
            Command::Import { file } => report(&store.import(file)?)?,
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
                let r = self.catalog(&store)?;
                let b = r.resolve(version)?;
                report(b)?;
                if !self.json {
                    for (name, files) in &b.profiles {
                        println!("{name}\t{} files", files.len());
                    }
                }
            }
            Command::Files { version } => {
                let r = self.catalog(&store)?;
                let b = r.resolve(version)?;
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
                let r = self.catalog(&store)?;
                let b = r.resolve(version)?;
                let files = match file {
                    Some(name) => vec![b.file(name)?],
                    None => b.select(profile.as_deref().unwrap_or("full"))?,
                };
                let plan = store.plan(b, &files)?;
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
                let r = self.catalog(&store)?;
                let b = r.resolve(version)?;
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
                Store::check_export(b, paths, &dest)?;
                fetch(b)?;
                if batch {
                    store.export_many(b, paths, &dest)?;
                } else {
                    store.export(b, &paths[0], &dest)?;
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
            Command::Open { uri } => protocol::open(uri, &store, self.offline, self.max_download)?,
            Command::RegisterProtocol => unreachable!(),
            Command::Install { version, profile } => {
                let r = self.catalog(&store)?;
                let b = r.resolve(version)?;
                b.select(profile)?;
                fetch(b)?;
                self.path(&store.install(b, profile)?)?;
            }
            Command::Lock | Command::Update => {
                let update = matches!(self.command, Command::Update);
                let lock = if !update && cwd.join("lqpm.lock").try_exists()? {
                    Lock::load(&cwd)?
                } else {
                    Lock::create(&cwd, &self.catalog(&store)?, update)?
                };
                report(&lock.build)?;
            }
            Command::Sync { .. } => {
                let mut lock = Lock::load(&cwd)?;
                if !self.offline
                    && (self.remote || self.registry.is_some())
                    && !store
                        .registry()?
                        .builds
                        .iter()
                        .any(|b| b.sha256 == lock.build.sha256)
                {
                    if let Some(record) = self
                        .catalog(&store)?
                        .builds
                        .into_iter()
                        .find(|b| b.sha256 == lock.build.sha256)
                    {
                        lock.build.source_url = record.source_url;
                    }
                }
                fetch(&lock.build)?;
                self.path(&store.install(&lock.build, &lock.request.profile)?)?;
            }
            Command::Path { target, .. } | Command::Verify(target) => {
                let (build, profile) = if target.locked {
                    let lock = Lock::load(&cwd)?;
                    (lock.build, lock.request.profile)
                } else {
                    (
                        store
                            .registry()?
                            .resolve(target.version.as_deref().context("missing version")?)?
                            .clone(),
                        target.profile.clone().unwrap_or_else(|| "full".into()),
                    )
                };
                let dir = store.verify(&build, &profile)?;
                match self.command {
                    Command::Path { app_dir: true, .. } => self.path(&dir.join("resources/app"))?,
                    Command::Path { .. } => self.path(&dir)?,
                    _ if self.json => json(
                        &serde_json::json!({"version":build.version,"profile":profile,"verified":true}),
                    )?,
                    _ => println!("{} {profile}: OK", build.version),
                }
            }
        }
        Ok(())
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(e) = cli.run() {
        if cli.json {
            eprintln!("{}", serde_json::json!({"error":format!("{e:#}")}));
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
    }
    #[test]
    fn transfer_limits() {
        assert_eq!(parse_budget("5MiB").unwrap(), 5 << 20);
        assert!(parse_budget("10000000000000GiB").is_err());
        assert!(parse_budget("3MB").is_err());
    }
}
