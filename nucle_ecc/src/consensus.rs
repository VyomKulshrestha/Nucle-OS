//! # Consensus Sequencing Engine
//!
//! When the same DNA strand is sequenced multiple times (coverage depth),
//! each copy has independent errors. By aligning multiple noisy copies
//! and taking a majority vote at each position, the consensus sequence
//! is dramatically more accurate than any individual read.
//!
//! Typical coverage: 5–20× per strand in DNA storage systems.
//!
//! Consensus is built with **partial-order alignment (POA)**: reads are
//! folded one at a time into a single growing DAG (a `PoaGraph`) rather
//! than each read being realigned pairwise against one arbitrarily-picked
//! "reference" read. That distinction matters once a single read carries
//! *several* indels (routine under Nanopore-grade noise on a 150+nt
//! strand): realigning read after read against one noisy anchor lets that
//! anchor's own errors -- and each read's individual drift -- corrupt every
//! subsequent vote, whereas folding every read into a shared graph lets
//! independent reads that agree on a base or an indel reinforce the same
//! graph node regardless of which read happened to be processed first.
//!
//! A single pass still seeds the graph's column numbering from one raw
//! (possibly indel-bearing) read, which can leave a small residual error
//! even after voting otherwise corrects everything else. So
//! [`build_consensus`] polishes: it reseeds a fresh graph from the
//! previous pass's own (already-corrected) result and re-folds every
//! read, repeating to a fixed point (capped) -- the same multi-round
//! approach real long-read polishers (Racon, Medaka) use, simplified for
//! DNA storage's much shorter strands. The reseed is unweighted (the
//! backbone contributes no vote of its own) so a read doesn't get counted
//! twice just because its content happens to already match the backbone.
//!
//! Sequential construction is also *fold-order dependent*: whichever read
//! is folded in first shapes which alternate nodes exist at all, and a
//! later read can "snap" onto an early alternate for loosely-related
//! reasons even when its own content doesn't really support it, letting
//! an accidental order-driven majority snowball around the wrong
//! interpretation at a position where several reads' unrelated edits
//! happen to cluster. Polishing alone doesn't fix this, since every round
//! reuses the same fold order. So when the primary pass's own weakest
//! position looks genuinely contested (not just "some noise," but low
//! enough that a rival interpretation was plausible), `build_consensus`
//! re-runs the whole pipeline with reads folded in a different order and
//! trusts whichever result at least two of three orderings agree on --
//! the same order-independence check a deterministic algorithm should be
//! able to pass trivially, made cheap by only paying for it when the
//! primary pass gives a reason to doubt itself.

use nucle_codec::base::{DnaStrand, Nucleotide};
use std::collections::HashMap;

/// Result of consensus calling for a single strand.
#[derive(Debug, Clone)]
pub struct ConsensusResult {
    /// The consensus sequence (majority-voted).
    pub sequence: DnaStrand,
    /// Number of reads that contributed to this consensus.
    pub coverage: usize,
    /// Per-position confidence (fraction of reads agreeing with consensus).
    pub confidence: Vec<f64>,
    /// Average confidence across all positions.
    pub avg_confidence: f64,
}

const MATCH: i64 = 2;
const MISMATCH: i64 = -1;
// Must satisfy 2*GAP + MATCH < 2*MISMATCH (i.e. GAP < MISMATCH - MATCH/2 = -2)
// or a run of plain substitutions ties exactly with an alternative alignment
// that opens two gaps to "recover" one match -- and on a tie, a real DAG can
// have many equally-scored paths, so accepting mismatches directly must be
// the strictly better choice whenever there is no genuine indel to correct.
const GAP: i64 = -4;

/// Where the budget of [`PoaGraph::align`] starts: enough for two
/// substitutions, or for one inserted or missing base.
const FIRST_BUDGET: u32 = 8;

/// A partial-order alignment graph: a DAG of nucleotide nodes built up
/// incrementally as reads are folded in.
///
/// Each node carries the number of reads that have its base at its place,
/// and a place is a column: together they say, for every base the consensus
/// could take, how many reads agree, how many have another base there and
/// how many have none (see `likeliest_path`). Edges carry the number of
/// reads that took each step. They say which bases can follow each other,
/// and settle a choice the votes leave even.
struct PoaGraph {
    bases: Vec<Nucleotide>,
    /// Predecessor node indices for each node. An empty list means the
    /// node's only "predecessor" is the graph's implicit start.
    preds: Vec<Vec<usize>>,
    /// Parallel to `preds`: weight of the edge from `preds[node][k]` to
    /// `node`, i.e. how many reads' path took that specific transition.
    pred_weights: Vec<Vec<usize>>,
    /// Weight of the implicit "start -> node" edge: how many reads' path
    /// began directly at this node with nothing skipped before it.
    start_weight: Vec<usize>,
    /// How many reads' own alignment *ended* at this node, the mirror of
    /// `start_weight` at the other end.
    terminal_weight: Vec<usize>,
    /// A stable reference-column identity, assigned once at node creation
    /// and never revised: `(backbone_position, insertion_depth)`.
    /// Mismatch alternatives at the same backbone position share their
    /// sibling's column exactly; an inserted node gets its predecessor's
    /// backbone position with `insertion_depth + 1`, so it can never
    /// collide with a genuine backbone/mismatch node (always depth 0) no
    /// matter what the backbone position number happens to be -- an
    /// earlier version used `column + 1` in the same namespace as backbone
    /// positions themselves and could alias an insertion onto a real
    /// downstream position, occasionally even creating a cycle. Backbone
    /// positions are 1-indexed here so `(0, k)` is free to mean "inserted
    /// before the very first backbone position."
    ///
    /// Node *predecessor sets* are not a safe identity key on their own:
    /// they can grow over the graph's life as later reads add edges (see
    /// `record_transition`), so two nodes from genuinely different
    /// reference positions can end up with coincidentally-equal
    /// predecessor sets after enough reads. Column identity can't drift
    /// like that, since it's fixed at birth.
    column: Vec<(usize, usize)>,
    /// How many reads have this node's base at this place.
    votes: Vec<usize>,
    /// Reads folded in, the seed included if it votes.
    reads: usize,
}

/// One node's worth of a read's realized path through the graph, produced
/// by `align_and_merge`'s traceback and (for `Use`/`Skip`) subject to
/// `PoaGraph::canonicalize_homopolymer_runs` before being folded in.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    Use(usize, Nucleotide),
    Skip(usize),
    Insert(Nucleotide),
}

impl PoaGraph {
    /// Seed the graph from a single read that is itself one of the votes:
    /// a plain linear chain with weight 1 throughout, representing that
    /// read's own contribution.
    fn seed(read: &[Nucleotide]) -> Self {
        Self::seed_with_weight(read, 1)
    }

    /// Seed the graph from a backbone sequence that is *not* itself a
    /// vote -- e.g. a previous polishing pass's own result, used only to
    /// fix the column numbering for a refinement pass where every real
    /// read (including whichever one seeded the first pass) gets folded
    /// in explicitly. Using `seed` here would double-count: its baked-in
    /// weight of 1 plus every read's own fold would let some positions
    /// out-vote their true coverage.
    fn seed_unweighted(read: &[Nucleotide]) -> Self {
        Self::seed_with_weight(read, 0)
    }

    fn seed_with_weight(read: &[Nucleotide], weight: usize) -> Self {
        let n = read.len();
        let preds: Vec<Vec<usize>> = (0..n).map(|i| if i == 0 { Vec::new() } else { vec![i - 1] }).collect();
        let pred_weights = preds.iter().map(|p| vec![weight; p.len()]).collect();
        let start_weight = (0..n).map(|i| if i == 0 { weight } else { 0 }).collect();
        let terminal_weight = (0..n).map(|i| if i + 1 == n { weight } else { 0 }).collect();
        let column = (0..n).map(|i| (i + 1, 0)).collect();
        PoaGraph { bases: read.to_vec(), preds, pred_weights, start_weight, terminal_weight, column, votes: vec![weight; n], reads: weight }
    }

    fn len(&self) -> usize {
        self.bases.len()
    }

    /// An existing node at the given reference column with a given base
    /// that is safe to reuse as the successor of `after` (if given)
    /// without creating a cycle, if one exists.
    ///
    /// Column identity is a strong but not absolute guarantee of "same
    /// reference slot": a graph built by folding in enough reads can
    /// still, rarely, let an edge get established between two nodes that
    /// share a column (e.g. two insertion alternates at the same slot)
    /// when one was reached via a path through the other in some earlier
    /// read. Reusing such a node as `after`'s successor would close a
    /// cycle, so this is checked before every reuse rather than trusting
    /// column equality alone.
    fn find_reusable_at_column(&self, column: (usize, usize), base: Nucleotide, after: Option<usize>) -> Option<usize> {
        (0..self.len())
            .filter(|&k| self.column[k] == column && self.bases[k] == base)
            .find(|&k| after.is_none_or(|p| !self.reaches(k, p)))
    }

