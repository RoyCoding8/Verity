pub use crate::sha256::sha256_bytes;
use std::fmt;
#[cfg(verus_only)]
use vstd::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeError {
    EmptyTaskId,
    InvalidTaskIdChar,
    InvalidCommitOid,
    InvalidSpecDigest,
    EmptyPath,
    AbsolutePath,
    BackslashPath,
    TraversalSegment,
    DotGitSegment,
    ReservedDeviceName,
    ControlCharInPath,
}

impl fmt::Display for TypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TypeError::EmptyTaskId => write!(f, "task id cannot be empty"),
            TypeError::InvalidTaskIdChar => write!(f, "task id contains invalid character"),
            TypeError::InvalidCommitOid => {
                write!(f, "commit oid must be 40 or 64 lowercase hex chars")
            }
            TypeError::InvalidSpecDigest => {
                write!(f, "spec digest must be 64 lowercase hex chars")
            }
            TypeError::EmptyPath => write!(f, "relative path cannot be empty"),
            TypeError::AbsolutePath => write!(f, "path must be relative"),
            TypeError::BackslashPath => write!(f, "path must use forward slashes"),
            TypeError::TraversalSegment => write!(f, "path cannot contain '.' or '..' segments"),
            TypeError::DotGitSegment => write!(f, "path cannot reference '.git'"),
            TypeError::ReservedDeviceName => write!(f, "path segment uses a reserved device name"),
            TypeError::ControlCharInPath => write!(f, "path contains control characters"),
        }
    }
}

impl std::error::Error for TypeError {}

pub fn validate_task_id_bytes(bytes: &[u8]) -> Result<(), TypeError> {
    if bytes.is_empty() || bytes.len() > 128 {
        return Err(TypeError::EmptyTaskId);
    }
    if bytes == b"." || bytes == b".." {
        return Err(TypeError::TraversalSegment);
    }
    let mut prev_dot = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if !(b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.') {
            return Err(TypeError::InvalidTaskIdChar);
        }
        if b == b'.' && prev_dot {
            return Err(TypeError::TraversalSegment);
        }
        prev_dot = b == b'.';
        i += 1;
    }
    let mut dot_trim = bytes.len();
    while dot_trim > 0 && bytes[dot_trim - 1] == b'.' {
        dot_trim -= 1;
    }
    if bytes[..dot_trim].eq_ignore_ascii_case(b".GIT") {
        return Err(TypeError::DotGitSegment);
    }
    if is_windows_reserved_bytes(bytes) {
        return Err(TypeError::ReservedDeviceName);
    }
    if dot_trim < bytes.len() {
        return Err(TypeError::InvalidTaskIdChar);
    }
    Ok(())
}

fn is_lower_hex(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'a'..=b'f')
}

pub fn validate_commit_oid_bytes(bytes: &[u8]) -> Result<(), TypeError> {
    let len = bytes.len();
    if len != 40 && len != 64 {
        return Err(TypeError::InvalidCommitOid);
    }
    let mut i = 0;
    while i < len {
        if !is_lower_hex(bytes[i]) {
            return Err(TypeError::InvalidCommitOid);
        }
        i += 1;
    }
    Ok(())
}

pub fn validate_spec_digest_bytes(bytes: &[u8]) -> Result<(), TypeError> {
    if bytes.len() != 64 {
        return Err(TypeError::InvalidSpecDigest);
    }
    let mut i = 0;
    while i < 64 {
        if !is_lower_hex(bytes[i]) {
            return Err(TypeError::InvalidSpecDigest);
        }
        i += 1;
    }
    Ok(())
}

fn hex_nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        _ => 0,
    }
}

fn is_windows_reserved_bytes(segment: &[u8]) -> bool {
    let mut stem_len = 0;
    while stem_len < segment.len() && segment[stem_len] != b'.' {
        stem_len += 1;
    }
    while stem_len > 0 && segment[stem_len - 1] == b' ' {
        stem_len -= 1;
    }
    let stem = &segment[..stem_len];
    if stem.len() == 3 {
        stem.eq_ignore_ascii_case(b"CON")
            || stem.eq_ignore_ascii_case(b"PRN")
            || stem.eq_ignore_ascii_case(b"AUX")
            || stem.eq_ignore_ascii_case(b"NUL")
    } else if stem.len() == 4 || stem.len() == 5 {
        matches!(&stem[3..], [b'1'..=b'9'] | [0xc2, 0xb2 | 0xb3 | 0xb9])
            && (stem[..3].eq_ignore_ascii_case(b"COM") || stem[..3].eq_ignore_ascii_case(b"LPT"))
    } else if stem.len() == 6 {
        stem.eq_ignore_ascii_case(b"CONIN$")
    } else if stem.len() == 7 {
        stem.eq_ignore_ascii_case(b"CONOUT$")
    } else {
        false
    }
}

