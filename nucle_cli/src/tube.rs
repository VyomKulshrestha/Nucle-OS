//! What a tube already holds, as `nucle hardware order --in-tube` names it:
//! earlier order sheets, and pool directories. An order whose strands join
//! it needs primer pairs, file names and an archive header that none of
//! them has.

use crate::order_cli::Made;
use nucle_codec::base::DnaStrand;
use nucle_codec::bootstrap::ArchiveHeader;
use nucle_ecc::realdata::parse_sequences;
use nucle_index::primer::DEFAULT_PRIMER_LENGTH;
use nucle_vfs::pool_name::check_length;
use nucle_vfs::export::{export, ExportedFile};
use nucle_vfs::header::{is_header_strand, read_headers, row_counts};
use nucle_vfs::syscall::{NucleOS, MOST_PRIMER_PAIRS, STATE_FILE_NAME};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// Outer primers (`--flank`) are at most this long, so a file's own primer
/// starts no further in.
const LONGEST_FLANK: usize = 30;

/// Primer pairs a sheet's strands are looked up among, and so the most an
/// order may reach.
pub const PAIRS_KNOWN: usize = 4_096;

/// The part of them looked through first, which holds nearly every sheet.
const PAIRS_USUAL: usize = 512;

/// One sheet or pool directory in the tube.
pub struct Part {
    pub label: String,
    /// Numbers in the primer library of the pairs its files are under.
    pub pairs: BTreeSet<usize>,
    /// Names of the files its archive header lists.
    pub files: Vec<String>,
    /// How many data rows each of its archive headers has. Those of earlier
    /// releases have none and are told from the others by their code.
    pub header_sizes: Vec<usize>,
    /// Whether it is a sheet, whose header lists a file for every pair. A
    /// pool directory also counts the pairs of what it no longer lists.
    pub is_sheet: bool,
    /// Why an archive header that belongs to its files cannot be read.
    pub unread_header: Option<String>,
    /// Its strands without any outer primers, each with the number of its
    /// pair.
    pub strands: Vec<(Option<usize>, DnaStrand)>,
    /// Strands under no pair of the library that are no header's either.
    pub unknown: usize,
}

#[derive(Default)]
pub struct Tube {
    pub parts: Vec<Part>,
}

impl Tube {
    /// The key is for those of the pools that are encrypted, if any is.
    pub fn read(paths: &[String], passphrase: Option<&str>) -> Result<Self, String> {
        let is_encrypted = |path: &String| nucle_vfs::crypto::is_encrypted(Path::new(path));
        let any = paths.iter().any(is_encrypted);
        let parts = paths.iter().map(|path| if Path::new(path).is_dir() { read_pool(path, passphrase.filter(|_| !any || is_encrypted(path))) } else { read_sheet(path) });
        let tube = Self { parts: parts.collect::<Result<_, _>>()? };
        // Without its header, nothing says what size the next one must not
        // have, and two of one size cannot be read apart.
        match tube.parts.iter().find_map(|part| Some((&part.label, part.unread_header.as_ref()?))) {
            Some((label, why)) => Err(format!(
                "{label} holds files under primer pairs, but not an archive header that can be read ({why}), so a new header could not be kept apart from the one in the tube. \
                 Give the whole sheet as it was ordered, header_ strands included. If the tube holds no such header, leave this out and pass --first-primer {}",
                tube.first_free()
            )),
            None => Ok(tube),
        }
    }

    /// Counts an order from `label` as in the tube too.
    pub fn add(&mut self, label: &str, order: &Made) {
        let strands: Vec<DnaStrand> = order.strands.iter().map(|(_, strand)| strand.clone()).collect();
        self.parts.push(Part {
            label: label.to_string(),
            pairs: order.files.iter().map(|file| file.pair).collect(),
            files: order.files.iter().map(|file| file.name.clone()).collect(),
            header_sizes: row_counts(&strands),
            is_sheet: true,
            unread_header: None,
            strands: order.strands.clone(),
            unknown: 0,
        });
    }

    /// The first primer pair after every one the tube holds.
    pub fn first_free(&self) -> usize {
        self.parts.iter().filter_map(|part| part.pairs.last()).max().map_or(0, |last| last + 1)
    }

    pub fn holder_of_pair(&self, pair: usize) -> Option<&str> {
        self.parts.iter().find(|part| part.pairs.contains(&pair)).map(|part| part.label.as_str())
    }

    pub fn holder_of_file(&self, name: &str) -> Option<&str> {
        self.parts.iter().find(|part| part.files.iter().any(|f| f == name)).map(|part| part.label.as_str())
    }

    pub fn has_header_of(&self, data_rows: usize) -> bool {
        self.parts.iter().any(|part| part.header_sizes.contains(&data_rows))
    }

    /// Pairs two parts share: their files cannot be told apart any more,
    /// whatever the new order does.
    pub fn shared_pairs(&self) -> Vec<(usize, &str, &str)> {
        let mut shared = Vec::new();
        for (i, a) in self.parts.iter().enumerate() {
            for b in &self.parts[i + 1..] {
                shared.extend(a.pairs.intersection(&b.pairs).map(|&pair| (pair, a.label.as_str(), b.label.as_str())));
            }
        }
        shared
    }
}