    /// Whether `from` is `to` itself or can already reach `to` by
    /// following existing predecessor edges backward from `to`. If so,
    /// adding a new edge `to -> from` would close a cycle.
    fn reaches(&self, from: usize, to: usize) -> bool {
        if from == to {
            return true;
        }
        let mut stack = vec![to];
        let mut seen = vec![false; self.len()];
        while let Some(n) = stack.pop() {
            if seen[n] {
                continue;
            }
            seen[n] = true;
            for &p in &self.preds[n] {
                if p == from {
                    return true;
                }
                stack.push(p);
            }
        }
        false
    }

    fn successors_of(&self, node: usize) -> Vec<usize> {
        (0..self.len()).filter(|&k| self.preds[k].contains(&node)).collect()
    }

    /// The earliest backbone node in the run of consecutive same-base
    /// backbone positions that `node` belongs to (or `node` itself, if it
    /// isn't part of one).
    ///
    /// This exists to fix a real ambiguity: inserting an extra base that
    /// matches an adjacent homopolymer run (e.g. one more `C` right next
    /// to an existing `CC`) scores identically to Needleman-Wunsch-style
    /// alignment whether it's placed as "after the 1st C" or "after the
    /// 2nd C" -- both add one more `C` to the run. Without normalizing,
    /// different reads' realigned paths can independently pick different
    /// internal columns for what is really the same event, splitting
    /// their votes across two insertion nodes instead of one and letting
    /// a minority fragment slip past the majority. Anchoring every
    /// same-base insertion to the run's start (not wherever this
    /// particular read's alignment happened to land) makes their votes
    /// converge regardless of which internal position was used.
    fn homopolymer_run_start(&self, node: usize) -> usize {
        let mut current = node;
        loop {
            let (backbone, depth) = self.column[current];
            if depth != 0 || backbone <= 1 {
                return current;
            }
            match self.find_reusable_at_column((backbone - 1, 0), self.bases[current], None) {
                Some(prev) => current = prev,
                None => return current,
            }
        }
    }

    /// Canonicalize runs of `Skip`/exact-match-`Use` steps that walk
    /// through a homopolymer stretch of the backbone (consecutive
    /// same-base positions) so a read providing `U` out of `K` run
    /// members always "keeps" the same leading `U` members and "skips"
    /// the same trailing `K - U` -- rather than whichever specific
    /// members the DP's tied scoring happened to mark.
    ///
    /// Skipping any one member of a homopolymer run scores identically
    /// regardless of *which* member is skipped (a `C` matched against a
    /// `C` is the same everywhere in a run of `C`s), so different reads
    /// correcting the same "this run is one base too long" error can have
    /// their skips land on different internal members. Each specific
    /// choice creates its own distinct bypass edge, splitting what should
    /// be one shared, clearly-majority vote across several edges, none of
    /// which individually outweighs simply not skipping at all -- the
    /// bug this fixes let a backbone run that started one base too long
    /// (from whichever raw read seeded the graph) survive polishing
    /// indefinitely even though most reads agree it's wrong.
    fn canonicalize_homopolymer_runs(&self, steps: &[Step]) -> Vec<Step> {
        let run_member = |step: &Step| -> Option<usize> {
            match *step {
                Step::Use(node, base) if self.bases[node] == base => Some(node),
                Step::Skip(node) => Some(node),
                _ => None,
            }
        };

        let mut result = Vec::with_capacity(steps.len());
        let mut i = 0;
        while i < steps.len() {
            let Some(first_node) = run_member(&steps[i]) else {
                result.push(steps[i]);
                i += 1;
                continue;
            };

            let run_base = self.bases[first_node];
            let first_backbone = self.column[first_node].0;
            let end = (i + 1..steps.len())
                .find(|&j| {
                    let next = (first_backbone + j - i, 0);
                    !run_member(&steps[j]).is_some_and(|node| self.column[node] == next && self.bases[node] == run_base)
                })
                .unwrap_or(steps.len());
            let run = &steps[i..end];
            if run.len() < 2 {
                result.push(steps[i]);
                i += 1;
                continue;
            }

            let use_count = run.iter().filter(|s| matches!(s, Step::Use(..))).count();
            for (k, node) in run.iter().filter_map(run_member).enumerate() {
                result.push(if k < use_count { Step::Use(node, run_base) } else { Step::Skip(node) });
            }
            i = end;
        }
        result
    }

    /// Add `pred` as a predecessor of `node` (`pred -> node`), unless it's
    /// already present or doing so would create a cycle. This is the sole
    /// place any edge is ever added, so it's the one place a cycle check
    /// needs to live to cover every caller -- including ones that don't
    /// look like they need it: the "reuse an existing sibling" call sites
    /// already filter out cycle-creating candidates themselves, but the
    /// *exact-match* fast path (a read's base already equals an existing
    /// node's base, so no search happens at all) does not, and a read can
    /// legitimately visit the same node twice in its own realigned path
    /// under heavy compounding indel noise. Refusing silently here rather
    /// than trusting every caller to have already checked is what makes
    /// the graph's acyclic invariant actually hold.
    fn add_pred_if_missing(&mut self, node: usize, pred: usize) {
        if !self.preds[node].contains(&pred) && !self.reaches(node, pred) {
            self.preds[node].push(pred);
            self.pred_weights[node].push(0);
        }
    }

    /// Record that a read's realized path transitioned from `from` (or
    /// the implicit start, if `None`) into `to`, incrementing that
    /// specific edge's weight -- unless `add_pred_if_missing` refused the
    /// edge as cycle-forming, in which case this one read's vote for this
    /// specific transition is dropped rather than corrupting the graph.
    fn record_transition(&mut self, from: Option<usize>, to: usize) {
        self.votes[to] += 1;
        match from {
            None => self.start_weight[to] += 1,
            Some(p) => {
                self.add_pred_if_missing(to, p);
                if let Some(idx) = self.preds[to].iter().position(|&x| x == p) {
                    self.pred_weights[to][idx] += 1;
                }
            }
        }
    }

    /// Whether `node` sits at a column that can legitimately be reached
    /// directly from the graph's implicit start with nothing real skipped
    /// -- the genuine first backbone position (and its mismatch siblings,
    /// which share its column exactly), or a leading insertion before it.
    ///
    /// This must be checked independently of whether `node` also has real
    /// predecessors: a node can gain a real predecessor later (e.g. the
    /// first backbone position becomes reachable via a leading-insertion
    /// node once some read has one) without that ever invalidating the
    /// direct "start" route other reads still take. Treating "has
    /// predecessors" and "reachable from start" as mutually exclusive (the
    /// original design) silently drops whichever route wasn't checked --
    /// here, that dropped an overwhelming direct-start majority in favor
    /// of a single stray leading insertion.
    fn reachable_from_start(&self, node: usize) -> bool {
        self.column[node] == (0, 0) || self.column[node] == (1, 0)
    }

    /// A topological order over the graph's nodes (Kahn's algorithm).
    ///
    /// Node indices are assigned in creation order, but that is *not* a
    /// valid topological order by itself: splicing an alternate node in as
    /// a predecessor of an already-existing (lower-indexed) node -- which
    /// `align_and_merge` does whenever a later read's path rejoins the
    /// graph after a mismatch or insertion -- can make a higher-indexed
    /// node a predecessor of a lower-indexed one. Both the per-read
    /// alignment DP and the choice of the consensus path need every
    /// node's predecessors processed before the node itself, so both
    /// compute this fresh rather than assuming index order.
    fn topological_order(&self) -> Vec<usize> {
        let n = self.len();
        // Successors of node v are successors[first[v]..first[v + 1]].
        let mut first = vec![0usize; n + 2];
        for &p in self.preds.iter().flatten() {
            first[p + 2] += 1;
        }
        for v in 2..n + 2 {
            first[v] += first[v - 1];
        }
        let mut successors = vec![0usize; first[n + 1]];
        for (node, preds) in self.preds.iter().enumerate() {
            for &p in preds {
                successors[first[p + 1]] = node;
                first[p + 1] += 1;
            }
        }
        let mut in_degree: Vec<usize> = self.preds.iter().map(Vec::len).collect();
        let mut order: Vec<usize> = (0..n).filter(|&v| in_degree[v] == 0).collect();
        let mut next = 0;
        while let Some(&u) = order.get(next) {
            next += 1;
            for &v in &successors[first[u]..first[u + 1]] {
                in_degree[v] -= 1;
                if in_degree[v] == 0 {
                    order.push(v);
                }
            }
        }
        debug_assert_eq!(order.len(), n, "PoaGraph must always remain acyclic");
        order
    }

