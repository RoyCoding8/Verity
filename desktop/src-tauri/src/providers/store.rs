use super::model_scan::models_url_for;
use super::{VERITY_PI_EXTENSION_FILENAME, VERITY_PI_EXTENSION_SOURCE};
use crate::fs_util::{atomic_write_bytes, default_verity_home};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use verity_core::provider::{
    provider_env_key_name, validate_external_sign_in_url, validate_provider_url,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderApi {
    OpenAiCompletions,
    OpenAiResponses,
    AnthropicMessages,
    GoogleGenerativeAi,
}

#[derive(Clone, PartialEq, Eq)]
pub struct StoredProviderProfile {
    pub id: String,
    pub name: String,
    pub api: ProviderApi,
    pub base_url: String,
    pub sign_in_url: Option<String>,
    pub models: Vec<String>,
    pub api_key: Option<String>,
}

impl fmt::Debug for StoredProviderProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredProviderProfile")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("api", &self.api)
            .field("base_url", &self.base_url)
            .field("sign_in_url", &self.sign_in_url)
            .field("models", &self.models)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicProviderProfile {
    pub id: String,
    pub name: String,
    pub api: String,
    pub base_url: String,
    pub sign_in_url: Option<String>,
    pub models: Vec<String>,
    pub has_api_key: bool,
}

impl From<&StoredProviderProfile> for PublicProviderProfile {
    fn from(profile: &StoredProviderProfile) -> Self {
        Self {
            id: profile.id.clone(),
            name: profile.name.clone(),
            api: provider_api_str(profile.api).to_string(),
            base_url: profile.base_url.clone(),
            sign_in_url: profile.sign_in_url.clone(),
            models: profile.models.clone(),
            has_api_key: profile
                .api_key
                .as_deref()
                .is_some_and(|key| !key.is_empty()),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProviderProfileInput {
    pub id: String,
    pub name: String,
    pub api: String,
    pub base_url: String,
    #[serde(default)]
    pub sign_in_url: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub api_key: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct ProviderModelScanInput {
    pub provider_id: Option<String>,
    pub api: String,
    pub base_url: String,
    pub api_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProviderStore {
    pub profiles: Vec<StoredProviderProfile>,
}

pub fn provider_api_str(api: ProviderApi) -> &'static str {
    match api {
        ProviderApi::OpenAiCompletions => "openai-completions",
        ProviderApi::OpenAiResponses => "openai-responses",
        ProviderApi::AnthropicMessages => "anthropic-messages",
        ProviderApi::GoogleGenerativeAi => "google-generative-ai",
    }
}

pub fn parse_provider_api(raw: &str) -> Result<ProviderApi, String> {
    match raw {
        "openai-completions" => Ok(ProviderApi::OpenAiCompletions),
        "openai-responses" => Ok(ProviderApi::OpenAiResponses),
        "anthropic-messages" => Ok(ProviderApi::AnthropicMessages),
        "google-generative-ai" => Ok(ProviderApi::GoogleGenerativeAi),
        other => Err(format!(
            "unsupported provider api '{}' (expected openai-completions, openai-responses, anthropic-messages, or google-generative-ai)",
            other
        )),
    }
}

pub fn validate_provider_id(raw: &str) -> Result<String, String> {
    verity_core::provider::validate_provider_id(raw).map_err(|e| e.to_string())
}

pub fn normalize_provider_base_url(api: ProviderApi, raw: &str) -> String {
    if api != ProviderApi::AnthropicMessages {
        return raw.to_string();
    }
    let Ok(mut url) = reqwest::Url::parse(raw) else {
        return raw.to_string();
    };
    let trimmed = url.path().trim_end_matches('/');
    let Some(prefix) = trimmed.strip_suffix("/v1") else {
        return raw.to_string();
    };
    let normalized_path = prefix.trim_end_matches('/').to_string();
    url.set_path(&normalized_path);
    if url.query().is_none() && url.fragment().is_none() {
        url.as_str().trim_end_matches('/').to_string()
    } else {
        url.into()
    }
}

pub fn default_store_path() -> PathBuf {
    default_verity_home().join("providers.json")
}

pub fn default_pi_extension_path() -> PathBuf {
    default_verity_home()
        .join("extensions")
        .join(VERITY_PI_EXTENSION_FILENAME)
}

pub fn ensure_verity_pi_extension_at(path: &Path) -> Result<PathBuf, String> {
    if let Ok(existing) = fs::read(path) {
        if existing == VERITY_PI_EXTENSION_SOURCE.as_bytes() {
            return Ok(path.to_path_buf());
        }
    }

    atomic_write_bytes(path, VERITY_PI_EXTENSION_SOURCE.as_bytes(), false)?;
    Ok(path.to_path_buf())
}

pub fn ensure_verity_pi_extension_path() -> Result<PathBuf, String> {
    ensure_verity_pi_extension_at(&default_pi_extension_path())
}

fn validate_optional_sign_in_url(raw: Option<String>) -> Result<Option<String>, String> {
    match raw {
        None => Ok(None),
        Some(url) if url.is_empty() => Ok(None),
        Some(url) => {
            validate_external_sign_in_url(&url).map_err(|e| e.to_string())?;
            Ok(Some(url))
        }
    }
}

fn sanitize_models(models: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for m in models {
        let trimmed = m.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

#[derive(Deserialize)]
struct RawProviderStore {
    profiles: Vec<RawProviderProfile>,
}

#[derive(Deserialize)]
struct RawProviderProfile {
    id: String,
    name: String,
    api: String,
    base_url: String,
    #[serde(default)]
    sign_in_url: Option<String>,
    #[serde(default)]
    models: Option<Vec<String>>,
    #[serde(default)]
    api_key: Option<String>,
}

#[derive(Serialize)]
struct SerializedProviderStore<'a> {
    version: u32,
    profiles: Vec<SerializedProviderProfile<'a>>,
}

#[derive(Serialize)]
struct SerializedProviderProfile<'a> {
    id: &'a str,
    name: &'a str,
    api: &'static str,
    base_url: &'a str,
    sign_in_url: Option<&'a str>,
    models: &'a [String],
    api_key: Option<&'a str>,
}

#[derive(Serialize)]
struct PiProviderEnvEntry<'a> {
    id: &'a str,
    name: &'a str,
    api: &'static str,
    base_url: &'a str,
    models: &'a [String],
    api_key_env: Option<String>,
}

impl ProviderStore {
    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => {
                return Err(format!(
                    "failed to read provider store {}: {}",
                    path.display(),
                    err
                ))
            }
        };
        Self::from_json(&raw)
    }

    pub fn from_json(raw: &str) -> Result<Self, String> {
        let parsed: RawProviderStore =
            serde_json::from_str(raw).map_err(|e| format!("invalid provider store json: {}", e))?;

        let mut profiles: Vec<StoredProviderProfile> = Vec::with_capacity(parsed.profiles.len());
        for item in parsed.profiles {
            let id = validate_provider_id(&item.id)?;
            if profiles.iter().any(|existing| existing.id == id) {
                return Err(format!(
                    "provider store contains duplicate provider id '{}'",
                    id
                ));
            }
            let env_key = provider_env_key_name(&id);
            if let Some(conflict) = profiles
                .iter()
                .find(|existing| provider_env_key_name(&existing.id) == env_key)
            {
                return Err(format!(
                    "provider id '{}' collides with existing provider '{}' environment key '{}'",
                    id, conflict.id, env_key
                ));
            }
            let name = item.name.trim().to_string();
            if name.is_empty() {
                return Err(format!("provider '{}' has empty name", id));
            }
            let api = parse_provider_api(&item.api)?;
            validate_provider_url(&item.base_url).map_err(|e| e.to_string())?;
            let base_url = normalize_provider_base_url(api, &item.base_url);
            let sign_in_url = validate_optional_sign_in_url(item.sign_in_url)?;
            let models = sanitize_models(item.models.unwrap_or_default());
            let api_key = item.api_key.filter(|k| !k.is_empty());

            profiles.push(StoredProviderProfile {
                id,
                name,
                api,
                base_url,
                sign_in_url,
                models,
                api_key,
            });
        }

        profiles.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Self { profiles })
    }

    pub fn to_json(&self) -> String {
        let store = SerializedProviderStore {
            version: 1,
            profiles: self
                .profiles
                .iter()
                .map(|p| SerializedProviderProfile {
                    id: &p.id,
                    name: &p.name,
                    api: provider_api_str(p.api),
                    base_url: &p.base_url,
                    sign_in_url: p.sign_in_url.as_deref(),
                    models: &p.models,
                    api_key: p.api_key.as_deref().filter(|k| !k.is_empty()),
                })
                .collect(),
        };
        serde_json::to_string(&store).expect("serializing provider store should not fail")
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        let payload = self.to_json();
        atomic_write_bytes(path, payload.as_bytes(), true)
    }

    pub fn public_profiles(&self) -> Vec<PublicProviderProfile> {
        self.profiles
            .iter()
            .map(PublicProviderProfile::from)
            .collect()
    }

    pub(super) fn saved_key_for(
        &self,
        id: &str,
        api: ProviderApi,
        url: &reqwest::Url,
    ) -> Option<String> {
        self.profiles
            .iter()
            .find(|profile| {
                profile.id == id
                    && profile.api == api
                    && models_url_for(profile.api, &profile.base_url).ok().as_ref() == Some(url)
            })
            .and_then(|profile| profile.api_key.clone())
    }

    pub fn upsert(&mut self, input: ProviderProfileInput) -> Result<PublicProviderProfile, String> {
        let id = validate_provider_id(&input.id)?;
        let env_key = provider_env_key_name(&id);
        if let Some(conflict) = self
            .profiles
            .iter()
            .find(|p| p.id != id && provider_env_key_name(&p.id) == env_key)
        {
            return Err(format!(
                "provider id '{}' collides with existing provider '{}' environment key '{}'",
                id, conflict.id, env_key
            ));
        }

        let name = input.name.trim().to_string();
        if name.is_empty() {
            return Err("provider name cannot be empty".to_string());
        }
        let api = parse_provider_api(&input.api)?;
        validate_provider_url(&input.base_url).map_err(|e| e.to_string())?;
        let base_url = normalize_provider_base_url(api, &input.base_url);
        let sign_in_url = validate_optional_sign_in_url(input.sign_in_url)?;
        let models = sanitize_models(input.models);

        let api_key = match input.api_key {
            Some(k) if k.is_empty() => None,
            Some(k) => Some(k),
            None => models_url_for(api, &base_url)
                .ok()
                .and_then(|url| self.saved_key_for(&id, api, &url)),
        };

        let profile = StoredProviderProfile {
            id: id.clone(),
            name,
            api,
            base_url,
            sign_in_url,
            models,
            api_key,
        };

        let public = PublicProviderProfile::from(&profile);
        if let Some(slot) = self.profiles.iter_mut().find(|p| p.id == id) {
            *slot = profile;
        } else {
            self.profiles.push(profile);
            self.profiles.sort_by(|a, b| a.id.cmp(&b.id));
        }

        Ok(public)
    }

    pub fn remove(&mut self, id: &str) -> Result<bool, String> {
        let id = validate_provider_id(id)?;
        let before = self.profiles.len();
        self.profiles.retain(|p| p.id != id);
        Ok(self.profiles.len() < before)
    }
}

pub fn build_pi_provider_env(store: &ProviderStore) -> Vec<(String, String)> {
    let mut env_pairs = Vec::new();
    let mut metadata = Vec::with_capacity(store.profiles.len());

    for profile in &store.profiles {
        let key_env = provider_env_key_name(&profile.id);
        let api_key_env = match profile.api_key.as_deref() {
            Some(key) if !key.is_empty() => {
                env_pairs.push((key_env.clone(), key.to_string()));
                Some(key_env)
            }
            _ => None,
        };
        metadata.push(PiProviderEnvEntry {
            id: &profile.id,
            name: &profile.name,
            api: provider_api_str(profile.api),
            base_url: &profile.base_url,
            models: &profile.models,
            api_key_env,
        });
    }

    let mut out = Vec::with_capacity(env_pairs.len() + 1);
    out.push((
        "VERITY_DESKTOP_PROVIDERS".to_string(),
        serde_json::to_string(&metadata).expect("serializing provider env should not fail"),
    ));
    out.extend(env_pairs);
    out
}
