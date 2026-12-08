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
