use std::borrow::Cow;
use std::cell::OnceCell;
use std::ops::Range;

fn snippet(line: &str) -> Cow<'_, str> {
    let line = line.trim();
    let mut space = false;
    for (index, (offset, ch)) in line.char_indices().enumerate() {
        if index == 240 {
            return Cow::Borrowed(&line[..offset]);
        }
        if ch.is_whitespace() {
            if ch != ' ' || space {
                let mut normalized = String::with_capacity(line.len().min(240));
                normalized.push_str(&line[..offset]);
                let suffix = line[offset..].chars().filter_map(|ch| {
                    let whitespace = ch.is_whitespace();
                    let duplicate = space && whitespace;
                    space = whitespace;
                    (!duplicate).then_some(if whitespace { ' ' } else { ch })
                });
                normalized.extend(suffix.take(240 - index));
                return Cow::Owned(normalized);
            }
            space = true;
        } else {
            space = false;
        }
    }
    Cow::Borrowed(line)
}

#[test]
fn normalizes_and_truncates_source_lines_by_character() {
    let text = format!("  α\t β    {}   ", "é".repeat(240));
    let expected = format!("α β {}", "é".repeat(236));
    assert_eq!(snippet(&text), expected);
    let canonical = format!("   {} β   ", "é".repeat(240));
    assert_eq!(snippet(&canonical), "é".repeat(240));
}

pub(super) fn unique_offset(definition: &str, sql: &str) -> Option<usize> {
    let start = definition.find(sql)?;
    (definition.rfind(sql) == Some(start)).then_some(start)
}

struct Line {
    start: usize,
    snippet: OnceCell<String>,
}

pub(super) struct EvidenceSource<'a> {
    pub(super) sql: &'a str,
    pub(super) definition_start: Option<usize>,
    lines: OnceCell<Vec<Line>>,
    utf16_blocks: OnceCell<Vec<usize>>,
}

impl<'a> EvidenceSource<'a> {
    pub(super) fn new(sql: &'a str, definition: &str) -> Self {
        let definition_start =
            unique_offset(definition, sql).map(|start| definition[..start].encode_utf16().count());
        Self::at(sql, definition_start)
    }

    pub(super) fn at(sql: &'a str, definition_start: Option<usize>) -> Self {
        Self {
            sql,
            definition_start,
            lines: OnceCell::new(),
            utf16_blocks: OnceCell::new(),
        }
    }

    pub(super) fn snippet(&self, pos: usize) -> &str {
        if !self.sql.is_char_boundary(pos) {
            return "";
        }
        let lines = self.lines.get_or_init(|| {
            std::iter::once(0)
                .chain(self.sql.match_indices('\n').map(|(i, _)| i + 1))
                .map(|start| Line {
                    start,
                    snippet: OnceCell::new(),
                })
                .collect()
        });
        let index = lines.partition_point(|line| line.start <= pos) - 1;
        let line = &lines[index];
        line.snippet.get_or_init(|| {
            let end = lines
                .get(index + 1)
                .map_or(self.sql.len(), |next| next.start - 1);
            snippet(&self.sql[line.start..end]).into_owned()
        })
    }