pub fn validate_rel_path_bytes(raw: &[u8]) -> Result<usize, TypeError> {
    if raw.is_empty() {
        return Err(TypeError::EmptyPath);
    }
    if raw[0] == b'/' {
        return Err(TypeError::AbsolutePath);
    }
    let mut end = raw.len();
    while end > 0 && raw[end - 1] == b'/' {
        end -= 1;
    }
    if end == 0 {
        return Err(TypeError::EmptyPath);
    }
    let trimmed = &raw[..end];
    let mut i = 0;
    while i < trimmed.len() {
        let b = trimmed[i];
        if b == b'\\' {
            return Err(TypeError::BackslashPath);
        }
        if b < 0x20 || b == 0x7f {
            return Err(TypeError::ControlCharInPath);
        }
        if b == b':' {
            return Err(TypeError::AbsolutePath);
        }
        i += 1;
    }

    let mut seg_start = 0;
    let mut idx = 0;
    while idx <= trimmed.len() {
        if idx == trimmed.len() || trimmed[idx] == b'/' {
            let segment = &trimmed[seg_start..idx];
            if segment.is_empty() || segment == b"." || segment == b".." {
                return Err(TypeError::TraversalSegment);
            }
            let mut norm_end = segment.len();
            while norm_end > 0 && (segment[norm_end - 1] == b' ' || segment[norm_end - 1] == b'.') {
                norm_end -= 1;
            }
            let win_norm = &segment[..norm_end];
            if win_norm.is_empty() {
                return Err(TypeError::TraversalSegment);
            }
            if win_norm.eq_ignore_ascii_case(b".GIT") {
                return Err(TypeError::DotGitSegment);
            }
            if is_windows_reserved_bytes(segment) {
                return Err(TypeError::ReservedDeviceName);
            }
            if norm_end < segment.len() {
                return Err(TypeError::TraversalSegment);
            }
            seg_start = idx + 1;
        }
        idx += 1;
    }

    Ok(end)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TaskId(String);

impl TaskId {
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        validate_task_id_bytes(raw.as_bytes())?;
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommitOid(String);

impl CommitOid {
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        validate_commit_oid_bytes(raw.as_bytes())?;
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelPath(String);

#[cfg(verus_only)]
verus! {
    impl crate::scope::proof::ScopeAsRefImpl<str> for RelPath {
        open spec fn has_scope_ref() -> bool { true }
        closed spec fn scope_chars(&self) -> Seq<char> { self.0@ }
        open spec fn ref_chars(value: &str) -> Seq<char> { value@ }
    }
}

#[cfg_attr(verus_only, verus_verify)]
impl AsRef<str> for RelPath {
    fn as_ref(&self) -> &str {
        self.0.as_str()
    }
}

#[cfg_attr(verus_only, verus_verify)]
impl Clone for RelPath {
    #[cfg_attr(verus_only, verus_spec(result =>
        ensures result == *self,
    ))]
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl RelPath {
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        let end = validate_rel_path_bytes(raw.as_bytes())?;
        Ok(Self(raw[..end].to_string()))
    }

    #[cfg_attr(verus_only, verus_spec(result =>
        ensures result@ == <Self as crate::scope::proof::ScopeAsRef<str>>::scope_chars(self),
        no_unwind
    ))]
    pub fn as_str(&self) -> &str {
        self.as_ref()
    }
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SpecDigest([u8; 32]);

#[cfg(verus_only)]
verus! {
    impl SpecDigest {
        pub closed spec fn digest_bytes(&self) -> Seq<u8> {
            self.0@
        }
    }
}

impl SpecDigest {
    pub fn parse_hex(raw: &str) -> Result<Self, TypeError> {
        let bytes = raw.as_bytes();
        validate_spec_digest_bytes(bytes)?;
        let mut out = [0u8; 32];
        let mut i = 0;
        while i < 32 {
            out[i] = (hex_nibble(bytes[i * 2]) << 4) | hex_nibble(bytes[i * 2 + 1]);
            i += 1;
        }
        Ok(Self(out))
    }

    pub fn of_spec(spec_text: &str) -> Self {
        Self(sha256_bytes(spec_text.as_bytes()))
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    #[cfg_attr(verus_only, verus_spec(result =>
        ensures result@ == self.digest_bytes(),
        no_unwind
    ))]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for &b in &self.0 {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        out
    }
}

macro_rules! define_digest_newtype {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(SpecDigest);

        impl $name {
            pub fn parse(raw: &str) -> Result<Self, TypeError> {
                Ok(Self(SpecDigest::parse_hex(raw)?))
            }

            pub fn from_spec_digest(digest: SpecDigest) -> Self {
                Self(digest)
            }

            pub fn as_spec_digest(&self) -> SpecDigest {
                self.0
            }

            pub fn to_hex(&self) -> String {
                self.0.to_hex()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.to_hex())
            }
        }

        #[cfg(not(verus_only))]
        impl serde::Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                serializer.serialize_str(&self.to_hex())
            }
        }

        #[cfg(not(verus_only))]
        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                let raw = String::deserialize(deserializer)?;
                Self::parse(&raw).map_err(serde::de::Error::custom)
            }
        }
    };
}