    /// Align `read` against the graph built so far (Needleman-Wunsch
    /// generalized to a DAG: the "previous column" of the classic
    /// recurrence becomes "any predecessor of this node") and return the
    /// best alignment's steps in order.
    ///
    /// A read that belongs here is close to some path through the graph, so
    /// most of the table is never on the way to the best alignment. Counted
    /// as what is lost against matching every base, a mismatch costs
    /// `MATCH - MISMATCH`, an inserted base `MATCH - GAP` and a skipped node
    /// `-GAP`, none of them negative, so a cell that has lost more than the
    /// best whole alignment does cannot lead to it. [`Self::align_within`]
    /// leaves out every cell past a budget; if any alignment fits the
    /// budget, it finds the best one, choosing among equals exactly as the
    /// full table would. If none does, the budget grows, so `budget` only
    /// decides how long this takes. It is left a little above what the read
    /// lost, which is about what it will lose in the next graph too.
    fn align(&self, read: &[Nucleotide], budget: &mut u32) -> Vec<Step> {
        let order = self.topological_order();
        loop {
            if let Some((steps, loss)) = self.align_within(read, &order, *budget) {
                *budget = loss + FIRST_BUDGET;
                return steps;
            }
            // Inserting the whole read always fits in the end.
            *budget *= 2;
        }
    }

    /// The best alignment of `read` that loses at most `budget`, if any
    /// does, and what it loses; see [`Self::align`].
    fn align_within(&self, read: &[Nucleotide], order: &[usize], budget: u32) -> Option<(Vec<Step>, u32)> {
        const MISMATCH_LOSS: u32 = (MATCH - MISMATCH) as u32;
        const INSERT_LOSS: u32 = (MATCH - GAP) as u32;
        const SKIP_LOSS: u32 = -GAP as u32;
        const OUT: u32 = u32::MAX / 2;

        /// How a cell was reached; the predecessor it was reached from.
        #[derive(Clone, Copy)]
        enum Move {
            Diag(usize),
            Del(usize),
            Ins,
            StartDiag,
            StartDel,
        }

        /// A node's cells: the loss after `from..to` bases of the read,
        /// stored from `at` on. Cells outside are past the budget.
        #[derive(Clone, Copy, Default)]
        struct Span {
            from: usize,
            to: usize,
            at: usize,
        }

        let (n, m) = (self.len(), read.len());
        let mut spans = vec![Span::default(); n];
        let mut losses: Vec<u32> = Vec::with_capacity(8 * n);
        let mut moves: Vec<Move> = Vec::with_capacity(8 * n);
        // After i bases with no node visited, all of them are insertions.
        let start_to = m.min((budget / INSERT_LOSS) as usize) + 1;
        let start_loss = |i: usize| if i < start_to { i as u32 * INSERT_LOSS } else { OUT };

        for &node in order {
            let preds = &self.preds[node];
            let startable = self.reachable_from_start(node);
            let reach = preds.iter().map(|&p| (spans[p].from, spans[p].to)).filter(|(from, to)| from < to).chain(startable.then_some((0, start_to)));
            let (from, to) = reach.fold((usize::MAX, 0), |(a, b), (from, to)| (a.min(from), b.max(to)));
            // One base further than any predecessor by a match, and then as
            // far as insertions stay in the budget.
            let mut span = Span { from, to: from, at: losses.len() };
            let mut above = OUT;
            for i in from..=m {
                if i > to && above + INSERT_LOSS > budget {
                    break;
                }
                let loss_of = |p: usize, i: usize| {
                    let s = &spans[p];
                    if (s.from..s.to).contains(&i) { losses[s.at + i - s.from] } else { OUT }
                };
                // The order of these comparisons decides between equal
                // alignments: the start before the predecessors, and
                // insertions before skips before matches.
                let (mut loss, mut mv) = (OUT, Move::StartDiag);
                if i > 0 {
                    let here = if read[i - 1] == self.bases[node] { 0 } else { MISMATCH_LOSS };
                    if startable {
                        loss = start_loss(i - 1) + here;
                    }
                    for &p in preds {
                        let v = loss_of(p, i - 1) + here;
                        if v < loss {
                            (loss, mv) = (v, Move::Diag(p));
                        }
                    }
                }
                let (mut skip, mut skip_mv) = (OUT, Move::StartDel);
                if startable {
                    skip = start_loss(i) + SKIP_LOSS;
                }
                for &p in preds {
                    let v = loss_of(p, i) + SKIP_LOSS;
                    if v < skip {
                        (skip, skip_mv) = (v, Move::Del(p));
                    }
                }
                if skip <= loss {
                    (loss, mv) = (skip, skip_mv);
                }
                if above + INSERT_LOSS <= loss {
                    (loss, mv) = (above + INSERT_LOSS, Move::Ins);
                }
                above = loss;
                losses.push(if loss > budget { OUT } else { loss });
                moves.push(mv);
                if loss <= budget {
                    span.to = i + 1;
                }
            }
            // Only the cells within the budget, first to last, are kept.
            losses.truncate(span.at + (span.to - span.from));
            moves.truncate(losses.len());
            let past = losses[span.at..].iter().take_while(|&&loss| loss == OUT).count();
            span.from += past;
            span.at += past;
            spans[node] = span;
        }

        // The alignment may end at any node; of equal ones, the last wins.
        let ends = |node: usize| {
            let s = &spans[node];
            if s.to == m + 1 { losses[s.at + m - s.from] } else { OUT }
        };
        let mut end = (start_loss(m), None);
        for node in 0..n {
            if ends(node) <= end.0 {
                end = (ends(node), Some(node));
            }
        }
        if end.0 > budget {
            return None;
        }

        let mut steps = Vec::with_capacity(m + 8);
        let (mut i, mut node) = (m, end.1);
        while let Some(here) = node {
            let s = &spans[here];
            match moves[s.at + i - s.from] {
                Move::Diag(p) => {
                    steps.push(Step::Use(here, read[i - 1]));
                    i -= 1;
                    node = Some(p);
                }
                Move::StartDiag => {
                    steps.push(Step::Use(here, read[i - 1]));
                    i -= 1;
                    node = None;
                }
                Move::Del(p) => {
                    steps.push(Step::Skip(here));
                    node = Some(p);
                }
                Move::StartDel => {
                    steps.push(Step::Skip(here));
                    node = None;
                }
                Move::Ins => {
                    steps.push(Step::Insert(read[i - 1]));
                    i -= 1;
                }
            }
        }
        steps.extend(read[..i].iter().rev().map(|&base| Step::Insert(base)));
        steps.reverse();
        Some((steps, end.0))
    }

    /// Fold `read` into the graph along its best alignment, creating new
    /// nodes for insertions and true mismatches while reinforcing existing
    /// nodes wherever this read agrees with them.
    fn align_and_merge(&mut self, read: &[Nucleotide], budget: &mut u32) {
        if read.is_empty() {
            return;
        }
        let steps = self.canonicalize_homopolymer_runs(&self.align(read, budget));
        self.reads += 1;

        let mut prev_node: Option<usize> = None;
        for step in steps {
            match step {
                Step::Skip(_) => {}
                Step::Use(node, base) => {
                    let actual = if self.bases[node] == base {
                        node
                    } else {
                        let column = self.column[node];
                        if let Some(sibling) = self.find_reusable_at_column(column, base, prev_node) {
                            sibling
                        } else {
                            let preds_here = self.preds[node].clone();
                            let successors = self.successors_of(node);
                            let new_id = self.bases.len();
                            self.bases.push(base);
                            self.pred_weights.push(vec![0; preds_here.len()]);
                            self.preds.push(preds_here);
                            self.start_weight.push(0);
                            self.terminal_weight.push(0);
                            self.column.push(column);
                            self.votes.push(0);
                            for succ in successors {
                                self.add_pred_if_missing(succ, new_id);
                            }
                            new_id
                        }
                    };
                    self.record_transition(prev_node, actual);
                    prev_node = Some(actual);
                }
                Step::Insert(base) => {
                    // An insertion that matches the base it's following
                    // extends a homopolymer run, which is ambiguous about
                    // exactly which internal run position it's "after" --
                    // canonicalize to the run's start so independent reads
                    // converge on one column instead of splitting votes
                    // across several (see `homopolymer_run_start`).
                    let column = match prev_node {
                        Some(p) => {
                            let anchor = if self.bases[p] == base { self.homopolymer_run_start(p) } else { p };
                            (self.column[anchor].0, self.column[anchor].1 + 1)
                        }
                        None => (0, 0),
                    };
                    let actual = if let Some(sibling) = self.find_reusable_at_column(column, base, prev_node) {
                        sibling
                    } else {
                        let preds_here: Vec<usize> = prev_node.into_iter().collect();
                        let new_id = self.bases.len();
                        self.bases.push(base);
                        self.pred_weights.push(vec![0; preds_here.len()]);
                        self.preds.push(preds_here);
                        self.start_weight.push(0);
                        self.terminal_weight.push(0);
                        self.column.push(column);
                        self.votes.push(0);
                        new_id
                    };
                    self.record_transition(prev_node, actual);
                    prev_node = Some(actual);
                }
            }
        }
        self.terminal_weight[prev_node.expect("a non-empty read always consumes at least one base via Use or Insert")] += 1;
    }

