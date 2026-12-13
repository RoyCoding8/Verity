use super::{inside, CheckContext};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use verity_core::check_policy::{baseline_file, relevant_config, runner_config};
use verity_core::delegation::{TestAdapter, TestCheck};
use verity_core::hygiene::{
    is_ident_byte, parse_rust_string_literal, skip_rust_literal, skip_ws, starts_with_ident,
    strip_rust_source,
};
use verity_core::{CommitOid, RelPath};

fn git(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = crate::git::run_git(repo, args).map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    Ok(output.stdout)
}

pub fn tracked(repo: &Path, commit: &CommitOid) -> Result<Vec<String>, String> {
    let bytes = git(
        repo,
        &["ls-tree", "-r", "--name-only", "-z", commit.as_str()],
    )?;
    bytes
        .split(|b| *b == 0)
        .filter(|b| !b.is_empty())
        .map(|b| String::from_utf8(b.to_vec()).map_err(|e| e.to_string()))
        .collect()
}

pub(super) fn tracked_blobs(
    repo: &Path,
    commit: &CommitOid,
) -> Result<BTreeMap<String, String>, String> {
    let bytes = git(repo, &["ls-tree", "-r", "-z", commit.as_str()])?;
    let mut blobs = BTreeMap::new();
    for entry in bytes.split(|b| *b == 0).filter(|b| !b.is_empty()) {
        let tab = entry
            .iter()
            .position(|b| *b == b'\t')
            .ok_or_else(|| "malformed git ls-tree entry".to_string())?;
        let header = std::str::from_utf8(&entry[..tab]).map_err(|e| e.to_string())?;
        let path = String::from_utf8(entry[tab + 1..].to_vec()).map_err(|e| e.to_string())?;
        let mut parts = header.split(' ');
        let _mode = parts.next();
        let kind = parts.next();
        let oid = parts
            .next()
            .ok_or_else(|| "malformed git ls-tree header".to_string())?;
        if kind == Some("blob") {
            blobs.insert(path, oid.to_string());
        }
    }
    Ok(blobs)
}

#[derive(Clone, Copy)]
struct AllowedLanguages {
    rust: bool,
    python: bool,
    js: bool,
}

impl AllowedLanguages {
    fn from_checks(checks: &[TestCheck]) -> Self {
        let mut langs = Self {
            rust: false,
            python: false,
            js: false,
        };
        for check in checks {
            match check.adapter {
                TestAdapter::Cargo => langs.rust = true,
                TestAdapter::Pytest | TestAdapter::Unittest => langs.python = true,
                TestAdapter::Node | TestAdapter::Vitest => langs.js = true,
            }
        }
        langs
    }

    fn matches_path(self, path: &str) -> bool {
        match Path::new(path).extension().and_then(|e| e.to_str()) {
            Some("rs") => self.rust,
            Some("py") => self.python,
            Some("js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx") => self.js,
            _ => false,
        }
    }
}

fn check_matches_source_ext(check: &TestCheck, path: &str) -> bool {
    let ext = Path::new(path).extension().and_then(|e| e.to_str());
    match check.adapter {
        TestAdapter::Cargo => ext == Some("rs"),
        TestAdapter::Pytest | TestAdapter::Unittest => ext == Some("py"),
        TestAdapter::Node | TestAdapter::Vitest => {
            matches!(
                ext,
                Some("js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx")
            )
        }
    }
}

fn normalize_write_scope(write_scope: &[String]) -> Result<Vec<RelPath>, String> {
    write_scope
        .iter()
        .map(|scope| {
            RelPath::parse(scope).map_err(|e| format!("invalid write_scope path '{scope}': {e}"))
        })
        .collect()
}

fn is_within_write_scope(path: &str, write_scope: &[RelPath]) -> bool {
    write_scope
        .iter()
        .any(|scope| verity_core::scope::within_str(path, scope.as_str()))
}

