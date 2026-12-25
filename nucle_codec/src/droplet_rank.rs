//! Whether a set of Fountain droplets gives the file back, and whether it
//! still does after any one or any two of them are lost.
//!
//! A droplet is an equation over GF(2): the XOR of some of the file's
//! segments. The file decodes from a set of droplets exactly when their
//! equations have full rank. Asking that of every pair of losses one by one
//! would take a rank computation per pair; this keeps enough about the
//! equations to answer all of them at once.
//!
//! Droplets split into a *basis*, one per segment, and *spares*, each the
//! sum of some basis droplets. Losing a set of droplets costs rank exactly
//! when some nonzero combination of segments is seen by those droplets
//! alone. Give every basis droplet the list of spares whose sum it is part
//! of, and every spare the list holding only itself. Then the lists are
//! columns of the code's parity-check matrix: losing one droplet hurts
//! exactly when its list is empty, and losing two exactly when one of them
//! is empty or both are the same. For the basis droplets this says that at
//! least two spares lean on each and no two are leaned on by the same ones.

use std::collections::HashMap;

/// What a droplet's segments add to the droplets already taken.
enum Reduced {
    /// A segment combination nothing taken so far covers: a new basis
    /// droplet, with its leading segment.
    New { pivot: usize, row: Row },
    /// The sum of these basis droplets.
    Spare(Vec<usize>),
}

/// An equation in echelon form: the segments left in it, and the basis
/// droplets summed to get it, as bit sets.
struct Row {
    segments: Vec<u64>,
    made_of: Vec<u64>,
}

/// The equations of the droplets taken so far. See the module doc.
pub(crate) struct DropletSet {
    segment_count: usize,
    /// The echelon row that starts at each segment.
    rows: Vec<Option<Row>>,
    /// Per basis droplet: how many spares lean on it, and the sum of those
    /// spares' tags, which stands for the list of them. Two lists with
    /// different sums differ; two that differ almost never share a sum, and
    /// a false match only makes the encoder add a droplet it did not need.
    leaned_on: Vec<(usize, u64)>,
    spares: u64,
    /// Sums more than one basis droplet has, with how many have each;
    /// `None` once a droplet has been taken since they were counted.
    shared: Option<HashMap<u64, usize>>,
}

impl DropletSet {
    /// The most losses [`Self::wanted`] can answer for.
    pub(crate) const MOST_LOSSES: usize = 2;

    pub(crate) fn new(segment_count: usize) -> Self {
        Self {
            segment_count,
            rows: (0..segment_count).map(|_| None).collect(),
            leaned_on: Vec::with_capacity(segment_count),
            spares: 0,
            shared: None,
        }
    }

    /// Segments the droplets taken so far determine.
    pub(crate) fn rank(&self) -> usize {
        self.leaned_on.len()
    }

    fn tag(spare: u64) -> u64 {
        // splitmix64's output function: distinct, well-spread tags.
        let mut x = (spare + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }

    fn reduce(&self, segments: &[usize]) -> Reduced {
        let words = self.segment_count.div_ceil(64);
        let mut row = Row { segments: vec![0; words], made_of: vec![0; words] };
        for &segment in segments {
            row.segments[segment / 64] ^= 1 << (segment % 64);
        }
        for word in 0..words {
            while row.segments[word] != 0 {
                let pivot = word * 64 + row.segments[word].trailing_zeros() as usize;
                let Some(basis) = &self.rows[pivot] else {
                    return Reduced::New { pivot, row };
                };
                for (a, b) in row.segments[word..].iter_mut().zip(&basis.segments[word..]) {
                    *a ^= b;
                }
                for (a, b) in row.made_of.iter_mut().zip(&basis.made_of) {
                    *a ^= b;
                }
            }
        }
        Reduced::Spare((0..self.rank()).filter(|b| row.made_of[b / 64] >> (b % 64) & 1 == 1).collect())
    }

    /// Takes a droplet, whatever it adds.
    pub(crate) fn take(&mut self, segments: &[usize]) {
        self.shared = None;
        match self.reduce(segments) {
            Reduced::New { pivot, mut row } => {
                let droplet = self.rank();
                row.made_of[droplet / 64] ^= 1 << (droplet % 64);
                self.rows[pivot] = Some(row);
                self.leaned_on.push((0, 0));
            }
            Reduced::Spare(basis) => {
                let tag = Self::tag(self.spares);
                self.spares += 1;
                for droplet in basis {
                    let (count, sum) = &mut self.leaned_on[droplet];
                    *count += 1;
                    *sum ^= tag;
                }
            }
        }
    }

    /// How much taking this droplet brings the set closer to
    /// surviving any `losses`: 1 for raising the rank, and with
    /// the rank full, the basis droplets with too few spares it leans on
    /// plus those it tells apart from others with the same ones. None of
    /// this can be undone, so taking only droplets that help always gets
    /// there.
    pub(crate) fn help(&mut self, losses: usize, segments: &[usize]) -> usize {
        self.count_shared();
        match &self.reduce(segments) {
            Reduced::New { .. } => 1,
            Reduced::Spare(_) if self.rank() < self.segment_count => 0,
            Reduced::Spare(basis) => {
                let short = basis.iter().filter(|&&d| self.leaned_on[d].0 < losses).count();
                let told_apart: usize = self
                    .shared_when(losses)
                    .map(|(sum, count)| {
                        let inside = basis.iter().filter(|&&d| self.leaned_on[d].1 == sum).count();
                        inside.min(count - inside)
                    })
                    .sum();
                short + told_apart
            }
        }
    }

    /// The most [`Self::help`] one droplet could give; 0 when nothing is
    /// left to mend and the file decodes with any `losses` droplets missing,
    /// for up to [`Self::MOST_LOSSES`].
    pub(crate) fn wanted(&mut self, losses: usize) -> usize {
        if self.rank() < self.segment_count {
            return 1;
        }
        self.count_shared();
        let short = self.leaned_on.iter().filter(|&&(count, _)| count < losses).count();
        short + self.shared_when(losses).map(|(_, count)| count / 2).sum::<usize>()
    }

    /// The shared lists, if they matter for this many losses.
    fn shared_when(&self, losses: usize) -> impl Iterator<Item = (u64, usize)> + '_ {
        self.shared.iter().flatten().filter(move |_| losses == Self::MOST_LOSSES).map(|(&sum, &count)| (sum, count))
    }

