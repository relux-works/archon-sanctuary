use crate::{MAX_NOTICE_PAYLOAD, Notice, Selection};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NoticeError {
    #[error("invalid_notice")]
    InvalidNotice,
    #[error("invalid_model_selection")]
    InvalidSelection,
}

pub fn is_scalar(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@+-".contains(&b))
}

/// Rust strings already guarantee valid UTF-8; JSON decoding rejects invalid
/// UTF-8 and unpaired surrogates before this boundary.
pub fn validate_notice(notice: &Notice) -> Result<(), NoticeError> {
    if !is_scalar(&notice.id)
        || (notice.reference.is_empty() && notice.prompt.is_empty())
        || notice.reference.len().saturating_add(notice.prompt.len()) > MAX_NOTICE_PAYLOAD
        || notice.reference.contains('\0')
        || notice.prompt.contains('\0')
    {
        return Err(NoticeError::InvalidNotice);
    }
    Ok(())
}

pub fn validate_selection(selection: &Selection) -> Result<(), NoticeError> {
    if [&selection.vendor, &selection.model, &selection.reasoning]
        .into_iter()
        .all(|v| is_scalar(v))
    {
        Ok(())
    } else {
        Err(NoticeError::InvalidSelection)
    }
}

/// Infallible Go JSON string encoding for the digest's fixed string/bool schema.
/// Keeping this encoder local avoids hiding a serialization error behind a
/// fallback digest. U+2028/U+2029 are escaped by Go even when HTML is disabled.
fn quoted(output: &mut String, value: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    output.push('"');
    for ch in value.chars() {
        match ch {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            '\u{8}' => output.push_str("\\b"),
            '\u{c}' => output.push_str("\\f"),
            '<' => output.push_str("\\u003c"),
            '>' => output.push_str("\\u003e"),
            '&' => output.push_str("\\u0026"),
            '\u{2028}' => output.push_str("\\u2028"),
            '\u{2029}' => output.push_str("\\u2029"),
            c if c < ' ' => {
                let byte = c as u8;
                output.push_str("\\u00");
                output.push(char::from(HEX[usize::from(byte >> 4)]));
                output.push(char::from(HEX[usize::from(byte & 15)]));
            }
            c => output.push(c),
        }
    }
    output.push('"');
}

/// SHA-256 of Go's `digestNoticeMode` envelope, including exact field order,
/// `omitempty`, and default `encoding/json` escaping (HS-RSHELL-002).
pub fn digest_notice_mode(notice_mode: &str, notice: &Notice, selection: &Selection) -> String {
    let mut json = String::new();
    if notice_mode == "work-reference" {
        json.push_str("{\"Mode\":\"work-reference\",");
    } else {
        json.push('{');
    }
    json.push_str("\"Notice\":{\"id\":");
    quoted(&mut json, &notice.id);
    json.push_str(",\"reference\":");
    quoted(&mut json, &notice.reference);
    if !notice.prompt.is_empty() {
        json.push_str(",\"prompt\":");
        quoted(&mut json, &notice.prompt);
    }
    if notice.urgent {
        json.push_str(",\"urgent\":true");
    }
    if notice.interrupt {
        json.push_str(",\"interrupt\":true");
    }
    json.push_str("},\"Selection\":{\"vendor\":");
    quoted(&mut json, &selection.vendor);
    json.push_str(",\"model\":");
    quoted(&mut json, &selection.model);
    json.push_str(",\"reasoning\":");
    quoted(&mut json, &selection.reasoning);
    json.push_str("}}");
    hex::encode(Sha256::digest(json.as_bytes()))
}
