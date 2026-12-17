use super::{field, rows};
use crate::analysis::parser::Parser;
use crate::wire::value::JsonValue;
use std::fmt::Write;
use std::sync::LazyLock;
use unicode_general_category::{GeneralCategory, get_general_category};

// Snapshot v1 uses Unicode 15.0 for both quoting and case folding.
pub(super) fn assigned(c: char) -> bool {
    static AGE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\p{Age:15.0}").unwrap());
    c.is_ascii() || AGE.is_match(c.encode_utf8(&mut [0; 4]))
}

pub(super) fn printable(c: char) -> bool {
    use GeneralCategory::*;
    c == ' '
        || assigned(c)
            && !matches!(
                get_general_category(c),
                Control
                    | Format
                    | PrivateUse
                    | Surrogate
                    | Unassigned
                    | LineSeparator
                    | ParagraphSeparator
                    | SpaceSeparator
            )
}

pub(super) fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x0b' => out.push_str("\\v"),
            c if c.is_ascii_control() => write!(out, "\\x{:02x}", c as u32).unwrap(),
            c if !c.is_ascii() && !printable(c) && u32::from(c) > 0xffff => {
                write!(out, "\\U{:08x}", u32::from(c)).unwrap()
            }
            c if !c.is_ascii() && !printable(c) => write!(out, "\\u{:04x}", c as u32).unwrap(),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn hex(chars: &mut std::str::Chars<'_>, n: usize) -> Option<u32> {
    (0..n).try_fold(0, |v, _| Some(v * 16 + chars.next()?.to_digit(16)?))
}

pub(super) fn unquote(s: &str) -> Option<Vec<u8>> {
    if let Some(raw) = s
        .strip_prefix('\u{60}')
        .and_then(|v| v.strip_suffix('\u{60}'))
    {
        return (!raw.contains('\u{60}')).then(|| raw.replace('\r', "").into_bytes());
    }
    let delim = s.chars().next()?;
    if !matches!(delim, '"' | '\'') {
        return None;
    }
    let body = s.strip_prefix(delim)?.strip_suffix(delim)?;
    let mut bytes = Vec::new();
    let mut chars = body.chars();
    let mut count = 0;
    while let Some(c) = chars.next() {
        count += 1;
        let c = match c {
            c if c == delim || c == '\n' => return None,
            '\\' => match chars.next()? {
                c if c == delim => delim,
                '\\' => '\\',
                't' => '\t',
                'n' => '\n',
                'r' => '\r',
                'v' => '\x0b',
                'f' => '\x0c',
                'b' => '\x08',
                'a' => '\x07',
                'x' => {
                    bytes.push(hex(&mut chars, 2)? as u8);
                    continue;
                }
                'u' => char::from_u32(hex(&mut chars, 4)?)?,
                'U' => char::from_u32(hex(&mut chars, 8)?)?,
                digit @ '0'..='7' => {
                    let value = digit.to_digit(8)? * 64
                        + chars.next()?.to_digit(8)? * 8
                        + chars.next()?.to_digit(8)?;
                    bytes.push(value.try_into().ok()?);
                    continue;
                }
                _ => return None,
            },
            c => c,
        };
        bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
    }
    (delim == '"' || count == 1).then_some(bytes)
}

// strconv.Unquote preserves bytes in backquoted strings. In interpreted
// strings it decodes each malformed UTF-8 byte as one replacement character.
pub(super) fn unquote_bytes(s: &[u8]) -> Option<Vec<u8>> {
    if let Ok(valid) = std::str::from_utf8(s) {
        return unquote(valid);
    }
    if let Some(body) = s.strip_prefix(b"`").and_then(|b| b.strip_suffix(b"`")) {
        return (!body.contains(&b'`'))
            .then(|| body.iter().copied().filter(|b| *b != b'\r').collect());
    }
    let mut interpreted = String::new();
    for chunk in s.utf8_chunks() {
        interpreted.push_str(chunk.valid());
        interpreted.extend(std::iter::repeat_n(
            char::REPLACEMENT_CHARACTER,
            chunk.invalid().len(),
        ));
    }
    unquote(&interpreted)
}

