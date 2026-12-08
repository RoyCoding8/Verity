pub const MAX_TIMEOUT_MS: u64 = (1u64 << 53) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DialogKindCore {
    Select,
    Confirm,
    Input,
    Editor,
}

impl DialogKindCore {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "select" => Some(Self::Select),
            "confirm" => Some(Self::Confirm),
            "input" => Some(Self::Input),
            "editor" => Some(Self::Editor),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Select => "select",
            Self::Confirm => "confirm",
            Self::Input => "input",
            Self::Editor => "editor",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DialogAnswerKind {
    Cancelled,
    Confirmed,
    Value,
}

pub fn parse_timeout_ms_f64(raw: f64) -> Option<u64> {
    if !raw.is_finite() || raw <= 0.0 || raw > MAX_TIMEOUT_MS as f64 {
        return None;
    }
    let ms = raw as u64;
    (ms > 0).then_some(ms)
}

pub fn compute_deadline_ms(now_ms: u64, timeout_ms: u64) -> Option<u64> {
    if timeout_ms == 0 {
        return None;
    }
    now_ms.checked_add(timeout_ms)
}

pub fn is_expired(now_ms: u64, deadline_ms: Option<u64>) -> bool {
    deadline_ms.is_some_and(|deadline| now_ms >= deadline)
}

pub fn validate_dialog_answer_kind(kind: DialogKindCore, answer: DialogAnswerKind) -> bool {
    matches!(
        (kind, answer),
        (_, DialogAnswerKind::Cancelled)
            | (DialogKindCore::Confirm, DialogAnswerKind::Confirmed)
            | (
                DialogKindCore::Select | DialogKindCore::Input | DialogKindCore::Editor,
                DialogAnswerKind::Value,
            )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_timeout_ms_f64_rejects_invalid_and_huge_values() {
        assert_eq!(parse_timeout_ms_f64(f64::NAN), None);
        assert_eq!(parse_timeout_ms_f64(f64::INFINITY), None);
        assert_eq!(parse_timeout_ms_f64(f64::NEG_INFINITY), None);
        assert_eq!(parse_timeout_ms_f64(-10.0), None);
        assert_eq!(parse_timeout_ms_f64(0.0), None);
        assert_eq!(parse_timeout_ms_f64(-0.0), None);
        assert_eq!(parse_timeout_ms_f64(0.5), None);
        assert_eq!(parse_timeout_ms_f64(1e20), None);
        assert_eq!(parse_timeout_ms_f64(1.0), Some(1));
        assert_eq!(parse_timeout_ms_f64(1500.9), Some(1500));
        assert_eq!(
            parse_timeout_ms_f64(MAX_TIMEOUT_MS as f64),
            Some(MAX_TIMEOUT_MS)
        );
    }

    #[test]
    fn compute_deadline_ms_and_is_expired_handle_boundaries() {
        assert_eq!(compute_deadline_ms(100, 0), None);
        assert_eq!(compute_deadline_ms(u64::MAX, 1), None);
        assert_eq!(compute_deadline_ms(100, 50), Some(150));

        assert!(!is_expired(100, None));
        assert!(!is_expired(149, Some(150)));
        assert!(is_expired(150, Some(150)));
        assert!(is_expired(151, Some(150)));
    }

    #[test]
    fn validate_dialog_answer_kind_matches_all_combinations() {
        for kind in [
            DialogKindCore::Select,
            DialogKindCore::Confirm,
            DialogKindCore::Input,
            DialogKindCore::Editor,
        ] {
            assert!(validate_dialog_answer_kind(
                kind,
                DialogAnswerKind::Cancelled
            ));
            assert_eq!(
                validate_dialog_answer_kind(kind, DialogAnswerKind::Confirmed),
                kind == DialogKindCore::Confirm
            );
            assert_eq!(
                validate_dialog_answer_kind(kind, DialogAnswerKind::Value),
                kind != DialogKindCore::Confirm
            );
        }
    }
}
