#[cfg(not(verus_only))]
use crate::types::SpecDigest;
#[cfg(not(verus_only))]
use std::fmt;

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(not(verus_only))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanonicalJsonError {
    NonFiniteNumber,
    InvalidDomainKind,
}

#[cfg(not(verus_only))]
impl fmt::Display for CanonicalJsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CanonicalJsonError::NonFiniteNumber => {
                write!(f, "canonical JSON does not allow non-finite numbers")
            }
            CanonicalJsonError::InvalidDomainKind => {
                write!(
                    f,
                    "domain kind must be non-empty and contain no NUL or whitespace"
                )
            }
        }
    }
}

#[cfg(not(verus_only))]
impl std::error::Error for CanonicalJsonError {}

#[cfg(not(verus_only))]
fn write_canonical_json(
    value: &serde_json::Value,
    out: &mut Vec<u8>,
) -> Result<(), CanonicalJsonError> {
    match value {
        serde_json::Value::Null => out.extend_from_slice(b"null"),
        serde_json::Value::Bool(true) => out.extend_from_slice(b"true"),
        serde_json::Value::Bool(false) => out.extend_from_slice(b"false"),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.extend_from_slice(i.to_string().as_bytes());
            } else if let Some(u) = n.as_u64() {
                out.extend_from_slice(u.to_string().as_bytes());
            } else if let Some(f) = n.as_f64() {
                if !f.is_finite() {
                    return Err(CanonicalJsonError::NonFiniteNumber);
                }
                if f == 0.0 {
                    out.push(b'0');
                } else {
                    let encoded =
                        serde_json::to_string(&f).map_err(|_| CanonicalJsonError::NonFiniteNumber)?;
                    out.extend_from_slice(encoded.as_bytes());
                }
            } else {
                return Err(CanonicalJsonError::NonFiniteNumber);
            }
        }
        serde_json::Value::String(s) => {
            let encoded = serde_json::to_string(s).expect("string serialization cannot fail");
            out.extend_from_slice(encoded.as_bytes());
        }
        serde_json::Value::Array(items) => {
            out.push(b'[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                write_canonical_json(item, out)?;
            }
            out.push(b']');
        }
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            out.push(b'{');
            for (idx, (key, val)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                let encoded_key =
                    serde_json::to_string(key).expect("string serialization cannot fail");
                out.extend_from_slice(encoded_key.as_bytes());
                out.push(b':');
                write_canonical_json(val, out)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

#[cfg(not(verus_only))]
pub fn canonical_json_bytes(value: &serde_json::Value) -> Result<Vec<u8>, CanonicalJsonError> {
    let mut out = Vec::new();
    write_canonical_json(value, &mut out)?;
    Ok(out)
}

#[cfg(not(verus_only))]
pub fn domain_separated_digest(
    kind: &str,
    canonical_payload: &[u8],
) -> Result<SpecDigest, CanonicalJsonError> {
    if kind.is_empty() || kind.chars().any(|c| c == '\0' || c.is_whitespace()) {
        return Err(CanonicalJsonError::InvalidDomainKind);
    }
    const DOMAIN_PREFIX: &[u8] = b"verity/object/v1\0";
    let mut buf =
        Vec::with_capacity(DOMAIN_PREFIX.len() + kind.len() + 1 + canonical_payload.len());
    buf.extend_from_slice(DOMAIN_PREFIX);
    buf.extend_from_slice(kind.as_bytes());
    buf.push(0);
    buf.extend_from_slice(canonical_payload);
    Ok(SpecDigest::from_bytes(sha256_bytes(&buf)))
}

#[cfg(not(verus_only))]
pub fn canonical_object_digest(
    kind: &str,
    value: &serde_json::Value,
) -> Result<SpecDigest, CanonicalJsonError> {
    let canonical = canonical_json_bytes(value)?;
    domain_separated_digest(kind, &canonical)
}

#[cfg(test)]
mod tests {
    #[cfg(not(verus_only))]
    use super::{
        canonical_json_bytes, canonical_object_digest, domain_separated_digest, CanonicalJsonError,
    };
    use crate::types::SpecDigest;

    #[test]
    fn sha256_matches_reference_at_padding_and_block_boundaries() {
        let digest = SpecDigest::of_spec("abc");
        assert_eq!(
            digest.to_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        for (len, expected) in [
            (
                0,
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                55,
                "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318",
            ),
            (
                56,
                "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a",
            ),
            (
                64,
                "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb",
            ),
            (
                65,
                "635361c48bb9eab14198e76ea8ab7f1a41685d6ad62aa9146d301d4f17eb0ae0",
            ),
        ] {
            assert_eq!(
                SpecDigest::of_spec(&"a".repeat(len)).to_hex(),
                expected,
                "{len} bytes"
            );
        }
    }

    #[cfg(not(verus_only))]
    #[test]
    fn canonical_json_is_deterministic_across_object_key_orders() {
        let a: serde_json::Value =
            serde_json::from_str(r#"{"z":1,"a":{"d":true,"b":[1,2],"c":"hi"}}"#).unwrap();
        let b: serde_json::Value =
            serde_json::from_str(r#"{"a":{"c":"hi","b":[1,2],"d":true},"z":1}"#).unwrap();

        let bytes_a = canonical_json_bytes(&a).unwrap();
        let bytes_b = canonical_json_bytes(&b).unwrap();
        assert_eq!(bytes_a, bytes_b);
        assert_eq!(
            String::from_utf8(bytes_a).unwrap(),
            r#"{"a":{"b":[1,2],"c":"hi","d":true},"z":1}"#
        );

        let digest_a = canonical_object_digest("value", &a).unwrap();
        let digest_b = canonical_object_digest("value", &b).unwrap();
        assert_eq!(digest_a, digest_b);
    }

    #[cfg(not(verus_only))]
    #[test]
    fn canonical_json_is_sensitive_to_array_order() {
        let first = serde_json::json!({"items": [1, 2, 3]});
        let swapped = serde_json::json!({"items": [1, 3, 2]});

        assert_ne!(
            canonical_json_bytes(&first).unwrap(),
            canonical_json_bytes(&swapped).unwrap()
        );
        assert_ne!(
            canonical_object_digest("value", &first).unwrap(),
            canonical_object_digest("value", &swapped).unwrap()
        );
    }

    #[cfg(not(verus_only))]
    #[test]
    fn canonical_json_sorts_object_keys_by_utf16_code_units() {
        let mut map = serde_json::Map::new();
        map.insert("\u{E000}".to_string(), serde_json::json!(1));
        map.insert("\u{10000}".to_string(), serde_json::json!(2));
        let val = serde_json::Value::Object(map);

        let bytes = canonical_json_bytes(&val).unwrap();
        let encoded = String::from_utf8(bytes).unwrap();
        assert_eq!(encoded, "{\"\u{10000}\":2,\"\u{E000}\":1}");
    }

    #[cfg(not(verus_only))]
    #[test]
    fn canonical_json_normalizes_negative_zero() {
        let neg_zero = serde_json::Value::Number(serde_json::Number::from_f64(-0.0).unwrap());
        let pos_zero = serde_json::json!(0);
        assert_eq!(
            canonical_json_bytes(&neg_zero).unwrap(),
            canonical_json_bytes(&pos_zero).unwrap()
        );
        assert_eq!(canonical_json_bytes(&neg_zero).unwrap(), b"0");
    }

    #[cfg(not(verus_only))]
    #[test]
    fn domain_separation_distinguishes_kinds_and_rejects_invalid_kinds() {
        let payload = serde_json::json!({"k": "v"});
        let d_value = canonical_object_digest("value", &payload).unwrap();
        let d_action = canonical_object_digest("action", &payload).unwrap();
        let d_derivation = canonical_object_digest("derivation", &payload).unwrap();

        assert_ne!(d_value, d_action);
        assert_ne!(d_value, d_derivation);
        assert_ne!(d_action, d_derivation);

        for invalid in ["", " ", "value\0extra", "my kind", "kind\n", "kind\t"] {
            assert_eq!(
                domain_separated_digest(invalid, b"{}"),
                Err(CanonicalJsonError::InvalidDomainKind),
                "expected invalid kind rejection for {invalid:?}"
            );
            assert_eq!(
                canonical_object_digest(invalid, &payload),
                Err(CanonicalJsonError::InvalidDomainKind),
                "expected invalid kind rejection for {invalid:?}"
            );
        }
    }
}