pub(super) fn push_identifier(out: &mut String, name: &str) {
    if !name.is_empty()
        && name.bytes().enumerate().all(|(i, c)| {
            c.is_ascii_lowercase() || c == b'_' || i > 0 && (c.is_ascii_digit() || c == b'$')
        })
    {
        out.push_str(name);
    } else {
        out.push('"');
        for part in name.split_inclusive('"') {
            out.push_str(part);
            if part.ends_with('"') {
                out.push('"');
            }
        }
        out.push('"');
    }
}

pub(super) fn signature(name: &str) -> (&str, &str) {
    let Some(body) = name.strip_suffix(')') else {
        return (name, "");
    };
    let mut depth = 1;
    let mut quote = None;
    for (i, c) in body.char_indices().rev() {
        if quote == Some(c) {
            quote = None;
        } else if quote.is_none() {
            match c {
                '\'' | '"' => quote = Some(c),
                ')' => depth += 1,
                '(' => {
                    depth -= 1;
                    if depth == 0 {
                        return name.split_at(i);
                    }
                }
                _ => (),
            }
        }
    }
    (name, "")
}

fn ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

fn quoted(s: &str, delim: char) -> Option<(String, &str)> {
    let mut chars = s.strip_prefix(delim)?.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c == delim {
            if !chars.as_str().starts_with(delim) {
                return Some((out, chars.as_str()));
            }
            chars.next();
        }
        out.push(c);
    }
    None
}

fn unicode_ident<'a>(s: &'a str, parser: &mut Parser) -> Option<(String, &'a str)> {
    let tokens = parser.scan(s)?;
    let &[0, ident_end] = tokens.first()? else {
        return None;
    };
    let mut end = ident_end;
    if let Some(&[start, stop]) = tokens.get(1)
        && s[ident_end..start].chars().all(ws)
        && s[start..stop].eq_ignore_ascii_case("uescape")
    {
        let &[start, stop2] = tokens.get(2)?;
        if !s[stop..start].chars().all(ws) {
            return None;
        }
        end = stop2;
    }
    let body = s
        .get(3..ident_end.checked_sub(1)?)?
        .replace("\"\"", "\"")
        .replace('\'', "''");
    // Literal escapes have identifier semantics without NAMEDATALEN clipping.
    let tree = parser.sql(&format!("SELECT U&'{body}'{}", &s[ident_end..end]))?;
    let decoded=tree["stmts"][0]["stmt"]["SelectStmt"]["targetList"][0]["ResTarget"]["val"]["A_Const"]["sval"]["sval"].as_str()?;
    Some((decoded.to_owned(), &s[end..]))
}

fn sql_ident<'a>(s: &'a str, parser: &mut Parser) -> Option<(String, &'a str)> {
    if s.starts_with('"') {
        return quoted(s, '"');
    }
    if s.starts_with("U&\"") || s.starts_with("u&\"") {
        return unicode_ident(s, parser);
    }
    let end = s
        .char_indices()
        .find(|&(i, c)| {
            !(c.is_ascii_alphabetic()
                || c == '_'
                || !c.is_ascii()
                || i > 0 && (c.is_ascii_digit() || c == '$'))
        })
        .map_or(s.len(), |(i, _)| i);
    (end > 0).then(|| (s[..end].to_ascii_lowercase(), &s[end..]))
}

fn qualified(input: &str, parser: &mut Parser) -> Option<[String; 3]> {
    if input.contains('\0') {
        return None;
    }
    let mut tail = input.trim_matches(ws);
    let mut names = [String::new(), String::new(), String::new()];
    for (i, name) in names.iter_mut().enumerate() {
        if i > 0 {
            tail = tail.strip_prefix('.')?.trim_start_matches(ws);
        }
        let (id, rest) = sql_ident(tail, parser)?;
        if id.is_empty() {
            return None;
        }
        *name = id;
        tail = rest.trim_start_matches(ws);
    }
    tail.is_empty().then_some(names)
}