    fn count_shared(&mut self) {
        if self.shared.is_none() {
            let mut counts: HashMap<u64, usize> = HashMap::new();
            for &(_, sum) in &self.leaned_on {
                *counts.entry(sum).or_default() += 1;
            }
            counts.retain(|_, count| *count > 1);
            self.shared = Some(counts);
        }
    }
}

/// A droplet's segments: a list of a few of them, or a bit for each. In a
/// file of 1 MB one droplet in twenty has 32,768.
#[derive(Debug, Clone)]
pub(crate) enum Equation {
    Few(Vec<u32>),
    Many(Vec<u64>),
}

impl Equation {
    pub(crate) fn new(segments: &[usize], segment_count: usize) -> Self {
        if segments.len() * 32 < segment_count {
            return Self::Few(segments.iter().map(|&segment| segment as u32).collect());
        }
        let mut bits = vec![0; segment_count.div_ceil(64)];
        segments.iter().for_each(|&segment| bits[segment / 64] |= 1 << (segment % 64));
        Self::Many(bits)
    }

    pub(crate) fn count(&self) -> usize {
        match self {
            Self::Few(segments) => segments.len(),
            Self::Many(bits) => bits.iter().map(|bits| bits.count_ones() as usize).sum(),
        }
    }

    pub(crate) fn holds(&self, segment: usize) -> bool {
        match self {
            Self::Few(segments) => segments.contains(&(segment as u32)),
            Self::Many(bits) => bits[segment / 64] >> (segment % 64) & 1 == 1,
        }
    }

    pub(crate) fn find(&self, wanted: impl Fn(usize) -> bool) -> Option<usize> {
        match self {
            Self::Few(segments) => segments.iter().map(|&segment| segment as usize).find(|&segment| wanted(segment)),
            Self::Many(bits) => ones(bits).find(|&segment| wanted(segment)),
        }
    }

    pub(crate) fn for_each(&self, mut f: impl FnMut(usize)) {
        match self {
            Self::Few(segments) => segments.iter().for_each(|&segment| f(segment as usize)),
            Self::Many(bits) => ones(bits).for_each(f),
        }
    }
}

fn ones(bits: &[u64]) -> impl Iterator<Item = usize> + '_ {
    let without_the_first = |bits: u64| Some(bits & bits.wrapping_sub(1)).filter(|&bits| bits != 0);
    bits.iter().enumerate().filter(|(_, &bits)| bits != 0).flat_map(move |(word, &bits)| {
        std::iter::successors(Some(bits), move |&bits| without_the_first(bits)).map(move |bits| word * 64 + bits.trailing_zeros() as usize)
    })
}

