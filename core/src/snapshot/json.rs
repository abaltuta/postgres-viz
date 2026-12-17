use super::selectors::quote;
use serde_json::{Map, Number, Value};

fn whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

fn syntax(ch: u8, context: &str) -> String {
    let c = char::from(ch);
    let quoted = match c {
        '\'' => r"'\''".to_owned(),
        '"' => "'\"'".to_owned(),
        _ => {
            let s = quote(&c.to_string());
            format!("'{}'", &s[1..s.len() - 1])
        }
    };
    format!("invalid character {quoted} {context}")
}

fn root(v: Value) -> Result<Value, String> {
    let kind = match v {
        Value::Object(_) => return Ok(v),
        Value::Null => return Ok(Value::Object(Map::new())),
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Bool(_) => "bool",
        Value::Array(_) => "array",
    };
    Err(format!(
        "json: cannot unmarshal {kind} into Go value of type map[string]interface {{}}"
    ))
}

pub(super) fn decode(bytes: &[u8]) -> Result<Value, String> {
    if let Ok(value) = serde_json::from_slice(bytes) {
        return root(value);
    }
    let input = std::str::from_utf8(bytes).map_err(|_| "expected UTF-8")?;
    // The usual decoder rejects lone UTF-16 surrogates, very large JSON
    // numbers, and deep extensions. Snapshot readers have accepted all three.
    Reader { input, pos: 0 }.read()
}

