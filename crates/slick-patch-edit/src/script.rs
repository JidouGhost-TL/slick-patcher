//! The `slick-edit-script/v1` model. Bytes travel as hex; offsets are absolute
//! `u64` and every one is bounds-checked at execution.

use serde::{Deserialize, Serialize};

pub const SCRIPT_SCHEMA: &str = "slick-edit-script/v1";

/// What a revert does with one op's bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Revert {
    /// Record the original bytes and restore them.
    Restore,
    /// Leave the patched bytes: they are dead to every reader that matters,
    /// and restoring them would clobber a sibling patch's cave.
    Leave,
}

/// An integer value: a literal, or an address derived from an earlier append.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Value {
    Literal(i64),
    /// `appends[id] - minus`. Repointing a table entry at EOF-appended bytes
    /// is a subtraction against a blob the format, not the script, defines.
    AppendOffset {
        id: String,
        minus: u64,
    },
}

/// Fixed-width integer codecs for typed field writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IntFmt {
    U8,
    U16Le,
    U16Be,
    U32Le,
    U32Be,
    I32Le,
    I32Be,
    U64Le,
    U64Be,
}

impl IntFmt {
    pub fn width(self) -> usize {
        match self {
            IntFmt::U8 => 1,
            IntFmt::U16Le | IntFmt::U16Be => 2,
            IntFmt::U32Le | IntFmt::U32Be | IntFmt::I32Le | IntFmt::I32Be => 4,
            IntFmt::U64Le | IntFmt::U64Be => 8,
        }
    }

    pub fn encode(self, value: i64) -> Result<Vec<u8>, String> {
        match self {
            IntFmt::U8 => u8::try_from(value)
                .map(|v| vec![v])
                .map_err(|_| range(value)),
            IntFmt::U16Le => u16::try_from(value)
                .map(|v| v.to_le_bytes().to_vec())
                .map_err(|_| range(value)),
            IntFmt::U16Be => u16::try_from(value)
                .map(|v| v.to_be_bytes().to_vec())
                .map_err(|_| range(value)),
            IntFmt::U32Le => u32::try_from(value)
                .map(|v| v.to_le_bytes().to_vec())
                .map_err(|_| range(value)),
            IntFmt::U32Be => u32::try_from(value)
                .map(|v| v.to_be_bytes().to_vec())
                .map_err(|_| range(value)),
            IntFmt::I32Le => i32::try_from(value)
                .map(|v| v.to_le_bytes().to_vec())
                .map_err(|_| range(value)),
            IntFmt::I32Be => i32::try_from(value)
                .map(|v| v.to_be_bytes().to_vec())
                .map_err(|_| range(value)),
            IntFmt::U64Le => u64::try_from(value)
                .map(|v| v.to_le_bytes().to_vec())
                .map_err(|_| range(value)),
            IntFmt::U64Be => u64::try_from(value)
                .map(|v| v.to_be_bytes().to_vec())
                .map_err(|_| range(value)),
        }
    }

    /// Decode exactly `width()` bytes, or `None` for any other length.
    /// Values above `i64::MAX` (only reachable in `U64` fields) saturate:
    /// silent wrap would corrupt an expected-value comparison, while
    /// saturation keeps every real-world offset and length exact.
    pub fn decode(self, bytes: &[u8]) -> Option<i64> {
        if bytes.len() != self.width() {
            return None;
        }
        let mut padded = [0u8; 8];
        padded[..bytes.len()].copy_from_slice(bytes);
        Some(match self {
            IntFmt::U8 => padded[0] as i64,
            IntFmt::U16Le => u16::from_le_bytes(padded[..2].try_into().unwrap()) as i64,
            IntFmt::U16Be => u16::from_be_bytes(padded[..2].try_into().unwrap()) as i64,
            IntFmt::U32Le => u32::from_le_bytes(padded[..4].try_into().unwrap()) as i64,
            IntFmt::U32Be => u32::from_be_bytes(padded[..4].try_into().unwrap()) as i64,
            IntFmt::I32Le => i32::from_le_bytes(padded[..4].try_into().unwrap()) as i64,
            IntFmt::I32Be => i32::from_be_bytes(padded[..4].try_into().unwrap()) as i64,
            IntFmt::U64Le => i64::try_from(u64::from_le_bytes(padded)).unwrap_or(i64::MAX),
            IntFmt::U64Be => i64::try_from(u64::from_be_bytes(padded)).unwrap_or(i64::MAX),
        })
    }
}

