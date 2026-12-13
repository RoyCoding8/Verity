mod model_scan;
mod store;

pub use store::*;
pub use verity_core::provider::provider_env_key_name;

use crate::fs_util::acquire_store_lock;
use crate::pi_ipc::run_blocking;
use model_scan::scan_models_at;
#[cfg(test)]
use model_scan::{models_url, MODEL_SCAN_BODY_LIMIT};
#[cfg(test)]
use std::fs;
use std::sync::Mutex;
use std::time::Duration;

static STORE_WRITE_LOCK: Mutex<()> = Mutex::new(());

pub const VERITY_PI_EXTENSION_FILENAME: &str = "verity-extension.ts";
pub const VERITY_PI_EXTENSION_SOURCE: &str = include_str!("../../resources/verity-extension.ts");

#[tauri::command]
pub async fn scan_provider_models(input: ProviderModelScanInput) -> Result<Vec<String>, String> {
    run_blocking(move || scan_models_at(&default_store_path(), input, Duration::from_secs(10)))
        .await
}

#[tauri::command]
pub async fn list_providers() -> Result<Vec<PublicProviderProfile>, String> {
    run_blocking(|| {
        let _guard = STORE_WRITE_LOCK
            .lock()
            .expect("provider store lock poisoned");
        let store = ProviderStore::load(&default_store_path())?;
        Ok(store.public_profiles())
    })
    .await
}

#[tauri::command]
pub async fn upsert_provider(
    state: tauri::State<'_, crate::pi_ipc::PiAppState>,
    input: ProviderProfileInput,
) -> Result<PublicProviderProfile, String> {
    let app_state = state.inner().clone();
    run_blocking(move || {
        let public = {
            let _guard = STORE_WRITE_LOCK
                .lock()
                .expect("provider store lock poisoned");
            let path = default_store_path();
            let _file_lock = acquire_store_lock(&path)?;
            let mut store = ProviderStore::load(&path)?;
            let public = store.upsert(input)?;
            store.save_atomic(&path)?;
            public
        };
        app_state.notify_providers_changed();
        Ok(public)
    })
    .await
}

