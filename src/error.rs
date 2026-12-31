//! Stable error classification for applications embedding LQPM.
use serde::Serialize;

/// Machine-readable error categories returned by the CLI and library helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    OfflineMiss,
    IntegrityMismatch,
    AmbiguousBuild,
    DownloadLimit,
    NotFound,
    NotInstalled,
    AlreadyExists,
    InvalidInput,
    Unsupported,
    Network,
    Cancelled,
    Other,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OfflineMiss => "OFFLINE_MISS",
            Self::IntegrityMismatch => "INTEGRITY_MISMATCH",
            Self::AmbiguousBuild => "AMBIGUOUS_BUILD",
            Self::DownloadLimit => "DOWNLOAD_LIMIT",
            Self::NotFound => "NOT_FOUND",
            Self::NotInstalled => "NOT_INSTALLED",
            Self::AlreadyExists => "ALREADY_EXISTS",
            Self::InvalidInput => "INVALID_INPUT",
            Self::Unsupported => "UNSUPPORTED",
            Self::Network => "NETWORK",
            Self::Cancelled => "CANCELLED",
            Self::Other => "ERROR",
        }
    }

    pub const fn retryable(self) -> bool {
        matches!(self, Self::Network)
    }
}

/// Classify an existing `anyhow` error without changing its message.
pub fn classify(error: &anyhow::Error) -> ErrorCode {
    let text = format!("{error:#}").to_ascii_lowercase();
    if text.contains("offline_miss") || text.contains("requires network access") {
        ErrorCode::OfflineMiss
    } else if text.contains("integrity_mismatch")
        || text.contains("hash") && text.contains("mismatch")
    {
        ErrorCode::IntegrityMismatch
    } else if text.contains("ambiguous_build") || text.contains("ambiguous") {
        ErrorCode::AmbiguousBuild
    } else if text.contains("download_limit") || text.contains("download budget") {
        ErrorCode::DownloadLimit
    } else if text.contains("cancelled") || text.contains("canceled") {
        ErrorCode::Cancelled
    } else if text.contains("cache_miss") {
        ErrorCode::NotFound
    } else if text.contains("is not installed") || text.contains("not installed") {
        ErrorCode::NotInstalled
    } else if text.contains("already exists") || text.contains("output exists") {
        ErrorCode::AlreadyExists
    } else if text.contains("no matching") || text.contains("not found") || text.contains("missing")
    {
        ErrorCode::NotFound
    } else if text.contains("unsupported")
        || text.contains("only amd64")
        || text.contains("requires linux")
    {
        ErrorCode::Unsupported
    } else if text.contains("unexpected http status")
        || text.contains("connection failed")
        || text.contains("timed out")
        || text.contains("timeout")
        || text.contains("tls")
        || text.contains("network")
    {
        ErrorCode::Network
    } else if text.contains("invalid") || text.contains("unsafe") || text.contains("expected") {
        ErrorCode::InvalidInput
    } else {
        ErrorCode::Other
    }
}

pub fn error_json(error: &anyhow::Error) -> serde_json::Value {
    let code = classify(error);
    serde_json::json!({
        "error": format!("{error:#}"),
        "code": code.as_str(),
        "retryable": code.retryable(),
    })
}
