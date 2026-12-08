use crate::fs_util::{atomic_write_bytes, read_json_or_default};
use crate::pi_ipc::run_blocking;
use crate::projects::validate_project_dir;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::Manager;

pub const DEFAULT_AUTO_BACKGROUND_AFTER_SECS: u64 = 120;
pub const MAX_AUTO_BACKGROUND_AFTER_SECS: u64 = 3600;
pub const DEFAULT_THINKING_DISPLAY_MODE: &str = "concise";
pub const UI_SETTINGS_FILENAME: &str = "ui-settings.json";

static UI_SETTINGS_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn default_auto_background_after_secs() -> u64 {
    DEFAULT_AUTO_BACKGROUND_AFTER_SECS
}

fn default_thinking_display_mode() -> String {
    DEFAULT_THINKING_DISPLAY_MODE.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UiSettings {
    #[serde(default = "default_auto_background_after_secs")]
    pub auto_background_after_secs: u64,
    #[serde(default = "default_thinking_display_mode")]
    pub thinking_display_mode: String,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            auto_background_after_secs: DEFAULT_AUTO_BACKGROUND_AFTER_SECS,
            thinking_display_mode: DEFAULT_THINKING_DISPLAY_MODE.to_string(),
        }
    }
}

impl UiSettings {
    pub fn normalized(self) -> Self {
        let auto_background_after_secs = self
            .auto_background_after_secs
            .clamp(0, MAX_AUTO_BACKGROUND_AFTER_SECS);
        let thinking_display_mode = match self
            .thinking_display_mode
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "verbose" => "verbose",
            _ => DEFAULT_THINKING_DISPLAY_MODE,
        }
        .to_string();
        Self {
            auto_background_after_secs,
            thinking_display_mode,
        }
    }
}

fn app_ui_settings_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("failed to resolve app config directory: {e}"))?;
    Ok(dir.join(UI_SETTINGS_FILENAME))
}

pub fn load_ui_settings_at(path: &Path) -> Result<UiSettings, String> {
    let settings: UiSettings = read_json_or_default(path, "UI settings")?;
    Ok(settings.normalized())
}

pub fn save_ui_settings_at(
    config_path: &Path,
    settings: UiSettings,
    project_path: Option<&str>,
) -> Result<UiSettings, String> {
    let normalized = settings.normalized();
    let payload = serde_json::to_vec_pretty(&normalized)
        .map_err(|e| format!("failed to serialize UI settings: {e}"))?;

    let mirror_path = project_path
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|raw| {
            validate_project_dir(Path::new(raw))
                .map(|dir| dir.join(".verity").join(UI_SETTINGS_FILENAME))
        })
        .transpose()?;

    let _guard = UI_SETTINGS_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let prior_mirror = match mirror_path.as_deref() {
        Some(path) => {
            let previous = std::fs::read(path).ok();
            atomic_write_bytes(path, &payload, false)?;
            Some((path, previous))
        }
        None => None,
    };

    if let Err(err) = atomic_write_bytes(config_path, &payload, false) {
        if let Some((path, previous)) = prior_mirror {
            match previous {
                Some(bytes) => {
                    let _ = atomic_write_bytes(path, &bytes, false);
                }
                None => {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        return Err(err);
    }

    Ok(normalized)
}

#[tauri::command]
pub async fn get_ui_settings(app: tauri::AppHandle) -> Result<UiSettings, String> {
    let config_path = app_ui_settings_path(&app)?;
    run_blocking(move || load_ui_settings_at(&config_path)).await
}

#[tauri::command]
pub async fn set_ui_settings(
    app: tauri::AppHandle,
    settings: UiSettings,
    project_path: Option<String>,
) -> Result<UiSettings, String> {
    let config_path = app_ui_settings_path(&app)?;
    run_blocking(move || save_ui_settings_at(&config_path, settings, project_path.as_deref())).await
}