pub fn freeze_baseline(
    repo: &Path,
    base: &CommitOid,
    checks: &[TestCheck],
    write_scope: &[String],
) -> Result<BTreeMap<String, String>, String> {
    let mut frozen = BTreeMap::new();
    let blobs = tracked_blobs(repo, base)?;
    let mut content_candidates: Vec<(&str, &str, &str)> = Vec::new();
    for check in checks {
        let project = check.project_dir.trim_end_matches('/');
        let prefix = if project == "." {
            String::new()
        } else {
            format!("{project}/")
        };
        for (path, oid) in &blobs {
            if relevant_config(path, &check.project_dir) {
                frozen.insert(path.clone(), oid.clone());
                continue;
            }
            let Some(local) = path.strip_prefix(&prefix) else {
                continue;
            };
            let explicit_target = check.adapter != TestAdapter::Cargo
                && check
                    .targets
                    .iter()
                    .any(|target| target.trim_end_matches('/') == local);
            let explicit_protected = check.protected_paths.iter().any(|protected| {
                let protected = protected.trim_end_matches('/');
                local == protected || local.starts_with(&format!("{protected}/"))
            });
            if explicit_target || explicit_protected {
                frozen.insert(path.clone(), oid.clone());
                continue;
            }
            if !check_matches_source_ext(check, local) {
                continue;
            }
            if baseline_file(local, "") {
                frozen.insert(path.clone(), oid.clone());
            } else if !frozen.contains_key(path) {
                content_candidates.push((path.as_str(), local, oid.as_str()));
            }
        }
    }
    if !content_candidates.is_empty() {
        let oids: Vec<&str> = content_candidates.iter().map(|(_, _, oid)| *oid).collect();
        let contents = crate::git::cat_file_batch(repo, &oids).map_err(|e| e.to_string())?;
        for (path, local, oid) in content_candidates {
            let bytes = contents.get(oid).ok_or_else(|| {
                format!("baseline candidate blob could not be read: {path} ({oid})")
            })?;
            let text = String::from_utf8_lossy(bytes);
            if baseline_file(local, &text) {
                frozen.insert(path.to_string(), oid.to_string());
            }
        }
    }
    let project_prefixes: Vec<String> = checks
        .iter()
        .map(|check| check.project_dir.trim_end_matches('/'))
        .filter(|project| *project != ".")
        .map(|project| format!("{project}/"))
        .collect();
    let langs = AllowedLanguages::from_checks(checks);
    let seeds: Vec<String> = frozen.keys().cloned().collect();
    freeze_external_test_deps(
        repo,
        &blobs,
        &project_prefixes,
        write_scope,
        langs,
        seeds,
        &mut frozen,
    )?;
    Ok(frozen)
}

fn is_scannable_test_source(path: &str, langs: AllowedLanguages) -> bool {
    !runner_config(path) && langs.matches_path(path)
}

