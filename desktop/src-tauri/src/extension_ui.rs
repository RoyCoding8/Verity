use crate::fs_util::opt_str;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use verity_core::extension_ui_core::{
    compute_deadline_ms, is_expired, parse_timeout_ms_f64, validate_dialog_answer_kind,
    DialogAnswerKind, DialogKindCore,
};
use verity_core::json::{to_json_string, JsonValue};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DialogId(String);

impl DialogId {
    pub fn parse(raw: impl Into<String>) -> Result<Self, ExtensionUiError> {
        let s = raw.into();
        if s.trim().is_empty() {
            return Err(ExtensionUiError::InvalidDialogId);
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DialogId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DialogKind {
    Select,
    Confirm,
    Input,
    Editor,
}

impl DialogKind {
    pub fn parse(raw: &str) -> Result<Self, ExtensionUiError> {
        match DialogKindCore::parse(raw) {
            Some(DialogKindCore::Select) => Ok(Self::Select),
            Some(DialogKindCore::Confirm) => Ok(Self::Confirm),
            Some(DialogKindCore::Input) => Ok(Self::Input),
            Some(DialogKindCore::Editor) => Ok(Self::Editor),
            None => Err(ExtensionUiError::UnsupportedKind(raw.to_string())),
        }
    }

    pub fn as_str(&self) -> &'static str {
        self.to_core().as_str()
    }

    fn to_core(self) -> DialogKindCore {
        match self {
            Self::Select => DialogKindCore::Select,
            Self::Confirm => DialogKindCore::Confirm,
            Self::Input => DialogKindCore::Input,
            Self::Editor => DialogKindCore::Editor,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDialog {
    pub id: DialogId,
    pub kind: DialogKind,
    pub title: Option<String>,
    pub message: Option<String>,
    pub placeholder: Option<String>,
    pub prefill: Option<String>,
    pub options: Vec<String>,
    pub timeout_ms: Option<u64>,
    pub deadline_ms: Option<u64>,
}

fn system_now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ExtensionUiAnswer {
    Cancelled,
    Confirmed(bool),
    Value(String),
}

impl ExtensionUiAnswer {
    fn answer_kind(&self) -> DialogAnswerKind {
        match self {
            Self::Cancelled => DialogAnswerKind::Cancelled,
            Self::Confirmed(_) => DialogAnswerKind::Confirmed,
            Self::Value(_) => DialogAnswerKind::Value,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionUiResponse {
    pub id: DialogId,
    pub answer: ExtensionUiAnswer,
}

impl ExtensionUiResponse {
    pub fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "type".to_string(),
            JsonValue::String("extension_ui_response".to_string()),
        );
        map.insert("id".to_string(), JsonValue::String(self.id.0.clone()));
        match &self.answer {
            ExtensionUiAnswer::Cancelled => {
                map.insert("cancelled".to_string(), JsonValue::Bool(true));
            }
            ExtensionUiAnswer::Confirmed(b) => {
                map.insert("confirmed".to_string(), JsonValue::Bool(*b));
            }
            ExtensionUiAnswer::Value(v) => {
                map.insert("value".to_string(), JsonValue::String(v.clone()));
            }
        }
        JsonValue::Object(map)
    }

    pub fn to_jsonl(&self) -> String {
        to_json_string(&self.to_json_value())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionUiError {
    InvalidDialogId,
    UnsupportedKind(String),
    DuplicateDialog(DialogId),
    UnknownDialog(DialogId),
    Expired(DialogId),
    InvalidAnswerForKind { id: DialogId, kind: DialogKind },
    InvalidSelection { id: DialogId, value: String },
}

impl fmt::Display for ExtensionUiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDialogId => write!(f, "extension ui dialog id must not be empty"),
            Self::UnsupportedKind(k) => write!(f, "unsupported extension ui dialog kind '{}'", k),
            Self::DuplicateDialog(id) => write!(f, "dialog '{}' is already open", id),
            Self::UnknownDialog(id) => write!(f, "dialog '{}' is not open", id),
            Self::Expired(id) => write!(f, "dialog '{}' has expired", id),
            Self::InvalidAnswerForKind { id, kind } => write!(
                f,
                "answer payload does not match dialog '{}' kind '{}'",
                id,
                kind.as_str()
            ),
            Self::InvalidSelection { id, value } => write!(
                f,
                "selection '{}' is not one of the allowed options for dialog '{}'",
                value, id
            ),
        }
    }
}

impl std::error::Error for ExtensionUiError {}

pub fn parse_extension_ui_request(val: &JsonValue) -> Result<PendingDialog, ExtensionUiError> {
    let raw_id = val
        .get("id")
        .and_then(JsonValue::as_str)
        .ok_or(ExtensionUiError::InvalidDialogId)?;
    let id = DialogId::parse(raw_id)?;

    let raw_kind = val
        .get("method")
        .or_else(|| val.get("kind"))
        .and_then(JsonValue::as_str)
        .ok_or_else(|| ExtensionUiError::UnsupportedKind("<missing>".to_string()))?;
    let kind = DialogKind::parse(raw_kind)?;

    let title = val
        .get("title")
        .and_then(JsonValue::as_str)
        .map(ToString::to_string);
    let message = opt_str(val, &["message", "description"]);
    let placeholder = opt_str(val, &["placeholder"]);
    let prefill = opt_str(
        val,
        &[
            "prefill",
            "defaultValue",
            "default_value",
            "initialValue",
            "initial_value",
        ],
    );

    let options = val
        .get("options")
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.as_str()
                        .map(ToString::to_string)
                        .or_else(|| {
                            item.get("value")
                                .and_then(JsonValue::as_str)
                                .map(ToString::to_string)
                        })
                        .or_else(|| {
                            item.get("label")
                                .and_then(JsonValue::as_str)
                                .map(ToString::to_string)
                        })
                })
                .collect()
        })
        .unwrap_or_default();

    let timeout_ms = val
        .get("timeout_ms")
        .or_else(|| val.get("timeoutMs"))
        .or_else(|| val.get("timeout"))
        .and_then(|v| match v {
            JsonValue::Number(n) => parse_timeout_ms_f64(*n),
            _ => None,
        });

    let deadline_ms = timeout_ms.and_then(|ms| compute_deadline_ms(system_now_epoch_ms(), ms));

    Ok(PendingDialog {
        id,
        kind,
        title,
        message,
        placeholder,
        prefill,
        options,
        timeout_ms,
        deadline_ms,
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionUiEffectPayload {
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub widget_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub widget_lines: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

pub fn parse_extension_ui_effect(val: &JsonValue) -> Option<ExtensionUiEffectPayload> {
    let raw_method = val
        .get("method")
        .or_else(|| val.get("kind"))
        .and_then(JsonValue::as_str)?;

    match raw_method {
        "notify" => Some(ExtensionUiEffectPayload {
            method: "notify".to_string(),
            message: opt_str(val, &["message", "text"]),
            notify_type: opt_str(val, &["notifyType", "notify_type", "level"]),
            title: opt_str(val, &["title"]),
            ..Default::default()
        }),
        "setStatus" | "set_status" => Some(ExtensionUiEffectPayload {
            method: raw_method.to_string(),
            status_key: opt_str(val, &["statusKey", "status_key", "key"]),
            status_text: opt_str(val, &["statusText", "status_text", "text", "value"]),
            ..Default::default()
        }),
        "setWidget" | "set_widget" => {
            let widget_lines = val
                .get("widgetLines")
                .or_else(|| val.get("widget_lines"))
                .or_else(|| val.get("lines"))
                .and_then(JsonValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect()
                });
            Some(ExtensionUiEffectPayload {
                method: raw_method.to_string(),
                widget_key: opt_str(val, &["widgetKey", "widget_key", "key"]),
                widget_lines,
                ..Default::default()
            })
        }
        "setTitle" | "set_title" => Some(ExtensionUiEffectPayload {
            method: raw_method.to_string(),
            title: opt_str(val, &["title", "value"]),
            ..Default::default()
        }),
        "set_editor_text" | "setEditorText" => Some(ExtensionUiEffectPayload {
            method: raw_method.to_string(),
            text: opt_str(val, &["text", "value"]),
            ..Default::default()
        }),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TrackedDialog {
    dialog: PendingDialog,
    deadline_ms: Option<u64>,
}

#[derive(Debug, Default)]
pub struct ExtensionUiTracker {
    epoch: Option<Instant>,
    open: BTreeMap<DialogId, TrackedDialog>,
}

impl ExtensionUiTracker {
    pub fn new() -> Self {
        Self::default()
    }

    fn now_ms(&mut self, now: Instant) -> u64 {
        let epoch = *self.epoch.get_or_insert(now);
        now.saturating_duration_since(epoch)
            .as_millis()
            .min(u64::MAX as u128) as u64
    }

    pub fn open_count(&self) -> usize {
        self.open.len()
    }

    pub fn get(&self, id: &DialogId) -> Option<&PendingDialog> {
        self.open.get(id).map(|entry| &entry.dialog)
    }

    pub fn remove(&mut self, id: &DialogId) -> Option<PendingDialog> {
        self.open.remove(id).map(|entry| entry.dialog)
    }

    pub fn register(
        &mut self,
        dialog: PendingDialog,
    ) -> Result<Vec<ExtensionUiResponse>, ExtensionUiError> {
        self.register_at(dialog, Instant::now())
    }

    pub fn register_at(
        &mut self,
        dialog: PendingDialog,
        now: Instant,
    ) -> Result<Vec<ExtensionUiResponse>, ExtensionUiError> {
        let expired = self.purge_expired_at(now);
        if self.open.contains_key(&dialog.id) {
            return Err(ExtensionUiError::DuplicateDialog(dialog.id));
        }
        let now_ms = self.now_ms(now);
        let deadline_ms = dialog
            .timeout_ms
            .and_then(|ms| compute_deadline_ms(now_ms, ms));
        self.open.insert(
            dialog.id.clone(),
            TrackedDialog {
                dialog,
                deadline_ms,
            },
        );
        Ok(expired)
    }

    pub fn purge_expired(&mut self) -> Vec<ExtensionUiResponse> {
        self.purge_expired_at(Instant::now())
    }

    pub fn validate_resolve(
        &mut self,
        id: &DialogId,
        answer: ExtensionUiAnswer,
    ) -> Result<ExtensionUiResponse, ExtensionUiError> {
        self.validate_resolve_at(id, answer, Instant::now())
    }

    pub fn validate_resolve_at(
        &mut self,
        id: &DialogId,
        answer: ExtensionUiAnswer,
        now: Instant,
    ) -> Result<ExtensionUiResponse, ExtensionUiError> {
        let now_ms = self.now_ms(now);
        let entry = self
            .open
            .get(id)
            .ok_or_else(|| ExtensionUiError::UnknownDialog(id.clone()))?;

        if is_expired(now_ms, entry.deadline_ms) {
            self.open.remove(id);
            return Err(ExtensionUiError::Expired(id.clone()));
        }

        validate_answer(&entry.dialog, &answer)?;
        Ok(ExtensionUiResponse {
            id: entry.dialog.id.clone(),
            answer,
        })
    }

    pub fn resolve_at(
        &mut self,
        id: &DialogId,
        answer: ExtensionUiAnswer,
        now: Instant,
    ) -> Result<ExtensionUiResponse, ExtensionUiError> {
        let resp = self.validate_resolve_at(id, answer, now)?;
        self.open.remove(id);
        Ok(resp)
    }

    pub fn purge_expired_at(&mut self, now: Instant) -> Vec<ExtensionUiResponse> {
        let now_ms = self.now_ms(now);
        let expired_ids: Vec<DialogId> = self
            .open
            .iter()
            .filter_map(|(id, entry)| {
                if is_expired(now_ms, entry.deadline_ms) {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();

        expired_ids
            .into_iter()
            .filter_map(|id| {
                self.open.remove(&id).map(|entry| ExtensionUiResponse {
                    id: entry.dialog.id,
                    answer: ExtensionUiAnswer::Cancelled,
                })
            })
            .collect()
    }
}

fn validate_answer(
    dialog: &PendingDialog,
    answer: &ExtensionUiAnswer,
) -> Result<(), ExtensionUiError> {
    if !validate_dialog_answer_kind(dialog.kind.to_core(), answer.answer_kind()) {
        return Err(ExtensionUiError::InvalidAnswerForKind {
            id: dialog.id.clone(),
            kind: dialog.kind,
        });
    }
    if let (DialogKind::Select, ExtensionUiAnswer::Value(val)) = (dialog.kind, answer) {
        if !dialog.options.is_empty() && !dialog.options.iter().any(|opt| opt == val) {
            return Err(ExtensionUiError::InvalidSelection {
                id: dialog.id.clone(),
                value: val.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use verity_core::json::parse_json;

    #[test]
    fn tracks_and_validates_all_four_dialog_kinds() {
        let now = Instant::now();
        let mut tracker = ExtensionUiTracker::new();

        let confirm_id = DialogId::parse("dlg-confirm").unwrap();
        tracker
            .register_at(
                PendingDialog {
                    id: confirm_id.clone(),
                    kind: DialogKind::Confirm,
                    title: Some("Proceed?".to_string()),
                    message: None,
                    placeholder: None,
                    prefill: None,
                    options: Vec::new(),
                    timeout_ms: None,
                    deadline_ms: None,
                },
                now,
            )
            .unwrap();

        assert_eq!(
            tracker.resolve_at(
                &confirm_id,
                ExtensionUiAnswer::Value("yes".to_string()),
                now
            ),
            Err(ExtensionUiError::InvalidAnswerForKind {
                id: confirm_id.clone(),
                kind: DialogKind::Confirm,
            })
        );
        assert_eq!(tracker.open_count(), 1);

        let resp = tracker
            .resolve_at(&confirm_id, ExtensionUiAnswer::Confirmed(true), now)
            .unwrap();
        let parsed = parse_json(&resp.to_jsonl()).unwrap();
        assert_eq!(
            parsed.get("type").and_then(JsonValue::as_str),
            Some("extension_ui_response")
        );
        assert_eq!(
            parsed.get("id").and_then(JsonValue::as_str),
            Some("dlg-confirm")
        );
        assert_eq!(
            parsed.get("confirmed").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(tracker.open_count(), 0);

        let select_id = DialogId::parse("dlg-select").unwrap();
        tracker
            .register_at(
                PendingDialog {
                    id: select_id.clone(),
                    kind: DialogKind::Select,
                    title: Some("Pick one".to_string()),
                    message: None,
                    placeholder: None,
                    prefill: None,
                    options: vec!["alpha".to_string(), "beta".to_string()],
                    timeout_ms: None,
                    deadline_ms: None,
                },
                now,
            )
            .unwrap();
        assert!(matches!(
            tracker.resolve_at(
                &select_id,
                ExtensionUiAnswer::Value("gamma".to_string()),
                now
            ),
            Err(ExtensionUiError::InvalidSelection { .. })
        ));
        let sel_resp = tracker
            .resolve_at(
                &select_id,
                ExtensionUiAnswer::Value("beta".to_string()),
                now,
            )
            .unwrap();
        let sel_json = parse_json(&sel_resp.to_jsonl()).unwrap();
        assert_eq!(
            sel_json.get("value").and_then(JsonValue::as_str),
            Some("beta")
        );

        let input_id = DialogId::parse("dlg-input").unwrap();
        let editor_id = DialogId::parse("dlg-editor").unwrap();
        tracker
            .register_at(
                PendingDialog {
                    id: input_id.clone(),
                    kind: DialogKind::Input,
                    title: None,
                    message: None,
                    placeholder: None,
                    prefill: None,
                    options: Vec::new(),
                    timeout_ms: None,
                    deadline_ms: None,
                },
                now,
            )
            .unwrap();
        tracker
            .register_at(
                PendingDialog {
                    id: editor_id.clone(),
                    kind: DialogKind::Editor,
                    title: None,
                    message: None,
                    placeholder: None,
                    prefill: None,
                    options: Vec::new(),
                    timeout_ms: None,
                    deadline_ms: None,
                },
                now,
            )
            .unwrap();
        let in_resp = tracker
            .resolve_at(
                &input_id,
                ExtensionUiAnswer::Value("hello".to_string()),
                now,
            )
            .unwrap();
        assert_eq!(
            parse_json(&in_resp.to_jsonl())
                .unwrap()
                .get("value")
                .and_then(JsonValue::as_str),
            Some("hello")
        );
        let ed_resp = tracker
            .resolve_at(&editor_id, ExtensionUiAnswer::Cancelled, now)
            .unwrap();
        assert_eq!(
            parse_json(&ed_resp.to_jsonl())
                .unwrap()
                .get("cancelled")
                .and_then(JsonValue::as_bool),
            Some(true)
        );
    }

    #[test]
    fn expires_timed_out_dialogs_idempotently() {
        let t0 = Instant::now();
        let mut tracker = ExtensionUiTracker::new();
        let id = DialogId::parse("dlg-timeout").unwrap();
        tracker
            .register_at(
                PendingDialog {
                    id: id.clone(),
                    kind: DialogKind::Input,
                    title: Some("Timed".to_string()),
                    message: None,
                    placeholder: None,
                    prefill: None,
                    options: Vec::new(),
                    timeout_ms: Some(5_000),
                    deadline_ms: None,
                },
                t0,
            )
            .unwrap();

        assert!(tracker
            .purge_expired_at(t0 + Duration::from_secs(4))
            .is_empty());
        let expired = tracker.purge_expired_at(t0 + Duration::from_secs(5));
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].id, id);
        assert_eq!(expired[0].answer, ExtensionUiAnswer::Cancelled);
        assert!(tracker
            .purge_expired_at(t0 + Duration::from_secs(6))
            .is_empty());
        assert_eq!(
            tracker.resolve_at(
                &id,
                ExtensionUiAnswer::Cancelled,
                t0 + Duration::from_secs(6)
            ),
            Err(ExtensionUiError::UnknownDialog(id))
        );

        let id2 = DialogId::parse("dlg-timeout-2").unwrap();
        let id3 = DialogId::parse("dlg-fresh").unwrap();
        assert!(tracker
            .register_at(
                PendingDialog {
                    id: id2.clone(),
                    kind: DialogKind::Confirm,
                    title: None,
                    message: None,
                    placeholder: None,
                    prefill: None,
                    options: Vec::new(),
                    timeout_ms: Some(1_000),
                    deadline_ms: None,
                },
                t0 + Duration::from_secs(6),
            )
            .unwrap()
            .is_empty());
        let purged_on_register = tracker
            .register_at(
                PendingDialog {
                    id: id3,
                    kind: DialogKind::Confirm,
                    title: None,
                    message: None,
                    placeholder: None,
                    prefill: None,
                    options: Vec::new(),
                    timeout_ms: None,
                    deadline_ms: None,
                },
                t0 + Duration::from_secs(8),
            )
            .unwrap();
        assert_eq!(purged_on_register.len(), 1);
        assert_eq!(purged_on_register[0].id, id2);
        assert_eq!(purged_on_register[0].answer, ExtensionUiAnswer::Cancelled);
    }

    #[test]
    fn parses_extension_ui_request_json() {
        let raw = parse_json(
            r#"{"type":"extension_ui_request","id":"req-ui-1","method":"select","title":"Choose","description":"Pick target","placeholder":"Search...","prefill":"a","options":["a","b"],"timeoutMs":1500}"#,
        )
        .unwrap();
        let before_ms = system_now_epoch_ms();
        let dialog = parse_extension_ui_request(&raw).unwrap();
        assert_eq!(dialog.id.as_str(), "req-ui-1");
        assert_eq!(dialog.kind, DialogKind::Select);
        assert_eq!(dialog.title.as_deref(), Some("Choose"));
        assert_eq!(dialog.message.as_deref(), Some("Pick target"));
        assert_eq!(dialog.placeholder.as_deref(), Some("Search..."));
        assert_eq!(dialog.prefill.as_deref(), Some("a"));
        assert_eq!(dialog.options, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(dialog.timeout_ms, Some(1500));
        assert!(dialog.deadline_ms.is_some_and(|d| d >= before_ms + 1500));

        let huge = parse_json(
            r#"{"type":"extension_ui_request","id":"req-huge","method":"confirm","title":"Huge","timeout":1e20}"#,
        )
        .unwrap();
        let huge_dialog = parse_extension_ui_request(&huge).unwrap();
        assert_eq!(huge_dialog.id.as_str(), "req-huge");
        assert_eq!(huge_dialog.timeout_ms, None);
        assert_eq!(huge_dialog.deadline_ms, None);
    }

    #[test]
    fn parses_all_five_fire_and_forget_extension_ui_effects() {
        let notify = parse_json(
            r#"{"type":"extension_ui_request","id":"e1","method":"notify","message":"Saved!","notifyType":"info"}"#,
        )
        .unwrap();
        let eff = parse_extension_ui_effect(&notify).unwrap();
        assert_eq!(eff.method, "notify");
        assert_eq!(eff.message.as_deref(), Some("Saved!"));
        assert_eq!(eff.notify_type.as_deref(), Some("info"));

        let status = parse_json(
            r#"{"type":"extension_ui_request","id":"e2","method":"setStatus","statusKey":"git","statusText":"main"}"#,
        )
        .unwrap();
        let eff = parse_extension_ui_effect(&status).unwrap();
        assert_eq!(eff.method, "setStatus");
        assert_eq!(eff.status_key.as_deref(), Some("git"));
        assert_eq!(eff.status_text.as_deref(), Some("main"));

        let widget = parse_json(
            r#"{"type":"extension_ui_request","id":"e3","method":"setWidget","widgetKey":"tests","widgetLines":["3 passed","0 failed"]}"#,
        )
        .unwrap();
        let eff = parse_extension_ui_effect(&widget).unwrap();
        assert_eq!(eff.method, "setWidget");
        assert_eq!(eff.widget_key.as_deref(), Some("tests"));
        assert_eq!(
            eff.widget_lines,
            Some(vec!["3 passed".to_string(), "0 failed".to_string()])
        );

        let title = parse_json(
            r#"{"type":"extension_ui_request","id":"e4","method":"setTitle","title":"Verity - Auth"}"#,
        )
        .unwrap();
        let eff = parse_extension_ui_effect(&title).unwrap();
        assert_eq!(eff.method, "setTitle");
        assert_eq!(eff.title.as_deref(), Some("Verity - Auth"));

        let editor_text = parse_json(
            r#"{"type":"extension_ui_request","id":"e5","method":"set_editor_text","text":"/compact focus on auth"}"#,
        )
        .unwrap();
        let eff = parse_extension_ui_effect(&editor_text).unwrap();
        assert_eq!(eff.method, "set_editor_text");
        assert_eq!(eff.text.as_deref(), Some("/compact focus on auth"));

        let confirm = parse_json(
            r#"{"type":"extension_ui_request","id":"d1","method":"confirm","title":"Sure?"}"#,
        )
        .unwrap();
        assert!(parse_extension_ui_effect(&confirm).is_none());
    }
}