    pub(super) fn identifier_bytes(
        &self,
        tokens: &[[usize; 2]],
        pos: usize,
        parts: &[&str],
        call: bool,
    ) -> Option<Range<usize>> {
        let mut i = tokens.binary_search_by_key(&pos, |r| r[0]).ok()?;
        let mut start = i;
        let token = |i: usize| {
            let &[a, b] = tokens.get(i)?;
            self.sql.get(a..b)
        };
        for (j, part) in parts.iter().enumerate() {
            if j > 0 {
                while !call && start > 0 && token(i) == Some(")") && token(start - 1) == Some("(") {
                    start -= 1;
                    i += 1;
                }
                if token(i)? != "." {
                    return None;
                }
                i += 1;
            }
            let raw = token(i)?;
            i += 1;
            if raw.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("U&\"")) {
                if token(i).is_some_and(|t| t.eq_ignore_ascii_case("uescape")) {
                    i += 2;
                }
                continue;
            }
            let mut word =
                if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                    inner.replace("\"\"", "\"")
                } else {
                    raw.to_ascii_lowercase()
                };
            word.truncate(word.floor_char_boundary(63));
            if word != *part {
                return None;
            }
        }
        if i <= start || call && token(i) != Some("(") {
            return None;
        }
        Some(tokens[start][0]..tokens.get(i - 1)?[1])
    }

    pub(super) fn utf16_range(&self, bytes: Range<usize>) -> Option<Range<usize>> {
        let start = self.position(bytes.start)?;
        let len = self.sql.get(bytes)?.encode_utf16().count();
        Some(start..start + len)
    }

    pub(super) fn position(&self, pos: usize) -> Option<usize> {
        let prefix = self.definition_start?;
        if !self.sql.is_char_boundary(pos) {
            return None;
        }
        // Parser locations are bytes. Bound the UTF-16 conversion for every
        // evidence record, including out-of-order visits on long Unicode lines.
        const BLOCK: usize = 256;
        let blocks = self.utf16_blocks.get_or_init(|| {
            if self.sql.is_ascii() {
                return Vec::new();
            }
            let mut offsets = vec![0];
            let mut start = 0;
            let mut units = 0;
            for byte in (BLOCK..=self.sql.len()).step_by(BLOCK) {
                let end = self.sql.floor_char_boundary(byte);
                units += self.sql[start..end].encode_utf16().count();
                offsets.push(units);
                start = end;
            }
            offsets
        });
        if blocks.is_empty() {
            return Some(prefix + pos);
        }
        let block = pos / BLOCK;
        let start = self.sql.floor_char_boundary(block * BLOCK);
        Some(prefix + blocks[block] + self.sql[start..pos].encode_utf16().count())
    }
}

#[test]
fn repeated_references_share_their_normalized_source_line() {
    let sql = "𐐀a   +\tb\nc";
    let source = EvidenceSource::new(sql, sql);
    let first = source.snippet(0);
    let second = source.snippet(sql.find('b').unwrap());
    assert_eq!(first, "𐐀a + b");
    assert_eq!(second, first);
    assert_eq!(first.as_ptr(), second.as_ptr());
}

#[test]
fn evidence_source_preserves_snippets_and_utf16_at_byte_boundaries() {
    let sql = format!("\t  select   {}🗺x\n\n  a\tb  \n", "é".repeat(252));
    let source = EvidenceSource::new(&sql, &format!("--🗺\n{sql}"));
    let prefix = "--🗺\n".encode_utf16().count();
    for (pos, _) in sql
        .char_indices()
        .chain(std::iter::once((sql.len(), '\0')))
        .rev()
    {
        assert_eq!(
            source.position(pos),
            Some(prefix + sql[..pos].encode_utf16().count())
        );
        let line = &sql[sql[..pos].rfind('\n').map_or(0, |i| i + 1)
            ..sql[pos..].find('\n').map_or(sql.len(), |i| pos + i)];
        let snippet: String = line
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(240)
            .collect();
        assert_eq!(source.snippet(pos), snippet);
    }
    let inside_char = sql.find('🗺').unwrap() + 1;
    assert_eq!(source.snippet(inside_char), "");
    assert_eq!(source.position(inside_char), None);
    assert_eq!(EvidenceSource::new("x", "x x").position(0), None);
    assert_eq!(EvidenceSource::new("aa", "aaa").position(0), None);
    assert_eq!(EvidenceSource::new("x", "abc").position(0), None);
    assert_eq!(unique_offset("𐐀x", "x"), Some(4));
    assert_eq!(EvidenceSource::new("x", "𐐀x").position(0), Some(2));
}
