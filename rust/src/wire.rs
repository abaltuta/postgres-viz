use serde_json::Value;
use std::io::{self, Write};

pub(crate) mod value;
use value::{JsonValue, Kind};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Record {
    Snapshot,
    Filters,
    Object,
    CatalogObject,
    Column,
    CatalogColumn,
    Relationship,
    Definition,
    Evidence,
    Diagnostics,
    Diagnostic,
    Hop,
    ReferenceEvidence,
}

impl Record {
    pub(crate) const fn fields(self) -> &'static [&'static str] {
        match self {
            Self::Snapshot => &[
                "format",
                "version",
                "capturedAt",
                "database",
                "databaseIdentity",
                "schemas",
                "objects",
                "columns",
                "relationships",
                "definitions",
                "evidence",
                "diagnostics",
            ],
            Self::Filters => &["include", "exclude"],
            Self::Object => &["id", "schema", "name", "kind", "parentId", "detail"],
            Self::CatalogObject => &["id", "schema", "name", "kind", "parentId", "detail", "sql"],
            Self::Column => &["id", "objectId", "name", "type", "position"],
            Self::CatalogColumn => &["id", "objectId", "name", "type", "position", "typeOID"],
            Self::Relationship => &[
                "id",
                "source",
                "target",
                "kind",
                "provenance",
                "constraintId",
                "position",
            ],
            Self::Definition => &["ownerId", "sql"],
            Self::Evidence => &[
                "id",
                "relationshipId",
                "ownerId",
                "provenance",
                "snippet",
                "start",
                "end",
            ],
            Self::Diagnostics => &["warnings", "unresolved"],
            Self::Diagnostic => &["ownerId", "identifier", "reason", "snippet", "candidateIds"],
            Self::Hop => &[
                "id",
                "source",
                "target",
                "kind",
                "provenance",
                "constraintId",
                "position",
                "sourceName",
                "targetName",
                "evidence",
                "definition",
            ],
            Self::ReferenceEvidence => &[
                "id",
                "relationshipId",
                "ownerId",
                "provenance",
                "snippet",
                "start",
                "end",
                "definition",
            ],
        }
    }

    pub(crate) fn child(self, key: &str) -> Option<Self> {
        Some(match key {
            "schemas" => Self::Filters,
            "objects" => Self::Object,
            "columns" => Self::Column,
            "relationships" => Self::Relationship,
            "definitions" => Self::Definition,
            "diagnostics" => Self::Diagnostics,
            "unresolved" => Self::Diagnostic,
            "evidence" if self == Self::Hop => Self::ReferenceEvidence,
            "evidence" => Self::Evidence,
            _ => return None,
        })
    }

    pub(crate) fn fields_with_values<V: JsonValue>(
        self,
        row: &V,
    ) -> impl Iterator<Item = (&'static str, Option<&V>)> {
        let ordered = row.ordered_fields(self);
        self.fields().iter().enumerate().map(move |(i, &key)| {
            let value = match ordered {
                Some(fields) => fields.get(i).and_then(Option::as_ref),
                None => row.get(key),
            };
            (key, value)
        })
    }

    fn omit(self, key: &str, v: &impl JsonValue) -> bool {
        match key {
            "databaseIdentity" | "parentId" | "detail" | "constraintId" | "definition" => {
                v.as_str().is_none_or(str::is_empty)
            }
            "candidateIds" => v.as_array().is_none_or(<[_]>::is_empty),
            "position" if self != Self::Column => v.as_f64() == Some(0.0),
            "start" | "end" => v.is_null(),
            _ => false,
        }
    }

    fn write<W: Write>(self, w: &mut W, row: &impl JsonValue) -> io::Result<()> {
        w.write_all(b"{")?;
        let mut first = true;
        for (key, field) in self.fields_with_values(row) {
            let Some(v) = field else { continue };
            if self.omit(key, v) {
                continue;
            }
            w.write_all(if first { b"\"" } else { b",\"" })?;
            first = false;
            w.write_all(key.as_bytes())?;
            w.write_all(b"\":")?;
            value(w, v, self.child(key))?;
        }
        w.write_all(b"}")
    }

    pub(crate) fn json(self, row: &Value) -> String {
        let mut out = Vec::new();
        self.write(&mut out, row).expect("in-memory JSON writer");
        String::from_utf8(out).expect("JSON is UTF-8")
    }
}

// encoding/json escapes HTML punctuation and both JavaScript line separators.
// Copy all intervening bytes together, including UTF-8 text in SQL definitions.
fn string<W: Write>(w: &mut W, s: &str) -> io::Result<()> {
    w.write_all(b"\"")?;
    let b = s.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        let mut control = *b"\\u0000";
        let escaped: &[u8] = match b[i] {
            b'"' => br#"\""#,
            b'\\' => br"\\",
            b'\t' => br"\t",
            b'\n' => br"\n",
            b'\r' => br"\r",
            8 => br"\b",
            12 => br"\f",
            b'<' => br"\u003c",
            b'>' => br"\u003e",
            b'&' => br"\u0026",
            n @ 0..=31 => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                control[4] = HEX[usize::from(n / 16)];
                control[5] = HEX[usize::from(n % 16)];
                &control
            }
            0xe2 if b[i..].starts_with(&[0xe2, 0x80, 0xa8]) => br"\u2028",
            0xe2 if b[i..].starts_with(&[0xe2, 0x80, 0xa9]) => br"\u2029",
            _ => {
                i += 1;
                continue;
            }
        };
        w.write_all(&b[start..i])?;
        w.write_all(escaped)?;
        i += if b[i] == 0xe2 { 3 } else { 1 };
        start = i;
    }
    w.write_all(&b[start..])?;
    w.write_all(b"\"")
}

pub(crate) fn json_string(s: &str) -> String {
    let mut buf = Vec::new();
    string(&mut buf, s).expect("in-memory JSON writer");
    String::from_utf8(buf).expect("JSON is UTF-8")
}

fn value<W: Write>(w: &mut W, v: &impl JsonValue, record: Option<Record>) -> io::Result<()> {
    match v.kind() {
        Kind::Array(items) => {
            w.write_all(b"[")?;
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    w.write_all(b",")?;
                }
                value(w, item, record)?;
            }
            w.write_all(b"]")
        }
        Kind::Object => record.expect("validated snapshot record").write(w, v),
        Kind::Null => w.write_all(b"null"),
        Kind::String(s) => string(w, s),
        Kind::Number(n) => write!(
            w,
            "{}",
            n.as_i64().unwrap_or_else(|| n.as_f64().unwrap() as i64)
        ),
        Kind::Bool(v) => w.write_all(if v { b"true" } else { b"false" }),
    }
}

/// Write a validated v1 snapshot in the CLI file format.
pub fn write_snapshot<W: Write>(mut writer: W, data: &impl JsonValue) -> io::Result<()> {
    Record::Snapshot.write(&mut writer, data)?;
    writer.write_all(b"\n")
}

/// Encode a validated snapshot for a live viewer response.
pub fn marshal_snapshot(data: &impl JsonValue) -> Vec<u8> {
    let mut out = Vec::new();
    Record::Snapshot
        .write(&mut out, data)
        .expect("in-memory JSON writer");
    out
}
