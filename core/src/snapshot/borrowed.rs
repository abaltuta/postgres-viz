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
                    .fields_with_values(self)
                    .filter_map(|(key, value)| {
                        let value = value?;
                        (!record.omit(key, value)).then(|| (key.to_owned(), value.to_value()))
                    })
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

#[derive(Clone, Copy)]
pub(super) enum SnapshotContent {
    Full,
    Structure,
}

pub(super) fn decode(bytes: &[u8], content: SnapshotContent) -> serde_json::Result<Node<'_>> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let snapshot = Seed(Some(Record::Snapshot), content).deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(snapshot)
}

struct Seed(Option<Record>, SnapshotContent);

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

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        let record = self
            .0
            .ok_or_else(|| de::Error::custom("unexpected object"))?;
        let mut values = Vec::new();
        values.resize_with(record.fields().len(), || None);
        read_fields(record, self.1, map, &mut values)?;
        Ok(Node::Object(record, values))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(Seed(self.0, self.1))? {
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

struct DiscardString;

impl<'de> DeserializeSeed<'de> for DiscardString {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for DiscardString {
    type Value = ();

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a string")
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
}

fn read_fields<'de, A: MapAccess<'de>>(
    record: Record,
    content: SnapshotContent,
    mut map: A,
    values: &mut [Option<Node<'de>>],
) -> Result<(), A::Error> {
    let fields = record.fields();
    while let Some(field) = map.next_key_seed(Field(record))? {
        if let Some(i) = field {
            let key = fields[i];
            values[i] = match (content, record, key) {
                (SnapshotContent::Structure, Record::Object, "detail") => {
                    map.next_value_seed(DiscardString)?;
                    None
                }
                (SnapshotContent::Structure, Record::Evidence, "snippet") => {
                    map.next_value_seed(DiscardString)?;
                    // Validation still requires the field before redaction drops the evidence.
                    Some(Node::String(Cow::Borrowed("")))
                }
                _ => Some(map.next_value_seed(Seed(record.child(key), content))?),
            };
        } else {
            // Extensions still use Serde's regular UTF-8, numeric, and depth checks.
            map.next_value::<Value>()?;
        }
    }
    Ok(())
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
