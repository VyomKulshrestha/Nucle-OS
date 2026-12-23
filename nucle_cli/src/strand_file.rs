//! The file `nucle encode` writes and `nucle decode` reads: a FASTA-like
//! list of strands under a few `#` lines.
//!
//! ```text
//! # NucleOS DNA Encoding
//! # Source: report.bin
//! # Size: 96 bytes
//! # Strands: 4
//! # Codec: ternary-rotating-cipher
//! # SHA-256: 340e085b1d8cf6d7...
//!
//! >0000 file=340e085b sha256=1a2b3c4d
//! TAGCTAGC...
//! ```
//!
//! The strands hold a file and nothing to check it by: one wrong base, or a
//! strand of another file, spells another valid file. So the `# SHA-256:`
//! line carries the file's checksum, and each strand's label its first eight
//! digits, which name the file, and four bytes of the SHA-256 of that name,
//! a space and the strand's bases. A strand that fails its checksum is
//! damaged, and one that passes it under another name belongs to another
//! file. The line has the last word on the result, so a file whose strands
//! are labelled and that has lost it is an error.
//!
//! Files written before there were checksums have neither the line nor the
//! labels, and older versions of `nucle decode` skip both.

use nucle_codec::base::{DnaCodec, DnaStrand, StrandCollection};
use nucle_codec::ternary::{TernaryCodec, TernaryConfig};
use sha2::{Digest, Sha256};

const FILE_SUM: &str = "# SHA-256:";
const FILE_NAME: &str = "file=";
const STRAND_SUM: &str = "sha256=";
/// Digits of the file's checksum that name it in a strand's label.
const NAME_DIGITS: usize = 8;
/// Strands listed one by one in a message before the rest are counted.
const LISTED: usize = 5;

