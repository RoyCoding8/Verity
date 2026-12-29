use crate::types::{RelPath, SpecDigest};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConeOrigin {
    CargoDepInfo,
    LeanImports,
    TlcParsedFiles,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObligationCone {
    pub obligation: String,
    pub origin: ConeOrigin,
    #[serde(with = "inside_serde")]
    pub inside: BTreeMap<RelPath, SpecDigest>,
    pub outside: BTreeSet<String>,
    #[serde(with = "tools_serde")]
    pub tools: BTreeMap<String, SpecDigest>,
}

mod inside_serde {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        map: &BTreeMap<RelPath, SpecDigest>,
        ser: S,
    ) -> Result<S::Ok, S::Error> {
        let encoded: BTreeMap<&str, String> = map
            .iter()
            .map(|(k, v)| (k.as_str(), v.to_hex()))
            .collect();
        encoded.serialize(ser)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        de: D,
    ) -> Result<BTreeMap<RelPath, SpecDigest>, D::Error> {
        let raw = BTreeMap::<String, String>::deserialize(de)?;
        let mut out = BTreeMap::new();
        for (k, v) in raw {
            let rel = RelPath::parse(&k).map_err(serde::de::Error::custom)?;
            let digest = SpecDigest::parse_hex(&v).map_err(serde::de::Error::custom)?;
            out.insert(rel, digest);
        }
        Ok(out)
    }
}

mod tools_serde {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        map: &BTreeMap<String, SpecDigest>,
        ser: S,
    ) -> Result<S::Ok, S::Error> {
        let encoded: BTreeMap<&str, String> = map
            .iter()
            .map(|(k, v)| (k.as_str(), v.to_hex()))
            .collect();
        encoded.serialize(ser)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        de: D,
    ) -> Result<BTreeMap<String, SpecDigest>, D::Error> {
        let raw = BTreeMap::<String, String>::deserialize(de)?;
        let mut out = BTreeMap::new();
        for (k, v) in raw {
            let digest = SpecDigest::parse_hex(&v).map_err(serde::de::Error::custom)?;
            out.insert(k, digest);
        }
        Ok(out)
    }
}

/// Extract raw dependency/file paths from checker-emitted cone records.
pub fn cone_paths(origin: ConeOrigin, raw: &str) -> Vec<String> {
    match origin {
        ConeOrigin::CargoDepInfo => parse_cargo_dep_info(raw),
        ConeOrigin::LeanImports => raw
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect(),
        ConeOrigin::TlcParsedFiles => raw
            .lines()
            .filter_map(|line| {
                line.trim_end()
                    .strip_prefix("Parsing file ")
                    .map(str::trim)
                    .filter(|path| !path.is_empty())
                    .map(str::to_string)
            })
            .collect(),
    }
}

fn parse_cargo_dep_info(raw: &str) -> Vec<String> {
    let mut logical_lines = Vec::new();
    let mut current = String::new();
    let mut continuing = false;

    for line in raw.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if continuing {
            current.push_str(line);
        } else {
            current = line.to_string();
        }
        if let Some(without_slash) = current.strip_suffix('\\') {
            current.truncate(without_slash.len());
            continuing = true;
        } else {
            continuing = false;
            logical_lines.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        logical_lines.push(current);
    }

    let mut paths = Vec::new();
    for line in logical_lines {
        let Some((_, rhs)) = line.split_once(": ") else {
            continue;
        };
        let mut token = String::new();
        let mut chars = rhs.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.peek() {
                    Some(&' ') => {
                        chars.next();
                        token.push(' ');
                    }
                    Some(&'\\') => {
                        chars.next();
                        token.push('\\');
                    }
                    _ => token.push('\\'),
                }
            } else if ch.is_ascii_whitespace() {
                if !token.is_empty() {
                    paths.push(std::mem::take(&mut token));
                }
            } else {
                token.push(ch);
            }
        }
        if !token.is_empty() {
            paths.push(token);
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cone_paths_parses_each_origin_format() {
        let cases = [
            (
                ConeOrigin::CargoDepInfo,
                "target/lib.rmeta: src/lib.rs src/my\\ dir/file.rs \\\n  src/extra.rs\r\nno_colon_line\n",
                vec![
                    "src/lib.rs",
                    "src/my dir/file.rs",
                    "src/extra.rs",
                ],
            ),
            (
                ConeOrigin::CargoDepInfo,
                "out.d: a.rs b\\\\c.rs  d\\ e\\ f.rs\n",
                vec!["a.rs", "b\\c.rs", "d e f.rs"],
            ),
            (
                ConeOrigin::LeanImports,
                "\n  Spec.lean  \r\n\nStd/Init.lean\n   \n",
                vec!["Spec.lean", "Std/Init.lean"],
            ),
            (
                ConeOrigin::TlcParsedFiles,
                "TLC2 Version 2.18\nParsing file /tmp/Model.tla\r\nParsing file /tmp/Sub dir/Helper.tla  \nParsing file \nDone.\n",
                vec!["/tmp/Model.tla", "/tmp/Sub dir/Helper.tla"],
            ),
        ];

        for (origin, raw, expected) in cases {
            assert_eq!(
                cone_paths(origin, raw),
                expected.into_iter().map(String::from).collect::<Vec<_>>(),
                "origin={origin:?}"
            );
        }
    }

    #[test]
    fn obligation_cone_round_trips_serde() {
        let mut inside = BTreeMap::new();
        inside.insert(
            RelPath::parse("src/lib.rs").unwrap(),
            SpecDigest::of_spec("lib"),
        );
        let outside = BTreeSet::from(["/usr/lib/std.lean".to_string()]);
        let mut tools = BTreeMap::new();
        tools.insert("kani".to_string(), SpecDigest::of_spec("kani-0.59"));

        let cone = ObligationCone {
            obligation: "prove_ok".into(),
            origin: ConeOrigin::CargoDepInfo,
            inside,
            outside,
            tools,
        };
        let encoded = serde_json::to_string(&cone).unwrap();
        let decoded: ObligationCone = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, cone);
    }
}