fn resolve_rel_path(base_file: &str, rel: &str) -> Option<String> {
    if rel.is_empty() || rel.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = base_file
        .rsplit_once('/')
        .map(|(dir, _)| dir.split('/').filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

pub(super) fn extract_rust_deps(file_path: &str, source: &str) -> Vec<String> {
    let stripped = strip_rust_source(source, false);
    let bytes = stripped.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next) = skip_rust_literal(bytes, i) {
            i = next;
            continue;
        }
        if bytes[i] == b'#' {
            let mut j = skip_ws(bytes, i + 1);
            if bytes.get(j) == Some(&b'[') {
                j = skip_ws(bytes, j + 1);
                if starts_with_ident(bytes, j, b"path") {
                    j = skip_ws(bytes, j + 4);
                    if bytes.get(j) == Some(&b'=') {
                        j = skip_ws(bytes, j + 1);
                        if let Some((rel, next)) = parse_rust_string_literal(&stripped, j) {
                            if let Some(p) = resolve_rel_path(file_path, &rel) {
                                out.push(p);
                            }
                            i = next;
                            continue;
                        }
                    }
                }
            }
        } else if let Some(kw_len) = [b"include_bytes".as_slice(), b"include_str", b"include"]
            .into_iter()
            .find(|kw| starts_with_ident(bytes, i, kw))
            .map(<[u8]>::len)
        {
            let mut j = skip_ws(bytes, i + kw_len);
            if bytes.get(j) == Some(&b'!') {
                j = skip_ws(bytes, j + 1);
                if matches!(bytes.get(j), Some(b'(' | b'[' | b'{')) {
                    j = skip_ws(bytes, j + 1);
                    if let Some((rel, next)) = parse_rust_string_literal(&stripped, j) {
                        if let Some(p) = resolve_rel_path(file_path, &rel) {
                            out.push(p);
                        }
                        i = next;
                        continue;
                    }
                }
            }
        } else if starts_with_ident(bytes, i, b"mod") {
            let j = skip_ws(bytes, i + 3);
            let mut end = j;
            while end < bytes.len() && is_ident_byte(bytes[end]) {
                end += 1;
            }
            let after = skip_ws(bytes, end);
            if end > j && bytes.get(after) == Some(&b';') {
                let ident = &stripped[j..end];
                let mut candidates = vec![format!("{ident}.rs"), format!("{ident}/mod.rs")];
                let file_name = file_path.rsplit('/').next().unwrap_or(file_path);
                if file_name != "mod.rs" {
                    if let Some(stem) = file_name.strip_suffix(".rs") {
                        if !stem.is_empty() {
                            candidates.push(format!("{stem}/{ident}.rs"));
                            candidates.push(format!("{stem}/{ident}/mod.rs"));
                        }
                    }
                }
                for rel in candidates {
                    if let Some(p) = resolve_rel_path(file_path, &rel) {
                        out.push(p);
                    }
                }
                i = after + 1;
                continue;
            }
        }
        i += stripped[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

fn push_python_module_candidates(out: &mut Vec<String>, project_prefix: &str, rel_mod: &str) {
    let mut pkg = String::new();
    for seg in rel_mod.split('/').filter(|s| !s.is_empty()) {
        if !pkg.is_empty() {
            pkg.push('/');
        }
        pkg.push_str(seg);
        out.push(format!("{project_prefix}{pkg}/__init__.py"));
    }
    if !pkg.is_empty() {
        out.push(format!("{project_prefix}{pkg}.py"));
    }
}

pub(super) fn extract_python_deps(
    file_path: &str,
    project_prefix: &str,
    source: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    for line in source.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if let Some(rest) = line.strip_prefix("import ") {
            for clause in rest.split(',') {
                if let Some(mod_name) = clause.split_whitespace().next() {
                    if !mod_name.is_empty()
                        && mod_name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
                    {
                        let rel_mod = mod_name.replace('.', "/");
                        push_python_module_candidates(&mut out, project_prefix, &rel_mod);
                        for suffix in [".py", "/__init__.py"] {
                            if let Some(p) =
                                resolve_rel_path(file_path, &format!("{rel_mod}{suffix}"))
                            {
                                out.push(p);
                            }
                        }
                    }
                }
            }
            continue;
        }
        let Some(rest) = line.strip_prefix("from ") else {
            continue;
        };
        let rest = rest.trim_start();
        let dots = rest.bytes().take_while(|&b| b == b'.').count();
        let after = &rest[dots..];
        let Some((mod_part, imported)) = after
            .split_once(" import ")
            .or_else(|| after.strip_prefix("import ").map(|imp| ("", imp)))
        else {
            continue;
        };
        let mod_part = mod_part.trim();
        if !mod_part.is_empty()
            && !mod_part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
        {
            continue;
        }
        let rel_mod = mod_part.replace('.', "/");
        if dots == 0 {
            if rel_mod.is_empty() {
                continue;
            }
            push_python_module_candidates(&mut out, project_prefix, &rel_mod);
            for suffix in [".py", "/__init__.py"] {
                if let Some(p) = resolve_rel_path(file_path, &format!("{rel_mod}{suffix}")) {
                    out.push(p);
                }
            }
            for item in imported.trim_matches(|c| c == '(' || c == ')').split(',') {
                if let Some(name) = item.split_whitespace().next() {
                    if !name.is_empty() && name.bytes().all(is_ident_byte) {
                        let sub = format!("{rel_mod}/{name}");
                        push_python_module_candidates(&mut out, project_prefix, &sub);
                        for suffix in [".py", "/__init__.py"] {
                            if let Some(p) = resolve_rel_path(file_path, &format!("{sub}{suffix}"))
                            {
                                out.push(p);
                            }
                        }
                    }
                }
            }
            continue;
        }
        let up = "../".repeat(dots - 1);
        if !rel_mod.is_empty() {
            for suffix in [".py", "/__init__.py"] {
                if let Some(p) = resolve_rel_path(file_path, &format!("{up}{rel_mod}{suffix}")) {
                    out.push(p);
                }
            }
        }
        for item in imported.trim_matches(|c| c == '(' || c == ')').split(',') {
            if let Some(name) = item.split_whitespace().next() {
                if !name.is_empty() && name.bytes().all(is_ident_byte) {
                    let sub = if rel_mod.is_empty() {
                        format!("{up}{name}")
                    } else {
                        format!("{up}{rel_mod}/{name}")
                    };
                    for suffix in [".py", "/__init__.py"] {
                        if let Some(p) = resolve_rel_path(file_path, &format!("{sub}{suffix}")) {
                            out.push(p);
                        }
                    }
                }
            }
        }
    }
    out
}

fn extract_js_deps(file_path: &str, source: &str) -> Vec<String> {
    const EXTS: &[&str] = &[
        "",
        ".js",
        ".mjs",
        ".cjs",
        ".ts",
        ".mts",
        "/index.js",
        "/index.mjs",
        "/index.cjs",
        "/index.ts",
        "/index.mts",
    ];
    let mut out = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with('*') {
            continue;
        }
        let bytes = trimmed.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let kw = if starts_with_ident(bytes, i, b"from") {
                Some((4, false))
            } else if starts_with_ident(bytes, i, b"import") {
                Some((6, true))
            } else if starts_with_ident(bytes, i, b"require") {
                Some((7, true))
            } else {
                None
            };
            if let Some((len, allow_paren)) = kw {
                let mut j = skip_ws(bytes, i + len);
                if allow_paren && bytes.get(j) == Some(&b'(') {
                    j = skip_ws(bytes, j + 1);
                }
                if let Some(&quote @ (b'\'' | b'"')) = bytes.get(j) {
                    let start = j + 1;
                    if let Some(rel_end) = bytes[start..].iter().position(|&b| b == quote) {
                        let spec = &trimmed[start..start + rel_end];
                        if spec.starts_with("./") || spec.starts_with("../") {
                            if let Some(base) = resolve_rel_path(file_path, spec) {
                                for ext in EXTS {
                                    out.push(format!("{base}{ext}"));
                                }
                            }
                        }
                        i = start + rel_end + 1;
                        continue;
                    }
                }
            }
            i += 1;
        }
    }
    out
}

