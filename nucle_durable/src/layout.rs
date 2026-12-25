//! # JSON that another program has written anew
//!
//! `jq -c`, Python's `json`, an editor: each writes a document in a layout of its
//! own, and may write characters and numbers in another way. The values are the
//! same, and the checksum is of the text. So the text is made again as this
//! program writes it, and only the checksum says whether it is what was saved.

/// How a document is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layout {
    Compact,
    /// Two spaces for each level, as `serde_json` has it.
    Pretty,
    /// Compact, with a number that is whole in digits alone, whatever type it is
    /// of: `3.0` and `3e0` are `3`. Not for a checksum, but to be read.
    WholeNumbers,
}

enum Token<'a> {
    /// One of `{}[],:`.
    Mark(u8),
    /// A string with its quotes.
    Text(&'a [u8]),
    /// A number, `true`, `false` or `null`.
    Word(&'a [u8]),
}

/// The tokens of a text. It ends early where there is none.
struct Tokens<'a> {
    rest: &'a [u8],
}

impl<'a> Tokens<'a> {
    fn is_done(&mut self) -> bool {
        self.rest = self.rest.trim_ascii_start();
        self.rest.is_empty()
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        if self.is_done() {
            return None;
        }
        let first = self.rest[0];
        let length = match first {
            b'{' | b'}' | b'[' | b']' | b',' | b':' => 1,
            b'"' => {
                let mut is_escaped = false;
                let end = self.rest[1..].iter().position(|&byte| {
                    let ends = byte == b'"' && !is_escaped;
                    is_escaped = byte == b'\\' && !is_escaped;
                    ends
                });
                end? + 2
            }
            _ => self.rest.iter().position(|byte| !byte.is_ascii_alphanumeric() && !b"+-.".contains(byte)).unwrap_or(self.rest.len()),
        };
        if length == 0 {
            return None;
        }
        let (token, rest) = self.rest.split_at(length);
        self.rest = rest;
        Some(match first {
            b'"' => Token::Text(token),
            _ if length == 1 && b"{}[],:".contains(&first) => Token::Mark(first),
            _ => Token::Word(token),
        })
    }
}

/// A string as this program writes it: another may write `é` as `\u00e9`.
fn text_as_ours(text: &[u8]) -> Option<Vec<u8>> {
    if !text.contains(&b'\\') {
        return Some(text.to_vec());
    }
    let meant: String = serde_json::from_slice(text).ok()?;
    serde_json::to_vec(&meant).ok()
}

/// A number, `true`, `false` or `null` as this program writes it.
fn word_as_ours(word: &[u8], layout: Layout) -> Option<Vec<u8>> {
    if [&b"true"[..], b"false", b"null"].contains(&word) {
        return Some(word.to_vec());
    }
    let digits = word.strip_prefix(b"-").unwrap_or(word);
    if digits.iter().all(u8::is_ascii_digit) {
        return Some(word.to_vec());
    }
    let number: f64 = std::str::from_utf8(word).ok()?.parse().ok()?;
    // Whole numbers up to there are all told apart.
    let is_whole = number.fract() == 0.0 && number.abs() < (1u64 << 53) as f64;
    if layout == Layout::WholeNumbers && is_whole { Some((number as i64).to_string().into_bytes()) } else { serde_json::to_vec(&number).ok() }
}

/// The top-level object in `text` in another layout, without its `sha256` field
/// ([`sum_in`]) and with the others in the order they have. `None` if there is no such
/// object, or something besides.
pub(crate) fn written_as(text: &[u8], layout: Layout) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let new_line = |out: &mut Vec<u8>, depth: usize| {
        if layout == Layout::Pretty {
            out.push(b'\n');
            out.resize(out.len() + 2 * depth, b' ');
        }
    };
    let mut tokens = Tokens { rest: text };
    let Some(Token::Mark(b'{')) = tokens.next() else { return None };
    out.push(b'{');
    let mut depth = 1usize;
    // Whether nothing is written yet at this level, and whether a field of the
    // object comes next. Its commas wait for the field after them, because the
    // `sha256` field is left out with one.
    let (mut is_first, mut at_field) = (true, true);
    while depth > 0 {
        match tokens.next()? {
            Token::Text(name) if depth == 1 && at_field => {
                let name = text_as_ours(name)?;
                at_field = false;
                let Some(Token::Mark(b':')) = tokens.next() else { return None };
                if name == b"\"sha256\"" {
                    let Some(Token::Text(_)) = tokens.next() else { return None };
                    continue;
                }
                if !is_first {
                    out.push(b',');
                }
                is_first = false;
                new_line(&mut out, 1);
                out.extend_from_slice(&name);
                out.extend_from_slice(if layout == Layout::Pretty { b": " } else { b":" });
            }
            Token::Mark(b',') if depth == 1 => at_field = true,
            Token::Mark(b',') => {
                out.push(b',');
                new_line(&mut out, depth);
            }
            Token::Mark(b':') => out.extend_from_slice(if layout == Layout::Pretty { b": " } else { b":" }),
            Token::Mark(mark @ (b'}' | b']')) => {
                depth -= 1;
                if !is_first {
                    new_line(&mut out, depth);
                }
                is_first = false;
                out.push(mark);
            }
            value => {
                if is_first && depth > 1 {
                    new_line(&mut out, depth);
                }
                is_first = false;
                match value {
                    Token::Mark(mark) => {
                        depth += 1;
                        is_first = true;
                        out.push(mark);
                    }
                    Token::Text(text) => out.extend_from_slice(&text_as_ours(text)?),
                    Token::Word(word) => out.extend_from_slice(&word_as_ours(word, layout)?),
                }
            }
        }
    }
    tokens.is_done().then_some(out)
}