fn read_pool(path: &str, passphrase: Option<&str>) -> Result<Part, String> {
    if !Path::new(path).join(STATE_FILE_NAME).exists() {
        return Err(format!("'{path}' is not a pool directory: it has no {STATE_FILE_NAME}"));
    }
    let os: NucleOS = crate::open_pool(Path::new(path), passphrase);
    if os.primers_used() > MOST_PRIMER_PAIRS {
        return Err(format!("the pool in '{path}' says it has given out {} primer pairs, and there are {MOST_PRIMER_PAIRS} for one", os.primers_used()));
    }
    // Whichever of its versions were made, their strands and header are kept
    // apart from.
    let unwritten = |e: String| format!("the archive header of '{path}' cannot be written: {e}");
    let (current, all) = (export(&os, false).map_err(unwritten)?, export(&os, true).map_err(unwritten)?);
    if let Some(name) = all.names_too_long.first() {
        return Err(unwritten(check_length(name).err().unwrap_or_default()));
    }
    let headers: Vec<DnaStrand> = current.header_strands.iter().chain(&all.header_strands).cloned().collect();
    let pair_of = |file: &ExportedFile| os.primers.primers.iter().position(|p| p.id == file.primer_id);
    let of_files = all.files.iter().flat_map(|file| file.strands().map(move |strand| (pair_of(file), strand.clone())));
    Ok(Part {
        label: path.to_string(),
        pairs: (0..os.primers_used()).collect(),
        files: current.files.iter().map(|f| f.name.clone()).collect(),
        header_sizes: row_counts(&headers),
        is_sheet: false,
        unread_header: None,
        strands: current.header_strands.iter().map(|s| (None, s.clone())).chain(of_files).collect(),
        unknown: 0,
    })
}

fn read_sheet(path: &str) -> Result<Part, String> {
    let text = nucle_vfs::input::read_to_string(path).map_err(|e| format!("Error reading '{path}': {e}"))?;
    let (strands, _) = parse_sequences(&text, false).map_err(|e| format!("'{path}' is not an order sheet: {e}"))?;
    if strands.is_empty() {
        return Err(format!("'{path}' holds no strands"));
    }
    let is_header = |strand: &DnaStrand| is_header_strand(strand) || !ArchiveHeader::sector_one_counts(std::slice::from_ref(strand)).is_empty();
    let mut found = Sites::of_first(PAIRS_USUAL).find_all(&strands);
    if strands.iter().zip(&found).any(|(strand, at)| at.is_none() && !is_header(strand)) {
        found = Sites::of_first(PAIRS_KNOWN).find_all(&strands);
    }
    let pairs: BTreeSet<usize> = found.iter().flatten().map(|(pair, _)| *pair).collect();
    let header_sizes = row_counts(&strands);
    let headers = read_headers(&strands);
    let older = ArchiveHeader::sector_one_counts(&strands).len();
    let unread_header = match headers.iter().find_map(|h| h.as_ref().err()) {
        // A sheet of other strands altogether has none to read.
        Some(_) if pairs.is_empty() && older == 0 && header_sizes.is_empty() => None,
        Some(why) => Some(why.clone()),
        // Sector-one strands whose sector zero is missing.
        None if older > ArchiveHeader::every_from_strands(&strands).len() => Some("no intact sector-zero strand".to_string()),
        None => None,
    };
    Ok(Part {
        label: path.to_string(),
        pairs,
        files: headers.into_iter().flatten().flat_map(|h| h.files).map(|f| f.name).collect(),
        header_sizes,
        is_sheet: true,
        unread_header,
        unknown: strands.iter().zip(&found).filter(|(strand, at)| at.is_none() && !is_header(strand)).count(),
        strands: strands.into_iter().zip(found).map(|(strand, at)| at.map_or((None, strand), |(pair, inside)| (Some(pair), inside))).collect(),
    })
}

/// The library's primer sites as they are written on a strand.
struct Sites {
    /// The forward primer, to the pair's number and the reverse primer's
    /// reverse complement.
    by_forward: HashMap<String, (usize, String)>,
}

impl Sites {
    fn of_first(pairs: usize) -> Self {
        let by_forward = NucleOS::new(pairs).primers.primers.iter().enumerate().map(|(i, p)| (p.forward.to_string(), (i, p.reverse.reverse_complement().to_string()))).collect();
        Self { by_forward }
    }

    fn find_all(&self, strands: &[DnaStrand]) -> Vec<Option<(usize, DnaStrand)>> {
        strands.iter().map(|strand| self.find(&strand.to_string())).collect()
    }

    /// The pair `strand` was written under, and the strand from the one
    /// site to the other: outer primers lie outside.
    fn find(&self, strand: &str) -> Option<(usize, DnaStrand)> {
        (0..=LONGEST_FLANK).find_map(|start| {
            let (pair, end_site) = self.by_forward.get(strand.get(start..start + DEFAULT_PRIMER_LENGTH)?)?;
            let end = strand.rfind(end_site.as_str())? + end_site.len();
            (end + LONGEST_FLANK >= strand.len()).then(|| Some((*pair, DnaStrand::from_str(strand.get(start..end)?).ok()?))).flatten()
        })
    }
}
