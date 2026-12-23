//! An archive id names one version of one file.

use nucle_vfs::syscall::NucleOS;

/// The id hashed the time in seconds, so two versions with one content
/// stored in one second shared it, and each listed the other's strands.
#[test]
fn two_versions_with_one_content_have_their_own_ids_and_strands() {
    let mut os = NucleOS::new(10);
    let a = os.dna_write("same.txt", b"the same bytes", 2).unwrap();
    let b = os.dna_write("same.txt", b"the same bytes", 2).unwrap();
    assert_ne!(a.file_id, b.file_id);
    for written in [&a, &b] {
        assert_eq!(os.pool.get_file_strands(&written.file_id).len(), written.total_strand_count);
    }
    let report = os.dna_scan("");
    assert!(report.results.iter().all(|r| r.present_strands == r.expected_strands), "{:?}", report.results);
}
