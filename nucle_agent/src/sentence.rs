//! The words of a sentence, taken one after the other.
//!
//! The planner gets on in a sentence only by understanding the next words, so
//! what it does not understand is there at the end, and nothing is done.

/// One word, or what stands in quotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Part {
    /// As it is written, without the comma or full stop after it.
    Word(String),
    /// Exactly what is between the quotes, with `\"` for one in the text.
    Quoted(String),
}

impl Part {
    /// The word in small letters, with a plain apostrophe. Quotes are no word.
    pub(crate) fn word(&self) -> Option<String> {
        match self {
            Part::Word(word) => Some(word.to_lowercase().replace('’', "'")),
            Part::Quoted(_) => None,
        }
    }

    fn written(&self) -> String {
        match self {
            Part::Word(word) => word.clone(),
            Part::Quoted(text) => format!("\"{text}\""),
        }
    }

    /// The file this names: anything in quotes, and otherwise a word with a dot
    /// or a slash in it. `Err` for a pattern, which names no one file.
    fn file(&self) -> Option<Result<&str, &str>> {
        match self {
            Part::Quoted(name) => Some(Ok(name)),
            Part::Word(word) if word.contains(['*', '?']) => Some(Err(word)),
            Part::Word(word) if word.contains(['.', '/', '\\']) && word.contains(char::is_alphanumeric) && !is_number(word.trim_end_matches(['x', 'X', '×'])) => Some(Ok(word)),
            Part::Word(_) => None,
        }
    }
}

fn is_number(word: &str) -> bool {
    word.contains(|c: char| c.is_ascii_digit()) && word.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '+'))
}

/// The parts of `text`, and whether there is a question mark after one. A quote
/// opens at the start of a word, so the one in `don't` does not, and ends at the
/// end of one.
fn parts(text: &str) -> Result<(Vec<Part>, bool), String> {
    let ends = |rest: &str| rest.chars().next().is_none_or(|c| c.is_whitespace() || ENDS_A_WORD.contains(&c));
    let mut parts = Vec::new();
    let mut asks = false;
    let mut rest = text.trim_start();
    while let Some(first) = rest.chars().next() {
        if let Some(close) = closing(first) {
            let inside = &rest[first.len_utf8()..];
            let end = inside
                .match_indices(close)
                .map(|(at, _)| at)
                .find(|&at| !(close == '"' && inside[..at].ends_with('\\')) && (close != '\'' && close != '’' || ends(&inside[at + close.len_utf8()..])))
                .ok_or_else(|| format!("nothing was done: the quote that starts at {rest} has no end"))?;
            let after = &inside[end + close.len_utf8()..];
            if !ends(after) {
                return Err(format!("nothing was done: the quote in {rest} ends in the middle of a word; write \\\" for one inside a text"));
            }
            let quoted = &inside[..end];
            parts.push(Part::Quoted(if close == '"' { quoted.replace("\\\"", "\"") } else { quoted.to_string() }));
            rest = after.trim_start_matches(ENDS_A_WORD);
            asks |= after[..after.len() - rest.len()].contains('?');
            rest = rest.trim_start();
            continue;
        }
        // `data:"..."` and `data="..."` are a word and a text.
        let mut end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let mut next = end;
        for (at, sign) in rest[..end].match_indices([':', '=']) {
            if rest[at + sign.len()..].chars().next().and_then(closing).is_some() {
                (end, next) = (at, at + sign.len());
                break;
            }
        }
        let word = rest[..end].trim_end_matches(ENDS_A_WORD);
        asks |= rest[word.len()..end].contains('?');
        if !word.is_empty() {
            parts.push(Part::Word(word.trim_end_matches('=').to_string()));
        }
        rest = rest[next..].trim_start();
    }
    parts.retain(|part| *part != Part::Word(String::new()));
    Ok((parts, asks))
}

/// What a sentence can have after a word.
const ENDS_A_WORD: &[char] = &['.', ',', ';', ':', '!', '?'];

/// What closes a quote that `open` opens.
fn closing(open: char) -> Option<char> {
    match open {
        '"' | '\'' | '`' => Some(open),
        '“' => Some('”'),
        '‘' => Some('’'),
        _ => None,
    }
}

/// A sentence, and how far it has been understood.
#[derive(Debug, Clone)]
pub(crate) struct Sentence {
    parts: Vec<Part>,
    at: usize,
    asks: bool,
}

impl Sentence {
    pub(crate) fn new(text: &str) -> Result<Self, String> {
        let (parts, asks) = parts(text)?;
        Ok(Sentence { parts, at: 0, asks })
    }

    /// Whether it is a question: it has a question mark, not in quotes.
    pub(crate) fn asks(&self) -> bool {
        self.asks
    }

    pub(crate) fn rest(&self) -> &[Part] {
        &self.parts[self.at..]
    }

