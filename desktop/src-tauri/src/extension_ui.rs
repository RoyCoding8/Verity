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
