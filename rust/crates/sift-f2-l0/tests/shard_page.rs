use sift_f2_l0::l0_wire::{
    L0HeapRef, L0ShardDirData, L0SlabPageHeader, SIFT_L0_HEAPREF_CAP, SIFT_L0_HREF_WIRE_SIZE, SIFT_L0_SHARD_DIR_SIZE,
    SIFT_L0_SLAB_HDR_SIZE, l0_slab_sum_ok,
};
use sift_f2_l0::shard_page::{add_refs, format_shard_page, ref_page_room, seal_slab_page};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, page_init, page_used};

const NEXT_XID: u64 = (7 << 32) | 1_000;
const SLAB_PAGE: u16 = 7;

fn page() -> [u8; BLCKSZ] {
    let mut page = [0; BLCKSZ];
    page_init(&mut page, SLAB_PAGE, 1, 1);
    page
}

fn wire(refs: &[L0HeapRef]) -> Vec<u8> {
    let mut out = vec![0; refs.len() * SIFT_L0_HREF_WIRE_SIZE];
    refs.iter().zip(out.chunks_exact_mut(SIFT_L0_HREF_WIRE_SIZE)).for_each(|(one, to)| one.encode(to));
    out
}

#[test]
fn references_follow_each_other_and_widen_the_transactions_of_the_page() {
    let refs = [
        L0HeapRef::new((9 << 16) | 3, 0, 900),
        L0HeapRef::new((9 << 16) | 4, 0, 2),
        L0HeapRef::new(5, 0, 4_000_000_000),
    ];
    let mut page = page();
    format_shard_page(&mut page, true, 41, 3, 50);
    add_refs(&mut page, &wire(&refs[..1]), NEXT_XID);
    add_refs(&mut page, &wire(&refs[1..]), NEXT_XID);
    let header = L0SlabPageHeader::of(&page);
    assert!(header.is_heapref());
    assert_eq!((header.link_blk, header.chain_pages, header.page_rows, header.chain_rows), (41, 3, 3, 53));
    assert_eq!((header.min_xid, header.max_xid), ((6 << 32) | 4_000_000_000, (7 << 32) | 900));
    assert_eq!(ref_page_room(&page), SIFT_L0_HEAPREF_CAP - 3);
    let at = SIFT_PAGE_DATA_OFFSET + SIFT_L0_SLAB_HDR_SIZE;
    assert_eq!(page[at..at + 36], wire(&refs));
    assert_eq!(page_used(&page), SIFT_L0_SLAB_HDR_SIZE + 36);
}

#[test]
fn a_sealed_page_carries_its_checksum() {
    let mut page = page();
    format_shard_page(&mut page, true, u32::MAX, 1, 0);
    add_refs(&mut page, &wire(&[L0HeapRef::new(5, 0, 900)]), NEXT_XID);
    seal_slab_page(&mut page);
    assert!(l0_slab_sum_ok(&page, false));
    page[SIFT_PAGE_DATA_OFFSET + SIFT_L0_SLAB_HDR_SIZE] ^= 1;
    assert!(!l0_slab_sum_ok(&page, false));
}

#[test]
fn a_directory_reads_back_as_it_was_written() {
    let mut dir = L0ShardDirData::empty(4, 12, 77, 1);
    (dir.slab_tail[2], dir.slab_pages[2], dir.slab_rows[2]) = (91, 5, 70_000);
    let mut page = page();
    dir.format(&mut page, 640);
    assert_eq!(L0ShardDirData::decode(&page, 1).unwrap(), dir);
    assert_eq!(dir.tails(), [u32::MAX, u32::MAX, 91, u32::MAX]);
    let header = L0SlabPageHeader::of(&page);
    assert_eq!((header.is_dir(), header.min_xid), (true, 640));
    assert_eq!(page_used(&page), SIFT_L0_SLAB_HDR_SIZE + SIFT_L0_SHARD_DIR_SIZE);
    dir.slab_rows[2] += 1;
    dir.put(&mut page);
    assert_eq!(L0ShardDirData::decode(&page, 1).unwrap(), dir);
}
