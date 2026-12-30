use anyhow::{anyhow, bail, ensure, Context, Result};
use lqpm::{
    read_registry, validate_path, validate_version, Store, DEFAULT_INDEX, MAX_PACKAGE_BYTES,
};
use std::env;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const MAX_URI_BYTES: usize = 8192;
const MAX_FILES: usize = 128;
const DESKTOP: &str = "lqpm-protocol.desktop";
const MIME: &str = "x-scheme-handler/lqpm";

struct Request<'a> {
    version: &'a str,
    sha256: &'a str,
    paths: Vec<String>,
}

fn unsafe_text(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

// An RFC 3986 component, not form data: no '+' substitution, lossy UTF-8,
// raw separators or second decoding pass.
fn file_path(raw: &str) -> Result<String> {
    let mut bytes = raw.bytes();
    let mut decoded = Vec::with_capacity(raw.len());
    while let Some(byte) = bytes.next() {
        match byte {
            b'%' => {
                let mut digit = || {
                    bytes
                        .next()
                        .and_then(|b| char::from(b).to_digit(16))
                        .context("invalid percent escape")
                };
                decoded.push((digit()? * 16 + digit()?) as u8);
            }
            b'-' | b'.' | b'_' | b'~' => decoded.push(byte),
            b if b.is_ascii_alphanumeric() => decoded.push(b),
            _ => bail!("expected a percent-encoded file path"),
        }
    }
    let path = String::from_utf8(decoded).context("file path is not UTF-8")?;
    ensure!(
        validate_path(&path).is_ok()
            && !path.chars().any(unsafe_text)
            && !path.contains(':')
            && path
                .split('/')
                .all(|p| !p.starts_with('-') && p.trim() == p)
            && !path
                .as_bytes()
                .windows(3)
                .any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit()),
        "unsafe or ambiguous file path"
    );
    Ok(path)
}

fn parse(uri: &str) -> Result<Request<'_>> {
    ensure!(
        uri.len() <= MAX_URI_BYTES,
        "link exceeds {MAX_URI_BYTES} bytes"
    );
    // Check the literal route before any normalization of credentials, path
    // segments, whitespace or the authority. Split fields before decoding.
    let query = uri
        .strip_prefix("lqpm://get?")
        .context("expected lqpm://get?")?;
    let (mut version, mut sha256) = (None, None);
    let mut paths = Vec::new();
    for field in query.split('&') {
        let (key, value) = field.split_once('=').context("invalid link parameter")?;
        match key {
            "version" if version.is_none() => {
                ensure!(
                    validate_version(value).is_ok(),
                    "expected a full build version"
                );
                version = Some(value);
            }
            "sha256" if sha256.is_none() => {
                ensure!(
                    value.len() == 64
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                    "expected a full lowercase SHA-256"
                );
                sha256 = Some(value);
            }
            "file" => {
                ensure!(
                    paths.len() < MAX_FILES,
                    "at most {MAX_FILES} files per link"
                );
                let path = file_path(value)?;
                ensure!(!paths.contains(&path), "duplicate file");
                paths.push(path);
            }
            _ => bail!("unknown or duplicate link parameter"),
        }
    }
    ensure!(!paths.is_empty(), "missing file");
    Ok(Request {
        version: version.context("missing version")?,
        sha256: sha256.context("missing sha256")?,
        paths,
    })
}

fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .context("set HOME to an absolute path")
}

fn destination(downloads: &Path, request: &Request<'_>) -> Result<PathBuf> {
    let name = format!("lqpm-{}-{}", request.version, &request.sha256[..12]);
    for n in 1..=1000 {
        let dest = if n == 1 {
            downloads.join(&name)
        } else {
            downloads.join(format!("{name}-{n}"))
        };
        match dest.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(dest),
            Err(e) => return Err(e.into()),
            Ok(_) => continue,
        }
    }
    bail!("no free LQPM download directory")
}

fn prompt(message: &str) -> Result<String> {
    eprint!("{message}");
    io::stderr().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(input)
}

