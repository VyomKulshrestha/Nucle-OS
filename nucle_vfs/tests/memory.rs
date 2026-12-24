//! How much memory storing and reading one file takes, counted by the
//! allocator. A strand has a byte for each base, 8 bytes for each byte of a
//! ternary file with its primers, so a copy of a file's strands is dear.

use nucle_vfs::syscall::NucleOS;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

struct Counting;

static HELD: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system's allocator as it is.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        MOST.fetch_max(HELD.fetch_add(layout.size(), Relaxed) + layout.size(), Relaxed);
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        HELD.fetch_sub(layout.size(), Relaxed);
        System.dealloc(at, layout)
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// What `f` returns, and the most memory it held beyond what there was.
fn most_held<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let before = HELD.load(Relaxed);
    MOST.store(before, Relaxed);
    let result = f();
    (result, MOST.load(Relaxed) - before)
}

#[test]
fn a_large_file_is_not_copied_over_and_over() {
    let dir = std::env::temp_dir().join(format!("nucle_vfs_memory_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let data: Vec<u8> = (0..500_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    let per_byte = |bytes: usize| bytes / data.len();

    let mut os = NucleOS::open(&dir, 1).unwrap();
    let ((), stored) = most_held(|| drop(os.dna_write("f", &data, 2).unwrap()));
    let ((), saved) = most_held(|| os.persist(&dir).unwrap());
    drop(os);
    let (mut os, opened) = most_held(|| NucleOS::open(&dir, 1).unwrap());
    let (back, read) = most_held(|| os.dna_read("f").unwrap());
    assert!(back == data);
    let held = [stored, saved, opened, read].map(per_byte);
    println!("bytes held for each byte of the file, to store, save, open and read it: {held:?}");
    for (held, most) in held.into_iter().zip([32, 16, 36, 40]) {
        assert!(held <= most, "{held} bytes for each byte of the file, where {most} should do");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
