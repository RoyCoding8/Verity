use verity_core::attachments::{
    validate_image_bytes, validate_pending_attachment_meta_bytes, AttachmentError, ImageMimeType,
    MAX_BASE64_IMAGE_BYTES, MAX_IMAGE_BYTES,
};
use verity_core::extension_ui_core::{
    compute_deadline_ms, is_expired, parse_timeout_ms_f64, validate_dialog_answer_kind,
    DialogAnswerKind, DialogKindCore, MAX_TIMEOUT_MS,
};
use verity_core::restore_policy::paths_overlap_bytes;

fn any_path_array<const N: usize>() -> [u8; N] {
    let mut buf = [b'a'; N];
    for slot in &mut buf {
        *slot = crate::pick(&[b'a', b'b', b'/', b'\\']);
    }
    buf
}

fn path_components(path: &[u8; 3]) -> ([u32; 3], usize) {
    let mut keys = [0; 3];
    let mut count = 0;
    for component in path.split(|byte| matches!(byte, b'/' | b'\\')) {
        if !component.is_empty() {
            keys[count] = component
                .iter()
                .fold(0, |key, &byte| (key << 8) | u32::from(byte));
            count += 1;
        }
    }
    (keys, count)
}

#[kani::proof]
#[kani::unwind(8)]
pub fn prove_restore_policy_laws() {
    let buf_a = any_path_array::<3>();
    let buf_b = any_path_array::<3>();
    let (a, a_len) = path_components(&buf_a);
    let (b, b_len) = path_components(&buf_b);
    let common = a_len.min(b_len);
    let overlap = common > 0 && (0..common).all(|index| a[index] == b[index]);
    assert_eq!(paths_overlap_bytes(&buf_a, &buf_b), overlap);
    kani::cover!(
        overlap && a_len != b_len,
        "strict_prefix_kills_equality_only"
    );
    kani::cover!(overlap && a_len == b_len, "equal_paths_overlap");
    kani::cover!(!overlap && common > 0, "disjoint_paths");
    kani::cover!(a_len == 0, "empty_path");
}

fn any_dialog_kind() -> DialogKindCore {
    crate::pick(&[
        DialogKindCore::Select,
        DialogKindCore::Confirm,
        DialogKindCore::Input,
        DialogKindCore::Editor,
    ])
}

fn any_answer_kind() -> DialogAnswerKind {
    crate::pick(&[
        DialogAnswerKind::Cancelled,
        DialogAnswerKind::Confirmed,
        DialogAnswerKind::Value,
    ])
}

#[kani::proof]
pub fn prove_extension_ui_deadline_and_kind_laws() {
    let now_ms: u64 = kani::any();
    let timeout_ms: u64 = kani::any();

    let deadline = compute_deadline_ms(now_ms, timeout_ms);
    match deadline {
        Some(d) => {
            assert!(timeout_ms > 0);
            assert!(d > now_ms);
            assert_eq!(d - now_ms, timeout_ms);
            assert!(!is_expired(now_ms, Some(d)));
            assert!(is_expired(d, Some(d)));
        }
        None => {
            assert!(timeout_ms == 0 || now_ms.checked_add(timeout_ms).is_none());
        }
    }

    let t1: u64 = kani::any();
    let t2: u64 = kani::any();
    assert!(!is_expired(t1, None));
    if t1 <= t2 && is_expired(t1, deadline) {
        assert!(is_expired(t2, deadline), "is_expired must be monotonic");
    }

    let kind = any_dialog_kind();
    let answer = any_answer_kind();
    let valid = validate_dialog_answer_kind(kind, answer);
    let expected = match answer {
        DialogAnswerKind::Cancelled => true,
        DialogAnswerKind::Confirmed => kind == DialogKindCore::Confirm,
        DialogAnswerKind::Value => kind != DialogKindCore::Confirm,
    };
    assert_eq!(valid, expected);

    assert_eq!(parse_timeout_ms_f64(f64::NAN), None);
    assert_eq!(parse_timeout_ms_f64(f64::INFINITY), None);
    assert_eq!(parse_timeout_ms_f64(0.0), None);
    assert_eq!(parse_timeout_ms_f64(-5.0), None);
    assert_eq!(parse_timeout_ms_f64(1e20), None);
    assert_eq!(parse_timeout_ms_f64(1500.0), Some(1500));
    assert_eq!(
        parse_timeout_ms_f64(MAX_TIMEOUT_MS as f64),
        Some(MAX_TIMEOUT_MS)
    );

    kani::cover!(deadline.is_some(), "deadline_valid");
    kani::cover!(deadline.is_none() && timeout_ms == 0, "deadline_zero");
    kani::cover!(deadline.is_none() && timeout_ms > 0, "deadline_overflow");
    kani::cover!(valid, "answer_valid");
    kani::cover!(!valid, "answer_invalid");
}

