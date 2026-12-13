use std::fmt;

/// Standardized error categories mapped deterministically to CLI exit codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    General = 1,
    Usage = 2,
    Auth = 3,
    RateLimited = 4,
    NotFound = 5,
    WriteBlocked = 6,
    ReadBlocked = 7,
}

impl ErrorKind {
    pub const fn exit_code(self) -> i32 {
        self as i32
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackError {
    pub kind: ErrorKind,
    pub code: i32,
    pub message: String,
    pub hint: Option<String>,
}

impl SlackError {
    pub fn new(kind: ErrorKind, msg: impl Into<String>, hint: impl Into<Option<String>>) -> Self {
        Self {
            kind,
            code: kind.exit_code(),
            message: msg.into(),
            hint: hint.into(),
        }
    }

    pub fn general(msg: impl Into<String>) -> Self {
        Self::new(ErrorKind::General, msg, None)
    }

    pub fn usage(msg: impl Into<String>, hint: impl Into<Option<String>>) -> Self {
        Self::new(ErrorKind::Usage, msg, hint)
    }

    pub fn auth(msg: impl Into<String>, hint: impl Into<Option<String>>) -> Self {
        Self::new(ErrorKind::Auth, msg, hint)
    }

    pub fn rate_limited(retry_after: u64) -> Self {
        Self::new(
            ErrorKind::RateLimited,
            format!("Slack rate limited request (retry after {retry_after}s)"),
            Some(format!("Wait {retry_after}s and retry, or reduce --limit.")),
        )
    }

    pub fn not_found(msg: impl Into<String>, hint: impl Into<Option<String>>) -> Self {
        Self::new(ErrorKind::NotFound, msg, hint)
    }

    pub fn write_blocked(msg: impl Into<String>, hint: impl Into<Option<String>>) -> Self {
        Self::new(ErrorKind::WriteBlocked, msg, hint)
    }

    pub fn read_blocked(msg: impl Into<String>, hint: impl Into<Option<String>>) -> Self {
        Self::new(ErrorKind::ReadBlocked, msg, hint)
    }
}

impl fmt::Display for SlackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for SlackError {}

impl From<std::io::Error> for SlackError {
    fn from(err: std::io::Error) -> Self {
        Self::general(err.to_string())
    }
}

impl From<serde_json::Error> for SlackError {
    fn from(err: serde_json::Error) -> Self {
        Self::general(format!("json error: {err}"))
    }
}

impl From<toml::de::Error> for SlackError {
    fn from(err: toml::de::Error) -> Self {
        Self::usage(
            format!("invalid TOML config: {err}"),
            Some("Check syntax in ~/.slack/slack.toml.".into()),
        )
    }
}

pub type Result<T, E = SlackError> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_kinds_and_conversions_map_to_documented_exit_codes() {
        assert_eq!(SlackError::general("g").code, 1);
        assert_eq!(SlackError::usage("u", None).code, 2);
        assert_eq!(SlackError::auth("a", None).code, 3);
        assert_eq!(SlackError::rate_limited(10).code, 4);
        assert_eq!(SlackError::not_found("n", None).code, 5);
        assert_eq!(SlackError::write_blocked("w", None).code, 6);
        assert_eq!(SlackError::read_blocked("r", None).code, 7);
        assert_eq!(SlackError::general("boom").to_string(), "boom");

        let io_err = SlackError::from(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        ));
        assert_eq!(io_err.kind, ErrorKind::General);

        let json_err =
            SlackError::from(serde_json::from_str::<serde_json::Value>("{").unwrap_err());
        assert_eq!(json_err.kind, ErrorKind::General);

        let toml_err = SlackError::from(toml::from_str::<toml::Value>("[[bad").unwrap_err());
        assert_eq!(toml_err.kind, ErrorKind::Usage);
    }
}
