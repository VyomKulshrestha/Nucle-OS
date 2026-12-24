//! What a HEDGES search holds while it runs. It keeps every state it has
//! seen, a read that is not a HEDGES strand runs it to its limit, and a file
//! is decoded with a search on every thread.

use nucle_codec::base::{DnaStrand, Nucleotide};
use nucle_codec::hedges::{HedgesCodec, HedgesConfig};
use nucle_codec::stable_rng::StableRng;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;
static HELD: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system's allocator unchanged; the counters
// are only added to.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let held = HELD.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        MOST.fetch_max(held, Ordering::Relaxed);
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        HELD.fetch_sub(layout.size(), Ordering::Relaxed);
        System.dealloc(at, layout)
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn a_search_that_finds_nothing_stays_small() {
    let codec = HedgesCodec::new(HedgesConfig::default());
    let mut rng = StableRng::seed_from_u64(1);
    let mut most = 0;
    for _ in 0..3 {
        let noise = DnaStrand::new((0..codec.strand_len()).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect());
        let before = HELD.load(Ordering::Relaxed);
        MOST.store(before, Ordering::Relaxed);
        assert!(codec.decode_read(&noise).is_none());
        most = most.max(MOST.load(Ordering::Relaxed) - before);
    }
    assert!(most < 80 << 20, "one search held {} MB", most >> 20);
}
