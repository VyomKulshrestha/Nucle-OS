//! Oligo-pool order sheets: the strands a program stores, in a file a
//! vendor's ordering page accepts, checked against that vendor's published
//! limits. Writing one orders nothing; a person uploads it.
//!
//! The limits are the ones the vendors publish for oligo pools, read on 24
//! December 2026: IDT's oPools page (Excel uploads only, 40-350 bases, 2-384
//! oligos at 50 pmol, 10-2,000 at 10 pmol, 100-20,000 at 1 pmol) and Twist's
//! oligo pool FAQ (20-350 nt, and the length tiers it prices by). That
//! Twist takes a .txt, .csv or .fasta file with one oligo per line is from
//! university core facilities' ordering instructions. IDT does not publish
//! its template's column names, so its sheet is a two-column CSV to paste
//! into the template its page provides.
//!
//! What a sequence may look like is in [`Vendor::chemistry`], with the page
//! each number is from and the product it was written for.

use std::collections::{HashMap, HashSet};

/// One oligo to synthesize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Oligo {
    pub name: String,
    pub sequence: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vendor {
    Twist,
    Idt,
}

/// The file an order sheet is written as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetFormat {
    /// `>name` lines, each followed by its sequence.
    Fasta,
    /// A `Name,Sequence` header and one oligo per row.
    Csv,
}

/// Twist's length tiers for oligo pools, shortest and longest oligo: its
/// oligo pool FAQ says a pool is priced by the number of oligos and by these
/// (read on 24 December 2026).
pub const TWIST_LENGTH_TIERS: [(usize, usize); 5] = [(20, 120), (121, 150), (151, 200), (201, 250), (251, 350)];

/// The fewest sequences a Twist oligo pool has, by its Oligo Pools
/// Amplification Protocol (DOC-4060 REV 1.0, read on 24 December 2026),
/// which gives no most.
pub const TWIST_SMALLEST_POOL: usize = 2_000;

/// IDT oPools scales: amount per oligo, and the fewest and most oligos a
/// pool at that scale may hold.
pub const IDT_SCALES: [(&str, usize, usize); 3] = [("50 pmol", 2, 384), ("10 pmol", 10, 2_000), ("1 pmol", 100, 20_000)];

impl Vendor {
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "twist" => Some(Vendor::Twist),
            "idt" => Some(Vendor::Idt),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Vendor::Twist => "Twist",
            Vendor::Idt => "IDT",
        }
    }

    /// Shortest and longest oligo the vendor makes in a pool, in nucleotides.
    pub fn length_range(self) -> (usize, usize) {
        match self {
            Vendor::Twist => (20, 350),
            Vendor::Idt => (40, 350),
        }
    }

    /// The length tier a pool is priced in by its longest oligo, where the
    /// vendor publishes one.
    pub fn length_tier(self, longest: usize) -> Option<(usize, usize)> {
        match self {
            Vendor::Twist => TWIST_LENGTH_TIERS.into_iter().find(|&(shortest, most)| (shortest..=most).contains(&longest)),
            Vendor::Idt => None,
        }
    }

    /// What to ask the vendor about a pool of `oligos`, where its size is one
    /// the vendor's pages do not offer but may still take.
    pub fn pool_size_note(self, oligos: usize) -> Option<String> {
        (self == Vendor::Twist && oligos < TWIST_SMALLEST_POOL)
            .then(|| format!("Twist's amplification protocol says its pools start at 2,000 sequences, and this sheet has {oligos}; ask Twist whether it takes the order, and at what price"))
    }

    /// The sheet format for an output path, by its extension, or why this
    /// vendor cannot take it.
    pub fn format_for(self, path: &str) -> Result<SheetFormat, String> {
        let extension = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
        match (self, extension.as_str()) {
            (Vendor::Twist, "fasta" | "fa") => Ok(SheetFormat::Fasta),
            (_, "csv") => Ok(SheetFormat::Csv),
            (Vendor::Idt, _) => Err("IDT's oPools page takes Excel uploads only; write a .csv and paste its Name and Sequence columns into the template the page provides".to_string()),
            (Vendor::Twist, _) => Err("Twist takes a .fasta or .csv sequence file; end the path with one of those".to_string()),
        }
    }
}

