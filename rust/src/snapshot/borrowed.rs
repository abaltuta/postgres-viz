use super::procedure_ids;
use crate::wire::{
    Record,
    value::{JsonValue, Kind},
};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Number, Value};
use std::{borrow::Cow, fmt, ops::Index, rc::Rc};

pub(crate) enum Node<'a> {
    Null,
    Bool(bool),
    Number(Number),
    String(Cow<'a, str>),
    CatalogString(Rc<str>, u32, u32),
    Array(Vec<Self>),
    Object(Record, Vec<Option<Self>>),
}

fn field_index(record: Record, key: &str) -> Option<usize> {
    record.fields().iter().position(|&field| field == key)
}

impl<'a> Node<'a> {
    pub(crate) fn slot(&mut self, key: &str) -> &mut Option<Self> {
        let Self::Object(record, fields) = self else {
            unreachable!()
        };
        &mut fields[field_index(*record, key).unwrap()]
    }

    pub(crate) fn array_mut(&mut self, key: &str) -> &mut Vec<Self> {
        let Some(Self::Array(items)) = self.slot(key) else {
            unreachable!()
        };
        items
    }

    fn own_catalog_row(self, row: &Rc<str>) -> Node<'static> {
        match self {
            Self::Null => Node::Null,
            Self::Bool(value) => Node::Bool(value),
            Self::Number(value) => Node::Number(value),
            Self::String(Cow::Borrowed(value)) => {
                // Serde borrows unescaped strings directly from this row's input slice.
                let start = value.as_ptr() as usize - row.as_ptr() as usize;
                let end = start + value.len();
                if let Ok(end) = u32::try_from(end) {
                    Node::CatalogString(row.clone(), start as u32, end)
                } else {
                    Node::String(Cow::Owned(value.to_owned()))
                }
            }
            Self::String(Cow::Owned(value)) => Node::String(Cow::Owned(value)),
            Self::CatalogString(row, start, end) => Node::CatalogString(row, start, end),
            Self::Array(items) => Node::Array(
                items
                    .into_iter()
                    .map(|item| item.own_catalog_row(row))
                    .collect(),
            ),
            Self::Object(record, fields) => Node::Object(
                record,
                fields
                    .into_iter()
                    .map(|field| field.map(|value| value.own_catalog_row(row)))
                    .collect(),
            ),
        }
    }

    pub(crate) fn into_value(self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Bool(value) => Value::Bool(value),
            Self::Number(value) => Value::Number(value),
            Self::String(value) => Value::String(value.into_owned()),
            Self::CatalogString(row, start, end) => {
                Value::String(row[start as usize..end as usize].to_owned())
            }
            Self::Array(items) => Value::Array(items.into_iter().map(Self::into_value).collect()),
            Self::Object(record, fields) => Value::Object(
                record
                    .fields()
                    .iter()
                    .zip(fields)
                    .filter_map(|(&key, field)| {
                        let field = field?;
                        Some((key.to_owned(), field.into_value()))
                    })
                    .collect(),
            ),
        }
    }

    pub(crate) fn from_value(value: Value, record: Option<Record>) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(value) => Self::Bool(value),
            Value::Number(value) => Self::Number(value),
            Value::String(value) => Self::String(Cow::Owned(value)),
            Value::Array(items) => Self::Array(
                items
                    .into_iter()
                    .map(|item| Self::from_value(item, record))
                    .collect(),
            ),
            Value::Object(mut fields) => {
                let record = record.expect("known snapshot record");
                Self::Object(
                    record,
                    record
                        .fields()
                        .iter()
                        .map(|&key| {
                            fields
                                .remove(key)
                                .map(|field| Self::from_value(field, record.child(key)))
                        })
                        .collect(),
                )
            }
        }
    }

    pub(super) fn redact(&mut self) {
        let mut objects = self.slot("objects").take().unwrap();
        let procedures = procedure_ids(self);
        if !procedures.is_empty() {
            let Self::Array(rows) = &mut objects else {
                unreachable!()
            };
            for row in rows {
                if row["kind"].as_str() == Some("function")
                    && procedures.contains(row["id"].as_str().unwrap())
                {
                    *row.slot("kind") = Some(Self::String(Cow::Borrowed("procedure")));
                }
            }
        }
        let Self::Array(rows) = &mut objects else {
            unreachable!()
        };
        for row in rows {
            *row.slot("detail") = None;
        }
        *self.slot("objects") = Some(objects);
        *self.slot("databaseIdentity") = None;
        for field in ["definitions", "evidence"] {
            *self.slot(field) = Some(Self::Array(Vec::new()));
        }
        let diagnostics = self.slot("diagnostics").as_mut().unwrap();
        for field in ["warnings", "unresolved"] {
            *diagnostics.slot(field) = Some(Self::Array(Vec::new()));
        }
    }
}

