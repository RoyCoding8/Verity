pub use crate::url::{
    is_loopback_host_bytes, validate_external_open_url, validate_external_open_url_bytes,
    validate_external_sign_in_url, validate_external_sign_in_url_bytes, validate_provider_url,
    validate_provider_url_bytes,
};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderError {
    EmptyUrl,
    WhitespaceNotAllowed,
    ControlCharNotAllowed,
    InvalidScheme,
    HttpsRequired,
    EmbeddedCredentials,
    QueryNotAllowed,
    FragmentNotAllowed,
    EmptyHost,
    InvalidHost,
    InvalidProviderIdLength,
    InvalidProviderIdChar,
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderError::EmptyUrl => write!(f, "provider URL cannot be empty"),
            ProviderError::WhitespaceNotAllowed => {
                write!(f, "provider URL cannot contain whitespace")
            }
            ProviderError::ControlCharNotAllowed => {
                write!(f, "provider URL cannot contain control characters")
            }
            ProviderError::InvalidScheme => {
                write!(f, "provider URL must use an http:// or https:// scheme")
            }
            ProviderError::HttpsRequired => {
                write!(
                    f,
                    "URL must use https:// (http:// is only allowed for loopback hosts)"
                )
            }
            ProviderError::EmbeddedCredentials => {
                write!(f, "provider URL cannot embed '@' credentials")
            }
            ProviderError::QueryNotAllowed => write!(f, "provider URL cannot contain '?' query"),
            ProviderError::FragmentNotAllowed => {
                write!(f, "provider URL cannot contain '#' fragment")
            }
            ProviderError::EmptyHost => write!(f, "provider URL must include a non-empty host"),
            ProviderError::InvalidHost => {
                write!(f, "provider URL contains an invalid host or port")
            }
            ProviderError::InvalidProviderIdLength => {
                write!(f, "provider id must be 1..=64 ASCII characters")
            }
            ProviderError::InvalidProviderIdChar => {
                write!(
                    f,
                    "provider id may only contain ASCII letters, digits, '-' or '_'"
                )
            }
        }
    }
}

impl std::error::Error for ProviderError {}

pub fn validate_provider_id_bytes(raw: &[u8]) -> Result<(), ProviderError> {
    if raw.is_empty() || raw.len() > 64 {
        return Err(ProviderError::InvalidProviderIdLength);
    }
    let mut i = 0usize;
    while i < raw.len() {
        let b = raw[i];
        if !(b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(ProviderError::InvalidProviderIdChar);
        }
        i += 1;
    }
    Ok(())
}

pub fn validate_provider_id(raw: &str) -> Result<String, ProviderError> {
    validate_provider_id_bytes(raw.as_bytes())?;
    Ok(raw.to_string())
}

pub fn provider_env_key_name(id: &str) -> String {
    let suffix: String = id
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() {
                (b as char).to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("VERITY_DESKTOP_KEY_{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_id_and_env_key_name_match_desktop_policy() {
        assert_eq!(
            validate_provider_id("my-provider_1"),
            Ok("my-provider_1".to_string())
        );
        assert_eq!(validate_provider_id(&"a".repeat(64)), Ok("a".repeat(64)));
        assert_eq!(
            validate_provider_id(""),
            Err(ProviderError::InvalidProviderIdLength)
        );
        assert_eq!(
            validate_provider_id(&"a".repeat(65)),
            Err(ProviderError::InvalidProviderIdLength)
        );
        assert_eq!(
            validate_provider_id("bad.id"),
            Err(ProviderError::InvalidProviderIdChar)
        );
        assert_eq!(
            provider_env_key_name("open-router_v2"),
            "VERITY_DESKTOP_KEY_OPEN_ROUTER_V2"
        );
    }
}
