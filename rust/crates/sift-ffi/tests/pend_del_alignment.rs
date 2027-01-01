#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use sift_abi::bytes::{put_u16_at, put_u32_at, put_u64_at};
use sift_abi::pg::BLCKSZ;
use sift_pg_f2_storage::storage::abi::base::CPendDelRec;
use sift_pg_f2_storage::storage::l0::del::pend::pd_decode;
use sift_pg_f2_storage::storage::l0::del::route_slab::pd_has_resolved_xid;
use sift_pg_f2_storage::storage::l0::del::{CPendDelPageData, SIFT_PD_TID_SUCC};

#[test]
fn pending_delete_readers_handle_four_byte_offset_page() {
    let hdr_sz = core::mem::size_of::<CPendDelPageData>();
    let rec_sz = core::mem::size_of::<CPendDelRec>();
    let recs = [
        CPendDelRec { tid: 0x1001, xmax: 500, cmax: 1 },
        CPendDelRec { tid: 0x2002 | SIFT_PD_TID_SUCC, xmax: 0, cmax: 0 },
        CPendDelRec { tid: 0x3003, xmax: 2, cmax: 0 },
    ];

    // Place the page image 4 bytes past an 8-byte boundary.
    let mut backing = vec![0u64; BLCKSZ / 8 + 1];
    // SAFETY: `backing` has room for `4 + BLCKSZ` bytes.
    let raw = unsafe { core::slice::from_raw_parts_mut(backing.as_mut_ptr().cast::<u8>(), 4 + BLCKSZ) };
    let page = &mut raw[4..4 + BLCKSZ];
    assert_eq!((page.as_ptr() as usize) % 8, 4);

    let used = hdr_sz + recs.len() * rec_sz;
    put_u16_at(page, 12, (24 + used) as u16);
    for (i, r) in recs.iter().enumerate() {
        let off = 24 + hdr_sz + i * rec_sz;
        put_u64_at(page, off, r.tid);
        put_u32_at(page, off + 8, r.xmax);
        put_u32_at(page, off + 12, r.cmax);
    }

    let mut out = [CPendDelRec { tid: 0, xmax: 0, cmax: 0 }; 4];
    assert_eq!(pd_decode(page, &mut out), Some(recs.len()));
    for (got, want) in out[..recs.len()].iter().zip(recs.iter()) {
        assert_eq!((got.tid, got.xmax, got.cmax), (want.tid, want.xmax, want.cmax));
    }

    // Record 2 has FrozenTransactionId (xmax = 2, not normal), so it is resolved even if xid 500 is in progress.
    assert!(pd_has_resolved_xid(page, |xid| xid == 500));
    // Rewrite record 2 to an in-progress xid: nothing resolved now.
    put_u32_at(page, 24 + hdr_sz + 2 * rec_sz + 8, 501);
    assert!(!pd_has_resolved_xid(page, |xid| xid == 500 || xid == 501));
    assert!(pd_has_resolved_xid(page, |xid| xid == 500));
}

#[test]
fn pending_delete_pairs_fit_whole_and_round_trip() {
    use sift_pg_f2_storage::storage::l0::del::{PD_MAX_RECS, SIFT_PD_TID_RUN, SIFT_PD_TID_UPDATED, sift_pd_encode};
    let mut recs = Vec::new();
    for i in 0..5 {
        recs.push(CPendDelRec { tid: SIFT_PD_TID_UPDATED | (100 + i), xmax: 500, cmax: 1 });
        recs.push(CPendDelRec { tid: SIFT_PD_TID_SUCC | (200 + i), xmax: 0, cmax: 0 });
    }
    recs.push(CPendDelRec { tid: 300, xmax: 501, cmax: 2 });
    for (room, left, expected) in [
        (0, 11, (0, 0)),
        (1, 11, (0, 0)),
        (2, 11, (10, 2)),
        (3, 11, (11, 3)),
        (3, 1, (0, 0)),
        (3, 7, (6, 2)),
        (3, 2, (2, 2)),
    ] {
        let mut encoded = [CPendDelRec::default(); 3];
        let have = PD_MAX_RECS as usize - left;
        let (take, held) = sift_pd_encode(&recs, room, have, Some(&mut encoded));
        assert_eq!((take, held), expected);
        assert_eq!(sift_pd_encode(&recs, room, have, None), expected);
        assert_eq!(encoded[0].tid & SIFT_PD_TID_RUN != 0, take > 2);
        let mut page = [0u8; BLCKSZ];
        let start = 24 + size_of::<CPendDelPageData>();
        put_u16_at(&mut page, 12, (start + held * size_of::<CPendDelRec>()) as u16);
        for (i, r) in encoded[..held].iter().enumerate() {
            let off = start + i * size_of::<CPendDelRec>();
            put_u64_at(&mut page, off, r.tid);
            put_u32_at(&mut page, off + 8, r.xmax);
            put_u32_at(&mut page, off + 12, r.cmax);
        }
        let mut out = vec![CPendDelRec::default(); take];
        assert_eq!(pd_decode(&page, &mut out), Some(take));
        for (got, want) in out.iter().zip(&recs) {
            assert_eq!((got.tid, got.xmax, got.cmax), (want.tid, want.xmax, want.cmax));
        }
    }
}
