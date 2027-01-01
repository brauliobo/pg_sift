#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use sift_pg_f2_storage::host::{CSiftLineageEvent, CSiftLineageLog, LineageLists};

#[test]
fn lineage_borrows_fold_data_and_distinguishes_unknown_columns() {
    let folds = [7, 13];
    for columns in [None, Some(0), Some(42)] {
        let lists = LineageLists { old_parts: &[], old_fold: &folds, new_parts: &[], gran_map: &[], folded: &[] };
        let event = CSiftLineageEvent::new(Default::default(), lists, columns);
        assert_eq!(event.old_fold(), &folds);
        assert_eq!(event.folded_columns(), columns);
    }
}

#[test]
fn empty_lineage_has_no_allocations() {
    let mut log = CSiftLineageLog::default();
    assert!(log.events().is_empty());
    log.clear();
    assert!(log.events().is_empty());
}

#[test]
fn legacy_lists_consume_only_complete_aligned_records() {
    use sift_f2_compact::compact_xform_ops_wire_types::CSiftLineageEventHdr;
    #[repr(align(8))]
    struct Wire([u8; 128]);
    let data = Wire([0; 128]);
    let hdr = CSiftLineageEventHdr { nold: 1, nnew: 1, nmap: 1, nfolded_del: 1, ..Default::default() };
    for mut bytes in [&data.0[..119], &data.0[1..]] {
        let len = bytes.len();
        assert!(LineageLists::read_legacy(&hdr, &mut bytes).is_none());
        assert_eq!(bytes.len(), len);
    }
    let mut bytes = data.0.as_slice();
    let lists = LineageLists::read_legacy(&hdr, &mut bytes).unwrap();
    assert_eq!(lists.old_parts.len(), 1);
    assert!(lists.old_fold.is_empty());
    assert_eq!(lists.new_parts.len(), 1);
    assert_eq!(lists.gran_map.len(), 1);
    assert_eq!(lists.folded.len(), 1);
    assert_eq!(bytes.len(), 8);
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_free(_: *mut u8) {
    std::process::abort();
}