/// The sequences a vendor says it has trouble with: it may take the order,
/// but such an oligo comes back rare, wrong or not at all.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Chemistry {
    /// Least and most GC of a whole oligo, in percent.
    pub gc_percent: (f64, f64),
    /// Most times A or T may stand in a row.
    pub at_run: usize,
    /// Most times G or C may stand in a row.
    pub gc_run: usize,
}

impl Vendor {
    /// The limits the vendor publishes, read on 24 December 2026. Neither
    /// gives a full set for its oligo pools, so each number missing there is
    /// the one the vendor gives for its nearest product.
    ///
    /// - Twist, 35-65% GC: for pools, "to avoid bad uniformity and high
    ///   dropout" (Oligo Pools Amplification Protocol, DOC-4060 REV 1.0, last
    ///   page).
    /// - Twist, no run of 14 or more: for genes (gene synthesis FAQ).
    /// - IDT, 25-75% GC, no run of 10 or more A or T, or of 6 or more G or C:
    ///   for gene fragments (gBlocks FAQ). For single oligos IDT also warns
    ///   that 6 or more G in a row are difficult to manufacture.
    pub fn chemistry(self) -> Chemistry {
        match self {
            Vendor::Twist => Chemistry { gc_percent: (35.0, 65.0), at_run: 13, gc_run: 13 },
            Vendor::Idt => Chemistry { gc_percent: (25.0, 75.0), at_run: 9, gc_run: 5 },
        }
    }

    /// Each limit of [`Self::chemistry`] that `sequence` is past.
    pub fn difficulties(self, sequence: &str) -> Vec<String> {
        let limits = self.chemistry();
        let mut found = Vec::new();
        let gc = gc_fraction(sequence) * 100.0;
        let (least, most) = limits.gc_percent;
        if gc < least || gc > most {
            found.push(format!("{gc:.0}% GC, outside {least:.0}-{most:.0}%"));
        }
        for (bases, limit) in [("AT", limits.at_run), ("GC", limits.gc_run)] {
            let longest = runs(sequence).filter(|(base, _)| bases.contains(*base)).max_by_key(|(_, length)| *length);
            if let Some((base, length)) = longest.filter(|(_, length)| *length > limit) {
                found.push(format!("{length} {base} in a row, more than {limit}"));
            }
        }
        found
    }
}

/// Whether an oligo is past what published DNA-storage pools were held to:
/// at most 4 of one base in a row and 40-60% GC in the Yin-Yang codec's
/// (Ping et al. 2022, made by Twist), and tighter still in DNA Fountain's
/// (Erlich and Zielinski 2017). No vendor refuses such an oligo; it costs
/// reads.
fn beyond_storage_practice(sequence: &str) -> bool {
    longest_run(sequence) > 4 || !(0.4..=0.6).contains(&gc_fraction(sequence))
}

/// Bases in a stretch that, met again as its own reverse complement, lets an
/// oligo fold back and pair with itself strongly enough to be named. This is
/// NucleOS's own figure. Twist and IDT both say hairpins and repeats can
/// spoil an oligo, and neither gives a number.
pub const HAIRPIN_ARM: usize = 20;

/// Fewest bases between the arms of a hairpin: DNA cannot turn in fewer.
const HAIRPIN_LOOP: usize = 3;

/// Where a stretch of `arm` bases and, far enough after it to fold back,
/// its reverse complement are, if `sequence` has both.
fn hairpin(sequence: &str, arm: usize) -> Option<(usize, usize)> {
    let stretches = || (0..(sequence.len() + 1).saturating_sub(arm)).filter_map(|at| Some((at, sequence.get(at..at + arm)?)));
    let last_at: HashMap<&str, usize> = stretches().map(|(at, stretch)| (stretch, at)).collect();
    stretches().find_map(|(at, stretch)| {
        let back = *last_at.get(reverse_complement(stretch).as_str())?;
        (back >= at + arm + HAIRPIN_LOOP).then_some((at, back))
    })
}

/// An oligo past a limit of its vendor's chemistry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difficult {
    pub oligo: String,
    pub reasons: Vec<String>,
}

