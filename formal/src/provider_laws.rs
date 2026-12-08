use verity_core::provider::{
    is_loopback_host_bytes, validate_external_open_url_bytes, validate_external_sign_in_url_bytes,
    validate_provider_id_bytes, validate_provider_url_bytes, ProviderError,
};

fn spec_is_valid_ipv4_octet(part: &[u8]) -> bool {
    match part {
        [d] => d.is_ascii_digit(),
        [d0, d1] => *d0 != b'0' && d0.is_ascii_digit() && d1.is_ascii_digit(),
        [d0, d1, d2] => {
            d0.is_ascii_digit()
                && d1.is_ascii_digit()
                && d2.is_ascii_digit()
                && (*d0 == b'1' || (*d0 == b'2' && (*d1 < b'5' || (*d1 == b'5' && *d2 <= b'5'))))
        }
        _ => false,
    }
}

fn spec_is_loopback_host(host: &[u8]) -> bool {
    if host.eq_ignore_ascii_case(b"localhost") || host == b"[::1]" {
        return true;
    }
    if host.len() < 9 || host.len() > 15 || !host.starts_with(b"127.") {
        return false;
    }
    let mut dot1 = 0usize;
    let mut dot2 = 0usize;
    let mut dots = 0usize;
    let mut i = 4usize;
    while i < host.len() {
        if host[i] == b'.' {
            if dots == 0 {
                dot1 = i;
            } else if dots == 1 {
                dot2 = i;
            } else {
                return false;
            }
            dots += 1;
        }
        i += 1;
    }
    if dots != 2 {
        return false;
    }
    spec_is_valid_ipv4_octet(&host[4..dot1])
        && spec_is_valid_ipv4_octet(&host[dot1 + 1..dot2])
        && spec_is_valid_ipv4_octet(&host[dot2 + 1..])
}

#[kani::proof]
#[kani::unwind(19)]
pub fn prove_provider_url_injection_and_scheme_laws() {
    let buf: [u8; 17] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= 17);
    let slice = &buf[..len];

    let signin_res = validate_external_sign_in_url_bytes(slice);

    let mut has_at = false;
    let mut has_ws = false;
    let mut has_ctrl = false;
    let mut has_query = false;
    let mut has_fragment = false;
    let mut i = 0usize;
    while i < len {
        let b = slice[i];
        if b == b'@' {
            has_at = true;
        }
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
            has_ws = true;
        }
        if b < 0x20 || b == 0x7f {
            has_ctrl = true;
        }
        if b == b'?' {
            has_query = true;
        }
        if b == b'#' {
            has_fragment = true;
        }
        i += 1;
    }

    let is_https = slice.len() >= 8 && slice[..8].eq_ignore_ascii_case(b"https://");
    let is_http = slice.len() >= 7 && slice[..7].eq_ignore_ascii_case(b"http://");
    let is_file = slice.starts_with(b"file:");
    let is_data = slice.starts_with(b"data:");

    if has_at || has_ws || has_ctrl || has_query || has_fragment || is_file || is_data || !is_https
    {
        assert!(signin_res.is_err());
    }

    if is_http && !has_ws && !has_ctrl {
        assert_eq!(signin_res, Err(ProviderError::HttpsRequired));
    }

    if signin_res.is_ok() {
        assert!(len >= 9);
        assert!(is_https);
    }

    kani::cover!(signin_res.is_ok(), "https_accept_reachable");
    kani::cover!(
        signin_res == Err(ProviderError::HttpsRequired),
        "http_reject_reachable"
    );
    kani::cover!(
        matches!(
            signin_res,
            Err(ProviderError::EmbeddedCredentials
                | ProviderError::QueryNotAllowed
                | ProviderError::FragmentNotAllowed)
        ),
        "injection_chars_reject_reachable"
    );
    kani::cover!(
        matches!(
            signin_res,
            Err(ProviderError::WhitespaceNotAllowed | ProviderError::ControlCharNotAllowed)
        ),
        "ws_or_ctrl_reject_reachable"
    );
    kani::cover!(
        signin_res == Err(ProviderError::EmptyHost),
        "empty_host_reject_reachable"
    );
}

#[kani::proof]
#[kani::unwind(26)]
pub fn prove_sign_in_with_full_authorities() {
    let first: u8 = kani::any();
    let valid = matches!(first, b'1'..=b'9');

    let mut dns = *b"https://api.example:443";
    let mut ipv6 = *b"https://[::1]:443";
    dns[dns.len() - 3] = first;
    ipv6[ipv6.len() - 3] = first;
    assert_eq!(validate_external_sign_in_url_bytes(&dns).is_ok(), valid);
    assert_eq!(validate_external_sign_in_url_bytes(&ipv6).is_ok(), valid);
    kani::cover!(first == b'4', "qualified_dns_and_ipv6_kill_short_url_cap");
}

