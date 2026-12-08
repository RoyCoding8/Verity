use crate::hygiene::tla_code;
use crate::delegation::Obligation;
use std::collections::BTreeSet;
use std::fmt;

pub fn runner_config(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let parent = lower.rsplit_once('/').map(|(parent, _)| parent);
    [
        "conftest.py",
        "pytest.ini",
        ".pytest.ini",
        "pyproject.toml",
        "tox.ini",
        "setup.cfg",
        "setup.py",
        "sitecustomize.py",
        "usercustomize.py",
        "package.json",
        "package-lock.json",
        "npm-shrinkwrap.json",
        "pnpm-lock.yaml",
        "yarn.lock",
        "cargo.toml",
        "cargo.lock",
        "requirements.txt",
        "rust-toolchain",
        "rust-toolchain.toml",
        ".npmrc",
        ".yarnrc",
        ".yarnrc.yml",
        ".pnp.cjs",
        "build.rs",
        "lakefile.lean",
        "lakefile.toml",
        "lake-manifest.json",
        "lean-toolchain",
        ".gitattributes",
        ".gitignore",
    ]
    .contains(&name)
        || (["config", "config.toml"].contains(&name)
            && parent.is_some_and(|parent| parent == ".cargo" || parent.ends_with("/.cargo")))
        || (["vitest.config.", "vitest.workspace.", "vite.config."]
            .iter()
            .any(|prefix| {
                name.strip_prefix(prefix).is_some_and(|extension| {
                    ["js", "ts", "mjs", "mts", "cjs", "cts"].contains(&extension)
                })
            }))
        || (name == "tsconfig.json" || (name.starts_with("tsconfig.") && name.ends_with(".json")))
        || (name == "__init__.py"
            && lower
                .split('/')
                .any(|part| ["test", "tests"].contains(&part)))
}

pub fn relevant_config(path: &str, project: &str) -> bool {
    if !runner_config(path) {
        return false;
    }
    let project = project.trim_end_matches('/');
    project == "."
        || path.starts_with(&format!("{project}/"))
        || path.rsplit_once('/').is_none_or(|(parent, _)| {
            project == parent
                || project.starts_with(&format!("{parent}/"))
                || parent
                    .strip_suffix("/.cargo")
                    .is_some_and(|root| project == root || project.starts_with(&format!("{root}/")))
                || parent == ".cargo"
        })
}

pub fn baseline_file(path: &str, content: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let lower = path.to_ascii_lowercase();
    lower
        .split('/')
        .any(|part| ["test", "tests", "__tests__", "spec", "specs"].contains(&part))
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.starts_with("test_")
        || name.ends_with("_test.py")
        || runner_config(path)
        || ["#[test]", "#[cfg(test)]", "node:test", "unittest.TestCase"]
            .iter()
            .any(|pattern| content.contains(pattern))
        || content.lines().any(|line| {
            ["def test_", "async def test_", "test(", "it(", "describe("]
                .iter()
                .any(|pattern| line.trim_start().starts_with(pattern))
        })
}

pub fn accept_counts_core(executed: usize, failed: usize, skipped: usize, success: bool) -> bool {
    success && executed > 0 && failed == 0 && skipped == 0
}

pub fn accept_counts(
    executed: usize,
    failed: usize,
    skipped: usize,
    success: bool,
) -> Result<(), String> {
    if !accept_counts_core(executed, failed, skipped, success) {
        return Err(format!(
            "required tests did not pass: executed={executed}, failed={failed}, skipped={skipped}, process_success={success}"
        ));
    }
    Ok(())
}