    /// The most likely sequence behind the reads folded in: the consensus.
    /// Returns each node on its path with the number of reads that have it.
    ///
    /// Nodes in one column are the bases the reads have there. To take base
    /// `v` in a column is to say that the reads with another base there
    /// misread it and the reads with none lost it. To pass the column by is
    /// to say that every read with a base there gained one. Which is likelier
    /// depends on how often the channel does each of these, and the reads
    /// show that themselves: [`Self::rates_along`] counts the errors the path
    /// chosen so far implies, and the path is chosen again with those rates
    /// until it stands still.
    ///
    /// This replaced the path with the most votes on its edges. That counted
    /// a base twice, on the way in and on the way out, and the edge around it
    /// once, so a base that 4 of 10 reads had gained won by 8 to 6 whatever
    /// the channel.
    fn likeliest_path(&self) -> Vec<(usize, usize)> {
        const MAX_ROUNDS: usize = 4;
        let mut covered: HashMap<(usize, usize), usize> = HashMap::new();
        for (&column, &votes) in self.column.iter().zip(&self.votes) {
            *covered.entry(column).or_default() += votes;
        }
        // Reads with a base in each node's column.
        let covered: Vec<usize> = self.column.iter().map(|column| covered[column]).collect();
        let order = self.topological_order();
        // Reads that split over a base can stand still either way: with it,
        // the channel looks as if it loses bases, and without it, as if it
        // gains them. So both kinds of channel are tried, and the likelier
        // outcome is kept.
        let mut likeliest: Option<(f64, Vec<usize>)> = None;
        for start in Rates::STARTS {
            let (mut path, _) = self.best_path(&order, &covered, start);
            let mut likelihood = f64::NEG_INFINITY;
            for _ in 0..MAX_ROUNDS {
                let (next, l) = self.best_path(&order, &covered, self.rates_along(&path, &covered));
                likelihood = l;
                if next == path {
                    break;
                }
                path = next;
            }
            if likeliest.as_ref().is_none_or(|(most, _)| likelihood > *most) {
                likeliest = Some((likelihood, path));
            }
        }
        likeliest.map_or(Vec::new(), |(_, path)| path.into_iter().map(|node| (node, self.votes[node])).collect())
    }

    /// Errors per base in the reads if `path` is what they were read from,
    /// as if one more of each kind had been seen in another
    /// [`Rates::PRIOR_BASES`]: a few clean reads do not show that errors
    /// never happen.
    fn rates_along(&self, path: &[usize], covered: &[usize]) -> Rates {
        // Per column of the path: reads that agree with it, and reads there.
        let mut columns: HashMap<(usize, usize), (usize, usize)> = HashMap::new();
        for &node in path {
            let (agree, here) = columns.entry(self.column[node]).or_default();
            *agree += self.votes[node];
            *here = covered[node];
        }
        let agree: usize = columns.values().map(|&(agree, _)| agree).sum();
        let here: usize = columns.values().map(|&(_, here)| here).sum();
        let lost: usize = columns.values().map(|&(_, here)| self.reads.saturating_sub(here)).sum();
        let gained = self.votes.iter().sum::<usize>() - here;
        let bases = (self.reads * columns.len()) as f64 + Rates::PRIOR_BASES;
        let rate = |errors: usize| (errors as f64 + 1.0) / bases;
        Rates { misread: rate(here - agree), gained: rate(gained), lost: rate(lost) }
    }

    /// The path with the highest likelihood at these error rates. Each node
    /// is scored against passing its column by. Of paths that are equally
    /// likely, the one whose steps more reads took wins.
    fn best_path(&self, order: &[usize], covered: &[usize], rates: Rates) -> (Vec<usize>, f64) {
        /// No error is so common that its absence says more than itself.
        const MOST: f64 = 0.4;
        let gained = (rates.gained.min(MOST) / 4.0).ln();
        let not_gained = (1.0 - rates.gained.min(MOST)).ln();
        let misread = (rates.misread.min(MOST) / 3.0).ln();
        let right = (1.0 - rates.misread.min(MOST) - rates.lost.min(MOST)).ln();

        let mut best = vec![(0.0f64, 0usize); self.len()];
        let mut came_from: Vec<Option<usize>> = vec![None; self.len()];
        // Equal bases in a row up to and including each node.
        let mut run = vec![1usize; self.len()];
        for &node in order {
            let mut on_the_way = (0.0, self.start_weight[node]);
            for (&p, &w) in self.preds[node].iter().zip(&self.pred_weights[node]) {
                let through = (best[p].0, best[p].1 + w);
                if through > on_the_way {
                    on_the_way = through;
                    came_from[node] = Some(p);
                    run[node] = if self.bases[p] == self.bases[node] { run[p] + 1 } else { 1 };
                }
            }
            // Which base of a run a read lost cannot be told, and
            // `canonicalize_homopolymer_runs` puts the loss on the last, so
            // the k-th base in a row had k chances to go missing. Gains are
            // not scaled: sequencers shorten runs far more often than they
            // lengthen them. In the MinION sample of the tests a run of 5 is
            // missing a base in 46% of reads and has one too many in 5%.
            let lost = (run[node] as f64 * rates.lost).min(MOST);
            let (votes, here) = (self.votes[node], covered[node]);
            let score = votes as f64 * (right - gained)
                + (here - votes) as f64 * (misread - gained)
                + self.reads.saturating_sub(here) as f64 * (lost.ln() - not_gained);
            best[node] = (on_the_way.0 + score, on_the_way.1);
        }

        let score = |node: usize| (best[node].0, best[node].1 + self.terminal_weight[node]);
        let mut end: Option<usize> = None;
        for node in 0..self.len() {
            if end.is_none_or(|e| score(node) >= score(e)) {
                end = Some(node);
            }
        }
        let mut path: Vec<usize> = std::iter::successors(end, |&node| came_from[node]).collect();
        path.reverse();

        // Passing every column by: all the bases the reads have were gained.
        let bases: usize = self.votes.iter().sum();
        let mut columns: Vec<(usize, usize)> = self.column.clone();
        columns.sort_unstable();
        columns.dedup();
        let nothing = bases as f64 * gained + (self.reads * columns.len()).saturating_sub(bases) as f64 * not_gained;
        (path, nothing + end.map_or(0.0, |node| best[node].0))
    }
}

/// Errors a channel makes per base: bases read as another, bases read that
/// were not there, and bases not read.
#[derive(Clone, Copy)]
struct Rates {
    misread: f64,
    gained: f64,
    lost: f64,
}

impl Rates {
    /// Where counting starts: a channel that loses bases more often than it
    /// gains them, as every measured one here does, and one that gains them.
    const STARTS: [Self; 2] = [Self { misread: 0.02, gained: 0.01, lost: 0.02 }, Self { misread: 0.02, gained: 0.05, lost: 0.01 }];
    const PRIOR_BASES: f64 = 100.0;
}

