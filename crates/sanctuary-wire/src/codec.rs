use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use std::ops::{Deref, DerefMut};

pub const GO_ZERO_TIME: &str = "0001-01-01T00:00:00Z";

pub(crate) fn zero_time() -> String {
    GO_ZERO_TIME.to_owned()
}

pub(crate) fn serialize_time<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(if value.is_empty() {
        GO_ZERO_TIME
    } else {
        value
    })
}

// Go emits the empty string for zero-valued string enums, notably in a refused
// Response's zero State. Keep it distinct from a valid enum; the store rejects
// absent fence/input observations instead of silently treating them as valid.
pub(crate) mod empty_enum {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    use std::{fmt::Display, str::FromStr};

    pub fn serialize<T: Display, S: Serializer>(
        value: &Option<T>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => s.collect_str(value),
            None => s.serialize_str(""),
        }
    }

    pub fn deserialize<'de, T: FromStr, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error>
    where
        T::Err: Display,
    {
        match Option::<String>::deserialize(d)? {
            None => Ok(None),
            Some(s) if s.is_empty() => Ok(None),
            Some(s) => s.parse().map(Some).map_err(D::Error::custom),
        }
    }
}

pub(crate) fn is_zero<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// Preserve Go's distinction between a nil slice (`null`) and an empty slice
/// (`[]`). Optional slices are omitted for either representation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GoSlice<T>(pub Option<Vec<T>>);

impl<T> Default for GoSlice<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T> From<Vec<T>> for GoSlice<T> {
    fn from(value: Vec<T>) -> Self {
        Self(Some(value))
    }
}

impl<T> GoSlice<T> {
    pub fn as_slice(&self) -> &[T] {
        match &self.0 {
            Some(values) => values,
            None => &[],
        }
    }

    pub fn make_mut(&mut self) -> &mut Vec<T> {
        self.0.get_or_insert_with(Vec::new)
    }

    pub fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }
}

impl<T> Deref for GoSlice<T> {
    type Target = [T];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl<T> DerefMut for GoSlice<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.make_mut()
    }
}

/// Go `[]byte`: padded standard base64 (or null for a nil slice).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GoBytes(pub Option<Vec<u8>>);

impl From<Vec<u8>> for GoBytes {
    fn from(value: Vec<u8>) -> Self {
        Self(Some(value))
    }
}

impl Deref for GoBytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        match &self.0 {
            Some(bytes) => bytes,
            None => &[],
        }
    }
}

impl GoBytes {
    pub fn is_empty(&self) -> bool {
        self.deref().is_empty()
    }
}

impl Serialize for GoBytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.0 {
            Some(bytes) => serializer.serialize_str(&STANDARD.encode(bytes)),
            None => serializer.serialize_none(),
        }
    }
}

impl<'de> Deserialize<'de> for GoBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Encoded {
            Base64(String),
            Array(Vec<u8>),
        }
        let encoded = Option::<Encoded>::deserialize(deserializer)?;
        match encoded {
            // Go's base64 decoder ignores CR and LF, including in JSON strings.
            Some(Encoded::Base64(value)) => STANDARD
                .decode(value.replace(['\r', '\n'], ""))
                .map(|bytes| Self(Some(bytes)))
                .map_err(D::Error::custom),
            Some(Encoded::Array(bytes)) => Ok(Self(Some(bytes))),
            None => Ok(Self(None)),
        }
    }
}

/// Opaque Go `json.RawMessage` metadata. Preserve key order and number lexemes;
/// decoding through `Value` would round numbers or reorder checkpoint keys.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(transparent)]
pub struct GoRawJson(Box<serde_json::value::RawValue>);

impl GoRawJson {
    pub fn new(json: String) -> Result<Self, serde_json::Error> {
        let raw = serde_json::value::RawValue::from_string(json)?;
        // Go compacts RawMessage on marshal. Whitespace within strings and
        // numeric/string lexemes must survive byte-for-byte.
        let mut compact = String::new();
        let mut quoted = false;
        let mut escaped = false;
        for ch in raw.get().chars() {
            if quoted {
                compact.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    quoted = false;
                }
            } else if ch == '"' {
                quoted = true;
                compact.push(ch);
            } else if !matches!(ch, ' ' | '\n' | '\r' | '\t') {
                compact.push(ch);
            }
        }
        serde_json::value::RawValue::from_string(compact).map(Self)
    }

    pub fn get(&self) -> &str {
        self.0.get()
    }
}

impl PartialEq for GoRawJson {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

impl Eq for GoRawJson {}

impl<'de> Deserialize<'de> for GoRawJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<serde_json::value::RawValue>::deserialize(deserializer)?;
        Self::new(raw.get().to_owned()).map_err(D::Error::custom)
    }
}

fn html_escape(json: String) -> String {
    json.replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// `encoding/json.Marshal` escaping, without a trailing newline.
pub fn to_go_json<T: Serialize + ?Sized>(value: &T) -> Result<String, serde_json::Error> {
    serde_json::to_string(value).map(html_escape)
}

/// `encoding/json.MarshalIndent(value, "", "  ")` escaping and indentation.
pub fn to_go_json_pretty<T: Serialize + ?Sized>(value: &T) -> Result<String, serde_json::Error> {
    let compact = to_go_json(value)?;
    // Indent the encoded stream so RawMessage objects are indented too, without
    // parsing numbers through f64 or rearranging keys. This mirrors Go's Indent
    // step after Marshal; serde's PrettyFormatter leaves RawValue compact.
    let mut pretty = String::new();
    let mut chars = compact.chars().peekable();
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    let mut previous = None;
    let newline = |output: &mut String, depth: usize| {
        output.push('\n');
        for _ in 0..depth {
            output.push_str("  ");
        }
    };
    while let Some(ch) = chars.next() {
        if quoted {
            pretty.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                quoted = false;
            }
        } else {
            match ch {
                '"' => {
                    quoted = true;
                    pretty.push(ch);
                }
                '{' | '[' => {
                    pretty.push(ch);
                    depth += 1;
                    let close = if ch == '{' { '}' } else { ']' };
                    if chars.peek() != Some(&close) {
                        newline(&mut pretty, depth);
                    }
                }
                '}' | ']' => {
                    depth = depth.saturating_sub(1);
                    let open = if ch == '}' { '{' } else { '[' };
                    if previous != Some(open) {
                        newline(&mut pretty, depth);
                    }
                    pretty.push(ch);
                }
                ',' => {
                    pretty.push(',');
                    newline(&mut pretty, depth);
                }
                ':' => pretty.push_str(": "),
                _ => pretty.push(ch),
            }
        }
        previous = Some(ch);
    }
    Ok(pretty)
}
