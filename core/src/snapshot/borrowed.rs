use crate::wire::{
    Record,
    value::{JsonValue, Kind},
};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Number, Value};
use std::{borrow::Cow, fmt, ops::Index};

pub(super) enum Node<'a> {
    Null,
    Number(Number),
    String(Cow<'a, str>),
    Array(Vec<Self>),
    Object(Record, Vec<Option<Self>>),
}

fn field_index(record: Record, key: &str) -> Option<usize> {
    record.fields().iter().position(|&field| field == key)
}

impl<'a> Node<'a> {
    pub(super) fn to_value(&self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Number(_) => Value::from(super::number(self).unwrap()),
            Self::String(text) => Value::String(text.to_string()),
            Self::Array(items) => Value::Array(items.iter().map(Self::to_value).collect()),
            Self::Object(record, _) => Value::Object(
                record
                    .output_fields(self)
                    .map(|(key, value)| (key.to_owned(), value.to_value()))
                    .collect(),
            ),
        }
    }

    fn slot(&mut self, key: &str) -> &mut Option<Self> {
        let Self::Object(record, fields) = self else {
            unreachable!()
        };
        &mut fields[field_index(*record, key).unwrap()]
    }

    pub(super) fn redact(&mut self) {
        *self.slot("databaseIdentity") = None;
        if let Some(Self::Array(objects)) = self.slot("objects") {
            for object in objects {
                *object.slot("detail") = None;
            }
        }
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
        match self {
            Self::Object(record, fields) => fields[field_index(*record, key)?].as_ref(),
            _ => None,
        }
    }

    fn ordered_fields(&self, record: Record) -> Option<&[Option<Self>]> {
        match self {
            Self::Object(stored, fields) if *stored == record => Some(fields),
            _ => None,
        }
    }

    fn kind(&self) -> Kind<'_, Self> {
        match self {
            Self::Null => Kind::Null,
            Self::Number(number) => Kind::Number(number),
            Self::String(text) => Kind::String(text),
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
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let snapshot = Seed(Some(Record::Snapshot)).deserialize(&mut deserializer)?;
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
        let mut values = Vec::new();
        values.resize_with(record.fields().len(), || None);
        while let Some(field) = map.next_key_seed(Field(record))? {
            let Some(i) = field else {
                // Extensions still use Serde's UTF-8, numeric, and depth checks.
                map.next_value::<Value>()?;
                continue;
            };
            let key = record.fields()[i];
            let value = map.next_value_seed(Seed(record.child(key)))?;
            // A duplicate key must not hide an invalid redacted field.
            if matches!(
                (record, key),
                (Record::Object, "detail") | (Record::Evidence, "snippet")
            ) && value.as_str().is_none()
            {
                return Err(de::Error::custom("expected a string"));
            }
            values[i] = Some(value);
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
