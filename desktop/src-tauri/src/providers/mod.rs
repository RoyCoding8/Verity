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
