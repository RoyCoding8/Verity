use std::fmt;

pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

pub const MAX_BASE64_IMAGE_BYTES: usize = MAX_IMAGE_BYTES.div_ceil(3) * 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageMimeType {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl ImageMimeType {
    pub fn parse_bytes(raw: &[u8]) -> Option<Self> {
        if raw.eq_ignore_ascii_case(b"image/png") {
            Some(Self::Png)
        } else if raw.eq_ignore_ascii_case(b"image/jpeg") {
            Some(Self::Jpeg)
        } else if raw.eq_ignore_ascii_case(b"image/gif") {
            Some(Self::Gif)
        } else if raw.eq_ignore_ascii_case(b"image/webp") {
            Some(Self::Webp)
        } else {
            None
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentError {
    EmptyFilename,
    ControlCharInFilename,
    UnsupportedMimeType,
    EmptyImage,
    TooLarge,
    InvalidBase64Length,
}

impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyFilename => write!(f, "attachment filename must not be empty"),
            Self::ControlCharInFilename => {
                write!(f, "attachment filename must not contain control characters")
            }
            Self::UnsupportedMimeType => write!(f, "unsupported image MIME type"),
            Self::EmptyImage => write!(f, "image attachment must not be empty"),
            Self::TooLarge => write!(f, "image attachment exceeds maximum allowed size"),
            Self::InvalidBase64Length => {
                write!(f, "image attachment base64 payload has invalid length")
            }
        }
    }
}

impl std::error::Error for AttachmentError {}

pub fn validate_pending_attachment_meta_bytes(
    filename: &[u8],
    mime_type: &[u8],
    size_bytes: usize,
    base64_len: usize,
) -> Result<ImageMimeType, AttachmentError> {
    let mut has_non_space = false;
    let mut i = 0usize;
    while i < filename.len() {
        let b = filename[i];
        if b < 0x20 || b == 0x7f {
            return Err(AttachmentError::ControlCharInFilename);
        }
        if b != b' ' {
            has_non_space = true;
        }
        i += 1;
    }
    if !has_non_space {
        return Err(AttachmentError::EmptyFilename);
    }
    let mime = ImageMimeType::parse_bytes(mime_type).ok_or(AttachmentError::UnsupportedMimeType)?;
    if size_bytes == 0 {
        return Err(AttachmentError::EmptyImage);
    }
    if size_bytes > MAX_IMAGE_BYTES {
        return Err(AttachmentError::TooLarge);
    }
    let expected_base64_len = size_bytes.div_ceil(3) * 4;
    if base64_len != expected_base64_len {
        return Err(AttachmentError::InvalidBase64Length);
    }
    Ok(mime)
}

pub fn validate_pending_attachment_meta(
    filename: &str,
    mime_type: &str,
    size_bytes: usize,
    base64_len: usize,
) -> Result<ImageMimeType, AttachmentError> {
    let mime = validate_pending_attachment_meta_bytes(
        filename.as_bytes(),
        mime_type.as_bytes(),
        size_bytes,
        base64_len,
    )?;
    if filename.trim().is_empty() {
        return Err(AttachmentError::EmptyFilename);
    }
    Ok(mime)
}

pub fn validate_image_bytes(
    mime_type: &str,
    bytes: &[u8],
) -> Result<ImageMimeType, AttachmentError> {
    let mime = ImageMimeType::parse_bytes(mime_type.as_bytes())
        .ok_or(AttachmentError::UnsupportedMimeType)?;
    if bytes.is_empty() {
        return Err(AttachmentError::EmptyImage);
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(AttachmentError::TooLarge);
    }
    Ok(mime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_rfc4648_padded_limit() {
        assert_eq!(MAX_IMAGE_BYTES, 10 * 1024 * 1024);
        assert_eq!(MAX_BASE64_IMAGE_BYTES, 13_981_016);
        assert_eq!(MAX_BASE64_IMAGE_BYTES % 4, 0);
    }

    #[test]
    fn mime_type_roundtrips_case_insensitively() {
        for (raw, expected) in [
            ("image/png", ImageMimeType::Png),
            ("IMAGE/PNG", ImageMimeType::Png),
            ("image/jpeg", ImageMimeType::Jpeg),
            ("image/gif", ImageMimeType::Gif),
            ("image/webp", ImageMimeType::Webp),
        ] {
            let parsed = ImageMimeType::parse_bytes(raw.as_bytes()).unwrap();
            assert_eq!(parsed, expected);
            assert_eq!(
                ImageMimeType::parse_bytes(parsed.as_str().as_bytes()),
                Some(expected)
            );
        }
        assert_eq!(ImageMimeType::parse_bytes(b"image/svg+xml"), None);
        assert_eq!(ImageMimeType::parse_bytes(b"application/pdf"), None);
    }

    #[test]
    fn validates_pending_attachment_meta_boundaries() {
        assert_eq!(
            validate_pending_attachment_meta("shot.png", "image/png", 1, 4),
            Ok(ImageMimeType::Png)
        );
        assert_eq!(
            validate_pending_attachment_meta(
                "max.webp",
                "image/webp",
                MAX_IMAGE_BYTES,
                MAX_BASE64_IMAGE_BYTES
            ),
            Ok(ImageMimeType::Webp)
        );
        assert_eq!(
            validate_pending_attachment_meta("   ", "image/png", 1, 4),
            Err(AttachmentError::EmptyFilename)
        );
        assert_eq!(
            validate_pending_attachment_meta("a\0b.png", "image/png", 1, 4),
            Err(AttachmentError::ControlCharInFilename)
        );
        assert_eq!(
            validate_pending_attachment_meta("a\nb.png", "image/png", 1, 4),
            Err(AttachmentError::ControlCharInFilename)
        );
        assert_eq!(
            validate_pending_attachment_meta("a.svg", "image/svg+xml", 1, 4),
            Err(AttachmentError::UnsupportedMimeType)
        );
        assert_eq!(
            validate_pending_attachment_meta("a.png", "image/png", 0, 4),
            Err(AttachmentError::EmptyImage)
        );
        assert_eq!(
            validate_pending_attachment_meta("a.png", "image/png", MAX_IMAGE_BYTES + 1, 4),
            Err(AttachmentError::TooLarge)
        );
        assert_eq!(
            validate_pending_attachment_meta("a.png", "image/png", 1, 0),
            Err(AttachmentError::InvalidBase64Length)
        );
        assert_eq!(
            validate_pending_attachment_meta("a.png", "image/png", 1, 5),
            Err(AttachmentError::InvalidBase64Length)
        );
        assert_eq!(
            validate_pending_attachment_meta("a.png", "image/png", 1, MAX_BASE64_IMAGE_BYTES + 4),
            Err(AttachmentError::InvalidBase64Length)
        );
        assert_eq!(
            validate_pending_attachment_meta("a.png", "image/png", 1, 2),
            Err(AttachmentError::InvalidBase64Length)
        );
        assert_eq!(
            validate_pending_attachment_meta("a.png", "image/png", 1, 4),
            Ok(ImageMimeType::Png)
        );
        assert_eq!(
            validate_pending_attachment_meta("a.png", "image/png", 1, 8),
            Err(AttachmentError::InvalidBase64Length)
        );
        assert_eq!(
            validate_pending_attachment_meta("a.png", "image/png", 100, 4),
            Err(AttachmentError::InvalidBase64Length)
        );
    }

    #[test]
    fn validates_image_bytes_boundaries() {
        assert_eq!(
            validate_image_bytes("image/gif", b"GIF89a"),
            Ok(ImageMimeType::Gif)
        );
        assert_eq!(
            validate_image_bytes("image/png", b""),
            Err(AttachmentError::EmptyImage)
        );
        assert_eq!(
            validate_image_bytes("text/plain", b"hi"),
            Err(AttachmentError::UnsupportedMimeType)
        );
        let oversize = vec![0u8; MAX_IMAGE_BYTES + 1];
        assert_eq!(
            validate_image_bytes("image/jpeg", &oversize),
            Err(AttachmentError::TooLarge)
        );
    }
}
