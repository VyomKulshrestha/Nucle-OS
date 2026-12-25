//! # The pool's state as JSON
//!
//! `state.json` holds the strands, the catalog and a few counters. In format
//! 1, which releases up to v0.1.98 write, every base was a quoted letter on a
//! line of its own: `"G",` under twelve spaces, 17 bytes for 2 bits, and the
//! whole file is written again for every change. In format 2 a strand is a
//! string of its bases, and nothing is indented.
//!
//! Format 1 is still read. The first save writes format 2 and keeps the file
//! it replaces, in format 1, as the previous copy.
//!
//! An older release has to refuse a format it does not know, since it would
//! read or save something else than what is there. Those up to v0.1.98 look
//! for no format. But the first field they know is `version`, a number, and
//! format 2 has a sentence there: they stop at it and print it. From now on
//! [`read`] looks at `format` first, and a later one is an error
//! ([`Unusable::Foreign`]), not damage to go back from to an older copy.
//!
//! So the number stands for the fields. A release that adds one, drops one or
//! gives one another type has to raise it, or releases with the same number
//! would lose what they do not know. A test pins the fields of format 2.

use crate::catalog::Catalog;
use crate::file::DnaFile;
use crate::pool::{DnaPool, PoolEntry};
use nucle_codec::base::DnaStrand;
use nucle_durable::Unusable;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The format [`write`] writes.
const FORMAT: u32 = 2;

/// What a release that does not know `format` prints.
const FOR_OLDER_RELEASES: &str = "this pool was saved by a later release of nucle; update nucle to open it";

/// The only state that can't be deterministically reconstructed at
/// `open()` time -- see `NucleOS::open`'s doc comment for why `primers`/
/// `search`/`crispr`/noise settings aren't part of this.
///
/// `version` is an optimistic-concurrency counter, incremented on every
/// successful `persist()` -- see `NucleOS::persist`'s doc comment for what
/// it protects against.
///
/// `max_nucleotides` is a pool-level setting (see `NucleOS::
/// set_max_nucleotides`), not a per-invocation flag, so it has to persist
/// alongside the data it limits -- otherwise a `--max-pool-size` given on
/// one `nucle store` call would silently stop applying the moment a later,
/// unrelated command opened the same pool without repeating it.
///
/// Its fields are those of format 1.
#[derive(Deserialize)]
pub(crate) struct PersistedState {
    #[serde(default)]
    pub version: u64,
    pub pool: DnaPool,
    pub catalog: Catalog,
    pub primers_used: usize,
    #[serde(default)]
    pub max_nucleotides: Option<usize>,
    /// Numbers in it that were not of their type, and whose.
    #[serde(skip)]
    pub wrong_numbers: Vec<String>,
}

/// A [`PersistedState`] to write, without a copy of the pool.
pub(crate) struct StateToSave<'a> {
    pub version: u64,
    pub pool: &'a DnaPool,
    pub catalog: &'a Catalog,
    pub primers_used: usize,
    pub max_nucleotides: Option<usize>,
}

/// Its ID in the pool, its index and source index in the file (see
/// [`PoolEntry`]), 1 for a parity strand, and its bases.
#[derive(Serialize)]
struct StrandToSave<'a>(u64, usize, usize, u8, Bases<'a>);

#[derive(Deserialize)]
struct SavedStrand(Count, Count, Count, Count, #[serde(deserialize_with = "bases")] DnaStrand);

/// A number that is not negative. One that is, or is no whole number of 64
/// bits, is read as the largest: no count or index can be that, so it costs
/// what it stands for and not the pool.
#[derive(Clone, Copy, PartialEq)]
struct Count(u64);

impl Count {
    fn size(self) -> usize {
        usize::try_from(self.0).unwrap_or(usize::MAX)
    }
}

impl<'de> Deserialize<'de> for Count {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Any;
        impl serde::de::Visitor<'_> for Any {
            type Value = Count;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a number")
            }
            fn visit_u64<E>(self, count: u64) -> Result<Count, E> {
                Ok(Count(count))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Count, E> {
                Ok(Count(u64::MAX))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Count, E> {
                Ok(Count(u64::MAX))
            }
        }
        deserializer.deserialize_any(Any)
    }
}