// pg_query clips parsed names. Inspect original tokens only at positions the
// AST identifies as type names, excluding argument names and type modifiers.
fn long_type_ids(spelling: &str, routine: bool, parser: &mut Parser) -> bool {
    if spelling.len() <= 63 {
        return false;
    }
    let sql = if routine {
        format!("CREATE FUNCTION f{spelling} RETURNS integer LANGUAGE sql AS 'SELECT 1'")
    } else {
        format!("SELECT CAST(NULL AS {spelling})")
    };
    let Some(tree) = parser.sql(&sql) else {
        return false;
    };
    let [stmt] = tree["stmts"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
    else {
        return false;
    };
    let stmt = &stmt["stmt"];
    let mut names = Vec::new();
    if routine {
        names.extend(
            rows(&stmt["CreateFunctionStmt"], "parameters")
                .iter()
                .map(|p| &p["FunctionParameter"]["argType"]),
        );
    } else {
        names
            .push(&stmt["SelectStmt"]["targetList"][0]["ResTarget"]["val"]["TypeCast"]["typeName"]);
    }
    let Some(tokens) = parser.scan(&sql) else {
        return false;
    };
    for typ in names {
        if typ["pct_type"] == true {
            continue;
        }
        let Some(loc) = typ["location"].as_u64() else {
            continue;
        };
        let Ok(mut i) = tokens.binary_search_by_key(&(loc as usize), |t| t[0]) else {
            continue;
        };
        while let Some(&[start, end]) = tokens.get(i) {
            let raw = &sql[start..end];
            let after = if raw.starts_with("U&\"") || raw.starts_with("u&\"") {
                let Some((name, rest)) = unicode_ident(&sql[start..], parser) else {
                    break;
                };
                if name.len() > 63 {
                    return true;
                }
                sql.len() - rest.len()
            } else {
                let decoded = if raw.starts_with('"') {
                    quoted(raw, '"').map(|(name, _)| name)
                } else {
                    None
                };
                if decoded.as_deref().unwrap_or(raw).len() > 63 {
                    return true;
                }
                end
            };
            while i < tokens.len() && tokens[i][0] < after {
                i += 1;
            }
            let Some(&[dot_start, dot_end]) = tokens.get(i) else {
                break;
            };
            if &sql[dot_start..dot_end] != "." || !sql[after..dot_start].chars().all(ws) {
                break;
            }
            i += 1;
            if let Some(next) = tokens.get(i)
                && !sql[dot_end..next[0]].chars().all(ws)
            {
                break;
            }
        }
    }
    false
}

pub(super) fn column_names(
    s: &impl JsonValue,
    selector: &str,
    worker: &std::path::Path,
) -> Result<[String; 3], String> {
    let mut parser = Parser::with_worker(0, worker);
    let mut names = qualified(selector, &mut parser)
        .ok_or("--column expects a SQL-qualified schema.table.column")?;
    if names.iter().any(|n| n.len() > 63) {
        let long = field(s, "database").len() > 63
            || rows(s, "objects").iter().any(|o| {
                let name = field(o, "name");
                let (raw, args) = if matches!(field(o, "kind"), "function" | "procedure") {
                    signature(name)
                } else {
                    (name, "")
                };
                raw.len() > 63
                    || field(o, "schema").len() > 63
                    || long_type_ids(args, true, &mut parser)
            })
            || rows(s, "columns").iter().any(|c| {
                field(c, "name").len() > 63 || long_type_ids(field(c, "type"), false, &mut parser)
            });
        if !long {
            for n in &mut names {
                n.truncate(n.floor_char_boundary(63));
            }
        }
    }
    Ok(names)
}
