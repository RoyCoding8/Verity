use serde::{Deserialize, Serialize};
pub use verity_core::attachments::{
    validate_pending_attachment_meta, AttachmentError, ImageMimeType, MAX_BASE64_IMAGE_BYTES,
    MAX_IMAGE_BYTES,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingAttachment {
    pub filename: String,
    pub mime_type: String,
    pub base64_data: String,
    pub size_bytes: usize,
}

fn decode_b64_char(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base64_strict(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return Err("image attachment base64 payload has invalid length".to_string());
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let (chunks, _) = bytes.as_chunks::<4>();
    let last_idx = chunks.len() - 1;
    for (idx, chunk) in chunks.iter().enumerate() {
        let a = decode_b64_char(chunk[0])
            .ok_or_else(|| "image attachment contains invalid base64 data".to_string())?;
        let b = decode_b64_char(chunk[1])
            .ok_or_else(|| "image attachment contains invalid base64 data".to_string())?;
        match (chunk[2], chunk[3]) {
            (b'=', b'=') => {
                if idx != last_idx || (b & 0x0f) != 0 {
                    return Err("image attachment contains invalid base64 padding".to_string());
                }
                out.push((a << 2) | (b >> 4));
            }
            (c_byte, b'=') => {
                let c = decode_b64_char(c_byte)
                    .ok_or_else(|| "image attachment contains invalid base64 data".to_string())?;
                if idx != last_idx || (c & 0x03) != 0 {
                    return Err("image attachment contains invalid base64 padding".to_string());
                }
                out.push((a << 2) | (b >> 4));
                out.push((b << 4) | (c >> 2));
            }
            (c_byte, d_byte) => {
                let c = decode_b64_char(c_byte)
                    .ok_or_else(|| "image attachment contains invalid base64 data".to_string())?;
                let d = decode_b64_char(d_byte)
                    .ok_or_else(|| "image attachment contains invalid base64 data".to_string())?;
                out.push((a << 2) | (b >> 4));
                out.push((b << 4) | (c >> 2));
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

fn matches_image_magic(mime: ImageMimeType, bytes: &[u8]) -> bool {
    match mime {
        ImageMimeType::Png => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        ImageMimeType::Jpeg => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        ImageMimeType::Gif => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        ImageMimeType::Webp => {
            bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
        }
    }
}

impl PendingAttachment {
    pub fn validate(&self) -> Result<ImageMimeType, String> {
        let mime = validate_pending_attachment_meta(
            &self.filename,
            &self.mime_type,
            self.size_bytes,
            self.base64_data.len(),
        )
        .map_err(|e| e.to_string())?;
        let decoded = decode_base64_strict(&self.base64_data)?;
        if decoded.len() != self.size_bytes {
            return Err("image attachment decoded size does not match declared size".to_string());
        }
        if !matches_image_magic(mime, &decoded) {
            return Err(format!(
                "image attachment bytes do not match declared MIME type '{}'",
                mime.as_str()
            ));
        }
        Ok(mime)
    }
}

pub fn validate_pending_attachments(images: &[PendingAttachment]) -> Result<(), String> {
    for image in images {
        image
            .validate()
            .map_err(|err| format!("invalid image attachment '{}': {err}", image.filename))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_base64_and_magic_bytes_table() {
        let valid = [
            ("a.png", "image/png", "iVBORw0KGgo=", 8, ImageMimeType::Png),
            ("a.jpg", "image/jpeg", "/9j/AA==", 4, ImageMimeType::Jpeg),
            ("a.gif", "image/gif", "R0lGODlh", 6, ImageMimeType::Gif),
            (
                "a.webp",
                "image/webp",
                "UklGRgAAAABXRUJQ",
                12,
                ImageMimeType::Webp,
            ),
        ];
        for (name, mime, b64, size, expected) in valid {
            let att = PendingAttachment {
                filename: name.to_string(),
                mime_type: mime.to_string(),
                base64_data: b64.to_string(),
                size_bytes: size,
            };
            assert_eq!(att.validate(), Ok(expected), "{name}");
        }

        let invalid = [
            ("bad-b64.png", "image/png", "iVBORw0K!go=", 8),
            ("bad-pad.png", "image/png", "iVBORw0KGgp=", 8),
            ("wrong-magic.png", "image/png", "/9j/AAAAAAAA", 9),
            ("wrong-magic.webp", "image/webp", "UklGRgAAAABBVkkg", 12),
            ("size-mismatch.jpg", "image/jpeg", "/9j/", 2),
        ];
        for (name, mime, b64, size) in invalid {
            let att = PendingAttachment {
                filename: name.to_string(),
                mime_type: mime.to_string(),
                base64_data: b64.to_string(),
                size_bytes: size,
            };
            assert!(att.validate().is_err(), "{name} should fail validation");
        }
    }
}
