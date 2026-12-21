use serde_json::Value;
use std::io::{self, Write};

pub(crate) mod value;
use value::{JsonValue, Kind};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Record {
    Snapshot,
    Filters,
    Object,
    Column,
    Relationship,
    Definition,
    Evidence,
    Diagnostics,
    Diagnostic,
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
            Self::Column => &["id", "objectId", "name", "type", "position"],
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

    pub(crate) fn output_fields<V: JsonValue>(
        self,
        row: &V,
    ) -> impl Iterator<Item = (&'static str, &V)> {
        self.fields_with_values(row)
            .filter_map(move |(key, value)| {
                let value = value?;
                (!self.omit(key, value)).then_some((key, value))
            })
    }

    fn omit(self, key: &str, v: &impl JsonValue) -> bool {
        match key {
            "databaseIdentity" | "parentId" | "detail" | "constraintId" => {
                v.as_str().is_none_or(str::is_empty)
            }
            "candidateIds" => v.as_array().is_none_or(<[_]>::is_empty),
            "position" if self != Self::Column => v.as_f64() == Some(0.0),
            "start" | "end" => v.is_null(),
            _ => false,
        }
    }
}

pub(crate) fn json_string(s: &str) -> String {
    serde_json::to_string(s).expect("strings serialize to JSON")
}

// Preserve snapshot field order and omission rules for both captured and borrowed data.
pub(crate) struct Ordered<'a, V>(pub &'a V, pub Option<Record>);

impl<V: JsonValue> serde::Serialize for Ordered<'_, V> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self(row, record) = *self;
        match row.kind() {
            Kind::Array(items) => {
                serializer.collect_seq(items.iter().map(|item| Ordered(item, record)))
            }
            Kind::Object => {
                let record = record.expect("validated snapshot record");
                serializer.collect_map(
                    record
                        .output_fields(row)
                        .map(|(key, value)| (key, Ordered(value, record.child(key)))),
                )
            }
            Kind::Null => serializer.serialize_unit(),
            Kind::String(s) => serializer.serialize_str(s),
            Kind::Number(n) => {
                serializer.serialize_i64(n.as_i64().unwrap_or_else(|| n.as_f64().unwrap() as i64))
            }
            Kind::Bool(v) => serializer.serialize_bool(v),
        }
    }
}

/// Write a validated v1 snapshot in the CLI file format.
pub fn write_snapshot<W: Write>(mut writer: W, data: &impl JsonValue) -> io::Result<()> {
    serde_json::to_writer(&mut writer, &Ordered(data, Some(Record::Snapshot)))?;
    writer.write_all(b"\n")
}

/// Encode a validated snapshot for a live viewer response.
pub fn marshal_snapshot(data: &Value) -> Vec<u8> {
    serde_json::to_vec(&Ordered(data, Some(Record::Snapshot))).expect("validated snapshot")
}
