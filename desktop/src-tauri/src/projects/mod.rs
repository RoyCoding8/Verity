mod registry;
mod scanner;

pub use crate::fs_util::default_verity_home;
pub(crate) use registry::try_load_archived_session_ids_from;
pub use registry::{
    default_projects_store_path, default_session_meta_path, delete_session_file_with_root,
    derive_project_id, load_archived_session_ids_from, load_or_init_projects,
    normalize_project_path, project_from_path, set_session_archived_at, validate_project_dir,
    PiProject, PiSessionSummary, ProjectRegistry, SessionMetaStore,
};
pub use scanner::{
    default_pi_sessions_root, encode_pi_session_dir_name, merge_live_and_disk_sessions,
    merge_live_sessions_and_disk, parse_jsonl_session_file, scan_project_sessions_with_archived,
    scan_project_sessions_with_root_and_archived,
};