fn freeze_external_test_deps(
    repo: &Path,
    blobs: &BTreeMap<String, String>,
    project_prefixes: &[String],
    write_scope: &[String],
    langs: AllowedLanguages,
    seeds: Vec<String>,
    frozen: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let write_scope = normalize_write_scope(write_scope)?;
    let mut visited = BTreeSet::new();
    let mut queue: Vec<String> = seeds
        .into_iter()
        .filter(|path| is_scannable_test_source(path, langs))
        .collect();
    while !queue.is_empty() {
        let mut wave: Vec<(String, &str)> = Vec::new();
        for path in std::mem::take(&mut queue) {
            if visited.insert(path.clone()) {
                if let Some(oid) = blobs.get(&path) {
                    wave.push((path, oid.as_str()));
                }
            }
        }
        if wave.is_empty() {
            break;
        }
        let oids: Vec<&str> = wave.iter().map(|(_, oid)| *oid).collect();
        let contents = crate::git::cat_file_batch(repo, &oids).map_err(|e| e.to_string())?;
        for (path, oid) in wave {
            let bytes = contents.get(oid).ok_or_else(|| {
                format!("baseline dependency blob could not be read: {path} ({oid})")
            })?;
            let source = String::from_utf8_lossy(bytes);
            let project_prefix = project_prefixes
                .iter()
                .find(|prefix| path.starts_with(prefix.as_str()))
                .map(String::as_str)
                .unwrap_or("");
            let deps = match Path::new(&path).extension().and_then(|e| e.to_str()) {
                Some("rs") => extract_rust_deps(&path, &source),
                Some("py") => extract_python_deps(&path, project_prefix, &source),
                Some("js" | "mjs" | "cjs" | "ts" | "mts") => extract_js_deps(&path, &source),
                _ => continue,
            };
            for dep in deps {
                if !frozen.contains_key(&dep)
                    && is_within_write_scope(&dep, &write_scope)
                    && !runner_config(&dep)
                    && !baseline_file(&dep, "")
                {
                    continue;
                }
                if let Some(dep_oid) = blobs.get(&dep) {
                    frozen.insert(dep.clone(), dep_oid.clone());
                    if !visited.contains(&dep) && is_scannable_test_source(&dep, langs) {
                        queue.push(dep);
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn freeze_cargo_targets(
    repo: &Path,
    base: &CommitOid,
    check: &TestCheck,
    targets: &[Option<String>],
    write_scope: &[String],
    frozen: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let external: Vec<&String> = check
        .targets
        .iter()
        .zip(targets.iter())
        .filter(|(spec, _)| spec.as_str() != "lib")
        .filter_map(|(_, path)| path.as_ref())
        .collect();
    if external.is_empty() {
        return Ok(());
    }
    let blobs = tracked_blobs(repo, base)?;
    let mut seeds = Vec::new();
    for path in external {
        let oid = blobs
            .get(path.as_str())
            .ok_or_else(|| format!("baseline test input is not a tracked file: {path}"))?;
        frozen.insert(path.clone(), oid.clone());
        seeds.push(path.clone());
    }
    let project = check.project_dir.trim_end_matches('/');
    let prefixes = if project == "." {
        vec![]
    } else {
        vec![format!("{project}/")]
    };
    let langs = AllowedLanguages::from_checks(std::slice::from_ref(check));
    freeze_external_test_deps(repo, &blobs, &prefixes, write_scope, langs, seeds, frozen)?;
    Ok(())
}

pub(crate) fn freeze_runner_configs(
    repo: &Path,
    base: &CommitOid,
    projects: &[&str],
) -> Result<BTreeMap<String, String>, String> {
    let mut frozen = BTreeMap::new();
    for (path, oid) in tracked_blobs(repo, base)? {
        if projects
            .iter()
            .any(|project| relevant_config(&path, project))
        {
            frozen.insert(path, oid);
        }
    }
    Ok(frozen)
}

pub fn validate_baseline(
    repo: &Path,
    candidate: &CommitOid,
    frozen: &BTreeMap<String, String>,
) -> Result<(), String> {
    if frozen.is_empty() {
        return Ok(());
    }
    let blobs = tracked_blobs(repo, candidate)?;
    for (path, expected) in frozen {
        if blobs.get(path) != Some(expected) {
            return Err(format!("required baseline test/config changed or deleted: {path}; embedded mutable tests are unsupported, add separate test artifacts"));
        }
    }
    Ok(())
}

pub fn validate_added_runner_configs(
    repo: &Path,
    base: &CommitOid,
    candidate: &CommitOid,
    checks: &[TestCheck],
) -> Result<(), String> {
    let projects: Vec<_> = checks
        .iter()
        .map(|check| check.project_dir.as_str())
        .collect();
    validate_added_configs(repo, base, candidate, &projects, &BTreeSet::new())
}

pub(crate) fn validate_added_configs(
    repo: &Path,
    base: &CommitOid,
    candidate: &CommitOid,
    projects: &[&str],
    authoritative: &BTreeSet<String>,
) -> Result<(), String> {
    let existing: BTreeSet<_> = tracked(repo, base)?.into_iter().collect();
    for path in tracked(repo, candidate)? {
        if !existing.contains(&path)
            && !authoritative.contains(&path)
            && projects
                .iter()
                .any(|project| relevant_config(&path, project))
        {
            return Err(format!(
                "candidate added executable runner configuration/setup/hook: {path}"
            ));
        }
    }
    Ok(())
}

pub(crate) fn baseline_cargo_targets(
    context: &CheckContext<'_>,
    check: &TestCheck,
) -> Result<Vec<Option<String>>, String> {
    let project = context
        .checkout
        .join(check.project_dir.trim_end_matches('/'));
    if !project.join("Cargo.toml").is_file() {
        return Ok(vec![None; check.targets.len()]);
    }
    let project = inside(context.checkout, &check.project_dir, true)?;
    resolve_cargo_targets(context.checkout, &project, &check.targets).map(|targets| targets.paths)
}

pub(super) struct CargoTargets {
    pub(super) package: String,
    pub(super) paths: Vec<Option<String>>,
}

pub(super) fn resolve_cargo_targets(
    checkout: &Path,
    project: &Path,
    targets: &[String],
) -> Result<CargoTargets, String> {
    let reject = |reason: &str| format!("Cargo test manifest rejected: {reason}");
    let root = checkout.canonicalize().map_err(|e| e.to_string())?;
    let manifest = inside(project, "Cargo.toml", false)?;
    let config = fs::read_to_string(manifest)
        .map_err(|error| reject(&error.to_string()))?
        .parse::<toml::Table>()
        .map_err(|error| reject(&error.to_string()))?;
    let package = config
        .get("package")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| reject("Cargo test checks require a package manifest"))?
        .get("name")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| reject("Cargo package name must be a string"))?
        .to_owned();

    let test_entries = match config.get("test") {
        Some(value) => value
            .as_array()
            .ok_or_else(|| reject("Cargo test targets must be an array of tables"))?
            .as_slice(),
        None => &[],
    };
    let paths = targets
        .iter()
        .map(|target| {
            let (entry, mut candidates) = if target == "lib" {
                (config.get("lib"), vec!["src/lib.rs".to_owned()])
            } else {
                let name = target.strip_prefix("test:").unwrap_or(target);
                let mut entries = test_entries
                    .iter()
                    .filter(|entry| entry.get("name").and_then(toml::Value::as_str) == Some(name));
                let entry = entries.next();
                if entries.next().is_some() {
                    return Err(reject(&format!("ambiguous test target: {target}")));
                }
                (
                    entry,
                    vec![format!("tests/{name}.rs"), format!("tests/{name}/main.rs")],
                )
            };
            if let Some(entry) = entry {
                let entry = entry
                    .as_table()
                    .ok_or_else(|| reject(&format!("Cargo target must be a table: {target}")))?;
                if entry
                    .get("harness")
                    .is_some_and(|value| value.as_bool() != Some(true))
                {
                    return Err(reject(&format!(
                        "custom Cargo test harness is unsupported: {target}"
                    )));
                }
                if let Some(path) = entry.get("path") {
                    candidates = vec![path
                        .as_str()
                        .ok_or_else(|| {
                            reject(&format!("Cargo target path must be a string: {target}"))
                        })?
                        .to_owned()];
                }
            }

            let Some(path) = candidates
                .into_iter()
                .map(|path| project.join(path))
                .find(|path| path.is_file())
            else {
                return Ok(None);
            };
            let resolved = path.canonicalize().map_err(|e| e.to_string())?;
            let relative = resolved
                .strip_prefix(&root)
                .map_err(|_| "Cargo test target escapes checkout")?;
            let text = relative
                .to_str()
                .ok_or("non-UTF-8 Cargo target")?
                .replace('\\', "/");
            RelPath::parse(&text).map_err(|e| e.to_string())?;
            Ok(Some(text))
        })
        .collect::<Result<_, String>>()?;
    Ok(CargoTargets { package, paths })
}
