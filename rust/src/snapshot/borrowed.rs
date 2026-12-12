use super::procedure_ids;
use crate::wire::{
    Record,
    value::{JsonValue, Kind},
};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Number, Value};
use std::{
    borrow::Cow,
    fmt,
    ops::{Index, Range},
    rc::Rc,
};

#[derive(Clone)]
pub(crate) enum Node<'a> {
    Null,
    Bool(bool),
    Number(Number),
    String(Cow<'a, str>),
    CatalogString(Rc<str>, u32, u32),
    SharedString(Rc<str>),
    Array(Vec<Self>),
    Object(Record, Vec<Option<Self>>),
    SharedObject(Record, Rc<Vec<Option<Self>>>, usize),
}

pub(crate) trait StringNode: JsonValue {
    fn own_string(&self) -> Node<'static> {
        Node::String(Cow::Owned(self.as_str().unwrap_or_default().to_owned()))
    }
}

impl StringNode for Value {}

impl StringNode for Node<'_> {
    fn own_string(&self) -> Node<'static> {
        match self {
            Self::CatalogString(row, start, end) => Node::CatalogString(row.clone(), *start, *end),
            Self::SharedString(value) => Node::SharedString(value.clone()),
            _ => Node::String(Cow::Owned(self.as_str().unwrap_or_default().to_owned())),
        }
    }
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
            Self::SharedString(value) => Node::SharedString(value),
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
            Self::SharedObject(record, fields, offset) => Self::Object(
                record,
                fields[offset..offset + record.fields().len()].to_vec(),
            )
            .own_catalog_row(row),
        }
    }

    pub(crate) fn into_value(self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Bool(value) => Value::Bool(value),
            Self::Number(value) => Value::Number(value),
            Self::String(value) => Value::String(value.into_owned()),
            Self::SharedString(value) => Value::String(value.as_ref().to_owned()),
            Self::CatalogString(row, start, end) => {
                Value::String(row[start as usize..end as usize].to_owned())
            }
            Self::Array(items) => Value::Array(items.into_iter().map(Self::into_value).collect()),
            Self::Object(record, fields) => Self::object_value(record, fields),
            Self::SharedObject(record, fields, offset) => Self::object_value(
                record,
                fields[offset..offset + record.fields().len()]
                    .iter()
                    .cloned(),
            ),
        }
    }

    pub(crate) fn object_value(
        record: Record,
        fields: impl IntoIterator<Item = Option<Self>>,
    ) -> Value {
        Value::Object(
            record
                .fields()
                .iter()
                .zip(fields)
                .filter_map(|(&key, field)| Some((key.to_owned(), field?.into_value())))
                .collect(),
        )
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

    pub(super) fn normalize_procedures(&mut self) {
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
                    if let Self::SharedObject(record, fields, offset) = row {
                        let end = *offset + record.fields().len();
                        *row = Self::Object(*record, fields[*offset..end].to_vec());
                    }
                    *row.slot("kind") = Some(Self::String(Cow::Borrowed("procedure")));
                }
            }
        }
        *self.slot("objects") = Some(objects);
    }

    pub(super) fn redact(&mut self) {
        self.normalize_procedures();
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
            Self::SharedObject(record, fields, offset) => {
                fields[offset + field_index(*record, key)?].as_ref()
            }
            _ => None,
        }
    }

    fn ordered_fields(&self, record: Record) -> Option<&[Option<Self>]> {
        let (stored, fields) = match self {
            Self::Object(stored, fields) => (*stored, fields.as_slice()),
            Self::SharedObject(stored, fields, offset) => {
                (*stored, &fields[*offset..offset + stored.fields().len()])
            }
            _ => return None,
        };
        (stored == record
            || matches!(
                (stored, record),
                (Record::CatalogColumn, Record::Column) | (Record::CatalogObject, Record::Object)
            ))
        .then_some(fields)
    }

    fn kind(&self) -> Kind<'_, Self> {
        match self {
            Self::Null => Kind::Null,
            Self::Bool(value) => Kind::Bool(*value),
            Self::Number(number) => Kind::Number(number),
            Self::String(text) => Kind::String(text),
            Self::SharedString(text) => Kind::String(text),
            Self::CatalogString(row, start, end) => {
                Kind::String(&row[*start as usize..*end as usize])
            }
            Self::Array(items) => Kind::Array(items),
            Self::Object(..) | Self::SharedObject(..) => Kind::Object,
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
    decode_record(bytes, Record::Snapshot, content)
}