#[kani::proof]
#[kani::unwind(17)]
pub fn prove_provider_loopback_host_laws() {
    let host_buf: [u8; 15] = kani::any();
    let host_len: usize = kani::any();
    kani::assume(host_len <= 15);
    let host = &host_buf[..host_len];

    let is_loopback = is_loopback_host_bytes(host);
    let spec_loopback = spec_is_loopback_host(host);
    assert_eq!(is_loopback, spec_loopback);

    kani::cover!(
        is_loopback && host.eq_ignore_ascii_case(b"localhost"),
        "loopback_localhost_reachable"
    );
    kani::cover!(is_loopback && host == b"[::1]", "loopback_ipv6_reachable");
    kani::cover!(
        is_loopback && host.starts_with(b"127."),
        "loopback_ipv4_reachable"
    );

    let is_127: bool = kani::any();
    let last_byte: u8 = kani::any();
    let url = [
        b'h',
        b't',
        b't',
        b'p',
        b':',
        b'/',
        b'/',
        b'1',
        b'2',
        if is_127 { b'7' } else { b'8' },
        b'.',
        b'0',
        b'.',
        b'0',
        b'.',
        last_byte,
    ];
    let http_res = validate_provider_url_bytes(&url, false);
    assert_eq!(http_res.is_ok(), is_127 && last_byte.is_ascii_digit());
    if !is_127 && last_byte.is_ascii_digit() {
        assert_eq!(http_res, Err(ProviderError::HttpsRequired));
    }
    kani::cover!(http_res.is_ok(), "loopback_http_accept_reachable");
    kani::cover!(
        http_res == Err(ProviderError::HttpsRequired),
        "remote_http_reject_reachable"
    );

    assert!(validate_provider_url_bytes(b"http://localhost", false).is_ok());
    assert!(validate_provider_url_bytes(b"http://[::1]", false).is_ok());
}

#[kani::proof]
#[kani::unwind(18)]
pub fn prove_provider_id_and_external_open_url_laws() {
    let id_buf: [u8; 8] = kani::any();
    let id_len: usize = kani::any();
    kani::assume(id_len <= 8);
    let id_slice = &id_buf[..id_len];

    let id_res = validate_provider_id_bytes(id_slice);
    let mut all_valid_chars = true;
    let mut i = 0usize;
    while i < id_len {
        let b = id_slice[i];
        if !(b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            all_valid_chars = false;
        }
        i += 1;
    }
    assert_eq!(id_res.is_ok(), id_len >= 1 && all_valid_chars);
    if id_len == 0 {
        assert_eq!(id_res, Err(ProviderError::InvalidProviderIdLength));
    } else if !all_valid_chars {
        assert_eq!(id_res, Err(ProviderError::InvalidProviderIdChar));
    }

    let over_id = [b'a'; 65];
    assert_eq!(
        validate_provider_id_bytes(&over_id),
        Err(ProviderError::InvalidProviderIdLength)
    );

    kani::cover!(id_res.is_ok(), "provider_id_accept_reachable");
    kani::cover!(
        id_res == Err(ProviderError::InvalidProviderIdLength),
        "provider_id_len_reject_reachable"
    );
    kani::cover!(
        id_res == Err(ProviderError::InvalidProviderIdChar),
        "provider_id_char_reject_reachable"
    );

    let url_buf: [u8; 15] = kani::any();
    let url_len: usize = kani::any();
    kani::assume(url_len <= 15);
    let url_slice = &url_buf[..url_len];

    let open_res = validate_external_open_url_bytes(url_slice);

    let mut has_ws = false;
    let mut has_ctrl = false;
    let mut j = 0usize;
    while j < url_len {
        let b = url_slice[j];
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
            has_ws = true;
        }
        if b < 0x20 || b == 0x7f {
            has_ctrl = true;
        }
        j += 1;
    }

    let is_https = url_slice.len() >= 8 && url_slice[..8].eq_ignore_ascii_case(b"https://");
    let is_http = url_slice.len() >= 7 && url_slice[..7].eq_ignore_ascii_case(b"http://");
    let is_file = url_slice.starts_with(b"file:");
    let is_data = url_slice.starts_with(b"data:");

    let mut has_at_in_authority = false;
    if is_https || is_http {
        let start = if is_https { 8 } else { 7 };
        let mut k = start;
        while k < url_len {
            let b = url_slice[k];
            if matches!(b, b'/' | b'?' | b'#') {
                break;
            }
            if b == b'@' {
                has_at_in_authority = true;
            }
            k += 1;
        }
    }

    if has_ws || has_ctrl || is_file || is_data || (!is_https && !is_http) || has_at_in_authority {
        assert!(open_res.is_err());
    }
    if open_res.is_ok() {
        assert!(
            (is_https && url_len >= 9)
                || (is_http && url_len >= 12 && url_slice[7..].starts_with(b"[::1]"))
        );
    }

    assert!(validate_external_open_url_bytes(b"https://a?q=1#f").is_ok());
    assert!(validate_external_open_url_bytes(b"http://[::1]?q#f").is_ok());
    assert_eq!(
        validate_external_open_url_bytes(b"http://a.b?q=1"),
        Err(ProviderError::HttpsRequired)
    );

    kani::cover!(
        open_res.is_ok() && is_https,
        "open_url_https_accept_reachable"
    );
    kani::cover!(
        open_res.is_ok() && is_http,
        "open_url_http_loopback_accept_reachable"
    );
    kani::cover!(
        open_res == Err(ProviderError::EmbeddedCredentials),
        "open_url_creds_reject_reachable"
    );
    kani::cover!(
        matches!(
            open_res,
            Err(ProviderError::WhitespaceNotAllowed | ProviderError::ControlCharNotAllowed)
        ),
        "open_url_ws_ctrl_reject_reachable"
    );
    kani::cover!(
        open_res == Err(ProviderError::InvalidScheme),
        "open_url_invalid_scheme_reachable"
    );
    kani::cover!(
        open_res == Err(ProviderError::HttpsRequired),
        "open_url_remote_http_reject_reachable"
    );
}
