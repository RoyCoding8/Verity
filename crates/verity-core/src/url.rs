use crate::provider::ProviderError;

fn is_ascii_whitespace_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn is_valid_port_bytes(port: &[u8]) -> bool {
    if port.is_empty() || port.len() > 5 {
        return false;
    }
    if port.len() > 1 && port[0] == b'0' {
        return false;
    }
    let mut value = 0u32;
    let mut p = 0usize;
    while p < port.len() {
        let b = port[p];
        if !b.is_ascii_digit() {
            return false;
        }
        value = (value << 3) + (value << 1) + (b - b'0') as u32;
        p += 1;
    }
    (1..=65535).contains(&value)
}

fn is_valid_reg_host_bytes(host: &[u8]) -> bool {
    if host.is_empty() {
        return false;
    }
    let first = host[0];
    let last = host[host.len() - 1];
    if first == b'.' || first == b'-' || last == b'.' || last == b'-' {
        return false;
    }
    let mut prev = b'.';
    let mut has_dot = false;
    let mut all_digits_or_dots = true;
    let mut i = 0usize;
    while i < host.len() {
        let b = host[i];
        if !(b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
            return false;
        }
        if b == b'.' && (prev == b'.' || prev == b'-') {
            return false;
        }
        if b == b'-' && prev == b'.' {
            return false;
        }
        if b == b'.' {
            has_dot = true;
        } else if !b.is_ascii_digit() {
            all_digits_or_dots = false;
        }
        prev = b;
        i += 1;
    }
    if has_dot && all_digits_or_dots {
        return parse_ipv4_octets(host).is_some();
    }
    true
}

fn parse_ipv4_octets(host: &[u8]) -> Option<[u8; 4]> {
    if host.len() < 7 || host.len() > 15 {
        return None;
    }
    let mut octets = [0u8; 4];
    let mut part = 0usize;
    let mut val = 0u16;
    let mut digits = 0usize;
    let mut leading_zero = false;
    let mut idx = 0usize;
    while idx < host.len() {
        let b = host[idx];
        if b == b'.' {
            if digits == 0 || (digits > 1 && leading_zero) || val > 255 || part >= 3 {
                return None;
            }
            octets[part] = val as u8;
            part += 1;
            val = 0;
            digits = 0;
            leading_zero = false;
        } else if b.is_ascii_digit() {
            if digits == 0 {
                leading_zero = b == b'0';
            }
            digits += 1;
            if digits > 3 {
                return None;
            }
            val = (val << 3) + (val << 1) + (b - b'0') as u16;
        } else {
            return None;
        }
        idx += 1;
    }
    if part != 3 || digits == 0 || (digits > 1 && leading_zero) || val > 255 {
        return None;
    }
    octets[3] = val as u8;
    Some(octets)
}

fn is_valid_ipv6_literal_inner(inner: &[u8]) -> bool {
    if inner.len() < 2 || inner.len() > 45 {
        return false;
    }
    let mut has_double_colon = false;
    let mut groups = 0usize;
    let mut seg_start = 0usize;
    let mut seg_len = 0usize;
    let mut ipv4_tail_start: Option<usize> = None;
    let mut i = 0usize;

    if inner[0] == b':' {
        if inner[1] != b':' {
            return false;
        }
        has_double_colon = true;
        i = 2;
        seg_start = 2;
    }

    while i < inner.len() {
        let b = inner[i];
        if b == b'.' {
            if groups + 2 > 8 {
                return false;
            }
            ipv4_tail_start = Some(seg_start);
            groups += 2;
            seg_len = 0;
            break;
        }
        if b == b':' {
            if seg_len == 0 {
                return false;
            }
            groups += 1;
            if groups > 8 {
                return false;
            }
            seg_len = 0;
            if i + 1 < inner.len() && inner[i + 1] == b':' {
                if has_double_colon {
                    return false;
                }
                has_double_colon = true;
                i += 2;
                if i < inner.len() && inner[i] == b':' {
                    return false;
                }
                seg_start = i;
                continue;
            }
            i += 1;
            if i == inner.len() {
                return false;
            }
            seg_start = i;
            continue;
        }
        if !b.is_ascii_hexdigit() || seg_len >= 4 {
            return false;
        }
        seg_len += 1;
        i += 1;
    }

    if seg_len > 0 {
        groups += 1;
        if groups > 8 {
            return false;
        }
    }

    if let Some(start) = ipv4_tail_start {
        if parse_ipv4_octets(&inner[start..]).is_none() {
            return false;
        }
    }

    if has_double_colon {
        groups <= 7
    } else {
        groups == 8
    }
}

fn is_ipv4_loopback_bytes(host: &[u8]) -> bool {
    matches!(parse_ipv4_octets(host), Some([127, _, _, _]))
}

pub fn is_loopback_host_bytes(host: &[u8]) -> bool {
    host.eq_ignore_ascii_case(b"localhost") || host == b"[::1]" || is_ipv4_loopback_bytes(host)
}