pub fn parse_libtest(
    output: &str,
    required: &BTreeSet<String>,
) -> Result<(usize, usize, usize), String> {
    let mut observed = BTreeSet::new();
    let mut failed = 0;
    let mut skipped = 0;
    let mut summary = None;
    for line in output.lines() {
        if let Some(fields) = line.strip_prefix("test result: ") {
            if summary.replace(fields).is_some() {
                return Err("duplicate libtest summary".into());
            }
            continue;
        }
        let Some(case) = line.strip_prefix("test ") else {
            continue;
        };
        let Some((name, status)) = case.rsplit_once(" ... ") else {
            continue;
        };
        let name = name.strip_suffix(" - should panic").unwrap_or(name);
        if summary.is_some() || !required.contains(name) || !observed.insert(name.to_string()) {
            return Err("unexpected or duplicate libtest case".into());
        }
        match status {
            "ok" => {}
            "FAILED" => failed += 1,
            value if value.starts_with("ignored") => skipped += 1,
            _ => return Err("unsupported libtest status".into()),
        }
    }
    if observed != *required {
        return Err("libtest omitted required cases or final summary".into());
    }
    let (status, fields) = summary
        .and_then(|summary| summary.split_once(". "))
        .ok_or("missing or malformed libtest summary")?;
    let mut fields = fields.split("; ");
    let passed = observed.len() - failed - skipped;
    for (suffix, expected) in [
        (" passed", passed),
        (" failed", failed),
        (" ignored", skipped),
        (" measured", 0),
        (" filtered out", 0),
    ] {
        let count = fields
            .next()
            .and_then(|field| field.strip_suffix(suffix))
            .filter(|count| count.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|count| count.parse::<usize>().ok());
        if count != Some(expected) {
            return Err("libtest summary counts disagree with case lines".into());
        }
    }
    let elapsed = fields
        .next()
        .and_then(|field| field.strip_prefix("finished in "))
        .and_then(|field| field.strip_suffix('s'))
        .and_then(|field| field.split_once('.'));
    if status != if failed == 0 { "ok" } else { "FAILED" }
        || !elapsed.is_some_and(|(seconds, fraction)| {
            !seconds.is_empty()
                && !fraction.is_empty()
                && seconds
                    .bytes()
                    .chain(fraction.bytes())
                    .all(|byte| byte.is_ascii_digit())
        })
        || fields.next().is_some()
    {
        return Err("malformed or contradictory libtest summary".into());
    }
    Ok((observed.len() - skipped, failed, skipped))
}

pub fn validate_lean_axioms(
    stdout: &str,
    obligations: &[Obligation],
    allowed: &[String],
) -> Result<(), String> {
    if obligations.is_empty() {
        return Err("Lean requires nonempty fixed obligations".into());
    }
    for obligation in obligations {
        let prefix = format!("'{}' ", obligation.name);
        let line = stdout
            .lines()
            .find(|line| line.starts_with(&prefix))
            .ok_or_else(|| format!("Lean did not report axioms for {}", obligation.name))?;
        if line.contains("does not depend on any axioms") {
            continue;
        }
        let axioms = line
            .split_once('[')
            .and_then(|(_, rest)| rest.split_once(']'))
            .map(|(inner, _)| inner)
            .ok_or("malformed Lean axiom report")?;
        if axioms.trim().is_empty() {
            continue;
        }
        for raw in axioms.split(',') {
            let axiom = raw.trim();
            if axiom.is_empty() {
                return Err("malformed Lean axiom report".into());
            }
            if axiom == "sorryAx" || !allowed.iter().any(|name| name == axiom) {
                return Err(format!("unauthorized Lean axiom {axiom}"));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerusValidationError {
    ProcessFailed,
    MissingSummary,
    MalformedSummary,
    ErrorsReported(usize),
    ZeroVerified,
    PartialVerification,
}

impl fmt::Display for VerusValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProcessFailed => write!(f, "Verus rejected the obligation"),
            Self::MissingSummary => write!(f, "missing Verus verification summary"),
            Self::MalformedSummary => write!(f, "malformed Verus summary"),
            Self::ErrorsReported(n) => write!(f, "Verus reported {n} verification error(s)"),
            Self::ZeroVerified => write!(f, "Verus executed zero obligations"),
            Self::PartialVerification => {
                write!(
                    f,
                    "Verus ran partial verification when full verification was required"
                )
            }
        }
    }
}

impl std::error::Error for VerusValidationError {}

pub fn validate_verus_typed(
    stdout: &str,
    success: bool,
    allow_partial: bool,
) -> Result<usize, VerusValidationError> {
    let Some(summary) = stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("verification results:: "))
    else {
        return Err(if success {
            VerusValidationError::MissingSummary
        } else {
            VerusValidationError::ProcessFailed
        });
    };

    let Some((verified_raw, errors_raw)) = summary.split_once(" verified, ") else {
        return Err(if success {
            VerusValidationError::MalformedSummary
        } else {
            VerusValidationError::ProcessFailed
        });
    };

    let trimmed_errors = errors_raw.trim();
    let (errors_part, is_partial) =
        match trimmed_errors.strip_suffix(" (partial verification with `--verify-*`)") {
            Some(rest) => (rest.trim(), true),
            None => (trimmed_errors, false),
        };

    let error_count = errors_part
        .strip_suffix(" errors")
        .or_else(|| errors_part.strip_suffix(" error"))
        .and_then(|n| n.trim().parse::<usize>().ok());

    match error_count {
        Some(n) if n > 0 => return Err(VerusValidationError::ErrorsReported(n)),
        Some(0) => {}
        None => {
            return Err(if success {
                VerusValidationError::MalformedSummary
            } else {
                VerusValidationError::ProcessFailed
            });
        }
        _ => unreachable!(),
    }

    if !success {
        return Err(VerusValidationError::ProcessFailed);
    }
    if is_partial && !allow_partial {
        return Err(VerusValidationError::PartialVerification);
    }
    let verified = verified_raw
        .trim()
        .parse::<usize>()
        .map_err(|_| VerusValidationError::MalformedSummary)?;
    if verified == 0 {
        return Err(VerusValidationError::ZeroVerified);
    }
    Ok(verified)
}