/// The droplets that are wrong, as far as the others show it: `droplets` are
/// each the sum of some segments, and which, the likeliest to be right first.
///
/// More droplets than a file needs can be checked against each other. A set of
/// them in which every segment cancels has to sum to zero: that is a check, and
/// there are as many as droplets to spare. A wrong droplet adds its error to
/// every check it is in, the same bytes in each. So take the checks as rows and
/// the bits of their sums as columns: every column is the sum of the lists of
/// checks that some of the wrong droplets are in, and with more bits than wrong
/// droplets each of those lists is a sum of columns. The list of a right
/// droplet is one only by chance, one in 2 for each check that is not needed to
/// tell the wrong ones apart.
///
/// A droplet has 128 bits, and a file can have more wrong ones than that. But
/// the first checks are made of the first droplets only, of which few are
/// wrong. So the wrong ones are told a portion at a time: once some are, the
/// checks are added up so that they are in none, and what is left speaks of the
/// others.
///
/// None are named if there are too few checks for that. If the errors of some
/// make up that of another, only some can be, and the rest then show without
/// them. Where a segment is held by two droplets and no more, all that can be
/// told is that one of them is wrong, and the less likely to be right is named.
pub(crate) fn wrong_droplets(droplets: &[(&Equation, &[u8])], segment_count: usize) -> Told {
    /// Wrong droplets to look for at once. More of them come with more checks
    /// that tell them from right ones, and fewer are less often alike.
    const PORTIONS: [usize; 4] = [120, 80, 48, 24];

    let mut checks = checks_of(droplets, segment_count);
    let mut all = Told::default();
    loop {
        // As many as the sums of the first checks have rank.
        let ranks = ranks_of_first(&checks);
        if ranks.last().is_none_or(|&rank| rank == 0) {
            return all;
        }
        let mut first = PORTIONS.map(|most| ranks.partition_point(|&rank| rank <= most)).to_vec();
        first.dedup();
        let told = [Look::Groups, Look::Alike(2), Look::Alike(3), Look::All].iter().find_map(|&look| {
            first.iter().find_map(|&first| {
                let rank = *ranks[..first].last()?;
                let told = told_by(&checks[..first], rank, droplets.len(), look);
                Some(told).filter(|told| !told.wrong.is_empty())
            })
        });
        let Some(told) = told else { return all };
        for &droplet in &told.wrong {
            // The first check it is in is given up for the others.
            let Some(at) = checks.iter().position(|check| check.holds(droplet)) else { continue };
            let given_up = checks.remove(at);
            checks[at..].iter_mut().filter(|check| check.holds(droplet)).for_each(|check| check.add(&given_up));
        }
        all.wrong.extend(told.wrong);
        all.or_these.extend(told.or_these);
    }
}

/// What the droplets say about each other.
#[derive(Default)]
pub(crate) struct Told {
    /// The likeliest way that some are wrong.
    pub wrong: Vec<usize>,
    /// Those that may be in place of one of them.
    pub or_these: Vec<usize>,
}

/// Droplets in which every segment cancels.
struct Check {
    made_of: Vec<u64>,
    sum: Vec<u64>,
}

impl Check {
    fn holds(&self, droplet: usize) -> bool {
        self.made_of[droplet / 64] >> (droplet % 64) & 1 == 1
    }

    fn add(&mut self, other: &Self) {
        add(&mut self.made_of, &other.made_of);
        add(&mut self.sum, &other.sum);
    }
}

fn add(a: &mut [u64], b: &[u64]) {
    a.iter_mut().zip(b).for_each(|(a, b)| *a ^= *b);
}

/// Every check there is, each of droplets up to one that is in no check before.
fn checks_of(droplets: &[(&Equation, &[u8])], segment_count: usize) -> Vec<Check> {
    let segment_words = segment_count.div_ceil(64);
    let sum_words = droplets.first().map_or(0, |(_, bytes)| bytes.len().div_ceil(8));
    let mut leading: Vec<Option<Vec<u64>>> = vec![None; segment_count];
    let mut checks = Vec::new();
    for (i, (equation, bytes)) in droplets.iter().enumerate() {
        // The segments left, the sum of the bytes, and the droplets summed: of
        // those there are none after this one.
        let mut row = vec![0u64; segment_words + sum_words + i / 64 + 1];
        equation.for_each(|segment| row[segment / 64] ^= 1 << (segment % 64));
        for (word, bytes) in row[segment_words..].iter_mut().zip(bytes.chunks(8)) {
            bytes.iter().enumerate().for_each(|(at, &byte)| *word |= u64::from(byte) << (8 * at));
        }
        row[segment_words + sum_words + i / 64] |= 1 << (i % 64);
        let mut word = 0;
        while word < segment_words {
            if row[word] == 0 {
                word += 1;
                continue;
            }
            let first = word * 64 + row[word].trailing_zeros() as usize;
            match &leading[first] {
                Some(other) => add(&mut row[word..], &other[word..]),
                None => {
                    leading[first] = Some(std::mem::take(&mut row));
                    break;
                }
            }
        }
        if !row.is_empty() {
            let mut made_of = row[segment_words + sum_words..].to_vec();
            made_of.resize(droplets.len().div_ceil(64), 0);
            checks.push(Check { made_of, sum: row[segment_words..segment_words + sum_words].to_vec() });
        }
    }
    checks
}