/// What a vendor would make of a set of oligos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderCheck {
    pub oligos: usize,
    pub shortest: usize,
    pub longest: usize,
    /// IDT scales whose pool size fits the order; empty for Twist.
    pub idt_scales: Vec<&'static str>,
    /// Everything the vendor would refuse. Empty when the order is fine.
    pub problems: Vec<String>,
    /// Oligos with the sequence of one before them. In a pool they are one
    /// oligo in a larger amount.
    pub copies: Vec<String>,
    /// Oligos with a stretch of [`HAIRPIN_ARM`] bases that pairs with
    /// another.
    pub folding: Vec<String>,
    /// The oligos past a limit of [`Vendor::chemistry`].
    pub difficult: Vec<Difficult>,
    /// Oligos within the vendor's limits or not that have a run of 5 or a GC
    /// content outside 40-60%, which published storage pools avoided.
    pub beyond_practice: usize,
}

/// Checks `oligos` against `vendor`'s limits: oligo lengths, plain
/// A/C/G/T sequences, unique names, for IDT a pool size some scale
/// accepts, and the chemistry of each sequence.
pub fn check(vendor: Vendor, oligos: &[Oligo]) -> OrderCheck {
    let (min, max) = vendor.length_range();
    let mut problems = Vec::new();
    if oligos.is_empty() {
        problems.push("the program stores nothing to synthesize".to_string());
    }
    let mut names = HashSet::new();
    let (mut sequences, mut copies) = (HashSet::new(), Vec::new());
    for oligo in oligos {
        let len = oligo.sequence.len();
        if len < min || len > max {
            problems.push(format!("{} is {} nt; {} makes {}-{} nt oligos", oligo.name, len, vendor.name(), min, max));
        }
        if let Some(bad) = oligo.sequence.chars().find(|c| !matches!(c, 'A' | 'C' | 'G' | 'T')) {
            problems.push(format!("{} contains '{}'; only A, C, G and T are ordered", oligo.name, bad));
        }
        if oligo.name.is_empty() || !names.insert(oligo.name.as_str()) {
            problems.push(format!("oligo name '{}' is empty or used twice", oligo.name));
        }
        // Opened as a table, such a cell is run.
        if let Some(sign) = oligo.name.chars().next().filter(|c| "=+-@\t\r".contains(*c)) {
            problems.push(format!("oligo name '{}' starts with '{sign}', which a spreadsheet takes for a formula", oligo.name));
        }
        if !sequences.insert(oligo.sequence.as_str()) {
            copies.push(oligo.name.clone());
        }
    }
    let idt_scales: Vec<&'static str> = match vendor {
        Vendor::Idt => IDT_SCALES.iter().filter(|(_, lo, hi)| (*lo..=*hi).contains(&oligos.len())).map(|(scale, _, _)| *scale).collect(),
        Vendor::Twist => Vec::new(),
    };
    if vendor == Vendor::Idt && idt_scales.is_empty() && !oligos.is_empty() {
        problems.push(format!("an IDT oPools pool holds 2 to 20,000 oligos; this order has {}", oligos.len()));
    }
    OrderCheck {
        oligos: oligos.len(),
        shortest: oligos.iter().map(|o| o.sequence.len()).min().unwrap_or(0),
        longest: oligos.iter().map(|o| o.sequence.len()).max().unwrap_or(0),
        idt_scales,
        problems,
        copies,
        folding: oligos.iter().filter(|o| hairpin(&o.sequence, HAIRPIN_ARM).is_some()).map(|o| o.name.clone()).collect(),
        difficult: oligos
            .iter()
            .map(|o| Difficult { oligo: o.name.clone(), reasons: vendor.difficulties(&o.sequence) })
            .filter(|d| !d.reasons.is_empty())
            .collect(),
        beyond_practice: oligos.iter().filter(|o| beyond_storage_practice(&o.sequence)).count(),
    }
}

/// One primer pair added to both ends of every oligo, so the whole pool
/// (header strands included) amplifies, and takes sequencing adapters,
/// with a single PCR. Each file's own primers stay inside, for picking
/// one file out later. Both primers are written 5' to 3' as they would be
/// ordered: an oligo becomes `forward`, then the payload, then the
/// reverse complement of `reverse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flanks {
    pub forward: String,
    pub reverse: String,
}

/// How many bases at a primer's 3' end must not occur anywhere in the
/// payload, on either strand: extension starts there, so a match is a
/// second place the primer could prime.
pub const PRIMER_3P_SCREEN: usize = 12;