pub fn validate_verus(stdout: &str, success: bool) -> Result<(), String> {
    validate_verus_typed(stdout, success, false)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn validate_tlc_obligations(config: &str, obligations: &[Obligation]) -> Result<(), String> {
    let code = tla_code(config);
    let headers = [
        "INIT",
        "NEXT",
        "SPECIFICATION",
        "CONSTANT",
        "CONSTANTS",
        "CONSTRAINT",
        "CONSTRAINTS",
        "ACTION_CONSTRAINT",
        "ACTION_CONSTRAINTS",
        "SYMMETRY",
        "VIEW",
        "CHECK_DEADLOCK",
        "POSTCONDITION",
        "ALIAS",
        "INVARIANT",
        "INVARIANTS",
        "PROPERTY",
        "PROPERTIES",
    ];
    let mut checking = false;
    let mut names = BTreeSet::new();
    for token in code.split_whitespace() {
        if headers.contains(&token) {
            checking = ["INVARIANT", "INVARIANTS", "PROPERTY", "PROPERTIES"].contains(&token);
        } else if checking {
            names.insert(token);
        }
    }
    if obligations.is_empty() {
        return Err("TLC requires nonempty fixed obligations".into());
    }
    for obligation in obligations {
        if !names.contains(obligation.name.as_str()) {
            return Err(format!(
                "TLC configuration omits required obligation {}",
                obligation.name
            ));
        }
    }
    Ok(())
}

pub fn tlc_help_version(output: &str, exit_code: Option<i32>) -> Result<String, String> {
    let version = output.lines().find_map(|line| {
        line.trim()
            .strip_prefix("TLC - ")?
            .split_once(" - Version ")
            .map(|(_, version)| version.trim())
            .filter(|version| !version.is_empty())
    });
    match (exit_code, version) {
        (Some(0 | 1), Some(version)) => Ok(format!("TLC Version {version}")),
        _ => Err(format!(
            "unavailable: TLC help/version query failed (exit {exit_code:?}): {output}"
        )),
    }
}

pub fn tlc_distinct_states(stdout: &str) -> Option<u64> {
    stdout.lines().rev().find_map(|line| {
        let (_, after_generated) = line.split_once(" states generated, ")?;
        let (distinct, _) = after_generated.split_once(" distinct states found")?;
        distinct.trim().replace(',', "").parse().ok()
    })
}

pub fn validate_tlc(stdout: &str, success: bool) -> Result<(), String> {
    if !success
        || !stdout.contains("Model checking completed. No error has been found.")
        || !tlc_distinct_states(stdout).is_some_and(|count| count > 0)
    {
        return Err("TLC did not finish a nonempty exhaustive exploration".into());
    }
    Ok(())
}