/// For the first check, the first two and so on, the rank of their sums.
fn ranks_of_first(checks: &[Check]) -> Vec<usize> {
    let mut leading: Vec<Option<Vec<u64>>> = vec![None; checks.first().map_or(0, |check| 64 * check.sum.len())];
    let mut rank = 0;
    let after = |check: &Check| {
        if let Some((first, sum)) = reduced(&leading, check.sum.clone()) {
            leading[first] = Some(sum);
            rank += 1;
        }
        rank
    };
    checks.iter().map(after).collect()
}

/// What is left of these bits without the rows that start where they do, and
/// where that starts, or `None` if they are a sum of rows.
fn reduced(leading: &[Option<Vec<u64>>], mut bits: Vec<u64>) -> Option<(usize, Vec<u64>)> {
    let first = |bits: &[u64]| ones(bits).next();
    while let Some(first) = first(&bits) {
        let Some(other) = &leading[first] else { return Some((first, bits)) };
        add(&mut bits, other);
    }
    None
}

/// What to look for in the sums.
#[derive(Clone, Copy)]
enum Look {
    /// Droplets of which the sums say that they are wrong, or one of a few.
    Groups,
    /// So many that have an error in common. They do not show one by one, but
    /// there is a bit that is wrong in these only.
    Alike(usize),
    /// The least likely that explain the sums, however many others would.
    All,
}

/// The droplets of these checks that their sums, of this rank, show to be
/// wrong.
fn told_by(checks: &[Check], rank: usize, droplets: usize, look: Look) -> Told {
    /// Droplets of a group, of which some are wrong. Also the rank up to which
    /// three are looked for: there are a million pairs to go with each.
    const FEW: usize = 8;
    // Of all pairs there are far more than of droplets for one to fit by chance.
    let to_spare = match look {
        Look::Alike(many) => 8 + many * droplets.ilog2() as usize,
        _ => 8,
    };
    let mut told = Told::default();
    if rank == 0 || rank + to_spare > checks.len() || (matches!(look, Look::Alike(3)) && rank > FEW) {
        return told;
    }
    let is_any = |list: &[u64]| list.iter().any(|&bits| bits != 0);
    let columns = (0..64 * checks[0].sum.len()).map(|bit| {
        let mut list = vec![0; checks.len().div_ceil(64)];
        checks.iter().enumerate().filter(|(_, check)| check.sum[bit / 64] >> (bit % 64) & 1 == 1).for_each(|(at, _)| list[at / 64] |= 1 << (at % 64));
        list
    });
    let mut in_checks: Vec<Vec<u64>> = vec![vec![0; checks.len().div_ceil(64)]; droplets];
    for (at, check) in checks.iter().enumerate() {
        ones(&check.made_of).for_each(|droplet| in_checks[droplet][at / 64] |= 1 << (at % 64));
    }
    if let Look::Alike(many) = look {
        let mut columns: Vec<Vec<u64>> = columns.filter(|column| is_any(column)).collect();
        columns.sort_unstable();
        columns.dedup();
        let lists = Lists::new(&in_checks);
        told.wrong = columns.iter().filter_map(|column| if many == 2 { lists.two_for(column) } else { lists.three_for(column) }).flatten().collect();
        told.wrong.sort_unstable();
        told.wrong.dedup();
        return told;
    }
    // What the columns span, each with its first check.
    let mut span: Vec<Option<Vec<u64>>> = vec![None; checks.len()];
    for column in columns {
        if let Some((first, column)) = reduced(&span, column) {
            span[first] = Some(column);
        }
    }
    // Where few droplets hold a segment, all that the sums say can be that one
    // of them is wrong. As many are as the rank is, so take the least likely to
    // be right that explain the sums. If it was another, the next checks say so.
    // After its list each row has a bit for each of those that it is made of.
    let words = checks.len().div_ceil(64);
    let mut explained: Vec<Option<Vec<u64>>> = vec![None; 64 * (words + rank.div_ceil(64))];
    let mut group_of: Vec<usize> = Vec::new();
    let mut or_these: Vec<(usize, usize)> = Vec::new();
    for (droplet, mut list) in in_checks.into_iter().enumerate().rev().filter(|(_, list)| is_any(list)) {
        if reduced(&span, list.clone()).is_some() {
            continue;
        }
        list.resize(explained.len() / 64, 0);
        let Some((first, mut list)) = reduced(&explained, list) else { continue };
        if first < 64 * words {
            let number = told.wrong.len();
            list[words + number / 64] |= 1 << (number % 64);
            explained[first] = Some(list);
            told.wrong.push(droplet);
            group_of.push(number);
        } else {
            // It may be in place of any of these, so they are one group.
            let of: Vec<usize> = ones(&list[words..]).map(|number| group_of[number]).collect();
            group_of.iter_mut().filter(|group| of.contains(group)).for_each(|group| *group = of[0]);
            or_these.push((droplet, ones(&list[words..]).next().unwrap_or(0)));
        }
    }
    let mut members = vec![0; group_of.len()];
    group_of.iter().chain(or_these.iter().map(|&(_, number)| &group_of[number])).for_each(|&group| members[group] += 1);
    let is_told = |number: usize| matches!(look, Look::All) || members[group_of[number]] <= FEW;
    told.or_these = or_these.into_iter().filter(|&(_, number)| is_told(number)).map(|(droplet, _)| droplet).collect();
    told.wrong = told.wrong.into_iter().enumerate().filter(|&(number, _)| is_told(number)).map(|(_, droplet)| droplet).collect();
    told
}