define_digest_newtype!(ValueDigest);
define_digest_newtype!(ActionDigest);
define_digest_newtype!(DerivationDigest);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifierKind {
    RustKani,
    Lean4Comparator,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_id_rejects_windows_reserved_and_unsafe_names_beyond_kani_range() {
        for bad in [
            "CON",
            "con",
            "prn.txt",
            "AUX.json",
            "nul.",
            "COM1",
            "com9.log",
            "LPT1",
            "lpt9.json",
            ".git",
            ".GIT",
            ".git.",
            "task.",
        ] {
            assert!(
                TaskId::parse(bad).is_err(),
                "expected TaskId rejection for {bad}"
            );
        }
        assert_eq!(TaskId::parse("CON"), Err(TypeError::ReservedDeviceName));
        assert_eq!(
            TaskId::parse("com1.json"),
            Err(TypeError::ReservedDeviceName)
        );
        assert_eq!(TaskId::parse(".git"), Err(TypeError::DotGitSegment));
        assert_eq!(TaskId::parse(&"a".repeat(129)), Err(TypeError::EmptyTaskId));

        assert!(TaskId::parse("task-1.v2_alpha").is_ok());
        assert!(TaskId::parse(&"a".repeat(128)).is_ok());
    }

    #[test]
    fn rel_path_rejects_unsafe_windows_and_root_classifications_beyond_kani_range() {
        assert_eq!(RelPath::parse("/"), Err(TypeError::AbsolutePath));
        assert_eq!(RelPath::parse("///"), Err(TypeError::AbsolutePath));
        assert_eq!(
            RelPath::parse("src/CON.txt"),
            Err(TypeError::ReservedDeviceName)
        );
        assert_eq!(
            RelPath::parse("src/CON .txt"),
            Err(TypeError::ReservedDeviceName)
        );
        assert_eq!(
            RelPath::parse("src/CONIN$"),
            Err(TypeError::ReservedDeviceName)
        );
        assert_eq!(
            RelPath::parse("src/conout$.log"),
            Err(TypeError::ReservedDeviceName)
        );
        assert_eq!(
            RelPath::parse("src/lpt³.txt"),
            Err(TypeError::ReservedDeviceName)
        );
        assert_eq!(
            RelPath::parse("src/.git./config"),
            Err(TypeError::DotGitSegment)
        );
        assert_eq!(
            RelPath::parse("src/.git /config"),
            Err(TypeError::DotGitSegment)
        );
        assert_eq!(
            RelPath::parse("src/file.txt:stream"),
            Err(TypeError::AbsolutePath)
        );
        assert_eq!(
            RelPath::parse("Cargo.toml."),
            Err(TypeError::TraversalSegment)
        );
        assert_eq!(
            RelPath::parse("Cargo.toml "),
            Err(TypeError::TraversalSegment)
        );

        assert_eq!(RelPath::parse("src/").unwrap().as_str(), "src");
        assert!(RelPath::parse(".github/workflows/ci.yml").is_ok());
    }

    #[cfg(not(verus_only))]
    #[test]
    fn digest_newtypes_round_trip_json_and_reject_malformed_digests() {
        let valid_hex = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let spec = SpecDigest::parse_hex(valid_hex).unwrap();

        let value = ValueDigest::parse(valid_hex).unwrap();
        let action = ActionDigest::from_spec_digest(spec);
        let derivation = DerivationDigest::parse(valid_hex).unwrap();

        assert_eq!(value.as_spec_digest(), spec);
        assert_eq!(action.as_spec_digest(), spec);
        assert_eq!(derivation.as_spec_digest(), spec);
        assert_eq!(value.to_string(), valid_hex);
        assert_eq!(action.to_hex(), valid_hex);
        assert_eq!(derivation.to_string(), valid_hex);

        let value_json = serde_json::to_string(&value).unwrap();
        let action_json = serde_json::to_string(&action).unwrap();
        let derivation_json = serde_json::to_string(&derivation).unwrap();
        let expected_json = format!("\"{valid_hex}\"");
        assert_eq!(value_json, expected_json);
        assert_eq!(action_json, expected_json);
        assert_eq!(derivation_json, expected_json);

        assert_eq!(
            serde_json::from_str::<ValueDigest>(&value_json).unwrap(),
            value
        );
        assert_eq!(
            serde_json::from_str::<ActionDigest>(&action_json).unwrap(),
            action
        );
        assert_eq!(
            serde_json::from_str::<DerivationDigest>(&derivation_json).unwrap(),
            derivation
        );

        let malformed = [
            "\"\"",
            "\"abcd\"",
            "\"BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD\"",
            "\"zz7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\"",
            "\"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad00\"",
            "12345",
        ];
        for bad in malformed {
            assert!(
                serde_json::from_str::<ValueDigest>(bad).is_err(),
                "expected ValueDigest rejection for {bad}"
            );
            assert!(
                serde_json::from_str::<ActionDigest>(bad).is_err(),
                "expected ActionDigest rejection for {bad}"
            );
            assert!(
                serde_json::from_str::<DerivationDigest>(bad).is_err(),
                "expected DerivationDigest rejection for {bad}"
            );
        }
    }
}