fn codec() -> TernaryCodec {
    TernaryCodec::new(TernaryConfig::no_overlap())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn file_sum(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// The checksum of a strand of the file called `file`.
fn strand_sum(file: &str, bases: &str) -> String {
    hex(&Sha256::digest(format!("{file} {bases}").as_bytes())[..4])
}

/// `data` as the text of a strand file, and how many strands it took.
pub fn write(source: &str, data: &[u8]) -> Result<(String, usize), String> {
    let encoded = codec().encode(data).map_err(|e| e.to_string())?;
    let sum = file_sum(data);
    let file = &sum[..NAME_DIGITS];
    let mut text = String::from("# NucleOS DNA Encoding\n");
    text.push_str(&format!("# Source: {source}\n"));
    text.push_str(&format!("# Size: {} bytes\n", data.len()));
    text.push_str(&format!("# Strands: {}\n", encoded.strand_count()));
    text.push_str("# Codec: ternary-rotating-cipher\n");
    text.push_str(&format!("{FILE_SUM} {sum}\n\n"));
    for (i, strand) in encoded.strands.iter().enumerate() {
        let bases = strand.to_string();
        text.push_str(&format!(">{i:04} {FILE_NAME}{file} {STRAND_SUM}{}\n{bases}\n", strand_sum(file, &bases)));
    }
    // What was written is what has to give the file back.
    match read(&text) {
        Ok(back) if back.data == data && back.notes.is_empty() => Ok((text, encoded.strand_count())),
        _ => Err("the strands do not decode back to the file; nothing was written".into()),
    }
}

/// A decoded strand file.
#[derive(Debug, PartialEq)]
pub struct Decoded {
    pub data: Vec<u8>,
    /// Whether `data` matches the checksum written with it. Only a file from
    /// before there were checksums decodes without one.
    pub verified: bool,
    /// What had to be repaired or left out to get there, and whether there
    /// was nothing to check the result against.
    pub notes: Vec<String>,
}

/// One strand as it stands in the file.
struct Record {
    /// Its label, or its line when it has none.
    name: String,
    /// As written, in capitals: a damaged strand can hold anything.
    bases: String,
    /// The file and the checksum in its label.
    file: Option<String>,
    sum: Option<String>,
}

/// The strands `names` out of `total`, the first few by name.
fn count_of(names: &[String], total: usize) -> (String, String) {
    let more = if names.len() > LISTED { format!(" and {} more", names.len() - LISTED) } else { String::new() };
    (format!("{} of {total} strands", names.len()), format!("({}{more})", names[..names.len().min(LISTED)].join(", ")))
}

/// The file's bytes. Copies of a strand count once, and one with a single
/// wrong, missing or extra base is put right. A strand past that, or of
/// another file, is left out, which is harmless when the rest hold the whole
/// file; otherwise the error says which strands are missing, damaged or of
/// another file.
pub fn read(text: &str) -> Result<Decoded, String> {
    let mut sums: Vec<String> = Vec::new();
    let mut records: Vec<Record> = Vec::new();
    let mut label: Option<&str> = None;
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('>') {
            label = Some(rest.trim());
        } else if let Some(sum) = line.strip_prefix(FILE_SUM) {
            sums.push(sum.trim().to_ascii_lowercase());
        } else if !line.is_empty() && !line.starts_with('#') {
            // A label is for the line under it.
            let label = label.take().unwrap_or_default();
            let field = |key: &str| label.split_whitespace().find_map(|word| word.strip_prefix(key)).map(str::to_ascii_lowercase);
            let name = label.split_whitespace().next().map_or_else(|| format!("on line {}", number + 1), str::to_string);
            records.push(Record { name, bases: line.to_ascii_uppercase(), file: field(FILE_NAME), sum: field(STRAND_SUM) });
        }
    }
    sums.sort_unstable();
    sums.dedup();
    let expected = match &sums[..] {
        [] if records.iter().any(|r| r.file.is_some() || r.sum.is_some()) => {
            return Err(format!(
                "the '{FILE_SUM}' line is missing. The strands were written with one, and without it nothing shows that together they are the file"
            ));
        }
        [] => None,
        [sum] if sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()) => Some(sum.as_str()),
        [_] => return Err(format!("the '{FILE_SUM}' line does not hold a SHA-256")),
        _ => return Err(format!("there are '{FILE_SUM}' lines of {} files here; decode them one at a time", sums.len())),
    };

    let mut notes = Vec::new();
    let mut good: Vec<String> = Vec::new();
    let (mut damaged, mut foreign, mut unchecked) = (Vec::new(), Vec::new(), 0);
    for record in &records {
        // Without the line there are no labels either, and nothing to check.
        let file = expected.map_or("", |sum| &sum[..NAME_DIGITS]);
        let other_file = record.file.as_deref().filter(|&name| name != file);
        let Some(sum) = &record.sum else {
            match other_file {
                Some(_) => foreign.push(record.name.clone()),
                None => {
                    unchecked += 1;
                    good.push(record.bases.clone());
                }
            }
            continue;
        };
        if strand_sum(file, &record.bases) == *sum {
            good.push(record.bases.clone());
        } else if other_file.is_some_and(|name| strand_sum(name, &record.bases) == *sum) {
            foreign.push(record.name.clone());
        } else if let Some((bases, what)) = undo_one_edit(&record.bases, |bases| strand_sum(file, bases) == *sum) {
            notes.push(format!("strand {} had {what}, put right from its checksum", record.name));
            good.push(bases);
        } else {
            damaged.push(record.name.clone());
        }
    }

    let strands: Vec<DnaStrand> = good.iter().filter_map(|bases| DnaStrand::from_str(bases).ok()).collect();
    let not_dna = good.len() - strands.len();
    let decoded = codec().decode(&StrandCollection::from_strands(strands, 0));

    let mut problem = Vec::new();
    if !foreign.is_empty() {
        let (count, which) = count_of(&foreign, records.len());
        problem.push(format!("{count} belong to another file {which}"));
    }
    if !damaged.is_empty() {
        let (count, which) = count_of(&damaged, records.len());
        problem.push(format!("{count} do not match their checksums and cannot be put right {which}"));
    }
    if not_dna > 0 {
        problem.push(format!("{not_dna} of {} strands hold characters that are not bases", records.len()));
    }
    let data = match decoded {
        Ok(data) => data,
        Err(e) => {
            problem.push(e.to_string());
            return Err(problem.join("; "));
        }
    };
    if expected.is_some_and(|sum| sum != file_sum(&data)) {
        let which = if unchecked > 0 { format!("the {unchecked} strands without a checksum") } else { "the strands".into() };
        problem.push(format!("the strands decode to {} bytes that are not the file's: one or more of {which} are damaged or belong to another file", data.len()));
        return Err(problem.join("; "));
    }
    if expected.is_none() {
        notes.push(
            "this file carries no checksum, so the result cannot be verified: a wrong base that still spells a valid strand goes unnoticed".into(),
        );
    }
    if !problem.is_empty() {
        problem.push("the other strands hold the whole file".into());
        notes.push(problem.join("; "));
    }
    Ok(Decoded { data, verified: expected.is_some(), notes })
}

