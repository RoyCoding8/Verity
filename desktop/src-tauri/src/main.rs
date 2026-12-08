#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use tauri::Manager;
use verity_desktop::mcp_servers;
use verity_desktop::pi_ipc::{self, PiAppState};
use verity_desktop::projects;
use verity_desktop::providers;
use verity_desktop::ui_settings;
use verity_desktop::verity_bridge;

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(PiAppState::new_default())
        .manage(verity_bridge::ActiveDelegations::default())
        .invoke_handler(tauri::generate_handler![
            ui_settings::get_ui_settings,
            ui_settings::set_ui_settings,
            projects::inspector::open_in_file_explorer,
            projects::inspector::git_repo_status,
            projects::inspector::git_init_repo,
            providers::list_providers,
            providers::scan_provider_models,
            providers::upsert_provider,
            providers::delete_provider,
            mcp_servers::list_mcp_servers,
            mcp_servers::upsert_mcp_server,
            mcp_servers::set_mcp_server_enabled,
            mcp_servers::delete_mcp_server,
            verity_bridge::list_run_log,
            verity_bridge::delegate_subagent,
            verity_bridge::cancel_delegation,
            verity_bridge::list_delegation_results,
            verity_bridge::list_tracked_delegations,
            verity_bridge::cleanup_delegation,
            verity_bridge::list_handoffs,
            verity_bridge::approve_and_merge_handoff,
            verity_bridge::verity_read_subagent_transcript,
            verity_bridge::verity_list_session_links,
            pi_ipc::pi_bootstrap,
            pi_ipc::pi_pick_project_folder,
            pi_ipc::pi_add_project,
            pi_ipc::pi_remove_project,
            pi_ipc::pi_switch_project,
            pi_ipc::pi_switch_session,
            pi_ipc::pi_new_session,
            pi_ipc::pi_set_session_name,
            pi_ipc::pi_archive_session,
            pi_ipc::pi_delete_session,
            pi_ipc::pi_get_tree,
            pi_ipc::pi_get_fork_messages,
            pi_ipc::pi_fork,
            pi_ipc::pi_clone,
            pi_ipc::pi_export_html,
            pi_ipc::pi_set_model,
            pi_ipc::pi_set_thinking_level,
            pi_ipc::pi_prompt,
            pi_ipc::pi_compact,
            pi_ipc::pi_steer,
            pi_ipc::pi_follow_up,
            pi_ipc::pi_clear_queue,
            pi_ipc::pi_abort,
            pi_ipc::pi_abort_retry,
            pi_ipc::pi_extension_ui_response,
            pi_ipc::pi_open_external_url,
            pi_ipc::pi_open_local_path,
            pi_ipc::pi_bash,
            pi_ipc::pi_abort_bash,
            pi_ipc::pi_get_session_stats,
            pi_ipc::pi_get_last_assistant_text,
            pi_ipc::pi_set_auto_compaction,
            pi_ipc::pi_set_auto_retry,
            pi_ipc::pi_set_steering_mode,
            pi_ipc::pi_set_follow_up_mode,
            pi_ipc::pi_cycle_model,
            pi_ipc::pi_cycle_thinking_level,
            pi_ipc::pi_revert_turn,
            pi_ipc::pi_redo_revert,
            pi_ipc::pi_discard_interrupted_restore,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Verity desktop");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::Exit = event {
            if let Some(active) = app_handle.try_state::<verity_bridge::ActiveDelegations>() {
                active.shutdown();
            }
            if let Some(state) = app_handle.try_state::<PiAppState>() {
                state.shutdown();
            }
        }
    });
}