/// Straight into a strand: a pool has as many of them as it is large.
fn bases<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<DnaStrand, D::Error> {
    struct Letters;
    impl serde::de::Visitor<'_> for Letters {
        type Value = DnaStrand;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a string of bases")
        }
        fn visit_str<E: serde::de::Error>(self, letters: &str) -> Result<DnaStrand, E> {
            if letters.is_empty() { Ok(DnaStrand::empty()) } else { DnaStrand::from_str(letters).map_err(E::custom) }
        }
    }
    deserializer.deserialize_str(Letters)
}

struct Bases<'a>(&'a DnaStrand);

impl Serialize for Bases<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let letters: String = self.0.bases().iter().map(|base| base.to_char()).collect();
        serializer.serialize_str(&letters)
    }
}

/// Format 2. `version` comes first, for older releases to stop at.
#[derive(Serialize)]
struct Format2ToSave<'a> {
    version: &'static str,
    format: u32,
    saves: u64,
    primers_used: usize,
    max_nucleotides: Option<usize>,
    next_strand: u64,
    /// By file ID, in the order of their own IDs.
    strands: BTreeMap<&'a str, Vec<StrandToSave<'a>>>,
    catalog: &'a Catalog,
}

#[derive(Deserialize)]
struct Format2<C> {
    saves: Count,
    primers_used: Count,
    max_nucleotides: Option<Count>,
    next_strand: Count,
    strands: BTreeMap<String, Vec<SavedStrand>>,
    catalog: C,
}

/// The number of a save. No pool was saved as often as this: then it is wrong,
/// and the count starts again.
fn save_number(saves: Count) -> u64 {
    if saves.0 < 1 << 53 { saves.0 } else { 0 }
}

/// The state as the bytes of a sealed JSON document.
pub(crate) fn write(state: StateToSave) -> Result<Vec<u8>, String> {
    // About as large as it gets: the bases, the numbers and brackets beside
    // them, and the catalog.
    let size = state.pool.total_nucleotides() + 40 * state.pool.total_strands() + (1 << 16);
    let mut strands: BTreeMap<&str, Vec<StrandToSave>> = BTreeMap::new();
    for (id, entry) in state.pool.entries() {
        let strand = StrandToSave(id, entry.strand_index, entry.source_index, entry.is_parity.into(), Bases(&entry.strand));
        strands.entry(&entry.file_id).or_default().push(strand);
    }
    strands.values_mut().for_each(|strands| strands.sort_unstable_by_key(|strand| strand.0));
    let state = Format2ToSave {
        version: FOR_OLDER_RELEASES,
        format: FORMAT,
        saves: state.version,
        primers_used: state.primers_used,
        max_nucleotides: state.max_nucleotides,
        next_strand: state.pool.next_id(),
        strands,
        catalog: state.catalog,
    };
    nucle_durable::seal_with(size, |out| Ok(serde_json::to_writer(out, &state)?)).map_err(|e| format!("failed to serialize pool state: {}", e))
}

/// A state without its checksum as it is saved now, if every number in it can be
/// read.
pub(crate) fn rewrite(json: &[u8]) -> Option<Vec<u8>> {
    let PersistedState { version, pool, catalog, primers_used, max_nucleotides, wrong_numbers } = read(json).ok()?;
    write(StateToSave { version, pool: &pool, catalog: &catalog, primers_used, max_nucleotides }).ok().filter(|_| wrong_numbers.is_empty())
}

#[derive(Deserialize)]
struct Header {
    #[serde(default = "first_format")]
    format: u32,
    /// Format 2's count of saves; format 1 has it under `version`.
    #[serde(default)]
    saves: Option<Count>,
}

fn first_format() -> u32 {
    1
}

fn does_not_parse(json: &[u8], e: serde_json::Error) -> Unusable {
    Unusable::does_not_parse(json, "pool state", &e)
}

/// Which save a state is, without its strands if that can be told: a document
/// that matches its seal is what was written.
pub(crate) fn read_version(json: &[u8]) -> Result<u64, Unusable> {
    let header: Header = serde_json::from_slice(json).map_err(|e| does_not_parse(json, e))?;
    match (header.format, header.saves) {
        (FORMAT, Some(saves)) if nucle_durable::is_sealed(json) => Ok(save_number(saves)),
        _ => read(json).map(|state| state.version),
    }
}