/// Lists of checks, to look up which few add up to another.
struct Lists<'a> {
    /// A number for each list and the droplet whose it is, in order: of those
    /// in the same checks, the least likely to be right.
    keys: Vec<(u64, usize)>,
    of: HashMap<u64, usize>,
    /// A bit for each number that is there, at [`Self::place`]: 64 to 128 bits
    /// for each droplet.
    seen: Vec<u64>,
    in_checks: &'a [Vec<u64>],
}

impl<'a> Lists<'a> {
    fn new(in_checks: &'a [Vec<u64>]) -> Self {
        let all = in_checks.iter().map(|list| Self::key(list)).enumerate().filter(|&(_, key)| key != 0);
        let of: HashMap<u64, usize> = all.map(|(droplet, key)| (key, droplet)).collect();
        let mut keys: Vec<(u64, usize)> = of.iter().map(|(&key, &droplet)| (key, droplet)).collect();
        keys.sort_unstable_by_key(|&(_, droplet)| droplet);
        let mut seen = vec![0; keys.len().next_power_of_two()];
        for &(key, _) in &keys {
            let place = Self::place(&seen, key);
            seen[place / 64] |= 1 << (place % 64);
        }
        Self { keys, of, seen, in_checks }
    }

    /// A random number for each check, summed. So the key of a sum of lists is
    /// the sum of their keys.
    fn key(list: &[u64]) -> u64 {
        ones(list).fold(0, |key, check| key ^ DropletSet::tag(check as u64))
    }

    fn place(seen: &[u64], key: u64) -> usize {
        key as usize % (64 * seen.len())
    }

    /// The droplet after `after` with this key.
    fn with_key(&self, key: u64, after: usize) -> Option<usize> {
        let place = Self::place(&self.seen, key);
        if self.seen[place / 64] >> (place % 64) & 1 == 0 {
            return None;
        }
        self.of.get(&key).copied().filter(|&droplet| droplet > after)
    }

    fn add_up(&self, droplets: &[usize], list: &[u64]) -> bool {
        let mut rest = list.to_vec();
        droplets.iter().for_each(|&droplet| add(&mut rest, &self.in_checks[droplet]));
        rest.iter().all(|&bits| bits == 0)
    }

    /// The two droplets that this list is the sum of, the least likely to be
    /// right if there is a choice.
    fn two_for(&self, list: &[u64]) -> Option<Vec<usize>> {
        let whole = Self::key(list);
        let two = |&(key, one): &(u64, usize)| Some(vec![one, self.with_key(whole ^ key, one)?]);
        self.keys.iter().rev().filter_map(two).find(|two| self.add_up(two, list))
    }

    /// [`Self::two_for`] of three.
    fn three_for(&self, list: &[u64]) -> Option<Vec<usize>> {
        let whole = Self::key(list);
        (0..self.keys.len()).rev().find_map(|at| {
            let (first, one) = self.keys[at];
            let three = |&(key, other): &(u64, usize)| Some(vec![one, other, self.with_key(whole ^ first ^ key, other)?]);
            self.keys[at + 1..].iter().filter_map(three).find(|three| self.add_up(three, list))
        })
    }
}

