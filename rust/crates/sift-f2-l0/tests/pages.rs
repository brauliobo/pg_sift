use sift_f2_l0::pend_del::{NewPendDelPage, PendDelAppend};
use sift_f2_l0::slab_page::{NewSlab, SlabAppend};
use sift_f2_wire::page::{BLCKSZ, PageReader, SIFT_PAGE_PAYLOAD};

/// A compact batch of 3 rows and 48 bytes.
fn compact_batch() -> Vec<u8> {
    let mut batch = vec![3, 0, 1, 0, 48, 0, 0, 0];
    batch.resize(48, 0x5A);
    batch
}

const SLAB: NewSlab = NewSlab { generation: 2, part_id: 3, prev_blk: 4, chain_pages: 1, flags: 4 };

#[test]
fn a_full_slab_page_refuses_a_batch_and_stays_as_it_is() {
    let batch = compact_batch();
    let mut page = Box::new([0xEE; BLCKSZ]);
    let append = SlabAppend { new_page: Some(SLAB), batch: &batch, fxid: 9, chain_rows: 3, seal: false };
    append.ready(&mut page).unwrap().apply();
    let more = SlabAppend { new_page: None, ..append };
    let mut held = 40 + batch.len();
    while held + batch.len() <= SIFT_PAGE_PAYLOAD {
        more.ready(&mut page).unwrap().apply();
        held += batch.len();
        assert!(PageReader::open(&page).unwrap().sum_ok());
    }
    let before = page.clone();
    assert!(more.ready(&mut page).is_err());
    assert_eq!(page, before);
}

#[test]
fn a_check_leaves_even_a_new_page_as_it_is() {
    let mut page = Box::new([0xEE; BLCKSZ]);
    let page_id = NewPendDelPage { generation: 1, part_id: 1, prev_blk: 1 };
    let append =
        PendDelAppend { new_page: Some(page_id), encoded: &[7; 16], nrecs: 1, flags: 0, min_xid: 5, max_xid: 5 };
    drop(append.ready(&mut page).unwrap());
    assert!(page.iter().all(|&byte| byte == 0xEE));
    let too_long = vec![0; SIFT_PAGE_PAYLOAD - 16];
    assert!(PendDelAppend { encoded: &too_long, ..append }.ready(&mut page).is_err());
    assert!(PendDelAppend { encoded: &[0; 15], ..append }.ready(&mut page).is_err());
}

/// What the page holds, with its checksum verified and then cleared.
fn payload_without_sum(page: &[u8; BLCKSZ]) -> Vec<u8> {
    let reader = PageReader::open(page).unwrap();
    assert!(reader.sum_ok());
    let mut payload = reader.payload().to_vec();
    payload[8..12].fill(0);
    payload
}

#[test]
fn slab_and_pending_delete_pages_keep_their_bytes() {
    let batch = compact_batch();
    let mut page = Box::new([0xEE; BLCKSZ]);
    let first = SlabAppend { new_page: Some(SLAB), batch: &batch, fxid: 9, chain_rows: 3, seal: false };
    first.ready(&mut page).unwrap().apply();
    let last = SlabAppend { new_page: None, batch: &batch, fxid: 7, chain_rows: 6, seal: true };
    last.ready(&mut page).unwrap().apply();
    let slab = [
        [0x4C30_5342_u32.to_le_bytes(), [5, 0, 2, 0]].concat(),
        [[0; 4], 4_u32.to_le_bytes()].concat(),
        [[6, 0, 1, 0], 6_u32.to_le_bytes()].concat(),
        7_u64.to_le_bytes().to_vec(),
        9_u64.to_le_bytes().to_vec(),
        batch.clone(),
        batch,
    ];
    assert_eq!(payload_without_sum(&page), slab.concat());

    let new_page = Some(NewPendDelPage { generation: 1, part_id: 3, prev_blk: 6 });
    let first = PendDelAppend { new_page, encoded: &[7; 16], nrecs: 1, flags: 16, min_xid: 5, max_xid: 8 };
    first.ready(&mut page).unwrap().apply();
    let last = PendDelAppend { new_page: None, encoded: &[8; 32], nrecs: 40, flags: 2, min_xid: 0, max_xid: 9 };
    last.ready(&mut page).unwrap().apply();
    let deletes = [
        [0x5044_454C_u32.to_le_bytes(), [18, 0, 41, 0]].concat(),
        [[0; 4], 6_u32.to_le_bytes()].concat(),
        5_u64.to_le_bytes().to_vec(),
        9_u64.to_le_bytes().to_vec(),
        vec![7; 16],
        vec![8; 32],
    ];
    assert_eq!(payload_without_sum(&page), deletes.concat());
}