impl Flanks {
    /// Parses `FORWARD,REVERSE`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (forward, reverse) = text
            .split_once(',')
            .ok_or_else(|| format!("expected two primers as FORWARD,REVERSE; got '{text}'"))?;
        Ok(Flanks { forward: forward.trim().to_ascii_uppercase(), reverse: reverse.trim().to_ascii_uppercase() })
    }

    /// What is wrong with the primers on their own: 18 to 30 nt of A/C/G/T,
    /// 40-60% GC, no run of four or more of one base, and melting
    /// temperatures (basic GC formula) within 5 °C of each other. These are
    /// common primer-design rules of thumb, not a substitute for the
    /// sequencing lab's own primers.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for (role, primer) in [("forward", &self.forward), ("reverse", &self.reverse)] {
            if let Some(bad) = primer.chars().find(|c| !matches!(c, 'A' | 'C' | 'G' | 'T')) {
                problems.push(format!("{role} primer contains '{bad}'; only A, C, G and T"));
                continue;
            }
            if !(18..=30).contains(&primer.len()) {
                problems.push(format!("{role} primer is {} nt; use 18-30", primer.len()));
            }
            let gc = gc_fraction(primer);
            if !(0.4..=0.6).contains(&gc) {
                problems.push(format!("{role} primer is {:.0}% GC; use 40-60%", gc * 100.0));
            }
            if longest_run(primer) >= 4 {
                problems.push(format!("{role} primer has a run of {} identical bases; keep runs to 3", longest_run(primer)));
            }
        }
        if problems.is_empty() {
            let (f, r) = (melting_celsius(&self.forward), melting_celsius(&self.reverse));
            if (f - r).abs() > 5.0 {
                problems.push(format!("the primers melt {:.1} °C apart ({f:.1} and {r:.1}); keep them within 5 °C", (f - r).abs()));
            }
        }
        problems
    }

    /// `oligos` with both primer sites added, and every payload where a
    /// primer's last [`PRIMER_3P_SCREEN`] bases also occur on either strand.
    pub fn apply(&self, oligos: &[Oligo]) -> (Vec<Oligo>, Vec<String>) {
        let mut problems = Vec::new();
        for (role, primer) in [("forward", &self.forward), ("reverse", &self.reverse)] {
            let end = &primer[primer.len().saturating_sub(PRIMER_3P_SCREEN)..];
            let end_rc = reverse_complement(end);
            for oligo in oligos {
                if oligo.sequence.contains(end) || oligo.sequence.contains(&end_rc) {
                    problems.push(format!("{} contains the {role} primer's last {} bases; it could prime there", oligo.name, end.len()));
                }
            }
        }
        (oligos.iter().map(|oligo| self.wrap(oligo)).collect(), problems)
    }

    /// `oligo` with both primer sites added.
    pub fn wrap(&self, oligo: &Oligo) -> Oligo {
        Oligo { name: oligo.name.clone(), sequence: format!("{}{}{}", self.forward, oligo.sequence, reverse_complement(&self.reverse)) }
    }

    /// `sequence` without the primer sites, when it starts with the
    /// forward primer and ends with the reverse one's complement; otherwise
    /// unchanged.
    pub fn strip<'a>(&self, sequence: &'a str) -> &'a str {
        let tail = reverse_complement(&self.reverse);
        match sequence.strip_prefix(self.forward.as_str()).and_then(|s| s.strip_suffix(tail.as_str())) {
            Some(inner) => inner,
            None => sequence,
        }
    }
}

/// The reverse complement of an A/C/G/T string (other characters kept).
pub fn reverse_complement(sequence: &str) -> String {
    sequence
        .chars()
        .rev()
        .map(|c| match c {
            'A' => 'T',
            'T' => 'A',
            'C' => 'G',
            'G' => 'C',
            other => other,
        })
        .collect()
}

fn gc_fraction(sequence: &str) -> f64 {
    if sequence.is_empty() {
        return 0.0;
    }
    sequence.chars().filter(|c| matches!(c, 'G' | 'C')).count() as f64 / sequence.len() as f64
}

/// Each run of one base, with its length.
fn runs(sequence: &str) -> impl Iterator<Item = (char, usize)> + '_ {
    sequence.as_bytes().chunk_by(|a, b| a == b).map(|run| (char::from(run[0]), run.len()))
}

fn longest_run(sequence: &str) -> usize {
    runs(sequence).map(|(_, length)| length).max().unwrap_or(0)
}

