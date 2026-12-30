use sift_abi::xid::{fxid_is_normal, xid_is_normal};
use sift_f2_l0::l0_wire::{L0SlabPageHeader, shard_slab_add_batch_raw};
use sift_f2_l0::l0_wire::{raw_page_reset_body, shard_slab_format_raw};
use sift_f2_l0::oldest::{pend_del_page_oldest, slab_page_oldest};
use sift_f2_l0::pend_del::{NewPendDelPage, PendDelAppend, PendDelPageHeader, SIFT_PD_TID_SUCC};
use sift_f2_l0::slab_page::{NewSlab, SlabAppend};
use sift_f2_wire::page::BLCKSZ;

const FROZEN: u32 = 2;
const DATA: usize = 24;

struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }

    fn writer(&mut self) -> u32 {
        if self.below(2) == 0 { FROZEN } else { 1000 + self.below(500) as u32 }
    }
}

fn page() -> [u8; BLCKSZ] {
    let mut page = [0; BLCKSZ];
    page[14..16].copy_from_slice(&8176u16.to_le_bytes());
    raw_page_reset_body(&mut page);
    page
}

fn batch(xmin: u32) -> [u8; 48] {
    let mut batch = [0; 48];
    batch[..8].copy_from_slice(&[1, 0, 1, 0, 48, 0, 0, 0]);
    batch[8..12].copy_from_slice(&xmin.to_le_bytes());
    batch
}

fn sharded_slab_page(writers: &[u32]) -> [u8; BLCKSZ] {
    let mut page = page();
    shard_slab_format_raw(&mut page, 77, 1, 0);
    for &xmin in writers {
        shard_slab_add_batch_raw(&mut page, &batch(xmin), u64::from(xmin));
    }
    page
}

fn slab_page(writers: &[u32]) -> [u8; BLCKSZ] {
    let mut page = [0; BLCKSZ];
    let mut new_page = Some(NewSlab { generation: 1, part_id: 1, prev_blk: 77, chain_pages: 1, flags: 0 });
    for &xmin in writers {
        let (batch, fxid) = (batch(xmin), u64::from(xmin));
        let append = SlabAppend { new_page: new_page.take(), batch: &batch, fxid, chain_rows: 0, seal: false };
        append.ready(&mut page).unwrap().apply();
    }
    page
}

fn pend_del_page(deleters: &[(u64, u32)]) -> [u8; BLCKSZ] {
    let mut page = [0; BLCKSZ];
    let new_page = Some(NewPendDelPage { generation: 1, part_id: 1, prev_blk: 77 });
    let start = PendDelAppend { new_page, encoded: &[], nrecs: 0, flags: 0, min_xid: 0, max_xid: 0 };
    start.ready(&mut page).unwrap().apply();
    for (tid, xmax) in deleters {
        let encoded = [tid.to_le_bytes(), u64::from(*xmax).to_le_bytes()].concat();
        let fxid = if tid & SIFT_PD_TID_SUCC == 0 { u64::from(*xmax) } else { 0 };
        let append =
            PendDelAppend { new_page: None, encoded: &encoded, nrecs: 1, min_xid: fxid, max_xid: fxid, ..start };
        append.ready(&mut page).unwrap().apply();
    }
    page
}

fn store_min(page: &mut [u8; BLCKSZ], offset: usize, xid: u64) {
    page[DATA + offset..DATA + offset + 8].copy_from_slice(&xid.to_le_bytes());
}

fn oldest_normal(xids: impl Iterator<Item = u32>) -> Option<u64> {
    xids.filter(|&x| xid_is_normal(x)).map(u64::from).min()
}

fn normal(found: Option<u64>) -> Option<u64> {
    Some(found.expect("the page tells its oldest transaction")).filter(|&x| fxid_is_normal(x))
}

#[test]
fn a_slab_page_never_hides_its_oldest_writer() {
    let mut random = Random(1);
    for _ in 0..500 {
        let writers: Vec<_> = (0..=random.below(8)).map(|_| random.writer()).collect();
        let want = oldest_normal(writers.iter().copied());
        for mut page in [slab_page(&writers), sharded_slab_page(&writers)] {
            let stored = L0SlabPageHeader::decode(&page[DATA..]).unwrap().min_xid;
            assert_eq!(Some(stored).filter(|&x| fxid_is_normal(x)), want, "{writers:?}");
            for old_version_min in [stored, 0, 1, 2] {
                store_min(&mut page, 24, old_version_min);
                assert_eq!(normal(slab_page_oldest(&page, u64::from)), want, "{writers:?} stored as {old_version_min}");
            }
        }
    }
}

#[test]
fn a_pending_delete_page_never_hides_its_oldest_deleter() {
    let mut random = Random(2);
    for _ in 0..500 {
        let dels: Vec<_> = (0..random.below(9)).map(|i| (i << 16 | 1, random.writer())).collect();
        let want = oldest_normal(dels.iter().map(|d| d.1));
        let mut page = pend_del_page(&dels);
        let stored = PendDelPageHeader::decode(&page[DATA..]).unwrap().min_xid;
        assert_eq!(Some(stored).filter(|&x| fxid_is_normal(x)), want, "{dels:?}");
        for old_version_min in [stored, 0, 1, 2] {
            store_min(&mut page, 16, old_version_min);
            assert_eq!(normal(pend_del_page_oldest(&page, u64::from)), want, "{dels:?} stored as {old_version_min}");
        }
    }
}

#[test]
fn a_successor_record_is_not_a_deleter() {
    let page = pend_del_page(&[(1, FROZEN), (2 | SIFT_PD_TID_SUCC, 5)]);
    assert_eq!(pend_del_page_oldest(&page, u64::from), Some(u64::from(FROZEN)));
}

#[test]
fn a_damaged_page_does_not_tell_its_oldest_transaction() {
    let batch_at = DATA + size_of::<L0SlabPageHeader>();
    for (offset, bytes) in [(4, 0u32), (4, 9000), (8, 0)] {
        let mut page = slab_page(&[FROZEN, 1200]);
        store_min(&mut page, 24, 2);
        page[batch_at + offset..batch_at + offset + 4].copy_from_slice(&bytes.to_le_bytes());
        assert_eq!(slab_page_oldest(&page, u64::from), None, "{bytes} at {offset}");
    }
    let mut page = pend_del_page(&[(1, FROZEN)]);
    page[DATA + 32 + 8..DATA + 32 + 12].fill(0);
    store_min(&mut page, 16, 0);
    assert_eq!(pend_del_page_oldest(&page, u64::from), None);
}
