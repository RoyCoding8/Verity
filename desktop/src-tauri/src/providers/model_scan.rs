use super::store::{parse_provider_api, ProviderApi, ProviderModelScanInput, ProviderStore};
use super::STORE_WRITE_LOCK;
use serde::Deserialize;
use std::io::Read;
use std::path::Path;
use std::time::Duration;
use verity_core::provider::validate_provider_url;

pub(super) const MODEL_SCAN_BODY_LIMIT: u64 = 1024 * 1024;

pub(super) fn models_url_for(api: ProviderApi, base_url: &str) -> Result<reqwest::Url, String> {
    validate_provider_url(base_url).map_err(|_| "Invalid provider base URL".to_string())?;
    let mut url =
        reqwest::Url::parse(base_url).map_err(|_| "Invalid provider base URL".to_string())?;
    let path = url.path().trim_end_matches('/');
    let path = if api == ProviderApi::AnthropicMessages {
        let prefix = path
            .strip_suffix("/v1")
            .unwrap_or(path)
            .trim_end_matches('/');
        if prefix.is_empty() {
            "/v1/models".to_string()
        } else {
            format!("{prefix}/v1/models")
        }
    } else if path.is_empty() {
        "/v1/models".to_string()
    } else {
        format!("{path}/models")
    };
    url.set_path(&path);
    Ok(url)
}

#[cfg(test)]
pub(super) fn models_url(base_url: &str) -> Result<reqwest::Url, String> {
    models_url_for(ProviderApi::OpenAiCompletions, base_url)
}

pub(super) fn scan_models_at(
    store_path: &Path,
    input: ProviderModelScanInput,
    timeout: Duration,
) -> Result<Vec<String>, String> {
    let api = parse_provider_api(&input.api).map_err(|_| "Unsupported provider API".to_string())?;
    if api == ProviderApi::GoogleGenerativeAi {
        return Err(
            "Model scanning is not supported for Google Generative AI; add model IDs manually"
                .to_string(),
        );
    }
    let url = models_url_for(api, &input.base_url)?;
    let key = match input.api_key {
        Some(key) => Some(key),
        None => match input.provider_id.as_deref() {
            None => None,
            Some(provider_id) => {
                let _guard = STORE_WRITE_LOCK
                    .lock()
                    .map_err(|_| "Provider store unavailable")?;
                let store = ProviderStore::load(store_path)
                    .map_err(|_| "Could not read saved provider credentials")?;
                store.saved_key_for(provider_id, api, &url)
            }
        },
    };
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|_| "Could not initialize model scan")?;
    let mut request = client.get(url);
    if api == ProviderApi::AnthropicMessages {
        request = request.header("anthropic-version", "2023-06-01");
        if let Some(key) = key.filter(|key| !key.is_empty()) {
            request = request.header("x-api-key", key);
        }
    } else if let Some(key) = key.filter(|key| !key.is_empty()) {
        request = request.bearer_auth(key);
    }
    let response = request.send().map_err(|error| {
        if error.is_timeout() {
            "Model scan timed out; try again"
        } else {
            "Could not connect to model catalog; check the endpoint and credentials"
        }
        .to_string()
    })?;
    if !response.status().is_success() {
        return Err(format!(
            "Model catalog returned HTTP {}; check the endpoint and credentials",
            response.status().as_u16()
        ));
    }
    let mut body = Vec::new();
    response
        .take(MODEL_SCAN_BODY_LIMIT + 1)
        .read_to_end(&mut body)
        .map_err(|_| "Could not read model catalog; try again")?;
    if body.len() as u64 > MODEL_SCAN_BODY_LIMIT {
        return Err("Model catalog exceeded the 1 MiB limit".to_string());
    }
    #[derive(Deserialize)]
    struct Catalog {
        data: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        id: String,
    }
    let catalog: Catalog = serde_json::from_slice(&body)
        .map_err(|_| "Invalid model catalog: expected data containing model IDs")?;
    let mut models: Vec<String> = catalog
        .data
        .into_iter()
        .map(|model| model.id.trim().to_string())
        .filter(|id| !id.is_empty())
        .collect();
    models.sort();
    models.dedup();
    Ok(models)
}