/// Build a consensus sequence from multiple noisy copies of the same strand.
///
/// # Algorithm
///
/// 1. Seed a `PoaGraph` from the read whose length is closest to the
///    group's median (a reasonable "typical" starting point).
/// 2. Fold every other read into the graph one at a time: align it
///    against the graph built so far, reinforcing nodes it agrees with
///    and creating new nodes for indels or true mismatches (reusing an
///    existing alternate node if a previous read already introduced the
///    same one, so independent reads converge instead of fragmenting).
/// 3. The consensus is the likeliest path through the resulting graph, with
///    error rates taken from the reads themselves.
/// 4. Confidence per consensus position is the share of the group's reads
///    that have its base there.
pub fn build_consensus(reads: &[DnaStrand]) -> Option<ConsensusResult> {
    // A read with no bases says nothing, and enough of them made the vote
    // itself empty.
    let reads: Vec<&[Nucleotide]> = reads.iter().map(DnaStrand::bases).filter(|r| !r.is_empty()).collect();
    let first = *reads.first()?;

    // A single read, or reads that all agree. The graph would be one line
    // of nodes that every read matches from end to end.
    if reads.iter().all(|&r| r == first) {
        return Some(ConsensusResult {
            sequence: DnaStrand::new(first.to_vec()),
            coverage: reads.len(),
            confidence: vec![1.0; first.len()],
            avg_confidence: 1.0,
        });
    }

    // Sequential POA construction is order-dependent: the reads folded in
    // *first* shape which alternate nodes exist at all, and a later read
    // can "snap" onto an early alternate for loosely-related reasons even
    // when its own true content doesn't really support it -- an
    // accidental fold-order majority can snowball around the wrong
    // interpretation at a position where several reads' unrelated edits
    // happen to cluster (confirmed directly: reversing the fold order
    // alone flips a real failure on a synthetic stress case to correct,
    // with the exact same reads and the exact same votes). Polishing
    // re-derives the backbone but reuses the *same* fold order each
    // round, so it can converge to a stable, order-biased wrong answer
    // just as easily as a right one.
    //
    // Running the whole pipeline again with reads folded in a different
    // order breaks that: if two orderings agree, the result didn't depend
    // on which read went first and is trustworthy. If they disagree, a
    // third, differently-ordered attempt breaks the tie by majority
    // rather than silently trusting whichever order happened to be given.
    //
    // Order-dependence specifically comes from *contested* positions --
    // ones where a real alternate path had enough votes to be a plausible
    // rival, not ones where reads overwhelmingly agree (there's no other
    // path for a snowball to have picked). So this only pays for the
    // extra orderings when the primary attempt's own weakest position
    // shows real contest; a clean, high-agreement result (the common
    // case at realistic Illumina-grade noise) returns after one pass, the
    // same cost as before this fix existed. Re-running always would
    // triple the cost of every consensus call regardless of whether
    // there was ever anything to double-check.
    const CONTESTED_CONFIDENCE_THRESHOLD: f64 = 0.9;
    let primary = run_poa_pipeline(&reads);
    let min_confidence = primary.1.iter().copied().fold(1.0, f64::min);
    let winner = if min_confidence >= CONTESTED_CONFIDENCE_THRESHOLD {
        primary
    } else {
        let reversed_order: Vec<&[Nucleotide]> = reads.iter().rev().copied().collect();
        let secondary = run_poa_pipeline(&reversed_order);
        if primary.0 == secondary.0 {
            primary
        } else {
            let mid = reads.len() / 2;
            let rotated_order = [&reads[mid..], &reads[..mid]].concat();
            let tertiary = run_poa_pipeline(&rotated_order);
            if tertiary.0 == primary.0 || tertiary.0 == secondary.0 {
                tertiary
            } else {
                // All three orderings disagree -- no majority to break the
                // tie with. Keep the original-order result rather than
                // picking arbitrarily among three equally-unconfirmed ones.
                primary
            }
        }
    };

    let (consensus_bases, confidence) = winner;
    let avg_conf = if confidence.is_empty() {
        0.0
    } else {
        confidence.iter().sum::<f64>() / confidence.len() as f64
    };

    Some(ConsensusResult {
        sequence: DnaStrand::new(consensus_bases),
        coverage: reads.len(),
        confidence,
        avg_confidence: avg_conf,
    })
}

/// One ordering's full first-pass-plus-polishing POA pipeline: fold
/// `reads`, in the order given, into a graph seeded from one of them, then
/// polish to a fixed point. Returns the consensus sequence and its
/// per-position confidence (the share of `reads` that have its base there).
fn run_poa_pipeline(reads: &[&[Nucleotide]]) -> (Vec<Nucleotide>, Vec<f64>) {
    let mut lengths: Vec<usize> = reads.iter().map(|r| r.len()).collect();
    lengths.sort_unstable();
    let median_len = lengths[lengths.len() / 2];
    let seed_idx = reads.iter()
        .enumerate()
        .min_by_key(|(_, r)| (r.len() as i64 - median_len as i64).abs())
        .map(|(i, _)| i)
        .unwrap();

    let seed_bases = reads[seed_idx];

    // First pass: fold every other read into a graph seeded from one raw
    // (possibly error-prone) read.
    let mut budgets = vec![FIRST_BUDGET; reads.len()];
    let mut graph = PoaGraph::seed(seed_bases);
    for (i, (read, budget)) in reads.iter().zip(&mut budgets).enumerate() {
        if i == seed_idx {
            continue;
        }
        graph.align_and_merge(read, budget);
    }
    let mut current: Vec<Nucleotide> = graph.likeliest_path().iter().map(|&(n, _)| graph.bases[n]).collect();

    // Polishing passes: rebuild from scratch seeded on the previous pass's
    // own result (unweighted -- it's not itself a vote) and fold in
    // *every* read, including the one that seeded pass one. A raw read's
    // own indels don't just cost that one read a few wrong votes -- they
    // reshape the graph's own column numbering for everything downstream
    // of them, so an occasional residual error can survive voting even
    // after the graph otherwise correctly outvotes every substitution.
    // Seeding the next pass from a result that has already been
    // majority-corrected removes that bias, the same way real long-read
    // consensus tools (Racon, Medaka) run more than one polishing round
    // rather than trusting a single raw read as ground truth for column
    // identity. Iterate to a fixed point (capped, as a backstop against
    // two columns trading places forever rather than settling) instead of
    // a single fixed extra pass, since one round can still leave a
    // smaller residual for the next round to fix.
    const MAX_POLISH_ROUNDS: usize = 5;
    let mut confidence = Vec::new();
    for _ in 0..MAX_POLISH_ROUNDS {
        let mut graph = PoaGraph::seed_unweighted(&current);
        for (read, budget) in reads.iter().zip(&mut budgets) {
            graph.align_and_merge(read, budget);
        }
        let path = graph.likeliest_path();
        let next: Vec<Nucleotide> = path.iter().map(|&(n, _)| graph.bases[n]).collect();
        confidence = path.iter().map(|&(_, w)| w as f64 / reads.len() as f64).collect();
        let converged = next == current;
        current = next;
        if converged {
            break;
        }
    }
    (current, confidence)
}

/// Build consensus for groups of reads, where each group corresponds
/// to copies of the same original strand.
///
/// `read_groups`: each inner Vec contains multiple noisy copies of one strand.
/// Returns one consensus sequence per group.
pub fn build_consensus_batch(read_groups: &[Vec<DnaStrand>]) -> Vec<Option<ConsensusResult>> {
    read_groups.iter().map(|group| build_consensus(group)).collect()
}

/// [`build_consensus`] followed by [`crate::polish::polish`] toward the
/// strand length the codec actually wrote.
///
/// Use this wherever the expected strand length is known (every codec in
/// this workspace writes fixed-length strands): it corrects the
/// homopolymer-length and end-junk errors a majority of reads can share,
/// which a vote alone cannot. `confidence` is recomputed as the fraction of
/// reads whose base agrees at each polished position under a global
/// alignment, so it stays aligned with the returned sequence.
pub fn build_consensus_with_length(reads: &[DnaStrand], expected_len: usize) -> Option<ConsensusResult> {
    Some(fit_to_length(build_consensus(reads)?, reads, expected_len))
}

/// `voted`, the consensus of `reads`, polished to `expected_len` bases.
///
/// Some reads miss a whole stretch of their strand, where synthesis stopped
/// early or a molecule broke, and where most of a group's do, the vote does
/// too, or has part of it. Polishing cannot make up a stretch base by base.
/// The reads of about the right length have it, so then the vote of those
/// alone is tried as well, and the one that fits the reads better is kept.
pub(crate) fn fit_to_length(voted: ConsensusResult, reads: &[DnaStrand], expected_len: usize) -> ConsensusResult {
    let far = |len: usize| len.abs_diff(expected_len) > (expected_len / 20).max(4);
    let mut sequence = crate::polish::polish(&voted.sequence, reads, Some(expected_len));
    let whole: Vec<DnaStrand> = reads.iter().filter(|r| !far(r.len())).cloned().collect();
    if far(voted.sequence.len()) || 2 * whole.len() < reads.len() {
        if let Some(theirs) = build_consensus(&whole) {
            let evidence = if whole.len() > 1 { &whole } else { reads };
            let theirs = crate::polish::polish(&theirs.sequence, evidence, Some(expected_len));
            // The bases a read is short of it is short of whatever the
            // strand is, so only edits beyond those count.
            let misfit = |strand: &DnaStrand| {
                let beyond = |r: &DnaStrand| crate::realdata::edit_distance(strand.bases(), r.bases()) - strand.len().abs_diff(r.len());
                (strand.len().abs_diff(expected_len), reads.iter().map(beyond).sum::<usize>())
            };
            if misfit(&theirs) < misfit(&sequence) {
                sequence = theirs;
            }
        }
    }
    if sequence == voted.sequence {
        return voted;
    }
    let confidence = crate::polish::column_agreement(&sequence, reads);
    let avg_confidence = if confidence.is_empty() {
        0.0
    } else {
        confidence.iter().sum::<f64>() / confidence.len() as f64
    };
    ConsensusResult { sequence, coverage: voted.coverage, confidence, avg_confidence }
}