    /// The rest as it is written.
    pub(crate) fn unread(&self) -> String {
        written(self.rest())
    }

    pub(crate) fn is_done(&self) -> bool {
        self.rest().is_empty()
    }

    /// The word that comes `ahead` words after this place.
    pub(crate) fn word(&self, ahead: usize) -> Option<String> {
        self.rest().get(ahead)?.word()
    }

    /// Goes past the next word if it is one of `words`.
    pub(crate) fn skip(&mut self, words: &[&str]) -> bool {
        let found = self.word(0).is_some_and(|word| words.contains(&word.as_str()));
        self.at += usize::from(found);
        found
    }

    /// Goes past `phrase`, if the next words are it.
    pub(crate) fn skip_phrase(&mut self, phrase: &[&str]) -> bool {
        let found = phrase.iter().enumerate().all(|(ahead, word)| self.word(ahead).is_some_and(|said| said == *word));
        self.at += if found { phrase.len() } else { 0 };
        found
    }

    /// Goes past all the next words that are among `words`.
    pub(crate) fn skip_all(&mut self, words: &[&str]) -> bool {
        let from = self.at;
        while self.skip(words) {}
        self.at > from
    }

    /// Leaves off the last words that are among `words`, but never all.
    pub(crate) fn drop_last(&mut self, words: &[&str]) {
        while self.rest().len() > 1 && self.rest().last().and_then(Part::word).is_some_and(|word| words.contains(&word.as_str())) {
            self.parts.pop();
        }
    }

    pub(crate) fn go_on(&mut self, by: usize) {
        self.at += by;
    }

    /// Reads on with `read`, and is back where it was if that finds nothing.
    pub(crate) fn if_it_is<T>(&mut self, read: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        let from = self.at;
        let found = read(self);
        if found.is_none() {
            self.at = from;
        }
        found
    }

    /// What comes next, if it is in quotes.
    pub(crate) fn quoted(&mut self) -> Option<String> {
        let Some(Part::Quoted(text)) = self.rest().first() else { return None };
        let text = text.clone();
        self.at += 1;
        Some(text)
    }

    /// The name of a file, if one comes next, after `the file` or without.
    pub(crate) fn file(&mut self) -> Option<Result<String, String>> {
        self.if_it_is(|said| {
            said.skip(&["the"]);
            said.skip(&["file"]);
            said.skip(&["named", "called"]);
            let name = said.rest().first()?.file()?.map(str::to_string).map_err(str::to_string);
            said.at += 1;
            Some(name)
        })
    }

    /// The next file that the rest names, wherever it is, and the words from
    /// here to it.
    pub(crate) fn file_ahead(&self) -> Option<(&str, String)> {
        let at = self.rest().iter().position(|part| part.file().is_some())?;
        let name = self.rest()[at].file()?.unwrap_or_else(|pattern| pattern);
        Some((name, written(&self.rest()[..=at])))
    }
}

fn written(parts: &[Part]) -> String {
    parts.iter().map(Part::written).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: &str) -> String {
        match parts(text) {
            Ok((parts, _)) => parts.iter().map(|part| match part { Part::Word(word) => word.clone(), Part::Quoted(text) => format!("<{text}>") }).collect::<Vec<_>>().join("|"),
            Err(why) => why,
        }
    }

    #[test]
    fn quotes_hold_a_name_or_a_text_together() {
        for (text, is) in [
            ("store  readme.txt.", "store|readme.txt"),
            ("store \"my file.txt\" now!", "store|<my file.txt>|now"),
            ("store 'it's here.txt', please", "store|<it's here.txt>|please"),
            ("don't delete last year's a.txt", "don't|delete|last|year's|a.txt"),
            ("store “a b.txt” ‘c d’ `e f`", "store|<a b.txt>|<c d>|<e f>"),
            ("data:\"x y\" data=\"z\" data: \"w\"", "data|<x y>|data|<z>|data|<w>"),
            ("text \"say \\\"hi\\\" now\" C:\\a\\b.txt", "text|<say \"hi\" now>|C:\\a\\b.txt"),
            ("./a.txt ... , a.tar.gz", "./a.txt|a.tar.gz"),
            ("type:jpg size:>1000", "type:jpg|size:>1000"),
            ("  ", ""),
        ] {
            assert_eq!(shown(text), is, "{text}");
        }
        for (text, asks) in [("a.txt?", true), ("a.txt ?!", true), ("\"a b\"? please", true), ("'a?' b.txt.", false), ("a?.txt", false)] {
            assert_eq!(parts(text).unwrap().1, asks, "{text}");
        }
        for text in ["store \"readme.txt", "text \"say \"hi\" now\" x", "the 'end", "\"a\"b"] {
            assert!(shown(text).starts_with("nothing was done: the quote"), "{text}: {}", shown(text));
        }
    }
}