pub(crate) fn decode_catalog(
    backing: &Rc<str>,
    range: Range<usize>,
    record: Record,
) -> serde_json::Result<Node<'static>> {
    if backing[range.clone()].trim_start().starts_with('[') {
        let mut rows = decode_catalog_rows(backing, record, std::iter::once(range))?;
        return Ok(rows.next().unwrap());
    }
    Ok(
        decode_record(&backing.as_bytes()[range], record, SnapshotContent::Full)?
            .own_catalog_row(backing),
    )
}

pub(crate) fn catalog_row_fields(record: Record) -> &'static [&'static str] {
    match record {
        Record::CatalogColumn => record.fields(),
        // Batched catalog edges omit the foreign-key constraint and position.
        Record::Relationship => &record.fields()[..5],
        _ => unreachable!(),
    }
}

pub(crate) fn decode_catalog_rows(
    backing: &Rc<str>,
    record: Record,
    ranges: impl Iterator<Item = Range<usize>> + Clone,
) -> serde_json::Result<impl Iterator<Item = Node<'static>>> {
    let capacity = ranges.clone().count() * record.fields().len();
    let mut fields = Vec::with_capacity(capacity);
    for range in ranges {
        decode_catalog_row(backing, range, record, &mut fields)?;
    }
    Ok(shared_objects(record, fields))
}

fn decode_catalog_row(
    backing: &Rc<str>,
    range: Range<usize>,
    record: Record,
    fields: &mut Vec<Option<Node<'static>>>,
) -> serde_json::Result<()> {
    let mut deserializer = serde_json::Deserializer::from_slice(&backing.as_bytes()[range]);
    let row = SharedRow {
        record,
        fields,
        capacity: 0,
        content: SnapshotContent::Full,
        convert: |node: Node<'_>| node.own_catalog_row(backing),
    };
    if record == Record::CatalogObject {
        row.deserialize(&mut deserializer)?;
    } else {
        deserializer.deserialize_any(row)?;
    }
    deserializer.end()
}

pub(crate) fn decode_catalog_objects(
    backing: &Rc<str>,
    ranges: impl Iterator<Item = Range<usize>> + Clone,
) -> Result<
    (
        impl Iterator<Item = Node<'static>>,
        impl Iterator<Item = Node<'static>>,
    ),
    String,
> {
    let record = Record::CatalogObject;
    let width = record.fields().len();
    let mut objects = Vec::with_capacity(ranges.clone().count() * width);
    let mut definitions = Vec::new();
    for range in ranges {
        let start = objects.len();
        if decode_catalog_row(backing, range.clone(), record, &mut objects).is_err() {
            objects.truncate(start);
            let value: Value = serde_json::from_str(&backing[range])
                .map_err(|_| "invalid PostgreSQL catalog JSON")?;
            let Value::Object(mut values) = value else {
                return Err("invalid catalog object".into());
            };
            // Catalog-only optional strings discard other JSON types.
            for key in ["parentId", "detail", "sql"] {
                if values.get(key).and_then(Value::as_str).is_none() {
                    values.remove(key);
                }
            }
            let Node::Object(_, values) = Node::from_value(Value::Object(values), Some(record))
            else {
                unreachable!()
            };
            objects.extend(values);
        }
        let row = &mut objects[start..];
        for key in ["parentId", "detail"] {
            let slot = &mut row[field_index(record, key).unwrap()];
            if slot
                .as_ref()
                .and_then(JsonValue::as_str)
                .is_none_or(str::is_empty)
            {
                *slot = None;
            }
        }
        let sql = row[field_index(record, "sql").unwrap()].take();
        if sql
            .as_ref()
            .and_then(JsonValue::as_str)
            .is_some_and(|sql| !sql.is_empty())
        {
            let owner = row[field_index(record, "id").unwrap()].as_ref();
            definitions.extend([Some(owner.cloned().unwrap_or(Node::Null)), sql]);
        }
    }
    Ok((
        shared_objects(record, objects),
        shared_objects(Record::Definition, definitions),
    ))
}

