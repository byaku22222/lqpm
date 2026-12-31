//! Bounded, resumable downloads shared by the library and CLI.
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use ureq::OrAnyStatus;
use url::Url;

/// Controls transport behavior and transfer limits.
#[derive(Debug, Clone)]
pub struct DownloadPolicy {
    pub offline: bool,
    pub max_bytes: Option<u64>,
    /// Optional HTTPS mirror base URL serving `linuxqq_<version>_<arch>.deb`
    /// and the native bundle assets under the same names as the Release.
    pub mirror: Option<String>,
    pub max_attempts: u32,
    pub connect_timeout: Duration,
    pub total_timeout: Duration,
    pub resume: bool,
    pub retry_delay: Duration,
}

impl Default for DownloadPolicy {
    fn default() -> Self {
        Self {
            offline: false,
            max_bytes: None,
            mirror: None,
            max_attempts: 2,
            connect_timeout: Duration::from_secs(20),
            total_timeout: Duration::from_secs(600),
            resume: true,
            retry_delay: Duration::from_millis(350),
        }
    }
}

impl DownloadPolicy {
    pub fn offline(max_bytes: Option<u64>) -> Self {
        Self {
            offline: true,
            max_bytes,
            ..Self::default()
        }
    }

    pub fn online(max_bytes: Option<u64>) -> Self {
        Self {
            max_bytes,
            ..Self::default()
        }
    }
}

/// Cooperative cancellation token usable across threads.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn check(&self) -> Result<()> {
        ensure!(!self.is_cancelled(), "CANCELLED: operation was cancelled");
        Ok(())
    }
}

/// Coarse progress events. `done`/`total` are bytes.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum Progress {
    Resolving,
    Downloading { done: u64, total: Option<u64> },
    Verifying,
    Extracting,
    Installing,
    Ready,
}

pub type ProgressFn = Arc<dyn Fn(Progress) + Send + Sync>;

pub fn emit(progress: Option<&ProgressFn>, event: Progress) {
    if let Some(callback) = progress {
        callback(event);
    }
}

/// One HTTP GET with optional range and strict timeouts. Redirects are not
/// followed here; callers must validate the single GitHub asset redirect.
pub fn http_get(url: &Url, range: Option<u64>, policy: &DownloadPolicy) -> Result<ureq::Response> {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(policy.connect_timeout)
        .timeout(policy.total_timeout)
        .build();
    let mut request = agent
        .get(url.as_str())
        .set("Accept-Encoding", "identity")
        .set("User-Agent", "lqpm/0.2");
    if let Some(start) = range {
        request = request.set("Range", &format!("bytes={start}-"));
    }
    request
        .call()
        .or_any_status()
        .map_err(|e| anyhow::anyhow!("{}: {}", url.origin().ascii_serialization(), e.kind()))
}

fn sleep_cancelled(policy: &DownloadPolicy, cancel: Option<&CancelToken>) -> Result<()> {
    if let Some(token) = cancel {
        token.check()?;
    }
    let delay = policy.retry_delay;
    if !delay.is_zero() {
        std::thread::sleep(delay);
    }
    if let Some(token) = cancel {
        token.check()?;
    }
    Ok(())
}

