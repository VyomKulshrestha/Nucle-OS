//! What the conditions of `retrieve ... where { ... }` ask of a file.
//!
//! A file is listed when every condition holds. The checker asks the same
//! code whether a condition can hold for any file at all, and warns if not.

use crate::ast::{QueryOp, QueryPredicate, QueryValue};
use crate::stored_name::stored_name;

/// A stored file, as far as conditions can ask about it.
pub struct StoredFile<'a> {
    /// Its name in its pool (see [`crate::stored_name`]).
    pub name: &'a str,
    pub size: usize,
    /// When it was stored, in seconds since 1970, UTC.
    pub stored_at: u64,
    pub tags: &'a [String],
}

/// Whether the condition holds for `file`, or why it cannot for any file.
pub fn holds(condition: &QueryPredicate, file: &StoredFile) -> Result<bool, String> {
    let field = condition.field.to_ascii_lowercase();
    match field.as_str() {
        "name" => {
            let name = text(condition, "a file name")?;
            Ok(match condition.op {
                QueryOp::Contains => file.name.to_lowercase().contains(&name.to_lowercase()),
                // A name without a folder is that file in any folder.
                _ => {
                    let name = stored_name(name);
                    file.name == name || (!name.contains('/') && file.name.rsplit('/').next() == Some(name.as_str()))
                }
            })
        }
        "type" => {
            let extension = text(condition, "a file name's ending, such as \"csv\"")?;
            let last = file.name.rsplit('/').next().unwrap_or(file.name);
            Ok(last.rsplit_once('.').is_some_and(|(_, ending)| ending.eq_ignore_ascii_case(extension.trim_start_matches('.'))))
        }
        "tag" => {
            let tag = text(condition, "one of the file's tags")?;
            Ok(file.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)))
        }
        "size" => {
            let bytes = match condition.value {
                QueryValue::SizeBytes(bytes) => bytes as f64,
                QueryValue::Number(bytes) => bytes,
                _ => return Err("'size' is compared with a number of bytes, such as 500, 20KB or 10MB".to_string()),
            };
            ordered(condition, file.size as f64, bytes)
        }
        "date" => {
            let day = match &condition.value {
                QueryValue::Date(date) | QueryValue::String(date) => day_number(date),
                _ => None,
            };
            let day = day.ok_or("'date' is compared with a day, written like 2025-01-31")?;
            ordered(condition, (file.stored_at / 86_400) as f64, day as f64)
        }
        _ => Err(format!("files have no '{}'; conditions can be on name, type, size, date and tag", condition.field)),
    }
}

/// Why no file can meet the condition, if that is so.
pub fn never_holds(condition: &QueryPredicate) -> Option<String> {
    holds(condition, &StoredFile { name: "", size: 0, stored_at: 0, tags: &[] }).err()
}

/// The text to look for with `contains` or `=`.
fn text<'a>(condition: &'a QueryPredicate, what: &str) -> Result<&'a str, String> {
    match (&condition.op, &condition.value) {
        (QueryOp::Contains | QueryOp::Eq, QueryValue::String(text) | QueryValue::Ident(text)) => Ok(text),
        // A name of nothing but digits is a number to the parser.
        _ => Err(format!("'{}' is compared with {what}, in quotes, by '=' or 'contains'", condition.field.to_ascii_lowercase())),
    }
}

fn ordered(condition: &QueryPredicate, is: f64, asked: f64) -> Result<bool, String> {
    match condition.op {
        QueryOp::Gt => Ok(is > asked),
        QueryOp::Lt => Ok(is < asked),
        QueryOp::Eq => Ok(is == asked),
        QueryOp::Contains => Err(format!("'{}' is compared by '<', '>' or '='", condition.field.to_ascii_lowercase())),
    }
}

/// Days from 1970-01-01 to a day written as year-month-day.
fn day_number(date: &str) -> Option<i64> {
    let parts: Vec<i64> = date.split('-').map(|part| part.parse().ok()).collect::<Option<_>>()?;
    let [year, month, day] = parts[..] else { return None };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let lengths = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let length = *lengths.get(usize::try_from(month - 1).ok()?)?;
    if !(1..=9_999).contains(&year) || !(1..=length).contains(&day) {
        return None;
    }
    let before = year - 1;
    let leap_days = |year: i64| year / 4 - year / 100 + year / 400;
    let of_year: i64 = lengths[..month as usize - 1].iter().sum();
    Some((year - 1970) * 365 + leap_days(before) - leap_days(1969) + of_year + day - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_counted_through_leap_years() {
        for (date, day) in [
            ("1970-01-01", Some(0)),
            ("1970-12-31", Some(364)),
            ("1969-12-31", Some(-1)),
            ("2000-02-29", Some(11_016)),
            ("2000-03-01", Some(11_017)),
            ("2024-12-31", Some(20_088)),
            ("2025-1-1", Some(20_089)),
            ("2025-02-29", None),
            ("1900-02-29", None),
            ("2025-00-10", None),
            ("2025-13-01", None),
            ("2025-04-31", None),
            ("2025-01", None),
            ("spring", None),
        ] {
            assert_eq!(day_number(date), day, "{date}");
        }
    }
}