impl JsonValue for Node<'_> {
    fn get(&self, key: &str) -> Option<&Self> {
        let Self::Object(record, fields) = self else {
            return None;
        };
        fields[field_index(*record, key)?].as_ref()
    }

    fn kind(&self) -> Kind<'_, Self> {
        match self {
            Self::Null => Kind::Null,
            Self::Bool(value) => Kind::Bool(*value),
            Self::Number(number) => Kind::Number(number),
            Self::String(text) => Kind::String(text),
            Self::CatalogString(row, start, end) => {
                Kind::String(&row[*start as usize..*end as usize])
            }
            Self::Array(items) => Kind::Array(items),
            Self::Object(..) => Kind::Object,
        }
    }
}

impl<'a> Index<&str> for Node<'a> {
    type Output = Self;

    fn index(&self, key: &str) -> &Self {
        self.get(key).unwrap_or(&Self::Null)
    }
}

pub(super) fn decode(bytes: &[u8]) -> serde_json::Result<Node<'_>> {
    decode_record(bytes, Record::Snapshot)
}

pub(crate) fn decode_catalog(data: &str, record: Record) -> serde_json::Result<Node<'static>> {
    let row = Rc::<str>::from(data);
    Ok(decode_record(row.as_bytes(), record)?.own_catalog_row(&row))
}

fn decode_record(bytes: &[u8], record: Record) -> serde_json::Result<Node<'_>> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let snapshot = Seed(Some(record)).deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(snapshot)
}

struct Seed(Option<Record>);

impl<'de> DeserializeSeed<'de> for Seed {
    type Value = Node<'de>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Seed {
    type Value = Node<'de>;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a snapshot value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let record = self
            .0
            .ok_or_else(|| de::Error::custom("unexpected object"))?;
        let fields = record.fields();
        let mut values = Vec::with_capacity(fields.len());
        values.resize_with(fields.len(), || None);
        while let Some(field) = map.next_key_seed(Field(record))? {
            if let Some(i) = field {
                values[i] = Some(map.next_value_seed(Seed(record.child(fields[i])))?);
            } else {
                // Extensions still use Serde's regular UTF-8, numeric, and depth checks.
                map.next_value::<Value>()?;
            }
        }
        Ok(Node::Object(record, values))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(Seed(self.0))? {
            items.push(item);
        }
        Ok(Node::Array(items))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Node::Null)
    }

    fn visit_borrowed_str<E: de::Error>(self, text: &'de str) -> Result<Self::Value, E> {
        Ok(Node::String(Cow::Borrowed(text)))
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Self::Value, E> {
        Ok(Node::String(Cow::Owned(text.to_owned())))
    }

    fn visit_u64<E: de::Error>(self, number: u64) -> Result<Self::Value, E> {
        Ok(Node::Number(number.into()))
    }

    fn visit_i64<E: de::Error>(self, number: i64) -> Result<Self::Value, E> {
        Ok(Node::Number(number.into()))
    }

    fn visit_f64<E: de::Error>(self, number: f64) -> Result<Self::Value, E> {
        Ok(Node::Number(Number::from_f64(number).unwrap()))
    }
}

struct Field(Record);

impl<'de> DeserializeSeed<'de> for Field {
    type Value = Option<usize>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_identifier(self)
    }
}

impl Visitor<'_> for Field {
    type Value = Option<usize>;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a snapshot field name")
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Self::Value, E> {
        Ok(field_index(self.0, text))
    }
}
