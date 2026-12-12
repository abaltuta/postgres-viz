use super::Record;
use serde_json::{Number, Value};
use std::ops::Index;

pub(crate) enum Kind<'a, V> {
    Null,
    Bool(bool),
    Number(&'a Number),
    String(&'a str),
    Array(&'a [V]),
    Object,
}

pub(crate) trait JsonValue: Sized + for<'key> Index<&'key str, Output = Self> {
    fn get(&self, key: &str) -> Option<&Self>;
    fn kind(&self) -> Kind<'_, Self>;

    fn ordered_fields(&self, _record: Record) -> Option<&[Option<Self>]> {
        None
    }

    fn as_str(&self) -> Option<&str> {
        match self.kind() {
            Kind::String(text) => Some(text),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Self]> {
        match self.kind() {
            Kind::Array(items) => Some(items),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self.kind() {
            Kind::Number(number) => number.as_f64(),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self.kind() {
            Kind::Number(number) => number.as_i64(),
            _ => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match self.kind() {
            Kind::Number(number) => number.as_u64(),
            _ => None,
        }
    }

    fn is_null(&self) -> bool {
        matches!(self.kind(), Kind::Null)
    }
}

impl JsonValue for Value {
    fn get(&self, key: &str) -> Option<&Self> {
        self.get(key)
    }

    fn kind(&self) -> Kind<'_, Self> {
        match self {
            Self::Null => Kind::Null,
            Self::Bool(value) => Kind::Bool(*value),
            Self::Number(number) => Kind::Number(number),
            Self::String(text) => Kind::String(text),
            Self::Array(items) => Kind::Array(items),
            Self::Object(_) => Kind::Object,
        }
    }
}