fn export(
    request: Request<'_>,
    open_store: impl FnOnce() -> Result<Store>,
    offline: bool,
    budget: Option<u64>,
) -> Result<()> {
    let downloads = home()?.join("Downloads");
    let dest = destination(&downloads, &request)?;
    let selector = format!("{}@{}", request.version, request.sha256);
    eprintln!("LQPM link: {selector}\nFiles ({}):", request.paths.len());
    for path in &request.paths {
        eprintln!("  {path:?}");
    }
    eprintln!("Save to: {dest:?}");
    if offline {
        eprintln!("Offline: use only the local package store.");
    } else {
        let limit = budget.unwrap_or(MAX_PACKAGE_BYTES).min(MAX_PACKAGE_BYTES);
        eprintln!(
            "Check the published index and download the full DEB if needed (up to {limit} B)."
        );
    }
    let answer = prompt("Export these files without running them? [y/N] ")?;
    ensure!(
        matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
        "export cancelled"
    );

    // Neither the link nor a registry override selects a network endpoint.
    fs::create_dir_all(&downloads)?;
    ensure!(
        downloads.canonicalize()? == downloads,
        "unsafe Downloads directory"
    );
    let store = open_store()?;
    let registry = if offline {
        store.registry()?
    } else {
        read_registry(DEFAULT_INDEX, false)?
    };
    let build = registry.resolve(&selector)?;
    Store::check_export(build, &request.paths, &dest)?;
    store.fetch(build, offline, budget)?;
    store.export_many(build, &request.paths, &dest)?;
    eprintln!("Saved {} file(s) to {dest:?}", request.paths.len());
    Ok(())
}

pub(super) fn open(
    uri: &str,
    open_store: impl FnOnce() -> Result<Store>,
    offline: bool,
    budget: Option<u64>,
) -> Result<()> {
    let interactive = io::stdin().is_terminal() && io::stderr().is_terminal();
    let result = parse(uri)
        .and_then(|request| {
            ensure!(
                interactive,
                "lqpm open requires an interactive terminal (TTY) for confirmation"
            );
            export(request, open_store, offline, budget)
        })
        // Keep even nested registry and I/O diagnostics safe for a terminal.
        .map_err(|e| anyhow!("{}", format!("{e:#}").escape_debug()));
    if interactive {
        // The desktop launcher may close the terminal the instant we exit.
        if let Err(e) = &result {
            eprintln!("lqpm: {e}");
        }
        let _ = prompt("Press Enter to close. ");
    }
    result
}

fn desktop_entry(exe: &Path) -> Result<String> {
    let path = exe.to_str().context("expected a UTF-8 executable path")?;
    // GLib checks that the executable exists before expanding %% in Exec.
    ensure!(
        exe.is_absolute() && !path.contains(['=', '%']) && !path.chars().any(unsafe_text),
        "use an absolute executable path without '=', '%' or control characters"
    );
    // Desktop Entry unescapes string values before unquoting Exec arguments.
    let mut escaped = String::new();
    for c in path.chars() {
        match c {
            '\\' => escaped.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                escaped.push_str(r"\\");
                escaped.push(c);
            }
            _ => escaped.push(c),
        }
    }
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=LQPM\nNoDisplay=true\nTerminal=true\n\
         Exec=\"{escaped}\" open -- %u\nMimeType={MIME};\n"
    ))
}