/// The strand `right` accepts that is one wrong, missing or extra base away
/// from `bases`, and what was wrong. Every strand of a file has one length,
/// so the length says which of the three it can be, and a line of any other
/// length is not searched. That leaves at most 648 candidates for a checksum
/// with 4 billion values, and the file's own checksum has the last word.
fn undo_one_edit(bases: &str, right: impl Fn(&str) -> bool) -> Option<(String, String)> {
    const BASES: [char; 4] = ['A', 'C', 'G', 'T'];
    let strand_len = codec().strand_len();
    let written: Vec<char> = bases.chars().take(strand_len + 2).collect();
    let mut candidate = written.clone();
    let accepted = |candidate: &[char]| Some(candidate.iter().collect::<String>()).filter(|c| right(c));
    if written.len() == strand_len {
        for (i, &was) in written.iter().enumerate() {
            for base in BASES.into_iter().filter(|&b| b != was) {
                candidate[i] = base;
                if let Some(fixed) = accepted(&candidate) {
                    return Some((fixed, format!("a wrong base ({was} for {base} at position {})", i + 1)));
                }
            }
            candidate[i] = was;
        }
    } else if written.len() == strand_len + 1 {
        for (i, &extra) in written.iter().enumerate() {
            candidate.remove(i);
            if let Some(fixed) = accepted(&candidate) {
                return Some((fixed, format!("an extra base at position {}", i + 1)));
            }
            candidate.insert(i, extra);
        }
    } else if written.len() + 1 == strand_len {
        for i in 0..=written.len() {
            for base in BASES {
                candidate.insert(i, base);
                if let Some(fixed) = accepted(&candidate) {
                    return Some((fixed, format!("a missing base at position {}", i + 1)));
                }
                candidate.remove(i);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use nucle_codec::stable_rng::StableRng;

    fn data(size: usize) -> Vec<u8> {
        let mut rng = StableRng::seed_from_u64(size as u64);
        (0..size).map(|_| rng.gen_u8()).collect()
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    /// The line strand `n` is on.
    fn at(lines: &[String], n: usize) -> usize {
        lines.iter().position(|l| l.starts_with(&format!(">{n:04}"))).unwrap() + 1
    }

    fn swap_base(line: &mut String, position: usize) {
        let new = if line.as_bytes()[position] == b'A' { "C" } else { "A" };
        line.replace_range(position..position + 1, new);
    }

    /// The same file without its checksums, as they were once written.
    fn without_sums(text: &str) -> String {
        text.lines()
            .filter(|l| !l.starts_with(FILE_SUM))
            .map(|l| if l.starts_with('>') { l.split(' ').next().unwrap() } else { l })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_file_comes_back_with_nothing_to_say() {
        for size in [1, 2, 15, 16, 17, 21, 22, 500] {
            let data = data(size);
            let (text, strands) = write("f.bin", &data).unwrap();
            assert_eq!(text.lines().filter(|l| l.starts_with('>')).count(), strands);
            assert_eq!(read(&text), Ok(Decoded { data, verified: true, notes: vec![] }));
        }
        assert!(write("empty", &[]).is_err());
    }

    #[test]
    fn copies_and_order_do_not_matter() {
        let data = data(300);
        let mut l = lines(&write("f", &data).unwrap().0);
        let (a, b) = (at(&l, 2), at(&l, 5));
        let copy = l[a - 1..=a].to_vec();
        l.extend(copy);
        l.swap(a - 1, b - 1);
        l.swap(a, b);
        assert_eq!(read(&l.join("\n")), Ok(Decoded { data, verified: true, notes: vec![] }));
    }

    #[test]
    fn one_edit_in_any_strand_is_put_right() {
        let data = data(200);
        let clean = lines(&write("f", &data).unwrap().0);
        let strands = clean.iter().filter(|l| l.starts_with('>')).count();
        for n in 0..strands {
            for position in [0, 5, 11, 12, 80, 161] {
                let line = at(&clean, n);
                for (kind, what) in ["a wrong base", "an extra base", "a missing base"].into_iter().enumerate() {
                    let mut l = clean.clone();
                    match kind {
                        0 => swap_base(&mut l[line], position),
                        1 => l[line].insert(position, 'G'),
                        _ => {
                            l[line].remove(position);
                        }
                    }
                    let back = read(&l.join("\n")).unwrap();
                    assert_eq!(back.data, data, "strand {n}, {what} at {position}");
                    assert!(back.notes.len() == 1 && back.notes[0].contains(what), "{:?}", back.notes);
                }
            }
        }
        let mut l = clean.clone();
        let line = at(&l, 1);
        l[line].replace_range(30..31, "N");
        assert_eq!(read(&l.join("\n")).unwrap().data, data);
    }

    #[test]
    fn what_cannot_be_put_right_is_named() {
        let data = data(200);
        let mut l = lines(&write("f", &data).unwrap().0);
        let line = at(&l, 3);
        let intact = l[line - 1..=line].to_vec();
        for position in [20, 60, 100] {
            swap_base(&mut l[line], position);
        }
        let err = read(&l.join("\n")).unwrap_err();
        assert!(err.contains("1 of 9 strands do not match their checksums and cannot be put right (0003)"), "{err}");
        assert!(err.contains("1 of 9 strands are missing (numbers from 0: 3)"), "{err}");
        // An intact copy makes up for it.
        l.extend(intact);
        let back = read(&l.join("\n")).unwrap();
        assert_eq!(back.data, data);
        assert!(back.notes[0].contains("the other strands hold the whole file"), "{:?}", back.notes);
    }

    /// A strand of another length than the file's cannot be one edit away
    /// from right, and trying every edit of a long line took minutes.
    #[test]
    fn a_long_line_is_not_searched_for_an_edit() {
        let sum = "0".repeat(64);
        let text = format!("{FILE_SUM} {sum}\n>0000 file=00000000 sha256=deadbeef\n{}\n", "ACGT".repeat(5_000));
        let start = std::time::Instant::now();
        assert!(read(&text).is_err());
        assert!(start.elapsed().as_secs() < 5, "took {:?}", start.elapsed());
    }

    /// Two files of one size, encoded apart: strand 7 of one is a perfectly
    /// good strand 7, only not of the other.
    #[test]
    fn a_strand_of_another_file_is_not_taken_for_this_files() {
        let (a, b) = (data(500), data(501)[..500].to_vec());
        let ours = lines(&write("a", &a).unwrap().0);
        let theirs = lines(&write("b", &b).unwrap().0);
        let line = at(&ours, 7);
        let mut mixed = ours.clone();
        mixed[line - 1..=line].clone_from_slice(&theirs[line - 1..=line]);
        let with_sum = read(&mixed.join("\n")).unwrap_err();
        assert!(with_sum.contains("0007") && with_sum.contains("another file"), "{with_sum}");
        assert!(!with_sum.contains("line may be"), "{with_sum}");
        let without: Vec<String> = mixed.into_iter().filter(|l| !l.starts_with(FILE_SUM)).collect();
        assert!(read(&without.join("\n")).is_err());
        // Beside the whole of this file it is left out, and said to be.
        let mut extra = ours.clone();
        extra.extend_from_slice(&theirs[line - 1..=line]);
        let back = read(&extra.join("\n")).unwrap();
        assert_eq!(back.data, a);
        assert!(back.notes.len() == 1 && back.notes[0].contains("another file"), "{:?}", back.notes);
    }

    #[test]
    fn a_missing_strand_is_an_error_even_with_a_copy_of_another() {
        let mut l = lines(&write("f", &data(200)).unwrap().0);
        let (a, b) = (at(&l, 4), at(&l, 6));
        l[a - 1] = l[b - 1].clone();
        l[a] = l[b].clone();
        for text in [l.join("\n"), without_sums(&l.join("\n"))] {
            let err = read(&text).unwrap_err();
            assert!(err.contains("1 of 9 strands are missing (numbers from 0: 4)"), "{err}");
        }
    }

    #[test]
    fn files_without_checksums_still_decode_with_a_warning() {
        let data = data(200);
        let text = without_sums(&write("f", &data).unwrap().0);
        let back = read(&text).unwrap();
        assert_eq!(back.data, data);
        assert!(!back.verified && back.notes.len() == 1 && back.notes[0].contains("cannot be verified"), "{:?}", back.notes);
        // Bare strands, one to a line.
        let bare: Vec<&str> = text.lines().filter(|l| !l.starts_with(['#', '>'])).collect();
        assert_eq!(read(&bare.join("\n")).unwrap().data, data);
        assert!(read("").is_err() && read("# nothing\n>0000\n").is_err());
    }

    /// The labels alone do not show that the strands belong together, so a
    /// file that has lost its checksum line is not taken on their word.
    #[test]
    fn labels_without_the_files_checksum_are_an_error() {
        let text = write("f", &data(200)).unwrap().0;
        let sum = text.lines().find(|l| l.starts_with(FILE_SUM)).unwrap();
        for without in [text.replace(sum, ""), text.replace(sum, "").replace(STRAND_SUM, "x="), text.replace(sum, "").replace(FILE_NAME, "x=")] {
            let err = read(&without).unwrap_err();
            assert!(err.contains("line is missing"), "{err}");
        }
        let err = read(&text.replace(sum, &format!("{FILE_SUM} 340e"))).unwrap_err();
        assert!(err.contains("does not hold a SHA-256"), "{err}");
        let two = format!("{text}\n{}", write("g", &data(201)).unwrap().0);
        let err = read(&two).unwrap_err();
        assert!(err.contains("of 2 files"), "{err}");
        assert_eq!(read(&format!("{text}\n{text}")).unwrap().data, data(200));
    }

    #[test]
    fn the_files_checksum_is_enough_without_labels() {
        let data = data(200);
        let text = write("f", &data).unwrap().0;
        let sum = text.lines().find(|l| l.starts_with(FILE_SUM)).unwrap();
        let unlabelled = format!("{sum}\n{}", without_sums(&text));
        assert_eq!(read(&unlabelled), Ok(Decoded { data, verified: true, notes: vec![] }));
        let mut wrong = 0;
        for position in 12..162 {
            let mut l = lines(&unlabelled);
            let line = at(&l, 2);
            swap_base(&mut l[line], position);
            let err = read(&l.join("\n")).unwrap_err();
            wrong += usize::from(err.contains("one or more of the 9 strands without a checksum are damaged"));
        }
        assert!(wrong > 0, "no wrong base spelled a valid strand");
    }

    /// The checksum line of another file over these strands: they are what
    /// does not fit it, and the message says so.
    #[test]
    fn strands_under_another_files_checksum_are_the_ones_named() {
        let text = write("f", &data(200)).unwrap().0;
        let sum = text.lines().find(|l| l.starts_with(FILE_SUM)).unwrap();
        let err = read(&text.replace(sum, &format!("{FILE_SUM} {}", "0".repeat(64)))).unwrap_err();
        assert!(err.contains("9 of 9 strands belong to another file (0000, 0001, 0002, 0003, 0004 and 4 more)"), "{err}");
        // The same first digits, and other ones after them.
        let tail = format!("{}{}", &sum[..sum.len() - 4], "0000");
        assert_ne!(tail, sum);
        let err = read(&text.replace(sum, &tail)).unwrap_err();
        assert!(err.contains("not the file's: one or more of the strands are damaged"), "{err}");
    }
}