/// Melting temperature by the basic formula for primers over 13 nt,
/// 64.9 + 41 (GC - 16.4) / N (no salt or concentration correction).
pub fn melting_celsius(primer: &str) -> f64 {
    let gc = primer.chars().filter(|c| matches!(c, 'G' | 'C')).count() as f64;
    64.9 + 41.0 * (gc - 16.4) / primer.len() as f64
}

/// The sheet's text.
pub fn render(format: SheetFormat, oligos: &[Oligo]) -> String {
    match format {
        SheetFormat::Fasta => oligos.iter().map(|o| format!(">{}\n{}\n", o.name, o.sequence)).collect(),
        SheetFormat::Csv => std::iter::once("Name,Sequence\n".to_string()).chain(oligos.iter().map(|o| format!("{},{}\n", o.name, o.sequence))).collect(),
    }
}

/// `text` reduced to the characters vendors accept in an oligo name
/// (letters, digits, `_`, `-` and `.`), every other run becoming `_`, as
/// does a sign at the start that a spreadsheet would take for a formula.
pub fn oligo_name(text: &str) -> String {
    let mut name = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || c == '.' || (c == '-' && !matches!(name.as_str(), "" | "_")) {
            name.push(c);
        } else if !name.ends_with('_') {
            name.push('_');
        }
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oligo(name: &str, len: usize) -> Oligo {
        Oligo { name: name.to_string(), sequence: "ACGT".repeat(len.div_ceil(4))[..len].to_string() }
    }

    #[test]
    fn idt_scales_follow_pool_size() {
        let pool = |n: usize| (0..n).map(|i| Oligo { name: format!("o{i}"), sequence: easy(i, 120) }).collect::<Vec<_>>();
        assert_eq!(check(Vendor::Idt, &pool(5)).idt_scales, vec!["50 pmol"]);
        assert_eq!(check(Vendor::Idt, &pool(200)).idt_scales, vec!["50 pmol", "10 pmol", "1 pmol"]);
        assert_eq!(check(Vendor::Idt, &pool(1_000)).idt_scales, vec!["10 pmol", "1 pmol"]);
        let one = check(Vendor::Idt, &pool(1));
        assert!(one.idt_scales.is_empty() && one.problems.iter().any(|p| p.contains("2 to 20,000")), "{:?}", one.problems);
        assert!(check(Vendor::Twist, &pool(1)).problems.is_empty());
    }

    #[test]
    fn lengths_letters_and_names_are_checked() {
        let order = [oligo("short", 30), oligo("long", 351), Oligo { name: "bad".into(), sequence: "ACGN".repeat(10) }, oligo("short", 100)];
        let idt = check(Vendor::Idt, &order);
        assert!(idt.problems.iter().any(|p| p.starts_with("short is 30 nt; IDT makes 40-350")), "{:?}", idt.problems);
        assert!(idt.problems.iter().any(|p| p.starts_with("long is 351 nt")));
        assert!(idt.problems.iter().any(|p| p.starts_with("bad contains 'N'")));
        assert!(idt.problems.iter().any(|p| p.contains("'short' is empty or used twice")));
        // Twist makes 30 nt oligos.
        assert!(!check(Vendor::Twist, &order).problems.iter().any(|p| p.starts_with("short is 30 nt")));
    }

    /// `len` bases with no run, no hairpin and 50% GC, a little different
    /// for each `seed`.
    fn easy(seed: usize, len: usize) -> String {
        let mut state = seed as u32 + 1;
        let mut previous = 'x';
        (0..len)
            .map(|i| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let pair = if i % 2 == 0 { ['A', 'T'] } else { ['C', 'G'] };
                previous = if pair[(state >> 24) as usize % 2] == previous { pair[0] } else { pair[(state >> 24) as usize % 2] };
                previous
            })
            .collect()
    }

    /// The published limits, each just met and just passed.
    #[test]
    fn chemistry_limits_are_the_published_ones() {
        let why = |vendor: Vendor, sequence: String| vendor.difficulties(&sequence).join("; ");
        for vendor in [Vendor::Twist, Vendor::Idt] {
            assert_eq!(why(vendor, easy(1, 200)), "");
        }
        // Twist: 35-65% GC, and no base more than 13 times in a row.
        let gc = |at: usize| format!("{}{}", "ATAAT".repeat(at / 5), easy(2, 200 - at));
        assert_eq!(why(Vendor::Twist, gc(60)), "");
        assert!(why(Vendor::Twist, gc(65)).contains("34% GC"), "{}", why(Vendor::Twist, gc(65)));
        assert_eq!(why(Vendor::Idt, gc(65)), "");
        assert!(why(Vendor::Idt, gc(105)).contains("24% GC"), "{}", why(Vendor::Idt, gc(105)));
        let run = |base: &str, n: usize| format!("{}{}{}", easy(3, 90), base.repeat(n), &easy(4, 91)[1..]);
        let runs = [(Vendor::Twist, "A", 13), (Vendor::Twist, "G", 13), (Vendor::Idt, "T", 9), (Vendor::Idt, "C", 5)];
        for (vendor, base, most) in runs {
            // The bases either side may add to the run.
            let allowed = (1..=most).rev().find(|&n| longest_run(&run(base, n)) == most).unwrap();
            assert_eq!(why(vendor, run(base, allowed)), "", "{vendor:?} {base}");
            assert!(why(vendor, run(base, allowed + 1)).contains(&format!("{} {base} in a row", most + 1)), "{vendor:?} {base}");
        }
        // Our own figure: no arm of 20 bases that pairs with another.
        let hairpin = |arm: usize| {
            let start = easy(5, 80);
            // The base the arm would go on with is met by its own like.
            format!("{start}{}{}{}", easy(6, 39), &start[30 + arm..31 + arm], reverse_complement(&start[30..30 + arm]))
        };
        let folds = |sequence: String| check(Vendor::Twist, &[Oligo { name: "x".into(), sequence }]).folding.len();
        assert_eq!((folds(hairpin(19)), folds(hairpin(20))), (0, 1));
        // A stretch that is its own reverse complement folds into arms half
        // as long.
        assert_eq!(folds(format!("{}{}{}", easy(8, 90), "AT".repeat(11), easy(9, 90))), 0);
        // No vendor gives a number for it, so none is said to be exceeded.
        for vendor in [Vendor::Twist, Vendor::Idt] {
            assert_eq!(why(vendor, hairpin(20)), "");
        }
    }

    #[test]
    fn difficult_oligos_are_reported_apart_from_what_the_vendor_cannot_take() {
        let order = [Oligo { name: "fine".into(), sequence: easy(7, 120) }, Oligo { name: "low".into(), sequence: "ATAAT".repeat(24) }];
        let report = check(Vendor::Twist, &order);
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        assert_eq!(report.difficult.iter().map(|d| d.oligo.as_str()).collect::<Vec<_>>(), ["low"]);
        assert_eq!(report.beyond_practice, 1);
    }

    #[test]
    fn formats_follow_what_each_vendor_takes() {
        assert_eq!(Vendor::Twist.format_for("order.fasta"), Ok(SheetFormat::Fasta));
        assert_eq!(Vendor::Twist.format_for("order.CSV"), Ok(SheetFormat::Csv));
        assert_eq!(Vendor::Idt.format_for("order.csv"), Ok(SheetFormat::Csv));
        assert!(Vendor::Idt.format_for("order.fasta").unwrap_err().contains("Excel uploads only"));
        assert!(Vendor::Twist.format_for("order.xlsx").is_err());
        let oligos = [oligo("a_d0", 8), oligo("a_p0", 4)];
        assert_eq!(render(SheetFormat::Fasta, &oligos), ">a_d0\nACGTACGT\n>a_p0\nACGT\n");
        assert_eq!(render(SheetFormat::Csv, &oligos), "Name,Sequence\na_d0,ACGTACGT\na_p0,ACGT\n");
    }

    const FORWARD: &str = "ACGTCAGTGCATGACTGACT";
    const REVERSE: &str = "TGCATCAGTCAGACTGCATG";

    #[test]
    fn flanks_wrap_every_oligo_and_come_off_again() {
        let flanks = Flanks::parse(&format!("{},{}", FORWARD.to_lowercase(), REVERSE)).unwrap();
        assert!(flanks.problems().is_empty(), "{:?}", flanks.problems());
        let (flanked, problems) = flanks.apply(&[oligo("a_d0", 40)]);
        assert!(problems.is_empty(), "{problems:?}");
        let seq = &flanked[0].sequence;
        assert_eq!(seq.len(), 80);
        assert!(seq.starts_with(FORWARD));
        // The reverse primer anneals to the top strand's 3' end.
        assert!(seq.ends_with(&reverse_complement(REVERSE)));
        assert_eq!(flanks.strip(seq), oligo("a_d0", 40).sequence);
        assert_eq!(flanks.strip("ACGT"), "ACGT", "a sequence without the flanks is left alone");
        assert!(Flanks::parse(FORWARD).is_err());
    }

    #[test]
    fn primers_that_would_not_amplify_well_are_refused() {
        let problems = |f: &str, r: &str| Flanks { forward: f.into(), reverse: r.into() }.problems();
        assert!(problems("ACGTCAGT", REVERSE).iter().any(|p| p.contains("8 nt")));
        assert!(problems("GCGCGCGCGCGCGCGCGCGC", REVERSE).iter().any(|p| p.contains("100% GC")));
        assert!(problems("ACGTAAAACAGTGCATGACG", REVERSE).iter().any(|p| p.contains("run of 4")));
        assert!(problems("ACGTNAGTGCATGACTGACT", REVERSE).iter().any(|p| p.contains("'N'")));
        // 40% and 60% GC are each fine alone but melt 8.2 °C apart.
        assert!(problems("ACGTCAGTACATGACTGATT", "GCATCAGTCAGCCTGCATGC").iter().any(|p| p.contains("°C apart")));
    }

    #[test]
    fn a_payload_holding_a_primer_end_is_flagged() {
        let flanks = Flanks { forward: FORWARD.into(), reverse: REVERSE.into() };
        let end = &FORWARD[FORWARD.len() - PRIMER_3P_SCREEN..];
        let inside = Oligo { name: "x_d0".into(), sequence: format!("AAC{end}CAA") };
        let other_strand = Oligo { name: "x_d1".into(), sequence: format!("AAC{}CAA", reverse_complement(&REVERSE[REVERSE.len() - PRIMER_3P_SCREEN..])) };
        let (_, problems) = flanks.apply(&[inside, other_strand]);
        assert!(problems.iter().any(|p| p.starts_with("x_d0 contains the forward primer's last 12 bases")), "{problems:?}");
        assert!(problems.iter().any(|p| p.starts_with("x_d1 contains the reverse primer's last 12 bases")), "{problems:?}");
    }

    #[test]
    fn a_sequence_ordered_twice_is_named() {
        let order = [("a_d0", easy(1, 100)), ("a_d1", easy(2, 100)), ("a_p2", easy(1, 100))].map(|(name, sequence)| Oligo { name: name.into(), sequence });
        assert_eq!(check(Vendor::Twist, &order).copies, ["a_p2"]);
    }

    /// A spreadsheet runs a cell that starts with one of these.
    #[test]
    fn no_name_starts_like_a_formula() {
        for text in ["=SUM(A1)", "+1", "-1+2", "@x", "\tx", "--y"] {
            assert!(oligo_name(text).starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'), "{}", oligo_name(text));
        }
        assert!(check(Vendor::Twist, &[Oligo { name: "-1+2".into(), sequence: easy(1, 100) }]).problems[0].contains("starts with '-'"));
    }

    #[test]
    fn twist_says_its_pools_start_at_2000_sequences() {
        assert!(Vendor::Twist.pool_size_note(23).unwrap().contains("2,000"));
        assert_eq!(Vendor::Twist.pool_size_note(2_000), None);
        assert_eq!(Vendor::Idt.pool_size_note(23), None, "IDT's scales cover it");
    }

    #[test]
    fn twist_prices_a_pool_by_its_longest_oligo() {
        assert_eq!(Vendor::Twist.length_tier(120), Some((20, 120)));
        assert_eq!(Vendor::Twist.length_tier(202), Some((201, 250)));
        assert_eq!(Vendor::Twist.length_tier(320), Some((251, 350)));
        assert_eq!(Vendor::Twist.length_tier(351), None);
        assert_eq!(Vendor::Idt.length_tier(202), None);
    }

    #[test]
    fn names_keep_only_what_vendors_accept() {
        assert_eq!(oligo_name("archive/patient records (2026).csv"), "archive_patient_records_2026_.csv");
        assert_eq!(oligo_name("p0/f1.txt"), "p0_f1.txt");
    }
}