struct Reader<'a> {
    input: &'a str,
    pos: usize,
}
enum State {
    Value,
    Key(bool),
    ArrayStart,
    Colon,
    Delimiter,
}
enum Frame {
    Object(Map<String, Value>, String),
    Array(Vec<Value>),
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.input.as_bytes().get(self.pos).copied()
    }

    fn byte(&mut self) -> Result<u8, String> {
        let b = self.peek().ok_or("unexpected EOF")?;
        self.pos += 1;
        Ok(b)
    }

    fn unit(&mut self) -> Result<u16, String> {
        let mut code = 0;
        for _ in 0..4 {
            let b = self.byte()?;
            code = code * 16
                + char::from(b)
                    .to_digit(16)
                    .ok_or_else(|| syntax(b, r"in \u hexadecimal character escape"))?
                    as u16;
        }
        Ok(code)
    }

    fn string(&mut self) -> Result<String, String> {
        self.pos += 1;
        let mut text = String::new();
        let mut start = self.pos;
        loop {
            match self.byte()? {
                b'"' => {
                    text.push_str(&self.input[start..self.pos - 1]);
                    return Ok(text);
                }
                b'\\' => {
                    text.push_str(&self.input[start..self.pos - 1]);
                    text.push(match self.byte()? {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\x08',
                        b'f' => '\x0c',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let unit = self.unit()?;
                            if (0xd800..=0xdbff).contains(&unit)
                                && self.input[self.pos..].starts_with("\\u")
                            {
                                let next = self.pos;
                                self.pos += 2;
                                let low = self.unit()?;
                                if (0xdc00..=0xdfff).contains(&low) {
                                    char::from_u32(
                                        0x10000
                                            + (u32::from(unit - 0xd800) << 10)
                                            + u32::from(low - 0xdc00),
                                    )
                                    .unwrap()
                                } else {
                                    self.pos = next;
                                    char::REPLACEMENT_CHARACTER
                                }
                            } else {
                                char::from_u32(u32::from(unit))
                                    .unwrap_or(char::REPLACEMENT_CHARACTER)
                            }
                        }
                        b => return Err(syntax(b, "in string escape code")),
                    });
                    start = self.pos;
                }
                b @ 0..=31 => return Err(syntax(b, "in string literal")),
                _ => (),
            }
        }
    }

    fn digits(&mut self, context: &str) -> Result<(), String> {
        let b = self.peek().ok_or("unexpected EOF")?;
        if !b.is_ascii_digit() {
            return Err(syntax(b, context));
        }
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        Ok(())
    }

    fn number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        if self.peek() == Some(b'0') {
            self.pos += 1;
        } else {
            self.digits("in numeric literal")?;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            self.digits("after decimal point in numeric literal")?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.digits("in exponent of numeric literal")?;
        }
        // All recognized snapshot numbers must be safe integers. An
        // out-of-range sentinel lets the schema report the offending field.
        let n = self.input[start..self.pos]
            .parse::<f64>()
            .unwrap_or(f64::INFINITY);
        Ok(Value::Number(
            Number::from_f64(n).unwrap_or_else(|| Number::from(u64::MAX)),
        ))
    }

    fn literal(&mut self, literal: &str, v: Value) -> Result<Value, String> {
        for want in literal.bytes() {
            let b = self.byte()?;
            if b != want {
                return Err(syntax(
                    b,
                    &format!("in literal {literal} (expecting '{}')", char::from(want)),
                ));
            }
        }
        Ok(v)
    }

    fn read(mut self) -> Result<Value, String> {
        use State::*;
        let mut state = Value;
        let mut stack = Vec::new();
        loop {
            while self.peek().is_some_and(whitespace) {
                self.pos += 1;
            }
            let Some(b) = self.peek() else {
                return Err(if stack.is_empty() {
                    "EOF"
                } else {
                    "unexpected EOF"
                }
                .into());
            };
            let completed = match state {
                Value | ArrayStart if !(matches!(state, ArrayStart) && b == b']') => match b {
                    b'{' | b'[' => {
                        if stack.len() == 10_000 {
                            return Err(syntax(b, "exceeded max depth"));
                        }
                        self.pos += 1;
                        if b == b'{' {
                            stack.push(Frame::Object(Map::new(), String::new()));
                            state = Key(true);
                        } else {
                            stack.push(Frame::Array(Vec::new()));
                            state = ArrayStart;
                        }
                        continue;
                    }
                    b'"' => serde_json::Value::String(self.string()?),
                    b'-' | b'0'..=b'9' => self.number()?,
                    b't' => self.literal("true", true.into())?,
                    b'f' => self.literal("false", false.into())?,
                    b'n' => self.literal("null", serde_json::Value::Null)?,
                    _ => return Err(syntax(b, "looking for beginning of value")),
                },
                Key(empty) if !(empty && b == b'}') => {
                    if b != b'"' {
                        return Err(syntax(b, "looking for beginning of object key string"));
                    }
                    if let Some(Frame::Object(_, key)) = stack.last_mut() {
                        *key = self.string()?;
                    }
                    state = Colon;
                    continue;
                }
                Colon => {
                    if b != b':' {
                        return Err(syntax(b, "after object key"));
                    }
                    self.pos += 1;
                    state = Value;
                    continue;
                }
                _ => {
                    let object = matches!(stack.last(), Some(Frame::Object(..)));
                    self.pos += 1;
                    if b == b',' && matches!(state, Delimiter) {
                        state = if object { Key(false) } else { Value };
                        continue;
                    }
                    if b != if object { b'}' } else { b']' } {
                        return Err(syntax(
                            b,
                            if object {
                                "after object key:value pair"
                            } else {
                                "after array element"
                            },
                        ));
                    }
                    match stack.pop().unwrap() {
                        Frame::Array(a) => a.into(),
                        Frame::Object(m, _) => m.into(),
                    }
                }
            };
            if stack.is_empty() {
                let result = root(completed)?;
                if self.input.as_bytes()[self.pos..]
                    .iter()
                    .any(|&b| !whitespace(b))
                {
                    return Err("trailing data".into());
                }
                return Ok(result);
            }
            // The deepest v1 value is a diagnostic candidate ID. Continue
            // validating nested extension syntax without a recursive Value tree.
            if stack.len() <= 8 {
                match stack.last_mut().unwrap() {
                    Frame::Array(a) => a.push(completed),
                    Frame::Object(m, key) => {
                        m.insert(std::mem::take(key), completed);
                    }
                }
            }
            state = Delimiter;
        }
    }
}