#[tauri::command]
pub async fn delete_provider(
    state: tauri::State<'_, crate::pi_ipc::PiAppState>,
    id: String,
) -> Result<bool, String> {
    let app_state = state.inner().clone();
    run_blocking(move || {
        let removed = {
            let _guard = STORE_WRITE_LOCK
                .lock()
                .expect("provider store lock poisoned");
            let path = default_store_path();
            let _file_lock = acquire_store_lock(&path)?;
            let mut store = ProviderStore::load(&path)?;
            let removed = store.remove(&id)?;
            if removed {
                store.save_atomic(&path)?;
            }
            removed
        };
        if removed {
            app_state.notify_providers_changed();
        }
        Ok(removed)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_util::unique_temp_dir;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use verity_core::json::{parse_json, JsonValue};

    fn profile_input(
        id: &str,
        name: &str,
        api: &str,
        base_url: &str,
        models: &[&str],
        api_key: Option<&str>,
    ) -> ProviderProfileInput {
        ProviderProfileInput {
            id: id.to_string(),
            name: name.to_string(),
            api: api.to_string(),
            base_url: base_url.to_string(),
            sign_in_url: None,
            models: models.iter().map(|m| (*m).to_string()).collect(),
            model_overrides: None,
            api_key: api_key.map(str::to_string),
        }
    }

    fn catalog_server(
        body: String,
        status: &str,
        delay: Duration,
    ) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let status = status.to_string();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            thread::sleep(delay);
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            String::from_utf8(request).unwrap().to_lowercase()
        });
        (base, handle)
    }

    #[test]
    fn model_scan_http_paths_credentials_and_storage_are_independent() {
        let dir = unique_temp_dir("scan");
        let path = dir.join("providers.json");
        for (suffix, expected_path, api, supplied, matched, expected_key) in [
            (
                "",
                "/v1/models",
                "openai-completions",
                None,
                true,
                Some("saved-secret"),
            ),
            (
                "/v1/",
                "/v1/models",
                "openai-responses",
                Some("override-secret"),
                true,
                Some("override-secret"),
            ),
            (
                "/deployment/api/v1",
                "/deployment/api/v1/models",
                "openai-completions",
                Some(""),
                true,
                None,
            ),
            (
                "/proxy",
                "/proxy/models",
                "openai-completions",
                None,
                false,
                None,
            ),
            (
                "/v1",
                "/v1/models",
                "anthropic-messages",
                Some("anthropic-secret"),
                true,
                Some("anthropic-secret"),
            ),
        ] {
            let (base, server) = catalog_server(
                r#"{"data":[{"id":" z "},{"id":"a"},{"id":"z"},{"id":" "}]}"#.to_string(),
                "200 OK",
                Duration::ZERO,
            );
            let base_url = format!("{base}{suffix}");
            let stored_url = if matched {
                base_url.clone()
            } else {
                format!("{base}/other")
            };
            let mut store = ProviderStore::default();
            store
                .upsert(profile_input(
                    "scan",
                    "Scan",
                    api,
                    &stored_url,
                    &["manual"],
                    Some("saved-secret"),
                ))
                .unwrap();
            store.save_atomic(&path).unwrap();
            let before = fs::read(&path).unwrap();
            let models = scan_models_at(
                &path,
                ProviderModelScanInput {
                    provider_id: Some("scan".into()),
                    api: api.into(),
                    base_url,
                    api_key: supplied.map(str::to_string),
                },
                Duration::from_secs(2),
            )
            .unwrap();
            assert_eq!(models, ["a", "z"]);
            assert_eq!(fs::read(&path).unwrap(), before);
            let request = server.join().unwrap();
            assert!(
                request.starts_with(&format!("get {expected_path} http/1.1\r\n")),
                "{request}"
            );
            if api == "anthropic-messages" {
                assert!(request.contains("anthropic-version: 2023-06-01\r\n"));
                assert!(request.contains("x-api-key: anthropic-secret\r\n"));
                assert!(!request.contains("authorization:"));
            } else if let Some(key) = expected_key {
                assert!(request.contains(&format!("authorization: bearer {key}\r\n")));
            } else {
                assert!(!request.contains("authorization:"));
                assert!(!request.contains("saved-secret"));
            }
        }
        for (id, api) in [
            (None, "openai-completions"),
            (Some("different"), "openai-completions"),
            (Some("scan"), "openai-responses"),
        ] {
            let (base, server) = catalog_server("{\"data\":[]}".into(), "200 OK", Duration::ZERO);
            let mut store = ProviderStore::default();
            store
                .upsert(profile_input(
                    "scan",
                    "Scan",
                    "openai-completions",
                    &base,
                    &[],
                    Some("saved-secret"),
                ))
                .unwrap();
            store.save_atomic(&path).unwrap();
            assert!(scan_models_at(
                &path,
                ProviderModelScanInput {
                    provider_id: id.map(str::to_string),
                    api: api.into(),
                    base_url: base,
                    api_key: None,
                },
                Duration::from_secs(2),
            )
            .unwrap()
            .is_empty());
            assert!(!server.join().unwrap().contains("saved-secret"));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn model_scan_rejects_bad_catalogs_redirects_and_excessive_responses() {
        let dir = unique_temp_dir("scan-errors");
        let path = dir.join("absent.json");
        let oversized = "x".repeat(MODEL_SCAN_BODY_LIMIT as usize + 1);
        for (body, status, delay, expected) in [
            (
                "not-json",
                "200 OK",
                Duration::ZERO,
                "Invalid model catalog",
            ),
            ("{}", "200 OK", Duration::ZERO, "Invalid model catalog"),
            (
                "{\"data\":[{\"id\":3}]}",
                "200 OK",
                Duration::ZERO,
                "Invalid model catalog",
            ),
            (
                "{\"data\":null}",
                "200 OK",
                Duration::ZERO,
                "Invalid model catalog",
            ),
            (
                "secret-body",
                "401 Unauthorized",
                Duration::ZERO,
                "HTTP 401",
            ),
            (
                "secret-body",
                "302 Found\r\nLocation: http://127.0.0.1:1/secret-destination",
                Duration::ZERO,
                "HTTP 302",
            ),
            (oversized.as_str(), "200 OK", Duration::ZERO, "1 MiB"),
            (
                "{\"data\":[]}",
                "200 OK",
                Duration::from_millis(150),
                "timed out",
            ),
        ] {
            let (base, server) = catalog_server(body.to_string(), status, delay);
            let error = scan_models_at(
                &path,
                ProviderModelScanInput {
                    provider_id: None,
                    api: "openai-completions".into(),
                    base_url: base.clone(),
                    api_key: Some("request-secret".into()),
                },
                if delay.is_zero() {
                    Duration::from_secs(2)
                } else {
                    Duration::from_millis(75)
                },
            )
            .unwrap_err();
            assert!(error.contains(expected), "{error}");
            for forbidden in [
                "secret-body",
                "request-secret",
                base.as_str(),
                "secret-destination",
            ] {
                assert!(!error.contains(forbidden));
            }
            server.join().unwrap();
        }
        assert!(models_url("ftp://example.com/v1").is_err());
        let error = scan_models_at(
            &path,
            ProviderModelScanInput {
                provider_id: None,
                api: "google-generative-ai".into(),
                base_url: "https://generativelanguage.googleapis.com/v1beta".into(),
                api_key: None,
            },
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(error.contains("not supported"));
        assert!(!path.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn upsert_applies_key_edits_for_the_selected_endpoint_and_api() {
        let base_url = "https://provider.example.com/v1";
        let api = "openai-completions";
        let new_url = "https://other.example.com/v1";
        let initial = profile_input(
            "provider",
            "Provider",
            api,
            base_url,
            &[],
            Some("original-key"),
        );

        for (case, url, api, key, expected) in [
            ("same endpoint", base_url, api, None, Some("original-key")),
            ("changed URL", new_url, api, None, None),
            ("changed API", base_url, "openai-responses", None, None),
            (
                "replacement key",
                new_url,
                api,
                Some("new-key"),
                Some("new-key"),
            ),
            (
                "equivalent URL",
                "https://PROVIDER.example.com/v1/",
                api,
                None,
                Some("original-key"),
            ),
            ("explicit clear", base_url, api, Some(""), None),
        ] {
            let mut store = ProviderStore::default();
            assert!(store.upsert(initial.clone()).unwrap().has_api_key);
            let public = store
                .upsert(ProviderProfileInput {
                    api: api.to_string(),
                    base_url: url.to_string(),
                    api_key: key.map(str::to_string),
                    ..initial.clone()
                })
                .unwrap();
            assert_eq!(store.profiles[0].api_key.as_deref(), expected, "{case}");
            assert_eq!(public.has_api_key, expected.is_some(), "{case}");
        }
    }

    #[test]
    fn atomic_persistence_enforces_0o600_and_roundtrips() {
        let dir = unique_temp_dir("atomic");
        let path = dir.join("providers.json");

        let mut store = ProviderStore::default();
        let mut first = profile_input(
            "local-vllm",
            "Local vLLM",
            "openai-completions",
            "http://127.0.0.1:8000/v1",
            &["qwen-2.5", "qwen-2.5"],
            Some("sk-super-secret-123"),
        );
        first.sign_in_url = Some("https://auth.example.com/login".to_string());
        first.model_overrides = Some(serde_json::from_value(serde_json::json!({
            "qwen-2.5": {"context_window": 1000000, "max_tokens": 65536, "reasoning": false, "image_input": false}
        })).unwrap());
        let pub_view = store.upsert(first).unwrap();
        assert!(pub_view.has_api_key);
        assert_eq!(pub_view.models, vec!["qwen-2.5"]);

        store.save_atomic(&path).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "provider store must have 0o600 permissions");
        }

        let mut updated = ProviderStore::load(&path).unwrap();
        assert_eq!(updated, store);
        let env: serde_json::Value =
            serde_json::from_str(&build_pi_provider_env(&updated)[0].1).unwrap();
        assert_eq!(
            env[0]["model_overrides"]["qwen-2.5"]["context_window"],
            1000000
        );
        assert_eq!(pub_view.model_overrides["qwen-2.5"].max_tokens, Some(65536));
        let preserved = updated
            .upsert(profile_input(
                "local-vllm",
                "Local vLLM",
                "openai-completions",
                "http://127.0.0.1:8000/v1",
                &["qwen-2.5"],
                None,
            ))
            .unwrap();
        assert_eq!(preserved.model_overrides, pub_view.model_overrides);
        let mut reset = profile_input(
            "local-vllm",
            "Local vLLM",
            "openai-completions",
            "http://127.0.0.1:8000/v1",
            &["qwen-2.5"],
            None,
        );
        reset.model_overrides = Some(Default::default());
        assert!(updated.upsert(reset).unwrap().model_overrides.is_empty());

        let pub2 = updated
            .upsert(profile_input(
                "local-vllm",
                "Local vLLM Renamed",
                "openai-completions",
                "http://127.0.0.1:8000/v1",
                &["qwen-3"],
                None,
            ))
            .unwrap();
        assert!(pub2.has_api_key);
        assert!(pub2.model_overrides.is_empty());
        updated.save_atomic(&path).unwrap();

        let reloaded2 = ProviderStore::load(&path).unwrap();
        assert_eq!(
            reloaded2.profiles[0].api_key.as_deref(),
            Some("sk-super-secret-123")
        );

        assert!(updated.remove("local-vllm").unwrap());
        assert!(!updated.remove("local-vllm").unwrap());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validates_provider_profiles_urls_and_uniqueness_on_upsert_and_load() {
        let mut store = ProviderStore::default();
        let google = store
            .upsert(profile_input(
                "my-gemini",
                "Google Gemini",
                "google-generative-ai",
                "https://generativelanguage.googleapis.com/v1beta",
                &["gemini-2.5-pro"],
                Some("gm-secret"),
            ))
            .unwrap();
        assert_eq!(google.api, "google-generative-ai");
        for settings in [
            serde_json::json!({"context_window": 0}),
            serde_json::json!({"max_tokens": 0}),
            serde_json::json!({"context_window": 8192, "max_tokens": 8193}),
            serde_json::json!({"context_window": -1}),
            serde_json::json!({"max_tokens": 1.5}),
            serde_json::json!({"context_window": 4294967296u64}),
            serde_json::json!({"reasoning": "yes"}),
            serde_json::json!({"contextWindow": 1000000}),
        ] {
            let raw = serde_json::json!({"profiles": [{
                "id": "limits", "name": "Limits", "api": "openai-completions", "base_url": "http://localhost:1/v1",
                "models": ["model"], "model_overrides": {"model": settings.clone()}
            }]});
            assert!(
                ProviderStore::from_json(&raw.to_string()).is_err(),
                "{settings}"
            );
            let input = serde_json::from_value::<ProviderProfileInput>(raw["profiles"][0].clone());
            assert!(
                input
                    .and_then(|input| store.upsert(input).map_err(serde::de::Error::custom))
                    .is_err(),
                "{settings}"
            );
        }
        let mut unknown = profile_input(
            "limits",
            "Limits",
            "openai-completions",
            "http://localhost:1",
            &["model"],
            None,
        );
        unknown.model_overrides = Some(
            serde_json::from_value(serde_json::json!({"other": {"context_window": 8192}})).unwrap(),
        );
        assert!(store.upsert(unknown).unwrap_err().contains("unknown model"));

        for (id, base_url, sign_in_url, expected) in [
            (
                "my_gemini",
                "https://generativelanguage.googleapis.com/v1beta",
                None,
                "collides",
            ),
            ("bad-url", "ftp://example.com/v1", None, "http"),
            (
                "bad-signin",
                "https://api.anthropic.com/v1",
                Some("http://auth.example.com/login"),
                "https://",
            ),
        ] {
            let mut input = profile_input(id, id, "google-generative-ai", base_url, &[], None);
            input.sign_in_url = sign_in_url.map(str::to_string);
            let err = store.upsert(input).unwrap_err();
            assert!(err.contains(expected), "{id}: {err}");
        }

        for (json, expected) in [
            (
                r#"{"version":1,"profiles":[
                    {"id":"alpha","name":"A1","api":"openai-completions","base_url":"https://a.example.com/v1"},
                    {"id":"alpha","name":"A2","api":"openai-completions","base_url":"https://b.example.com/v1"}
                ]}"#,
                "duplicate",
            ),
            (
                r#"{"version":1,"profiles":[
                    {"id":"my-gemini","name":"G1","api":"google-generative-ai","base_url":"https://a.example.com/v1"},
                    {"id":"my_gemini","name":"G2","api":"google-generative-ai","base_url":"https://b.example.com/v1"}
                ]}"#,
                "collides",
            ),
        ] {
            let err = ProviderStore::from_json(json).unwrap_err();
            assert!(err.contains(expected), "{err}");
        }
    }

    #[test]
    fn public_profile_and_debug_redact_secrets_and_env_injects_strictly() {
        let mut store = ProviderStore::default();
        let secret = "sk-live-secret-do-not-leak-999";

        store
            .upsert(profile_input(
                "my-anthropic",
                "Anthropic Proxy",
                "anthropic-messages",
                "https://proxy.example.com/v1",
                &["claude-sonnet"],
                Some(secret),
            ))
            .unwrap();
        store
            .upsert(profile_input(
                "ollama",
                "Ollama",
                "openai-completions",
                "http://localhost:11434/v1",
                &["llama3"],
                None,
            ))
            .unwrap();

        let stored_with_key = format!("{:?}", store.profiles[0]);
        assert!(stored_with_key.contains("[REDACTED]"), "{stored_with_key}");
        assert!(!stored_with_key.contains(secret), "{stored_with_key}");
        let stored_without_key = format!("{:?}", store.profiles[1]);
        assert!(
            stored_without_key.contains("api_key: None"),
            "{stored_without_key}"
        );

        let public = store.public_profiles();
        assert_eq!(public.len(), 2);
        let debug_repr = format!("{:?}", public);
        assert!(!debug_repr.contains(secret));
        assert!(
            public
                .iter()
                .find(|p| p.id == "my-anthropic")
                .unwrap()
                .has_api_key
        );
        assert!(
            !public
                .iter()
                .find(|p| p.id == "ollama")
                .unwrap()
                .has_api_key
        );

        let env = build_pi_provider_env(&store);
        assert_eq!(env[0].0, "VERITY_DESKTOP_PROVIDERS");
        assert!(
            !env[0].1.contains(secret),
            "VERITY_DESKTOP_PROVIDERS JSON must never contain raw api_key"
        );

        let parsed = parse_json(&env[0].1).unwrap();
        let arr = parsed.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        let anth = arr
            .iter()
            .find(|v| v.get("id").and_then(JsonValue::as_str) == Some("my-anthropic"))
            .unwrap();
        assert_eq!(
            anth.get("api_key_env").and_then(JsonValue::as_str),
            Some("VERITY_DESKTOP_KEY_MY_ANTHROPIC")
        );
        let ollama = arr
            .iter()
            .find(|v| v.get("id").and_then(JsonValue::as_str) == Some("ollama"))
            .unwrap();
        assert_eq!(ollama.get("api_key_env"), Some(&JsonValue::Null));

        assert!(env.contains(&(
            "VERITY_DESKTOP_KEY_MY_ANTHROPIC".to_string(),
            secret.to_string()
        )));
        assert!(!env.iter().any(|(k, _)| k == "VERITY_DESKTOP_KEY_OLLAMA"));
    }

    #[test]
    fn ensure_verity_pi_extension_is_idempotent_and_repairs_stale_content() {
        let dir = unique_temp_dir("pi-ext");
        let ext_path = dir.join("extensions").join(VERITY_PI_EXTENSION_FILENAME);

        let first = ensure_verity_pi_extension_at(&ext_path).unwrap();
        assert_eq!(first, ext_path);
        assert_eq!(
            fs::read_to_string(&ext_path).unwrap(),
            VERITY_PI_EXTENSION_SOURCE
        );

        let second = ensure_verity_pi_extension_at(&ext_path).unwrap();
        assert_eq!(second, ext_path);

        fs::write(&ext_path, "stale-content").unwrap();
        let repaired = ensure_verity_pi_extension_at(&ext_path).unwrap();
        assert_eq!(repaired, ext_path);
        assert_eq!(
            fs::read_to_string(&ext_path).unwrap(),
            VERITY_PI_EXTENSION_SOURCE
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn model_overrides_match_shared_parity_fixture() {
        const FIXTURE: &str = include_str!(
            "../../../../crates/verity-core/tests/fixtures/model-overrides-parity.json"
        );
        let parsed: serde_json::Value =
            serde_json::from_str(FIXTURE).expect("valid parity fixture json");
        let cases = parsed["cases"]
            .as_array()
            .expect("parity fixture must have cases array");
        assert!(!cases.is_empty());

        for case in cases {
            let name = case["name"].as_str().expect("case name");
            let valid = case["valid"].as_bool().expect("case valid flag");
            let mut profile = serde_json::Map::new();
            profile.insert("id".into(), serde_json::json!("parity"));
            profile.insert("name".into(), serde_json::json!("Parity"));
            profile.insert("api".into(), serde_json::json!("openai-completions"));
            profile.insert("base_url".into(), serde_json::json!("http://127.0.0.1:11434/v1"));
            profile.insert("models".into(), case["models"].clone());
            if let Some(overrides) = case.get("model_overrides") {
                profile.insert("model_overrides".into(), overrides.clone());
            }
            let profile_val = serde_json::Value::Object(profile);
            let raw_store = serde_json::json!({ "profiles": [profile_val.clone()] });

            let from_json = ProviderStore::from_json(&raw_store.to_string());
            let mut store = ProviderStore::default();
            let from_upsert = serde_json::from_value::<ProviderProfileInput>(profile_val)
                .map_err(|e| e.to_string())
                .and_then(|input| store.upsert(input));

            if valid {
                let loaded = from_json.unwrap_or_else(|e| panic!("{name}: from_json failed: {e}"));
                let upserted = from_upsert.unwrap_or_else(|e| panic!("{name}: upsert failed: {e}"));
                let expected = case["expected"]
                    .as_array()
                    .unwrap_or_else(|| panic!("{name}: missing expected array"));
                for model in expected {
                    let id = model["id"].as_str().expect("expected model id");
                    let loaded_ov = loaded.profiles[0].model_overrides.get(id);
                    let upserted_ov = upserted.model_overrides.get(id);
                    assert_eq!(loaded_ov, upserted_ov, "{name}: {id} load/upsert mismatch");
                    let context_window = loaded_ov.and_then(|o| o.context_window).unwrap_or(128000);
                    let max_tokens = loaded_ov
                        .and_then(|o| o.max_tokens)
                        .unwrap_or(16384.min(context_window));
                    let reasoning = loaded_ov.and_then(|o| o.reasoning).unwrap_or(true);
                    let image_input = loaded_ov.and_then(|o| o.image_input).unwrap_or(true);
                    assert_eq!(
                        u64::from(context_window),
                        model["context_window"].as_u64().unwrap(),
                        "{name}: {id} context_window"
                    );
                    assert_eq!(
                        u64::from(max_tokens),
                        model["max_tokens"].as_u64().unwrap(),
                        "{name}: {id} max_tokens"
                    );
                    assert_eq!(
                        reasoning,
                        model["reasoning"].as_bool().unwrap(),
                        "{name}: {id} reasoning"
                    );
                    assert_eq!(
                        image_input,
                        model["image_input"].as_bool().unwrap(),
                        "{name}: {id} image_input"
                    );
                }
            } else {
                assert!(
                    from_json.is_err(),
                    "{name}: expected from_json to reject invalid overrides"
                );
                assert!(
                    from_upsert.is_err(),
                    "{name}: expected upsert to reject invalid overrides"
                );
            }
        }
    }
}