/// The first droplets that are together enough for as many segments as all of
/// them are.
pub(crate) fn first_enough(droplets: &[&Equation], segment_count: usize) -> Vec<usize> {
    let mut leading: Vec<Option<Vec<u64>>> = vec![None; segment_count];
    let mut enough = Vec::new();
    for (i, equation) in droplets.iter().enumerate() {
        let mut segments = vec![0; segment_count.div_ceil(64)];
        equation.for_each(|segment| segments[segment / 64] ^= 1 << (segment % 64));
        if let Some((first, segments)) = reduced(&leading, segments) {
            leading[first] = Some(segments);
            enough.push(i);
        }
    }
    enough
}

/// Whether these droplets give the file with any two of them missing. Yes is
/// certain. No means that this did not find out.
///
/// A set of droplets whose sum is zero shows for each of them that the others
/// can do without it: it is the sum of the rest. Two that are never in such a
/// set together, or not always, can both be spared. So this draws 64 sets with
/// a sum of zero at once, as a word for each droplet with a bit for each set:
/// the words of the droplets that hold any one segment have to sum to zero. If
/// no word is zero and no two are the same, any two droplets can be lost.
///
/// Most droplets hold one to three segments, and peeling pairs most segments
/// with one of them each, whose word then follows from the others'. Only the
/// segments that are left need elimination, about one in six.
pub(crate) fn surely_survive_two_losses(droplets: &[Equation], segment_count: usize) -> bool {
    // Peel: a droplet with one segment not yet paired is paired with it.
    let mut found_in: Vec<Vec<u32>> = vec![Vec::new(); segment_count];
    let mut unpaired: Vec<usize> = vec![usize::MAX; droplets.len()];
    for (i, droplet) in droplets.iter().enumerate() {
        if let Equation::Few(segments) = droplet {
            unpaired[i] = segments.len();
            segments.iter().for_each(|&segment| found_in[segment as usize].push(i as u32));
        }
    }
    let mut is_paired = vec![false; segment_count];
    let mut pairs: Vec<(usize, usize)> = Vec::with_capacity(segment_count);
    let mut ready: Vec<usize> = (0..droplets.len()).filter(|&i| unpaired[i] == 1).collect();
    while let Some(i) = ready.pop() {
        let Equation::Few(segments) = &droplets[i] else { continue };
        let Some(&segment) = segments.iter().find(|&&segment| !is_paired[segment as usize]) else { continue };
        is_paired[segment as usize] = true;
        pairs.push((i, segment as usize));
        for &holder in &found_in[segment as usize] {
            unpaired[holder as usize] -= 1;
            if unpaired[holder as usize] == 1 {
                ready.push(holder as usize);
            }
        }
    }

    // Any words will do for the droplets without a segment of their own.
    let mut words: Vec<u64> = (0..droplets.len() as u64).map(DropletSet::tag).collect();
    pairs.iter().for_each(|&(i, _)| words[i] = 0);
    let mut sums = vec![0; segment_count];
    for (droplet, &word) in droplets.iter().zip(&words).filter(|(_, &word)| word != 0) {
        droplet.for_each(|segment| sums[segment] ^= word);
    }

    // None of the paired droplets holds a segment that is left. Change the
    // words of some of the others until the sums there are zero.
    let left: Vec<usize> = (0..segment_count).filter(|&segment| !is_paired[segment]).collect();
    let mut row_of = vec![usize::MAX; segment_count];
    left.iter().enumerate().for_each(|(row, &segment)| row_of[segment] = row);
    let held = |i: usize| {
        let mut rows = Vec::new();
        droplets[i].for_each(|segment| rows.extend(Some(row_of[segment]).filter(|&row| row != usize::MAX)));
        rows
    };
    let mut is_pair = vec![false; droplets.len()];
    pairs.iter().for_each(|&(i, _)| is_pair[i] = true);
    let mut free: Vec<(usize, Vec<usize>)> = (0..droplets.len()).filter(|&i| !is_pair[i]).map(|i| (i, held(i))).filter(|(_, rows)| !rows.is_empty()).collect();
    free.sort_by_key(|(_, rows)| std::cmp::Reverse(rows.len()));
    free.truncate(left.len() + left.len() / 4 + 64);
    let width = free.len().div_ceil(64);
    let mut rows: Vec<(Vec<u64>, u64)> = left.iter().map(|&segment| (vec![0; width], sums[segment])).collect();
    for (column, (_, held)) in free.iter().enumerate() {
        held.iter().for_each(|&row| rows[row].0[column / 64] |= 1 << (column % 64));
    }
    let Some(changes) = solve(rows, free.len()) else { return false };
    for ((i, _), change) in free.iter().zip(changes) {
        words[*i] ^= change;
        droplets[*i].for_each(|segment| sums[segment] ^= change);
    }

    // The rest follows, the last pair first: only droplets paired later hold
    // its segment as well.
    for &(i, segment) in pairs.iter().rev() {
        let word = sums[segment];
        words[i] = word;
        droplets[i].for_each(|segment| sums[segment] ^= word);
    }
    words.sort_unstable();
    sums.iter().all(|&sum| sum == 0) && words.first() != Some(&0) && words.windows(2).all(|pair| pair[0] != pair[1])
}