fn decode_record(
    bytes: &[u8],
    record: Record,
    content: SnapshotContent,
) -> serde_json::Result<Node<'_>> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let snapshot = Seed(Some(record), content).deserialize(&mut deserializer)?;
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
        let mut values = vec![None; record.fields().len()];
        read_fields(record, self.1, map, &mut values, |value| value)?;
        Ok(Node::Object(record, values))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        if let Some(
            record @ (Record::Object
            | Record::Column
            | Record::Relationship
            | Record::Definition
            | Record::Evidence),
        ) = self.0
        {
            return read_shared_rows(record, self.1, seq);
        }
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

fn read_fields<'de, 'out, A: MapAccess<'de>>(
    record: Record,
    content: SnapshotContent,
    mut map: A,
    values: &mut [Option<Node<'out>>],
    mut convert: impl FnMut(Node<'de>) -> Node<'out>,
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
                _ => Some(convert(
                    map.next_value_seed(Seed(record.child(key), content))?,
                )),
            };
        } else {
            // Extensions still use Serde's regular UTF-8, numeric, and depth checks.
            map.next_value::<Value>()?;
        }
    }
    Ok(())
}

const ROWS_PER_SLAB: usize = 64;

pub(crate) fn shared_objects(
    record: Record,
    fields: Vec<Option<Node<'_>>>,
) -> impl Iterator<Item = Node<'_>> {
    let fields = Rc::new(fields);
    (0..fields.len())
        .step_by(record.fields().len())
        .map(move |offset| Node::SharedObject(record, fields.clone(), offset))
}

fn read_shared_rows<'de, A: SeqAccess<'de>>(
    record: Record,
    content: SnapshotContent,
    mut seq: A,
) -> Result<Node<'de>, A::Error> {
    let mut items = Vec::new();
    let width = record.fields().len();
    let mut chunk_rows = 8;
    loop {
        let mut fields = Vec::new();
        let mut ended = false;
        for _ in 0..chunk_rows {
            if seq
                .next_element_seed(SharedRow {
                    record,
                    fields: &mut fields,
                    capacity: chunk_rows * width,
                    content,
                    convert: |value| value,
                })?
                .is_none()
            {
                ended = true;
                break;
            }
        }
        if !fields.is_empty() {
            items.extend(shared_objects(record, fields));
        }
        if ended {
            return Ok(Node::Array(items));
        }
        // Keep tail capacity small for short collections.
        let max_rows = if items.len() < 2048 {
            ROWS_PER_SLAB
        } else {
            256
        };
        chunk_rows = (chunk_rows * 2).min(max_rows);
    }
}

struct SharedRow<'a, 'out, F> {
    record: Record,
    fields: &'a mut Vec<Option<Node<'out>>>,
    capacity: usize,
    content: SnapshotContent,
    convert: F,
}

impl<'de, 'out, F: FnMut(Node<'de>) -> Node<'out>> DeserializeSeed<'de> for SharedRow<'_, 'out, F> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de, 'out, F: FnMut(Node<'de>) -> Node<'out>> Visitor<'de> for SharedRow<'_, 'out, F> {
    type Value = ();

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a snapshot row")
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        let Self {
            record,
            fields,
            capacity,
            content,
            convert,
        } = self;
        let width = record.fields().len();
        let offset = fields.len();
        if offset == 0 {
            fields.reserve_exact(capacity);
        }
        fields.resize_with(offset + width, || None);
        read_fields(record, content, map, &mut fields[offset..], convert)
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<Self::Value, A::Error> {
        let offset = self.fields.len();
        for _ in catalog_row_fields(self.record) {
            let value = seq
                .next_element_seed(Seed(None, self.content))?
                .ok_or_else(|| de::Error::custom("incomplete catalog row"))?;
            self.fields.push(Some((self.convert)(value)));
        }
        self.fields
            .resize_with(offset + self.record.fields().len(), || None);
        Ok(())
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