fn validate_url_bytes_inner(
    bytes: &[u8],
    require_https: bool,
    allow_query_fragment: bool,
) -> Result<(), ProviderError> {
    if bytes.is_empty() {
        return Err(ProviderError::EmptyUrl);
    }

    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if is_ascii_whitespace_byte(b) {
            return Err(ProviderError::WhitespaceNotAllowed);
        }
        if b < 0x20 || b == 0x7f {
            return Err(ProviderError::ControlCharNotAllowed);
        }
        i += 1;
    }

    let is_https = bytes.len() >= 8 && bytes[..8].eq_ignore_ascii_case(b"https://");
    let is_http = bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"http://");
    let scheme_len = if require_https {
        if is_https {
            8
        } else if is_http {
            return Err(ProviderError::HttpsRequired);
        } else {
            return Err(ProviderError::InvalidScheme);
        }
    } else if is_https {
        8
    } else if is_http {
        7
    } else {
        return Err(ProviderError::InvalidScheme);
    };

    let rest = &bytes[scheme_len..];
    let mut authority_end = rest.len();
    let mut found_authority_end = false;
    let mut j = 0usize;
    while j < rest.len() {
        let b = rest[j];
        if allow_query_fragment {
            if !found_authority_end {
                if b == b'@' {
                    return Err(ProviderError::EmbeddedCredentials);
                }
                if matches!(b, b'/' | b'?' | b'#') {
                    authority_end = j;
                    found_authority_end = true;
                }
            }
        } else {
            if b == b'@' {
                return Err(ProviderError::EmbeddedCredentials);
            }
            if b == b'?' {
                return Err(ProviderError::QueryNotAllowed);
            }
            if b == b'#' {
                return Err(ProviderError::FragmentNotAllowed);
            }
            if b == b'/' && !found_authority_end {
                authority_end = j;
                found_authority_end = true;
            }
        }
        j += 1;
    }

    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return Err(ProviderError::EmptyHost);
    }

    let host = if authority[0] == b'[' {
        let mut close_idx = None;
        let mut k = 1usize;
        while k < authority.len() {
            if authority[k] == b']' {
                close_idx = Some(k);
                break;
            }
            k += 1;
        }
        let Some(end_bracket) = close_idx else {
            return Err(ProviderError::InvalidHost);
        };
        if end_bracket <= 1 {
            return Err(ProviderError::EmptyHost);
        }
        if !is_valid_ipv6_literal_inner(&authority[1..end_bracket]) {
            return Err(ProviderError::InvalidHost);
        }
        let after = &authority[end_bracket + 1..];
        if !after.is_empty() && (after[0] != b':' || !is_valid_port_bytes(&after[1..])) {
            return Err(ProviderError::InvalidHost);
        }
        &authority[..=end_bracket]
    } else {
        let mut colon_idx = None;
        let mut k = 0usize;
        while k < authority.len() {
            if authority[k] == b':' {
                colon_idx = Some(k);
                break;
            }
            k += 1;
        }
        let host_slice = match colon_idx {
            None => authority,
            Some(0) => return Err(ProviderError::EmptyHost),
            Some(idx) => {
                let port = &authority[idx + 1..];
                if !is_valid_port_bytes(port) {
                    return Err(ProviderError::InvalidHost);
                }
                &authority[..idx]
            }
        };
        if !is_valid_reg_host_bytes(host_slice) {
            return Err(ProviderError::InvalidHost);
        }
        host_slice
    };

    if is_http && !is_loopback_host_bytes(host) {
        return Err(ProviderError::HttpsRequired);
    }

    Ok(())
}

pub fn validate_provider_url_bytes(bytes: &[u8], require_https: bool) -> Result<(), ProviderError> {
    validate_url_bytes_inner(bytes, require_https, false)
}

pub fn validate_external_sign_in_url_bytes(bytes: &[u8]) -> Result<(), ProviderError> {
    validate_provider_url_bytes(bytes, true)
}

pub fn validate_external_open_url_bytes(raw: &[u8]) -> Result<(), ProviderError> {
    validate_url_bytes_inner(raw, false, true)
}

pub fn validate_provider_url(url: &str) -> Result<(), ProviderError> {
    validate_provider_url_bytes(url.as_bytes(), false)
}

pub fn validate_external_sign_in_url(url: &str) -> Result<(), ProviderError> {
    validate_external_sign_in_url_bytes(url.as_bytes())
}