fn range(value: i64) -> String {
    format!("{value} does not fit its field")
}

/// Integrity algorithms a script can recompute and re-verify.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckAlgo {
    /// Sum of bytes mod 65536, stored big-endian u16.
    Sum16Be,
    /// Sum of bytes mod 65536, stored little-endian u16.
    Sum16Le,
}

impl CheckAlgo {
    pub fn width(self) -> usize {
        2
    }

    pub fn compute(self, bytes: &[u8]) -> Vec<u8> {
        let sum: u32 = bytes.iter().map(|b| *b as u32).sum();
        let sum = (sum & 0xFFFF) as u16;
        match self {
            CheckAlgo::Sum16Be => sum.to_be_bytes().to_vec(),
            CheckAlgo::Sum16Le => sum.to_le_bytes().to_vec(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// Fail unless these bytes are present. Pure gate, no write.
    Expect {
        offset: u64,
        #[serde(with = "hex")]
        bytes: Vec<u8>,
    },
    /// Fail unless the range matches the regex (read as UTF-8, full match).
    ExpectPattern {
        offset: u64,
        len: u64,
        regex: String,
    },
    /// Verified overwrite. Empty `bytes` is refused as a script bug.
    Write {
        offset: u64,
        #[serde(with = "hex")]
        expected: Vec<u8>,
        #[serde(with = "hex")]
        bytes: Vec<u8>,
        #[serde(default = "default_revert")]
        revert: Revert,
    },
    /// Typed field write. `expected: null` skips the pre-check explicitly.
    WriteInt {
        offset: u64,
        fmt: IntFmt,
        expected: Option<i64>,
        value: Value,
        #[serde(default = "default_revert")]
        revert: Revert,
    },
    /// Append bytes at EOF and bind the starting offset to `id` for later
    /// [`Value::AppendOffset`] references. Empty bytes are refused.
    Append {
        id: String,
        #[serde(with = "hex")]
        bytes: Vec<u8>,
    },
    /// Shrink the file to `len`. Refuses to extend. Emitted by revert
    /// generation; hand-written scripts rarely need it.
    Truncate {
        len: u64,
    },
    /// Writes after this must fall inside `[start, end)` until
    /// [`Op::EndRegion`]. Regions do not nest; a second begin replaces.
    BeginRegion {
        start: u64,
        end: u64,
    },
    EndRegion,
    /// Recompute a checksum over `[start, end)` and store it. The stored
    /// value is re-verified after writing, always.
    Checksum {
        algo: CheckAlgo,
        start: u64,
        end: u64,
        store_at: u64,
        #[serde(default = "default_revert")]
        revert: Revert,
    },
}

fn default_revert() -> Revert {
    Revert::Restore
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Script {
    pub schema: String,
    /// What this edits, for reports. Informational only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Refuse anything whose source does not hash here first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_sha256: Option<String>,
    pub ops: Vec<Op>,
}

impl Script {
    pub fn from_slice(raw: &[u8]) -> Result<Self, slick_patch::Error> {
        let script: Script = serde_json::from_slice(raw)
            .map_err(|source| slick_patch::Error::Refused(format!("edit script: {source}")))?;
        if script.schema != SCRIPT_SCHEMA {
            return Err(slick_patch::Error::Refused(format!(
                "edit script schema is {:?}, want {SCRIPT_SCHEMA:?}",
                script.schema
            )));
        }
        Ok(script)
    }
}

mod hex {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], out: S) -> Result<S::Ok, S::Error> {
        out.serialize_str(&hex_encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(input)?;
        hex_decode(&text).map_err(serde::de::Error::custom)
    }

    fn hex_encode(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn hex_decode(text: &str) -> Result<Vec<u8>, String> {
        // Byte-slicing below is only sound on single-byte chars; non-ASCII
        // input must be refused before any indexing, not during it.
        if !text.is_ascii() {
            return Err(format!("non-ascii hex: {text:?}"));
        }
        if !text.len().is_multiple_of(2) {
            return Err(format!("odd-length hex: {text:?}"));
        }
        (0..text.len())
            .step_by(2)
            .map(|i| {
                u8::from_str_radix(&text[i..i + 2], 16).map_err(|_| format!("bad hex: {text:?}"))
            })
            .collect()
    }
}