/// Determine if more coverage is needed based on confidence threshold.
///
/// Returns the positions where confidence is below the threshold.
pub fn low_confidence_positions(result: &ConsensusResult, threshold: f64) -> Vec<usize> {
    result.confidence.iter()
        .enumerate()
        .filter(|(_, &conf)| conf < threshold)
        .map(|(pos, _)| pos)
        .collect()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use nucle_codec::stable_rng::StableRng;

    impl PoaGraph {
        /// [`PoaGraph::align`] with every cell of the table filled in.
        fn align_full_table(&self, read: &[Nucleotide]) -> Vec<Step> {
            let n = self.len();
            let m = read.len();
            #[derive(Clone, Copy)]
            enum Move {
                Diag(usize),
                Del(usize),
                Ins,
                StartDiag,
                StartDel,
            }

            // dp[i][j]: j == 0 is the graph's implicit start; j in 1..=n is
            // real node (j - 1). Columns must be filled in topological order,
            // not raw index order -- see `topological_order`'s doc comment.
            let topo = self.topological_order();
            let mut dp = vec![vec![i64::MIN / 2; n + 1]; m + 1];
            let mut bp: Vec<Vec<Option<Move>>> = vec![vec![None; n + 1]; m + 1];
            dp[0][0] = 0;

            for &node in &topo {
                let j = node + 1;
                let mut best: Option<(i64, Move)> = None;
                if self.reachable_from_start(node) {
                    best = Some((dp[0][0] + GAP, Move::StartDel));
                }
                for &p in &self.preds[node] {
                    let v = dp[0][p + 1] + GAP;
                    if best.is_none_or(|(b, _)| v > b) {
                        best = Some((v, Move::Del(p)));
                    }
                }
                let (score, mv) = best.expect("every node is reachable from start or has a real predecessor");
                dp[0][j] = score;
                bp[0][j] = Some(mv);
            }

            for i in 1..=m {
                dp[i][0] = dp[i - 1][0] + GAP;
                bp[i][0] = Some(Move::Ins);

                for &node in &topo {
                    let j = node + 1;
                    let match_score = if read[i - 1] == self.bases[node] { MATCH } else { MISMATCH };
                    let preds = &self.preds[node];
                    let startable = self.reachable_from_start(node);

                    let mut diag_best: Option<(i64, Move)> = startable
                        .then(|| (dp[i - 1][0] + match_score, Move::StartDiag));
                    for &p in preds {
                        let v = dp[i - 1][p + 1] + match_score;
                        if diag_best.is_none_or(|(b, _)| v > b) {
                            diag_best = Some((v, Move::Diag(p)));
                        }
                    }

                    let mut del_best: Option<(i64, Move)> = startable
                        .then(|| (dp[i][0] + GAP, Move::StartDel));
                    for &p in preds {
                        let v = dp[i][p + 1] + GAP;
                        if del_best.is_none_or(|(b, _)| v > b) {
                            del_best = Some((v, Move::Del(p)));
                        }
                    }

                    let ins_score = dp[i - 1][j] + GAP;

                    let (best_score, best_move) = [diag_best.unwrap(), del_best.unwrap(), (ins_score, Move::Ins)]
                        .into_iter()
                        .max_by_key(|&(v, _)| v)
                        .unwrap();

                    dp[i][j] = best_score;
                    bp[i][j] = Some(best_move);
                }
            }

            let j_end = (0..=n).max_by_key(|&j| dp[m][j]).unwrap();

            let mut steps_rev = Vec::new();
            let (mut i, mut j) = (m, j_end);
            while i > 0 || j > 0 {
                match bp[i][j].expect("every cell on a traced-back path has a backpointer") {
                    Move::Diag(p) => {
                        steps_rev.push(Step::Use(j - 1, read[i - 1]));
                        i -= 1;
                        j = p + 1;
                    }
                    Move::StartDiag => {
                        steps_rev.push(Step::Use(j - 1, read[i - 1]));
                        i -= 1;
                        j = 0;
                    }
                    Move::Del(p) => {
                        steps_rev.push(Step::Skip(j - 1));
                        j = p + 1;
                    }
                    Move::StartDel => {
                        steps_rev.push(Step::Skip(j - 1));
                        j = 0;
                    }
                    Move::Ins => {
                        steps_rev.push(Step::Insert(read[i - 1]));
                        i -= 1;
                    }
                }
            }
            steps_rev.reverse();
            steps_rev
        }
    }

    /// A copy of `src` with a substitution, an insertion and a deletion at
    /// each base, each with probability `rate`.
    fn noisy(rng: &mut StableRng, src: &[Nucleotide], rate: f64) -> Vec<Nucleotide> {
        let mut out = Vec::new();
        for &b in src {
            if rng.gen_f64() >= rate {
                out.push(if rng.gen_f64() < rate { Nucleotide::ALL[rng.gen_range(0..4)] } else { b });
            }
            if rng.gen_f64() < rate {
                out.push(Nucleotide::ALL[rng.gen_range(0..4)]);
            }
        }
        out
    }

    /// Leaving out the cells past a budget changes neither the alignment
    /// chosen nor which of several equal ones it is: for reads of all
    /// qualities, a read of another strand, cut reads and repeats, in the
    /// growing graph and in the ones polishing seeds.
    #[test]
    fn alignment_is_the_full_tables() {
        let mut rng = StableRng::seed_from_u64(21);
        let mut compared = 0;
        for case in 0..60 {
            let len = rng.gen_range(1..90);
            // Every third strand is a repeat, where many alignments tie.
            let unit = if case % 3 == 0 { rng.gen_range(1..4) } else { len };
            let motif: Vec<Nucleotide> = (0..unit).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect();
            let strand: Vec<Nucleotide> = motif.iter().copied().cycle().take(len).collect();
            let rate = [0.002, 0.02, 0.06, 0.2][case % 4];
            let mut reads: Vec<Vec<Nucleotide>> = (0..8).map(|_| noisy(&mut rng, &strand, rate)).collect();
            reads.push((0..len).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect());
            reads.push(strand[..len / 2].to_vec());
            reads.retain(|r| !r.is_empty());
            for mut graph in [PoaGraph::seed(&reads[0]), PoaGraph::seed_unweighted(&strand)] {
                for read in &reads {
                    let full = graph.align_full_table(read);
                    for first in [1, FIRST_BUDGET, 50, 10_000] {
                        assert_eq!(graph.align(read, &mut first.clone()), full, "case {case}, budget {first}");
                    }
                    graph.align_and_merge(read, &mut FIRST_BUDGET.clone());
                    compared += 1;
                }
            }
        }
        assert!(compared > 900, "{compared}");
    }

    /// The path with the most votes on its edges counted an inserted base
    /// twice and the edge around it once, so one that 4 of 10 reads shared
    /// beat 6 reads that were exact, and a longer one needed only 3.
    #[test]
    fn a_minority_that_shares_an_insertion_does_not_outvote_exact_reads() {
        let clean = DnaStrand::from_str("ATCGATCGTACGATCGGATCCATGACTGATCGTACGGATCAGT").unwrap();
        for inserted in ["C", "A", "CA", "CAC", "CACT"] {
            for at in [0, 1, 20, 42, 43] {
                let mut longer = clean.to_string();
                longer.insert_str(at, inserted);
                let longer = DnaStrand::from_str(&longer).unwrap();
                for minority in 1..=4 {
                    let mut reads = vec![clean.clone(); 10 - minority];
                    reads.extend(vec![longer.clone(); minority]);
                    let result = build_consensus(&reads).unwrap();
                    assert_eq!(result.sequence, clean, "{minority} of 10 with {inserted} at {at}");
                    // The other way round, the insertion is the strand.
                    let mut reads = vec![longer.clone(); 10 - minority];
                    reads.extend(vec![clean.clone(); minority]);
                    assert_eq!(build_consensus(&reads).unwrap().sequence, longer, "{minority} of 10 without {inserted} at {at}");
                }
            }
        }
    }

    /// Of 7 reads, 3 have a base and 4 do not. Some reads lost it if the
    /// reads lose bases elsewhere, and some gained it if they gain them.
    #[test]
    fn a_split_vote_follows_the_errors_the_reads_make() {
        let mut rng = StableRng::seed_from_u64(31);
        for case in 0..40 {
            // No base like either neighbour, so each edit has one place.
            let mut with: Vec<Nucleotide> = Vec::new();
            while with.len() < 100 {
                let next = Nucleotide::ALL[rng.gen_range(0..4)];
                if !with.iter().rev().take(2).any(|&b| b == next) {
                    with.push(next);
                }
            }
            let mut without = with.clone();
            without.remove(94);
            for losing in [true, false] {
                let reads: Vec<DnaStrand> = (0..7)
                    .map(|k| {
                        let mut read = if k < 3 { with.clone() } else { without.clone() };
                        for j in (0..4).rev() {
                            let place = 3 + 3 * (k + 7 * j);
                            if losing {
                                read.remove(place);
                            } else {
                                let apart = |b: &Nucleotide| *b != read[place - 1] && *b != read[place];
                                let gained = Nucleotide::ALL.into_iter().find(apart).unwrap();
                                read.insert(place, gained);
                            }
                        }
                        DnaStrand::new(read)
                    })
                    .collect();
                let expected = if losing { &with } else { &without };
                assert_eq!(build_consensus(&reads).unwrap().sequence.bases(), &expected[..], "case {case}, losing: {losing}");
            }
        }
    }

    /// Reads cut short are the majority here, and only the written length
    /// says that they are not the strand.
    #[test]
    fn reads_that_miss_a_stretch_do_not_shorten_a_strand_of_known_length() {
        let mut rng = StableRng::seed_from_u64(44);
        let mut bases = |len: usize| -> Vec<Nucleotide> { (0..len).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect() };
        for case in 0..20 {
            let strand = bases(129);
            let missing = |from: usize, to: usize| DnaStrand::new([&strand[..from], &strand[to..]].concat());
            // One end gone, or a stretch from the middle, in 2 reads of 3 and 3 of 5.
            for short in [missing(90, 129), missing(0, 30), missing(40, 75)] {
                let whole = DnaStrand::new(strand.clone());
                for reads in [vec![short.clone(), whole.clone(), short.clone()], vec![short.clone(), whole.clone(), short.clone(), whole.clone(), short.clone()]] {
                    let result = build_consensus_with_length(&reads, 129).unwrap();
                    assert_eq!(result.sequence, whole, "case {case}");
                    assert_eq!(result.coverage, reads.len());
                    assert!(result.confidence.iter().any(|&c| c < 0.5), "only some reads have the stretch");
                }
            }
        }
    }

    /// Two reads of four say one base and two another. Nothing says which is
    /// right, so it must not be the one that breaks up a run every time.
    #[test]
    fn an_even_split_over_a_base_is_not_settled_by_the_run_it_is_in() {
        let mut kept = 0;
        let (before, after) = (DnaStrand::from_str("GATCAGTCATGC").unwrap(), DnaStrand::from_str("CATGACTGATAG").unwrap());
        let bases = Nucleotide::ALL;
        for (run, other) in bases.iter().flat_map(|&run| bases.iter().map(move |&other| (run, other))).filter(|(run, other)| run != other) {
            let clean = [before.bases(), &[run; 4], after.bases()].concat();
            let mut broken = clean.clone();
            broken[13] = other;
            let (clean, broken) = (DnaStrand::new(clean), DnaStrand::new(broken));
            for reads in [[&clean, &clean, &broken, &broken], [&broken, &broken, &clean, &clean], [&clean, &broken, &clean, &broken], [&broken, &clean, &broken, &clean]] {
                let reads: Vec<DnaStrand> = reads.into_iter().cloned().collect();
                kept += usize::from(build_consensus(&reads).unwrap().sequence == clean);
            }
        }
        assert!((12..=36).contains(&kept), "the run was kept {kept} times of 48");
    }

    #[test]
    fn reads_without_bases_do_not_vote() {
        let empty = DnaStrand::new(Vec::new());
        let read = DnaStrand::from_str("ACGTTGCA").unwrap();
        let result = build_consensus(&[empty.clone(), empty.clone(), read.clone()]).unwrap();
        assert_eq!((result.sequence, result.coverage), (read, 1));
        assert!(build_consensus(&[empty.clone(), empty]).is_none());
    }

    /// Regression guard: a single stray insertion at the very start or end
    /// of a strand, outvoted 9-to-1 by clean reads, must not survive into
    /// the consensus. This is the realistic Illumina case (indel rate
    /// ~0.01%, so on any given strand at most one read out of many is
    /// likely to have one at all) and it broke twice during development --
    /// once because a node gaining a real predecessor made the code think
    /// "reachable from start" and "has predecessors" were mutually
    /// exclusive (silently dropping the 9-vote direct-start edge), and
    /// again at the trailing end for the same reason in reverse (picking
    /// the path's end by raw sink-ness let a 1-vote trailing insertion
    /// outscore stopping at the true 9-vote final node, since include-one-
    /// more-node-with-any-positive-weight always looks "heavier").
    /// Regression guard for a graph-corruption crash found while fuzzing
    /// realistic-rate Nanopore noise (substitution 3%, insertion 2%,
    /// deletion 2% per base -- matching `HardwareProfile::OxfordNanopore`)
    /// at 50x coverage: under heavy compounding indels, a read's own
    /// realigned path could revisit the same existing node twice via the
    /// exact-base-match fast path (which, unlike the sibling-reuse paths,
    /// had no cycle check at all), wiring that node up as its own
    /// predecessor and crashing the `PoaGraph must always remain acyclic`
    /// debug assertion. `PoaGraph::add_pred_if_missing` now refuses any
    /// edge that would close a cycle regardless of caller, so this just
    /// needs to not panic -- output correctness at this noise density is
    /// the separate, already-documented open question about needing true
    /// multi-read partial-order alignment refinement.
    #[test]
    fn test_high_coverage_realistic_nanopore_fuzz_does_not_crash() {
        struct Xorshift(u64);
        impl Xorshift {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn frac(&mut self) -> f64 {
                (self.next() % 1_000_000) as f64 / 1_000_000.0
            }
            fn range(&mut self, n: usize) -> usize {
                (self.next() % n as u64) as usize
            }
        }
        let bases_alphabet = [Nucleotide::A, Nucleotide::C, Nucleotide::G, Nucleotide::T];
        let original = "TATATATATATATATATATATATGACAGATCTGTAGTAGATGTATCAGTACTAGACACAGTATCAGTACTAGTGATAGTACTATGAGCAGTGAGAGTAGATGTACGAGACGATGTATCAGACTGATGAGCAGAGCTAGACATAGTACATGTAGA";
        let orig_bases: Vec<Nucleotide> = DnaStrand::from_str(original).unwrap().bases().to_vec();

        for seed in 0u64..20 {
            let mut rng = Xorshift(0x9e37_79b9_7f4a_7c15 ^ seed.wrapping_mul(0x1234_5678));
            let mut reads = Vec::new();
            for _ in 0..50 {
                let mut bases = Vec::with_capacity(orig_bases.len());
                for &b in &orig_bases {
                    if rng.frac() < 0.02 {
                        continue; // deletion
                    }
                    if rng.frac() < 0.03 {
                        bases.push(bases_alphabet[rng.range(4)]); // substitution
                    } else {
                        bases.push(b);
                    }
                    if rng.frac() < 0.02 {
                        bases.push(bases_alphabet[rng.range(4)]); // insertion
                    }
                }
                reads.push(DnaStrand::new(bases));
            }
            let _ = build_consensus(&reads);
        }
    }

    #[test]
    fn test_boundary_insertion_outvoted_by_clean_majority() {
        let original = "ATCGATCGTACGATCGGATCCATGACTGATCGTACGGATCAGT";
        let clean = DnaStrand::from_str(original).unwrap();

        #[derive(Clone, Copy)]
        enum Edit {
            Delete,
            Insert(Nucleotide),
        }
        let edits = [
            Edit::Delete,
            Edit::Insert(Nucleotide::A),
            Edit::Insert(Nucleotide::C),
            Edit::Insert(Nucleotide::G),
            Edit::Insert(Nucleotide::T),
        ];

        for pos in 0..clean.len() {
            for edit in edits {
                let mut reads: Vec<DnaStrand> = (0..9).map(|_| clean.clone()).collect();
                let mut bases = clean.bases().to_vec();
                match edit {
                    Edit::Delete => {
                        bases.remove(pos);
                    }
                    Edit::Insert(base) => bases.insert(pos, base),
                }
                reads.push(DnaStrand::new(bases));

                let result = build_consensus(&reads).unwrap();
                assert_eq!(
                    result.sequence.to_string(), original,
                    "a single stray edit at position {pos}, outvoted 9-to-1, should not survive consensus"
                );
            }
        }
    }

    #[test]
    fn test_single_read_consensus() {
        let read = DnaStrand::from_str("ATCG").unwrap();
        let result = build_consensus(std::slice::from_ref(&read)).unwrap();

        assert_eq!(result.sequence, read);
        assert_eq!(result.coverage, 1);
        assert_eq!(result.avg_confidence, 1.0);
    }

    #[test]
    fn test_perfect_consensus() {
        // All reads identical — perfect consensus
        let reads = vec![
            DnaStrand::from_str("ATCGATCG").unwrap(),
            DnaStrand::from_str("ATCGATCG").unwrap(),
            DnaStrand::from_str("ATCGATCG").unwrap(),
        ];

        let result = build_consensus(&reads).unwrap();
        assert_eq!(result.sequence.to_string(), "ATCGATCG");
        assert_eq!(result.coverage, 3);
        assert_eq!(result.avg_confidence, 1.0);
    }

    #[test]
    fn test_majority_voting() {
        // 2 out of 3 agree at each position
        let reads = vec![
            DnaStrand::from_str("ATCG").unwrap(), // Original
            DnaStrand::from_str("ATCG").unwrap(), // Original
            DnaStrand::from_str("GCAT").unwrap(), // All different
        ];

        let result = build_consensus(&reads).unwrap();
        // Majority at each position should match the original
        assert_eq!(result.sequence.to_string(), "ATCG");
        // Confidence should be 2/3 at each position
        for &conf in &result.confidence {
            assert!((conf - 2.0 / 3.0).abs() < 0.01);
        }
    }

    #[test]
    fn test_empty_reads() {
        assert!(build_consensus(&[]).is_none());
    }

    #[test]
    fn test_low_confidence_detection() {
        let result = ConsensusResult {
            sequence: DnaStrand::from_str("ATCG").unwrap(),
            coverage: 5,
            confidence: vec![1.0, 0.6, 0.4, 1.0],
            avg_confidence: 0.75,
        };

        let low = low_confidence_positions(&result, 0.8);
        assert_eq!(low, vec![1, 2]); // Positions 1 and 2 are below 80%
    }

    #[test]
    fn test_consensus_batch() {
        let groups = vec![
            vec![
                DnaStrand::from_str("AAAA").unwrap(),
                DnaStrand::from_str("AAAA").unwrap(),
            ],
            vec![
                DnaStrand::from_str("TTTT").unwrap(),
                DnaStrand::from_str("TTTT").unwrap(),
            ],
        ];

        let results = build_consensus_batch(&groups);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].as_ref().unwrap().sequence.to_string(), "AAAA");
        assert_eq!(results[1].as_ref().unwrap().sequence.to_string(), "TTTT");
    }

    #[test]
    fn test_consensus_corrects_frame_shifting_indels() {
        // A majority-of-reads-affected scenario: only 2 of 5 copies are
        // exact, the other 3 each have a *different* single indel. Plain
        // positional voting (comparing raw index i across all 5 reads)
        // would be dominated by three different frame-shifted reads past
        // the indel point and would not reliably reconstruct the original.
        // The POA graph anchors every read to shared graph coordinates, so
        // the two exact copies plus the correctly-realigned bases from the
        // other three still agree.
        let original = "ATCGATCGTACGATCG";
        let exact_a = DnaStrand::from_str(original).unwrap();
        let exact_b = DnaStrand::from_str(original).unwrap();
        // Deletion: drop the 'T' at index 8.
        let deletion = DnaStrand::from_str("ATCGATCGACGATCG").unwrap();
        // Insertion: an extra 'A' after index 8.
        let insertion = DnaStrand::from_str("ATCGATCGTAACGATCG").unwrap();
        // A second, independent deletion: drop the 'G' at index 3.
        let deletion2 = DnaStrand::from_str("ATCATCGTACGATCG").unwrap();

        let reads = vec![exact_a, exact_b, deletion, insertion, deletion2];
        let result = build_consensus(&reads).expect("non-empty group must produce a consensus");
        assert_eq!(
            result.sequence.to_string(),
            original,
            "alignment-anchored voting should recover the original sequence \
             even though 3 of 5 reads are frame-shifted by an indel"
        );
    }

    #[test]
    fn test_consensus_handles_different_length_groups_without_panicking() {
        // Regression guard: reads of wildly different lengths (e.g. a
        // severely truncated Nanopore read) must not panic the aligner.
        let reads = vec![
            DnaStrand::from_str("ATCGATCGATCG").unwrap(),
            DnaStrand::from_str("AT").unwrap(),
            DnaStrand::from_str("ATCGATCGATCGATCGATCG").unwrap(),
        ];
        let result = build_consensus(&reads);
        assert!(result.is_some());
    }

    #[test]
    fn test_confidence_never_exceeds_one() {
        // Regression guard for the POA support bookkeeping: no node should
        // ever be double-counted for the same read.
        let reads = vec![
            DnaStrand::from_str("ATCGATCGATCGATCG").unwrap(),
            DnaStrand::from_str("ATCGATCGATCGATCG").unwrap(),
            DnaStrand::from_str("ATCGATTCGATCGATCG").unwrap(), // insertion
            DnaStrand::from_str("ATCGATCGATCGATC").unwrap(),   // deletion
            DnaStrand::from_str("ATCGATCGATCGATCG").unwrap(),
        ];
        let result = build_consensus(&reads).unwrap();
        assert!(result.confidence.iter().all(|&c| c <= 1.0 + 1e-9), "{:?}", result.confidence);
    }

    /// The scenario that pairwise single-reference realignment could not
    /// solve at all: many reads, each independently carrying *several*
    /// simultaneous indels (a higher combined edit rate than real Nanopore
    /// noise, deliberately, to stress-test past it), rather than just one
    /// indel each.
    ///
    /// This exact case (fixed seed `0x1234_5678_9abc_def0`) used to land 1
    /// base off even after multi-round polishing, and the real cause
    /// turned out *not* to be column-identity fragmentation (an earlier,
    /// wrong diagnosis) but fold-order dependence: sequential POA
    /// construction lets whichever read is folded in first shape which
    /// alternate nodes exist at all, and later reads can "snap" onto an
    /// early alternate for loosely-related reasons even when their own
    /// content doesn't really support it -- confirmed directly by folding
    /// the *exact same reads* in reverse order and getting the exactly
    /// correct answer instead. `build_consensus` now runs the pipeline
    /// against a second (reversed) and, if those disagree, a third
    /// (rotated) fold order and takes whichever result at least two of
    /// the three orderings agree on, which is what actually fixes this.
    #[test]
    fn test_consensus_exactly_recovers_original_under_many_simultaneous_indels_per_read() {
        let original = "ATCGATCGTACGATCGGATCCATGACTGATCGTACGGATCAGT";
        let orig_bases: Vec<Nucleotide> = DnaStrand::from_str(original).unwrap().bases().to_vec();

        // A tiny deterministic PRNG (xorshift) so this test has no external
        // randomness dependency but still exercises many distinct,
        // independent multi-indel reads.
        struct Xorshift(u64);
        impl Xorshift {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn range(&mut self, n: usize) -> usize {
                (self.next() % n as u64) as usize
            }
        }
        let bases_alphabet = [Nucleotide::A, Nucleotide::C, Nucleotide::G, Nucleotide::T];

        let mut rng = Xorshift(0x1234_5678_9abc_def0);
        let mut reads = Vec::new();
        for _ in 0..30 {
            let mut bases = orig_bases.clone();
            // 3-6 simultaneous edits per read: a mix of deletions,
            // insertions, and substitutions at independent, scattered
            // positions -- mirroring a single Nanopore read's error count
            // over a strand this length.
            let edits = 3 + rng.range(4);
            for _ in 0..edits {
                if bases.is_empty() {
                    break;
                }
                let pos = rng.range(bases.len());
                match rng.range(3) {
                    0 => {
                        bases.remove(pos); // deletion
                    }
                    1 => {
                        bases.insert(pos, bases_alphabet[rng.range(4)]); // insertion
                    }
                    _ => {
                        bases[pos] = bases_alphabet[rng.range(4)]; // substitution
                    }
                }
            }
            reads.push(DnaStrand::new(bases));
        }

        assert_eq!(
            build_consensus(&reads).expect("non-empty group must produce a consensus").sequence.to_string(),
            original,
            "POA consensus across 30 independently multi-indel reads should exactly recover \
             the original even though no single reference read is clean"
        );
    }
}