#[kani::proof]
#[kani::unwind(16)]
pub fn prove_attachment_meta_and_restore_entry_laws() {
    let fname_buf: [u8; 4] = kani::any();
    let fname_len: usize = kani::any();
    kani::assume(fname_len <= 4);
    let fname = &fname_buf[..fname_len];

    let mime_bytes: &[u8] = crate::pick(&[
        b"image/png" as &[u8],
        b"image/jpeg",
        b"image/gif",
        b"image/webp",
        b"IMAGE/PNG",
        b"image/svg+xml",
    ]);

    let size_bytes: usize = kani::any();
    let base64_len: usize = kani::any();

    let res = validate_pending_attachment_meta_bytes(fname, mime_bytes, size_bytes, base64_len);

    let mut has_ctrl = false;
    let mut has_non_space = false;
    let mut i = 0usize;
    while i < fname_len {
        let b = fname[i];
        if b < 0x20 || b == 0x7f {
            has_ctrl = true;
        }
        if b != b' ' {
            has_non_space = true;
        }
        i += 1;
    }
    let expected_mime_ok = mime_bytes != b"image/svg+xml";
    let size_ok = size_bytes > 0 && size_bytes <= MAX_IMAGE_BYTES;
    let b64_ok = if size_ok {
        let expected_b64 = size_bytes.div_ceil(3) * 4;
        base64_len == expected_b64 && expected_b64 <= MAX_BASE64_IMAGE_BYTES
    } else {
        false
    };
    let expected_ok = !has_ctrl && has_non_space && expected_mime_ok && size_ok && b64_ok;

    assert_eq!(res.is_ok(), expected_ok);
    if has_ctrl {
        assert_eq!(res, Err(AttachmentError::ControlCharInFilename));
    } else if !has_non_space {
        assert_eq!(res, Err(AttachmentError::EmptyFilename));
    }

    assert_eq!(
        validate_image_bytes("image/webp", b"RIFF"),
        Ok(ImageMimeType::Webp)
    );
    assert_eq!(
        validate_image_bytes("image/webp", b""),
        Err(AttachmentError::EmptyImage)
    );

    kani::cover!(res.is_ok(), "attachment_meta_accept_reachable");
    kani::cover!(
        res == Err(AttachmentError::EmptyFilename),
        "attachment_empty_filename_reachable"
    );
    kani::cover!(
        res == Err(AttachmentError::ControlCharInFilename),
        "attachment_ctrl_filename_reachable"
    );
    kani::cover!(
        res == Err(AttachmentError::UnsupportedMimeType),
        "attachment_bad_mime_reachable"
    );
    kani::cover!(
        res == Err(AttachmentError::EmptyImage),
        "attachment_empty_image_reachable"
    );
    kani::cover!(
        res == Err(AttachmentError::TooLarge),
        "attachment_too_large_reachable"
    );
    kani::cover!(
        res == Err(AttachmentError::InvalidBase64Length),
        "attachment_bad_b64_len_reachable"
    );
}