/// Reads a state in any format there has been.
pub(crate) fn read(json: &[u8]) -> Result<PersistedState, Unusable> {
    let parse = |e| does_not_parse(json, e);
    match serde_json::from_slice::<Header>(json).map_err(parse)?.format {
        1 => Ok(serde_json::from_slice(json).map_err(parse)?),
        FORMAT => match serde_json::from_slice::<Format2<Catalog>>(json) {
            Ok(state) => Ok(from_format_2(state, Vec::new())),
            Err(e) => with_wrong_numbers(json).ok_or_else(|| parse(e)),
        },
        0 => Err("it says that it is in format 0".to_string().into()),
        later => Err(Unusable::Foreign(format!("it is in format {later}, from a later release than this one, which reads up to format {FORMAT}; update nucle to open it"))),
    }
}

fn from_format_2(state: Format2<Catalog>, wrong_numbers: Vec<String>) -> PersistedState {
    let mut entries = Vec::new();
    for (file_id, strands) in state.strands {
        for SavedStrand(id, strand_index, source_index, parity, strand) in strands {
            let (strand_index, source_index) = (strand_index.size(), source_index.size());
            entries.push((id.0, PoolEntry { strand, file_id: file_id.clone(), strand_index, source_index, is_parity: parity != Count(0) }));
        }
    }
    PersistedState {
        version: save_number(state.saves),
        pool: DnaPool::from_entries(entries, state.next_strand.0),
        catalog: state.catalog,
        primers_used: state.primers_used.size(),
        max_nucleotides: state.max_nucleotides.map(Count::size),
        wrong_numbers,
    }
}

/// A state that would parse if some numbers of its files were of their types.
/// Each is set to the largest its type has, which no count can be, so that it
/// costs its own file ([`DnaFile::impossible`]) and not the pool.
fn with_wrong_numbers(json: &[u8]) -> Option<PersistedState> {
    let Format2 { saves, primers_used, max_nucleotides, next_strand, strands, mut catalog } = serde_json::from_slice::<Format2<Value>>(json).ok()?;
    let mut wrong = Vec::new();
    if let Some(files) = catalog.get_mut("files").and_then(Value::as_object_mut) {
        files.values_mut().for_each(|file| mend(file, &mut wrong));
    }
    if let Some(older) = catalog.get_mut("version_history").and_then(Value::as_object_mut) {
        older.values_mut().filter_map(Value::as_array_mut).flatten().for_each(|file| mend(file, &mut wrong));
    }
    let catalog = Catalog::deserialize(catalog).ok()?;
    Some(from_format_2(Format2 { saves, primers_used, max_nucleotides, next_strand, strands, catalog }, wrong))
}

fn mend(file: &mut Value, wrong: &mut Vec<String>) {
    let parses = |file: &Value| DnaFile::deserialize(file).is_ok();
    if parses(file) {
        return;
    }
    // Zero is of every type of number, so among zeros each number is tried
    // alone.
    let mut places = Vec::new();
    number_places(file, String::new(), &mut places);
    let mut zeros = file.clone();
    places.iter().for_each(|place| *zeros.pointer_mut(place).expect("it was found there") = 0.into());
    if !parses(&zeros) {
        return;
    }
    let name = file["filename"].as_str().unwrap_or_default().to_string();
    for place in &places {
        let number = file.pointer(place).cloned().unwrap_or_default();
        let mut alone = |number: &Value| {
            *zeros.pointer_mut(place).expect("it has the same places") = number.clone();
            parses(&zeros)
        };
        if !alone(&number) {
            wrong.push(format!("`{}` of '{name}' cannot be {number}", place[1..].replace('/', ".")));
            let largest = [u64::MAX, i64::MAX as u64, u32::MAX.into(), u8::MAX.into()].map(Value::from);
            if let Some(largest) = largest.into_iter().find(|largest| alone(largest)) {
                *file.pointer_mut(place).expect("it was found there") = largest;
            }
        }
        *zeros.pointer_mut(place).expect("it has the same places") = 0.into();
    }
}