/// Values of `columns` unknowns that satisfy every row, the sum of some of
/// them. None if the rows are not independent of each other.
fn solve(mut rows: Vec<(Vec<u64>, u64)>, columns: usize) -> Option<Vec<u64>> {
    let mut leading = Vec::with_capacity(rows.len());
    for at in 0..rows.len() {
        let (done, rest) = rows.split_at_mut(at + 1);
        let (row, sum) = &done[at];
        let column = ones(row).next()?;
        leading.push(column);
        let (word, bit) = (column / 64, column % 64);
        for (other, other_sum) in rest.iter_mut().filter(|(other, _)| other[word] >> bit & 1 == 1) {
            other[word..].iter_mut().zip(&row[word..]).for_each(|(a, b)| *a ^= b);
            *other_sum ^= sum;
        }
    }
    let mut values = vec![0; columns];
    for ((row, sum), column) in rows.iter().zip(leading).rev() {
        values[column] = ones(row).filter(|&other| other != column).fold(*sum, |sum, other| sum ^ values[other]);
    }
    Some(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stable_rng::StableRng;

    fn rank(segment_count: usize, droplets: impl Iterator<Item = Vec<usize>>) -> usize {
        let mut set = DropletSet::new(segment_count);
        droplets.for_each(|d| set.take(&d));
        set.rank()
    }

    /// The definition: the rank is full with every choice of `losses`
    /// droplets removed.
    fn survives_by_trying(losses: usize, segment_count: usize, droplets: &[Vec<usize>]) -> bool {
        let without = |a: usize, b: usize| {
            let left = droplets.iter().enumerate().filter(|(i, _)| *i != a && *i != b).map(|(_, d)| d.clone());
            rank(segment_count, left) == segment_count
        };
        let none = usize::MAX;
        match losses {
            0 => without(none, none),
            1 => (0..droplets.len()).all(|a| without(a, none)),
            _ => (0..droplets.len()).all(|a| (a..droplets.len()).all(|b| without(a, b))),
        }
    }

    fn random_droplet(rng: &mut StableRng, segment_count: usize) -> Vec<usize> {
        loop {
            let d: Vec<usize> = (0..segment_count).filter(|_| rng.gen_f64() < (2.5 / segment_count as f64).min(0.5)).collect();
            if !d.is_empty() {
                return d;
            }
        }
    }

    #[test]
    fn the_answer_matches_trying_every_loss() {
        let mut rng = StableRng::seed_from_u64(5);
        let mut seen = [[0; 2]; 3];
        for _ in 0..600 {
            let segment_count = rng.gen_range(1..9);
            let count = rng.gen_range(segment_count..3 * segment_count + 5);
            let droplets: Vec<Vec<usize>> = (0..count).map(|_| random_droplet(&mut rng, segment_count)).collect();
            let mut set = DropletSet::new(segment_count);
            droplets.iter().for_each(|d| set.take(d));
            for (losses, seen) in seen.iter_mut().enumerate() {
                let expected = survives_by_trying(losses, segment_count, &droplets);
                assert_eq!((set.wanted(losses) == 0), expected, "{losses} losses, {droplets:?}");
                seen[usize::from(expected)] += 1;
            }
        }
        assert!(seen.iter().flatten().all(|&n| n > 30), "sets that fail and survive 0, 1 and 2 losses: {seen:?}");
    }

    #[test]
    fn taking_only_what_helps_gets_there() {
        let mut rng = StableRng::seed_from_u64(6);
        for segment_count in [1, 2, 3, 7, 20, 64, 65, 130] {
            for losses in 0..=DropletSet::MOST_LOSSES {
                let mut set = DropletSet::new(segment_count);
                let mut kept = Vec::new();
                while set.wanted(losses) > 0 {
                    let droplet = random_droplet(&mut rng, segment_count);
                    if set.help(losses, &droplet) > 0 {
                        set.take(&droplet);
                        kept.push(droplet);
                    }
                }
                assert!(losses > 0 || kept.len() == segment_count);
                if segment_count <= 20 {
                    assert!(survives_by_trying(losses, segment_count, &kept), "{kept:?}");
                }
            }
        }
    }
    /// 90 droplets of 50 segments, some of them wrong in a few bytes or all.
    #[test]
    fn wrong_droplets_are_told_by_the_others() {
        let mut rng = StableRng::seed_from_u64(9);
        let (segment_count, count) = (50, 90);
        let (mut named, mut too_many) = (0, 0);
        for case in 0..200 {
            let segments: Vec<[u8; 16]> = (0..segment_count).map(|_| std::array::from_fn(|_| rng.gen_u8())).collect();
            let mut droplets: Vec<(Equation, [u8; 16])> = (0..count)
                .map(|_| {
                    let holds = random_droplet(&mut rng, segment_count);
                    (Equation::new(&holds, segment_count), std::array::from_fn(|byte| holds.iter().fold(0, |sum, &s| sum ^ segments[s][byte])))
                })
                .collect();
            let mut wrong: Vec<usize> = (0..case % 18).map(|_| rng.gen_range(0..count)).collect();
            wrong.sort_unstable();
            wrong.dedup();
            for &i in &wrong {
                let bytes = if case % 2 == 0 { 0..16 } else { 3..10 };
                let before = droplets[i].1;
                while droplets[i].1 == before {
                    droplets[i].1[bytes.clone()].iter_mut().for_each(|byte| *byte = rng.gen_u8());
                }
            }
            let borrowed: Vec<(&Equation, &[u8])> = droplets.iter().map(|(equation, bytes)| (equation, &bytes[..])).collect();
            let told = wrong_droplets(&borrowed, segment_count);
            // Where one of a few is wrong, the others are named apart.
            let found = [told.wrong, told.or_these].concat();
            if found.is_empty() {
                too_many += usize::from(!wrong.is_empty());
                continue;
            }
            // One that is in no check cannot be told.
            let told = wrong.iter().filter(|i| found.contains(i)).count();
            assert!(told + 3 >= wrong.len() && found.len() <= told + 10, "{wrong:?}: {found:?}");
            named += 1;
        }
        assert!(named > 150 && too_many < 20, "{named} named, {too_many} with too many wrong");
    }

    /// Yes from the quick check is always right, and it finds nearly every set
    /// that survives.
    #[test]
    fn the_quick_check_says_yes_only_where_every_pair_can_be_lost() {
        let mut rng = StableRng::seed_from_u64(7);
        let (mut found, mut survive) = (0, 0);
        for case in 0..600 {
            let segment_count = rng.gen_range(1..9);
            let count = rng.gen_range(segment_count..4 * segment_count + 6);
            let droplets: Vec<Vec<usize>> = (0..count).map(|_| random_droplet(&mut rng, segment_count)).collect();
            // Files this small have no short lists of their own.
            let equations: Vec<Equation> = droplets
                .iter()
                .map(|d| if case % 3 > 0 && d.len() <= case % 3 { Equation::Few(d.iter().map(|&s| s as u32).collect()) } else { Equation::new(d, segment_count) })
                .collect();
            let (quick, expected) = (surely_survive_two_losses(&equations, segment_count), survives_by_trying(2, segment_count, &droplets));
            assert!(expected || !quick, "{droplets:?}");
            found += usize::from(quick);
            survive += usize::from(expected);
        }
        assert!(survive > 100 && found * 10 > survive * 9, "{found} of {survive} found");
    }

    /// The droplets of a file of 40 KB, with and without the few that hold
    /// one of its segments.
    #[test]
    fn the_quick_check_sees_a_segment_that_too_few_droplets_hold() {
        let (segment_count, mut rng) = (2_501, StableRng::seed_from_u64(8));
        let droplet = |rng: &mut StableRng| {
            let degree = match rng.gen_range(0..20) {
                0..8 => 1,
                8..14 => 2,
                14..17 => 3,
                17..19 => 50,
                _ => segment_count / 2,
            };
            let mut all: Vec<usize> = (0..segment_count).collect();
            (0..degree).map(|i| {
                all.swap(i, rng.gen_range(i..segment_count));
                all[i]
            }).collect::<Vec<usize>>()
        };
        let droplets: Vec<Vec<usize>> = (0..segment_count * 3 / 2).map(|_| droplet(&mut rng)).collect();
        let check = |droplets: &[Vec<usize>]| surely_survive_two_losses(&droplets.iter().map(|d| Equation::new(d, segment_count)).collect::<Vec<_>>(), segment_count);
        assert!(check(&droplets));
        let mut without_it: Vec<Vec<usize>> = droplets.iter().map(|d| d.iter().copied().filter(|&s| s != 77).collect()).collect();
        without_it.retain(|d| !d.is_empty());
        assert!(!check(&without_it));
        for held in 1..5 {
            without_it.push(vec![77, held]);
            assert_eq!(check(&without_it), held > 2, "held by {held}");
        }
    }
}