pub(super) fn register() -> Result<()> {
    let entry = desktop_entry(&env::current_exe()?)?;
    let data = match env::var_os("XDG_DATA_HOME").map(PathBuf::from) {
        Some(dir) if dir.is_absolute() => dir,
        _ => home()?.join(".local/share"),
    };
    let apps = data.join("applications");
    fs::create_dir_all(&apps)?;
    let desktop = apps.join(DESKTOP);
    // Replace the entry atomically without opening an existing link for writing.
    let staged = apps.join(format!(".{DESKTOP}.{}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&staged)?;
    if let Err(e) = file
        .write_all(entry.as_bytes())
        .and_then(|_| fs::rename(&staged, &desktop))
    {
        let _ = fs::remove_file(&staged);
        return Err(e.into());
    }
    let status = Command::new("xdg-mime")
        .env("XDG_DATA_HOME", data)
        .args(["default", DESKTOP, MIME])
        .status()
        .context("cannot run xdg-mime; install xdg-utils and retry")?;
    ensure!(status.success(), "xdg-mime default failed ({status})");
    println!("Registered lqpm:// links with {desktop:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERSION: &str = "3.2.35-12345";
    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn link(file: &str) -> String {
        format!("lqpm://get?version={VERSION}&sha256={HASH}&file={file}")
    }

    #[test]
    fn repeated_files_are_decoded_once_in_order() {
        let uri = link("resources%2Fapp%2Fpackage.json&file=%E4%B8%AD%20%2B%25%26%3D");
        let request = parse(&uri).unwrap();
        assert_eq!(request.version, VERSION);
        assert_eq!(request.sha256, HASH);
        assert_eq!(request.paths, ["resources/app/package.json", "中 +%&="]);
    }

    #[test]
    fn exact_route_and_pinned_identity_only() {
        let uri = link("qq");
        for route in [
            "https://get",
            "lqpm:get",
            "lqpm://other",
            "lqpm://get:80",
            "lqpm://@get",
            "lqpm://user:pass@get",
            "lqpm://get/",
            "lqpm://get/..",
            "lqpm://ge\nt",
        ] {
            assert!(
                parse(&uri.replace("lqpm://get", route)).is_err(),
                "{route:?}"
            );
        }
        for version in [
            "",
            "latest",
            "3.2.35",
            "3.2.35-01",
            "3.2.35-0@abc",
            "3.2.35-1\n",
        ] {
            assert!(parse(&uri.replace(VERSION, version)).is_err());
        }
        for hash in ["", &HASH[..63], &HASH.to_uppercase(), &"z".repeat(64)] {
            assert!(parse(&uri.replace(HASH, hash)).is_err());
        }
        for bad in [
            uri.replace(&format!("version={VERSION}&"), ""),
            uri.replace(&format!("sha256={HASH}&"), ""),
            uri.replace("&file=qq", ""),
            format!("{uri}&version={VERSION}"),
            format!("{uri}&sha256={HASH}"),
            format!("{uri}&file=q%71"),
            format!("{uri}&output=%2Ftmp"),
            format!("{uri}&registry=example.org"),
            format!("{uri}&%66ile=more"),
            format!("{uri}#fragment"),
            format!("{uri}&"),
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn rejects_malformed_unsafe_or_ambiguous_paths_without_echoing_them() {
        for path in [
            "",
            "%",
            "%0",
            "%+A",
            "%AA",
            "%C0%AF",
            "%E4%B8",
            "%00",
            "x%7F",
            "%0A",
            "x%1B%5B31m",
            "x\x1b[31m",
            "%C2%9B",
            "%E2%80%AE",
            "%E2%80%A8",
            "a/b",
            "x+y",
            "中",
            "a b",
            "a=b",
            "x?y",
            ".",
            "%2e%2E%2Fqq",
            "a%2F.%2Fb",
            "a%2F%2Fb",
            "a%2F",
            "%2Froot",
            "a%5Cb",
            "C%3A%2Fqq",
            "--home",
            "%252E%252E%252Fqq",
            "%20qq",
            "qq%20",
        ] {
            let err = parse(&link(path))
                .err()
                .unwrap_or_else(|| panic!("{path:?}"));
            assert!(!err.to_string().chars().any(unsafe_text));
        }
    }

    #[test]
    fn file_count_and_raw_byte_limits_are_inclusive() {
        let mut many = link("first");
        for i in 1..MAX_FILES {
            many.push_str(&format!("&file={i}"));
        }
        assert_eq!(parse(&many).unwrap().paths.len(), MAX_FILES);
        assert!(parse(&format!("{many}&file=more")).is_err());

        let mut large = link("first");
        for i in 0..31 {
            large.push_str(&format!("&file={i:02}{}", "x".repeat(247)));
        }
        large.push_str("&file=");
        large.push_str(&"z".repeat(MAX_URI_BYTES - large.len()));
        assert!(parse(&large).is_ok());
        large.push('z');
        assert!(parse(&large).is_err());
    }

    #[test]
    fn desktop_exec_has_one_unquoted_uri_argument_after_option_terminator() {
        let entry = desktop_entry(Path::new(r#"/opt/a b/"$`;\x/lqpm"#)).unwrap();
        assert!(entry
            .lines()
            .any(|l| l == r#"Exec="/opt/a b/\\"\\$\\`;\\\\x/lqpm" open -- %u"#));
        assert!(entry.contains("\nTerminal=true\n"));
        assert!(entry.contains("\nMimeType=x-scheme-handler/lqpm;\n"));
        for bad in [
            "lqpm",
            "/tmp/a=b",
            "/tmp/%u",
            "/tmp/foo\nExec=other",
            "/tmp/\x1b",
        ] {
            assert!(desktop_entry(Path::new(bad)).is_err());
        }
    }
}