/// What the `sha256` field of a top-level object says, if it has one.
pub(crate) fn sum_in(text: &[u8]) -> Option<String> {
    let mut tokens = Tokens { rest: text };
    let Some(Token::Mark(b'{')) = tokens.next() else { return None };
    let (mut depth, mut at_field) = (1usize, true);
    while depth > 0 {
        match tokens.next()? {
            Token::Text(name) if depth == 1 && at_field => {
                at_field = false;
                let is_sum = text_as_ours(name)? == b"\"sha256\"";
                let Some(Token::Mark(b':')) = tokens.next() else { return None };
                if is_sum {
                    let Some(Token::Text(value)) = tokens.next() else { return None };
                    return serde_json::from_slice(value).ok();
                }
            }
            Token::Mark(b',') if depth == 1 => at_field = true,
            Token::Mark(b'{' | b'[') => depth += 1,
            Token::Mark(b'}' | b']') => depth -= 1,
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Whatever another program made of it, the text is made again as it was.
    #[test]
    fn a_text_is_made_again_as_serde_json_writes_it() {
        let value = json!({
            "a": [1, -2, 0.5, 3.0, 1e300, -2.5e-9, [], {}, [[]], {"b": {"c": null}}, true, "x"],
            "sha256": "no sum", "é\"\\\n\u{1}/": "ü\t\u{7f}", "": {"sha256": "kept"}, "z": {},
        });
        let mut without = value.clone();
        without.as_object_mut().unwrap().remove("sha256");
        let (compact, pretty) = (serde_json::to_string(&without).unwrap(), serde_json::to_string_pretty(&without).unwrap());
        let ascii = |text: &str| -> String { text.chars().map(|c| if c.is_ascii() && c != '/' { c.to_string() } else { format!("\\u{:04X}", c as u32) }).collect() };
        for text in [value.to_string(), serde_json::to_string_pretty(&value).unwrap()] {
            let others = [text.clone(), text.replace("  ", "\t").replace('\n', "\r\n"), ascii(&text), text.replace("0.5", "5e-1").replace("3.0", "3.00"), format!(" \n{text}\n")];
            for other in others {
                for (layout, ours) in [(Layout::Compact, &compact), (Layout::Pretty, &pretty)] {
                    let made = written_as(other.as_bytes(), layout).unwrap_or_else(|| panic!("{other}"));
                    assert_eq!(std::str::from_utf8(&made).unwrap(), ours, "{layout:?}: {other}");
                }
                assert_eq!(sum_in(other.as_bytes()).as_deref(), Some("no sum"), "{other}");
            }
        }
        let whole = written_as(br#"{"a":3.0,"b":[1e3,0.5,-7.00,9007199254740993.0]}"#, Layout::WholeNumbers).unwrap();
        assert_eq!(String::from_utf8(whole).unwrap(), r#"{"a":3,"b":[1000,0.5,-7,9007199254740992.0]}"#);
    }

    /// The order of the fields stays, wherever the sum was among them.
    #[test]
    fn the_sum_is_taken_out_wherever_it_stands() {
        for (text, rest) in [
            (r#"{"sha256":"s","b":1,"a":2}"#, r#"{"b":1,"a":2}"#),
            (r#"{"b":1,"sha256":"s","a":2}"#, r#"{"b":1,"a":2}"#),
            (r#"{"b":1,"a":2,"sha256":"s"}"#, r#"{"b":1,"a":2}"#),
            (r#"{"\u0073ha256":"s"}"#, "{}"),
        ] {
            let made = written_as(text.as_bytes(), Layout::Compact).unwrap();
            assert_eq!(std::str::from_utf8(&made).unwrap(), rest, "{text}");
            assert_eq!(sum_in(text.as_bytes()).as_deref(), Some("s"));
        }
        for text in ["", "[1]", "{", r#"{"a""#, r#"{"a":1} x"#, r#"{"a":1}{}"#, r#"{"a":"b}"#, r#"{"a":1,"sha256":5}"#, "{\"a\":\u{1}}", r#"{"a":1x}"#] {
            assert!(written_as(text.as_bytes(), Layout::Compact).is_none(), "{text}");
        }
        for text in [r#"{"a":{"sha256":"s"}}"#, r#"["sha256"]"#, r#"{"a":"sha256"}"#] {
            assert_eq!(sum_in(text.as_bytes()), None, "{text}");
        }
    }
}