/// JSON pointers to the numbers in a file's entry, whose keys need no escapes.
fn number_places(value: &Value, at: String, places: &mut Vec<String>) {
    match value {
        Value::Number(_) => places.push(at),
        Value::Object(object) => object.iter().for_each(|(key, value)| number_places(value, format!("{at}/{key}"), places)),
        Value::Array(list) => list.iter().enumerate().for_each(|(i, value)| number_places(value, format!("{at}/{i}"), places)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syscall::{CodecKind, NucleOS};
    use serde_json::json;
    use std::collections::BTreeSet;

    fn pool() -> NucleOS {
        let mut os = NucleOS::new(10);
        for (i, codec) in [CodecKind::Ternary, CodecKind::Fountain, CodecKind::YinYang, CodecKind::Hedges].into_iter().enumerate() {
            let data: Vec<u8> = (0..200).map(|b| (b * (i + 3)) as u8).collect();
            os.dna_write_with_codec(&format!("dir/file {i}"), &data, 2, codec).unwrap();
        }
        os.dna_write("dir/file 0", b"a second version", 1).unwrap();
        os.dna_delete("dir/file 1").unwrap();
        for i in [0, 2, 3] {
            assert!(os.dna_read(&format!("dir/file {i}")).is_ok());
        }
        os
    }

    fn save(os: &NucleOS) -> Vec<u8> {
        write(StateToSave { version: 7, pool: &os.pool, catalog: &os.catalog, primers_used: 5, max_nucleotides: Some(1 << 40) }).unwrap()
    }

    fn value_of(value: &impl Serialize) -> Value {
        serde_json::to_value(value).unwrap()
    }

    /// Fractions are read back to within their last digit.
    fn same(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(key, a)| b.get(key).is_some_and(|b| same(a, b))),
            (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
            (Value::Number(a), Value::Number(b)) if a.is_f64() => (a.as_f64().unwrap() - b.as_f64().unwrap()).abs() < 1e-12,
            _ => a == b,
        }
    }

    #[test]
    fn a_state_comes_back_as_it_was() {
        let os = pool();
        let bytes = save(&os);
        nucle_durable::check_seal(&bytes).unwrap();
        let back = read(&bytes).unwrap();
        assert_eq!((back.version, back.primers_used, back.max_nucleotides), (7, 5, Some(1 << 40)));
        assert!(same(&value_of(&back.catalog), &value_of(&os.catalog)));
        assert!(value_of(&back.pool) == value_of(&os.pool));
        // The next strand gets an ID nobody had.
        assert_eq!(back.pool.next_id(), os.pool.next_id());
    }

    /// Every field of a document with its type, `*` for the keys of a map and
    /// `[]` for the places of a list.
    fn fields(value: &Value, at: &str, found: &mut BTreeMap<String, BTreeSet<&'static str>>) {
        const MAPS: [&str; 5] = ["strands", "catalog.files", "catalog.name_index", "catalog.primer_index", "catalog.version_history"];
        let kind = match value {
            Value::Null => "null",
            Value::Bool(_) => "bool",
            Value::Number(n) if n.is_f64() => "fraction",
            Value::Number(_) => "number",
            Value::String(_) => "text",
            Value::Array(list) => {
                // A strand is a list whose places differ.
                let places = |i: usize| if at == "strands.*[]" { format!("{at}[{i}]") } else { format!("{at}[]") };
                list.iter().enumerate().for_each(|(i, value)| fields(value, &places(i), found));
                "list"
            }
            Value::Object(object) => {
                let within = |key: &str| if MAPS.contains(&at) { format!("{at}.*") } else { format!("{at}.{key}").trim_start_matches('.').to_string() };
                object.iter().for_each(|(key, value)| fields(value, &within(key), found));
                "object"
            }
        };
        // A file and its manifest are the same wherever they are.
        let mut name = at.to_string();
        for (place, short) in [("catalog.files.*", "file"), ("catalog.version_history.*[]", "file"), ("manifest_history[]", "manifest")] {
            name = name.replace(place, short);
        }
        found.entry(name).or_default().insert(kind);
    }

    /// The number stands for these fields. Two builds of format 2 with other
    /// fields once took each other's pools for damaged, went back to the save
    /// before, and saved over the last.
    #[test]
    fn the_fields_of_format_2_do_not_change() {
        let mut os = pool().with_noise(nucle_synth::noise::SimulationConfig::default());
        os.dna_write_with_codec("dir/noisy", b"with assumptions", 2, CodecKind::Fountain).unwrap();
        // The one channel counts copies and the other does not.
        os.noise_config = nucle_synth::noise::SimulationConfig::independent_copies(nucle_synth::profiles::HardwareProfile::Illumina, 10, 1);
        os.dna_write_with_codec("dir/labelled", b"without copies", 4, CodecKind::Ternary).unwrap();
        os.dna_read("dir/labelled").unwrap();
        for file in os.catalog.versions_mut() {
            file.tags = vec!["tag".into()];
            let manifest = file.manifest.clone().unwrap();
            file.manifest_history.push(manifest);
        }
        let mut found = BTreeMap::new();
        for max_nucleotides in [None, Some(1 << 40)] {
            let state = StateToSave { version: 7, pool: &os.pool, catalog: &os.catalog, primers_used: 5, max_nucleotides };
            fields(&serde_json::from_slice(&write(state).unwrap()).unwrap(), "", &mut found);
        }
        let found: String = found.iter().map(|(field, kinds)| format!("{field}: {}\n", kinds.iter().copied().collect::<Vec<_>>().join(" or "))).collect();
        let pinned = include_str!("../tests/fixtures/state_format_2_fields.txt");
        let changed: Vec<&str> = found.lines().filter(|line| !pinned.lines().any(|p| p == *line)).chain(pinned.lines().filter(|line| !found.lines().any(|f| f == *line))).collect();
        assert!(
            FORMAT == 2 && changed.is_empty(),
            "the fields of the saved state are not those of format 2: raise the format number, keep a reader for format 2, and pin the new fields under the new number. Differing:\n{}",
            changed.join("\n")
        );
    }

    /// Three files of 200 bytes took 160 KB.
    #[test]
    fn a_state_takes_about_a_byte_for_a_base() {
        let mut os = NucleOS::new(10);
        for i in 0..3u8 {
            os.dna_write(&format!("{i}"), &[i; 200], 2).unwrap();
        }
        let (bytes, bases) = (save(&os).len(), os.pool.total_nucleotides());
        assert!(bytes < 2 * bases, "{bytes} bytes for {bases} bases");
    }

    /// The fields v0.1.98 reads a state into, with its own `version`.
    #[test]
    fn a_release_that_knows_no_formats_is_stopped_and_told_why() {
        #[derive(Deserialize, Debug)]
        #[allow(dead_code)]
        struct V0198 {
            #[serde(default)]
            version: u64,
            pool: Value,
            catalog: Value,
            primers_used: usize,
        }
        let err = serde_json::from_slice::<V0198>(&save(&pool())).unwrap_err().to_string();
        assert!(err.contains("update nucle to open it"), "{err}");
    }

    #[test]
    fn later_formats_are_refused_and_damage_is_damage() {
        let text = String::from_utf8(save(&pool())).unwrap();
        let later = text.replacen("\"format\":2", "\"format\":3", 1);
        assert!(matches!(read(later.as_bytes()), Err(Unusable::Foreign(why)) if why.contains("format 3") && why.contains("update nucle")));
        let mut no_base = text.clone();
        let base = text.find(",0,\"").unwrap() + 4;
        no_base.replace_range(base..base + 1, "X");
        for (what, damaged) in [
            ("no base", no_base),
            ("cut short", text[..text.len() / 2].to_string()),
            ("nothing", String::new()),
        ] {
            assert!(damaged != text, "{what}");
            assert!(matches!(read(damaged.as_bytes()), Err(Unusable::Damaged(_))), "{what}");
        }
        // Two strands with one ID, or one numbered past the next, used to cost
        // the pool. The IDs are the pool's own, and are put right.
        for id in [json!(1), json!(1_000), json!(u64::MAX), json!(-1)] {
            let mut json: Value = serde_json::from_str(&text).unwrap();
            let file = json["strands"].as_object_mut().unwrap().values_mut().next().unwrap();
            let strands = file.as_array().unwrap().len();
            file[1][0] = if id == 1 { file[0][0].clone() } else { id };
            let file_id = json["strands"].as_object().unwrap().keys().next().unwrap().clone();
            let mut pool = read(json.to_string().as_bytes()).unwrap().pool;
            assert_eq!(pool.get_file_strand_ids(&file_id).len(), strands);
            let (count, entry) = (pool.total_strands(), pool.get_file_strands(&file_id)[0].clone());
            pool.add_strand(entry);
            assert_eq!(pool.total_strands(), count + 1, "the next strand took the place of another");
        }
    }
}