pub fn validate_external_open_url(raw: &str) -> Result<String, ProviderError> {
    let trimmed = raw.trim();
    validate_external_open_url_bytes(trimmed.as_bytes())?;
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_ipv6_bracket_literals_and_ports_beyond_kani_range() {
        for valid in [
            "http://[::1]:8080/v1",
            "https://[::1]:443/v1",
            "https://[2001:db8::1]/v1",
            "https://[2001:db8:85a3:0:0:8a2e:370:7334]:8443/v1",
            "https://[::ffff:127.0.0.1]:8080/v1",
            "https://[1:2:3:4:5:6:192.0.2.1]/v1",
            "https://[1::]/v1",
            "https://[::]/v1",
        ] {
            assert!(
                validate_provider_url(valid).is_ok(),
                "expected valid IPv6 URL: {valid}"
            );
        }

        for invalid in [
            "https://[:]/v1",
            "https://[:::]/v1",
            "https://[:1]/v1",
            "https://[1:]/v1",
            "https://[1::2::3]/v1",
            "https://[12345::1]/v1",
            "https://[1:2:3:4:5:6:7:8:9]/v1",
            "https://[1:2:3:4:5:6:7::8]/v1",
            "https://[1:2:3:4:5:6:7:1.2.3.4]/v1",
            "https://[::ffff:999.0.0.1]/v1",
            "https://[::1.2.3]/v1",
            "https://[::1.2.3.4:5]/v1",
            "https://[192.168.1.1::]/v1",
            "https://[::1]:/v1",
            "https://[::1]:0/v1",
            "https://[::1]:65536/v1",
            "https://[::1]:080/v1",
            "https://[::1]extra/v1",
            "https://[::1/v1",
            "https://[]/v1",
        ] {
            assert!(
                validate_provider_url(invalid).is_err(),
                "expected invalid IPv6 URL: {invalid}"
            );
        }
    }

    #[test]
    fn enforces_reg_host_label_and_documented_at_policy() {
        assert!(validate_provider_url("https://api-1.example.com:8443/v1").is_ok());
        assert!(validate_provider_url("https://192.168.1.10:8080/v1").is_ok());
        assert_eq!(
            validate_provider_url("https://a.-b.com/v1"),
            Err(ProviderError::InvalidHost)
        );
        assert_eq!(
            validate_provider_url("https://a-.b.com/v1"),
            Err(ProviderError::InvalidHost)
        );
        assert_eq!(
            validate_provider_url("https://api.example.com/@org/v1"),
            Err(ProviderError::EmbeddedCredentials)
        );
    }

    #[test]
    fn rejects_invalid_all_numeric_dotted_hosts_and_accepts_valid_ipv4() {
        assert!(validate_provider_url("https://127.0.0.1/v1").is_ok());
        assert!(validate_provider_url("http://127.0.0.1/v1").is_ok());
        for invalid in [
            "https://999.999.999.999/v1",
            "https://1.2.3/v1",
            "https://1.2.3.4.5/v1",
            "https://01.2.3.4/v1",
            "https://127.0.0.256/v1",
        ] {
            assert_eq!(
                validate_provider_url(invalid),
                Err(ProviderError::InvalidHost),
                "expected InvalidHost for {invalid}"
            );
        }
    }

    #[test]
    fn external_open_url_allows_query_and_fragment_and_rejects_credentials() {
        assert_eq!(
            validate_external_open_url("  https://example.com/docs?q=1&b=2#top  "),
            Ok("https://example.com/docs?q=1&b=2#top".to_string())
        );
        assert_eq!(
            validate_external_open_url("http://localhost:3000/?foo=bar#sec"),
            Ok("http://localhost:3000/?foo=bar#sec".to_string())
        );
        assert_eq!(
            validate_external_open_url("https://example.com/@user?email=a@b.com"),
            Ok("https://example.com/@user?email=a@b.com".to_string())
        );
        assert_eq!(
            validate_external_open_url("https://user:pass@example.com/"),
            Err(ProviderError::EmbeddedCredentials)
        );
        assert_eq!(
            validate_external_open_url("http://example.com/"),
            Err(ProviderError::HttpsRequired)
        );
        assert_eq!(
            validate_external_open_url("javascript:alert(1)"),
            Err(ProviderError::InvalidScheme)
        );
        assert_eq!(
            validate_external_open_url("https://example.com/a b"),
            Err(ProviderError::WhitespaceNotAllowed)
        );
        assert_eq!(
            validate_external_open_url("https://example.com/\x00"),
            Err(ProviderError::ControlCharNotAllowed)
        );
    }

    #[test]
    fn accepts_ascii_case_insensitive_http_and_https_schemes() {
        assert_eq!(
            validate_external_open_url("HTTPS://example.test/report"),
            Ok("HTTPS://example.test/report".to_string())
        );
        assert!(validate_provider_url("HTTPS://example.test/report").is_ok());
        assert!(validate_provider_url("HtTpS://example.test/v1").is_ok());
        assert!(validate_provider_url("HTTP://127.0.0.1:8080/v1").is_ok());
        assert_eq!(
            validate_external_open_url("HTTP://127.0.0.1:8080/v1"),
            Ok("HTTP://127.0.0.1:8080/v1".to_string())
        );
        assert!(validate_external_sign_in_url("HTTPS://example.test/auth").is_ok());
        assert_eq!(
            validate_external_sign_in_url("HTTP://127.0.0.1:8080/v1"),
            Err(ProviderError::HttpsRequired)
        );
        assert_eq!(
            validate_provider_url("HTTP://example.test/v1"),
            Err(ProviderError::HttpsRequired)
        );
    }
}