/// Download `url` to `partial` and verify the complete file. A partial file is
/// reused with Range only when the server returns a matching 206 response.
#[allow(clippy::too_many_arguments)]
pub fn download_to_file(
    url: &Url,
    partial: &Path,
    expected_size: u64,
    expected_sha256: &str,
    policy: &DownloadPolicy,
    cancel: Option<&CancelToken>,
    progress: Option<&ProgressFn>,
    get: &mut dyn FnMut(&Url, Option<u64>) -> Result<ureq::Response>,
) -> Result<()> {
    ensure!(!policy.offline, "OFFLINE_MISS: download disabled");
    ensure!(
        policy.max_bytes.is_none_or(|n| n >= expected_size),
        "DOWNLOAD_LIMIT: file requires {expected_size} bytes"
    );
    if let Some(parent) = partial.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut offset = match fs::metadata(partial) {
        Ok(meta) if policy.resume && meta.is_file() && meta.len() < expected_size => meta.len(),
        Ok(_) => {
            let _ = fs::remove_file(partial);
            0
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e.into()),
    };
    let attempts = policy.max_attempts.max(1);
    let mut last_error: Option<anyhow::Error> = None;
    for attempt in 0..attempts {
        if let Some(token) = cancel {
            token.check()?;
        }
        let range = (policy.resume && offset > 0).then_some(offset);
        let response = match get(url, range) {
            Ok(response) => response,
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < attempts {
                    sleep_cancelled(policy, cancel)?;
                    continue;
                }
                break;
            }
        };
        let status = response.status();
        let mut file = match status {
            200 => {
                offset = 0;
                OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(partial)?
            }
            206 => {
                let content_range = response
                    .header("Content-Range")
                    .context("206 response lacks Content-Range")?;
                let parsed = content_range
                    .strip_prefix("bytes ")
                    .and_then(|value| value.split_once('/'))
                    .and_then(|(range, total)| {
                        let (start, end) = range.split_once('-')?;
                        Some((
                            start.parse::<u64>().ok()?,
                            end.parse::<u64>().ok()?,
                            total.parse::<u64>().ok()?,
                        ))
                    });
                let Some((start, end, total)) = parsed else {
                    bail!("INTEGRITY_MISMATCH: invalid Content-Range");
                };
                ensure!(
                    start == offset && total == expected_size && end >= start,
                    "INTEGRITY_MISMATCH: unexpected Content-Range"
                );
                ensure!(
                    response
                        .header("Content-Length")
                        .and_then(|value| value.parse::<u64>().ok())
                        .is_some_and(|length| length == end - start + 1),
                    "INTEGRITY_MISMATCH: unexpected partial Content-Length"
                );
                OpenOptions::new().append(true).open(partial)?
            }
            408 | 429 | 500..=599 => {
                last_error = Some(anyhow::anyhow!("HTTP {status}"));
                if attempt + 1 < attempts {
                    sleep_cancelled(policy, cancel)?;
                    continue;
                }
                break;
            }
            _ => bail!("unexpected HTTP status {status}"),
        };
        if status == 200 {
            if let Some(length) = response.header("Content-Length") {
                ensure!(
                    length.parse::<u64>().ok() == Some(expected_size),
                    "INTEGRITY_MISMATCH: DEB size"
                );
            }
        }
        let mut reader = response.into_reader();
        let mut buffer = [0u8; 64 * 1024];
        let mut read_error = None;
        loop {
            if let Some(token) = cancel {
                token.check()?;
            }
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    ensure!(
                        offset + n as u64 <= expected_size,
                        "INTEGRITY_MISMATCH: DEB size"
                    );
                    file.write_all(&buffer[..n])?;
                    offset += n as u64;
                    emit(
                        progress,
                        Progress::Downloading {
                            done: offset,
                            total: Some(expected_size),
                        },
                    );
                }
                Err(error) => {
                    read_error = Some(error);
                    break;
                }
            }
        }
        drop(file);
        if let Some(error) = read_error {
            last_error = Some(error.into());
            if attempt + 1 < attempts {
                sleep_cancelled(policy, cancel)?;
                continue;
            }
            break;
        }
        if offset != expected_size {
            last_error = Some(anyhow::anyhow!("INTEGRITY_MISMATCH: DEB size or SHA-256"));
            if attempt + 1 < attempts {
                sleep_cancelled(policy, cancel)?;
                continue;
            }
            break;
        }
        emit(progress, Progress::Verifying);
        let actual = crate::file_sha256(partial)?;
        if actual != expected_sha256 {
            let _ = fs::remove_file(partial);
            bail!("INTEGRITY_MISMATCH: DEB size or SHA-256");
        }
        return Ok(());
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("download failed")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use tempfile::TempDir;
    use ureq::Response;

    fn sha(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    fn ok(body: &str) -> Response {
        Response::new(200, "OK", body).unwrap()
    }

    fn partial(range: &str, length: usize, body: &str) -> Response {
        format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: {range}\r\nContent-Length: {length}\r\n\r\n{body}"
        )
        .parse()
        .unwrap()
    }

    fn policy() -> DownloadPolicy {
        DownloadPolicy {
            retry_delay: Duration::ZERO,
            ..DownloadPolicy::default()
        }
    }

    #[test]
    fn resumes_with_a_matching_206_response() {
        let root = TempDir::new().unwrap();
        let file = root.path().join("partial");
        fs::write(&file, b"abcd").unwrap();
        let content = b"abcdefghij";
        let url = Url::parse("https://example.invalid/a").unwrap();
        let mut calls = 0;
        download_to_file(
            &url,
            &file,
            content.len() as u64,
            &sha(content),
            &policy(),
            None,
            None,
            &mut |_, range| {
                calls += 1;
                assert_eq!(range, Some(4));
                Ok(partial("bytes 4-9/10", 6, "efghij"))
            },
        )
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(fs::read(&file).unwrap(), content);
    }

    #[test]
    fn restarts_when_server_ignores_range() {
        let root = TempDir::new().unwrap();
        let file = root.path().join("partial");
        fs::write(&file, b"ab").unwrap();
        let content = b"abc";
        let url = Url::parse("https://example.invalid/a").unwrap();
        download_to_file(
            &url,
            &file,
            content.len() as u64,
            &sha(content),
            &policy(),
            None,
            None,
            &mut |_, range| {
                assert_eq!(range, Some(2));
                Ok(ok("abc"))
            },
        )
        .unwrap();
        assert_eq!(fs::read(&file).unwrap(), content);
    }

    #[test]
    fn retries_transient_status_but_not_integrity_failures() {
        let root = TempDir::new().unwrap();
        let file = root.path().join("partial");
        let url = Url::parse("https://example.invalid/a").unwrap();
        let mut calls = 0;
        download_to_file(
            &url,
            &file,
            3,
            &sha(b"abc"),
            &policy(),
            None,
            None,
            &mut |_, _| {
                calls += 1;
                if calls == 1 {
                    Ok(Response::new(503, "Unavailable", "busy").unwrap())
                } else {
                    Ok(ok("abc"))
                }
            },
        )
        .unwrap();
        assert_eq!(calls, 2);

        let file = root.path().join("wrong");
        let mut calls = 0;
        let error = download_to_file(
            &url,
            &file,
            3,
            &sha(b"abc"),
            &policy(),
            None,
            None,
            &mut |_, _| {
                calls += 1;
                Ok(ok("abd"))
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("INTEGRITY_MISMATCH"));
        assert_eq!(calls, 1);
        assert!(!file.exists());
    }

    #[test]
    fn rejects_bad_content_range_and_limits() {
        let root = TempDir::new().unwrap();
        let file = root.path().join("partial");
        fs::write(&file, b"ab").unwrap();
        let url = Url::parse("https://example.invalid/a").unwrap();
        let error = download_to_file(
            &url,
            &file,
            3,
            &sha(b"abc"),
            &policy(),
            None,
            None,
            &mut |_, _| Ok(partial("bytes 0-2/3", 3, "abc")),
        )
        .unwrap_err();
        assert!(error.to_string().contains("Content-Range"));

        let mut calls = 0;
        let error = download_to_file(
            &url,
            &root.path().join("limited"),
            3,
            &sha(b"abc"),
            &DownloadPolicy::online(Some(2)),
            None,
            None,
            &mut |_, _| {
                calls += 1;
                Ok(ok("abc"))
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("DOWNLOAD_LIMIT"));
        assert_eq!(calls, 0);
        assert!(download_to_file(
            &url,
            &root.path().join("offline"),
            3,
            &sha(b"abc"),
            &DownloadPolicy::offline(None),
            None,
            None,
            &mut |_, _| {
                calls += 1;
                Ok(ok("abc"))
            },
        )
        .unwrap_err()
        .to_string()
        .contains("OFFLINE_MISS"));
        assert_eq!(calls, 0);
    }

    #[test]
    fn cancellation_stops_before_any_request() {
        let root = TempDir::new().unwrap();
        let token = CancelToken::new();
        token.cancel();
        let url = Url::parse("https://example.invalid/a").unwrap();
        let mut calls = 0;
        let error = download_to_file(
            &url,
            &root.path().join("partial"),
            3,
            &sha(b"abc"),
            &policy(),
            Some(&token),
            None,
            &mut |_, _| {
                calls += 1;
                Ok(ok("abc"))
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("CANCELLED"));
        assert_eq!(calls, 0);
    }
}
