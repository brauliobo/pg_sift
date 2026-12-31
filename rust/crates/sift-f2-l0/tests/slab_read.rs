use sift_f2_l0::l0_wire::{
    L0HeapRef, L0SlabPageHeader, SIFT_L0_HEAPREF_CAP, SIFT_L0_HREF_WIRE_SIZE, SIFT_L0_SLAB_HDR_SIZE,
    SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_NOCRC_OPEN, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED,
    SIFT_L0_SLAB_SHARD_DIR,
};
use sift_f2_l0::slab_read::{SlabBatches, check_ref_page, slab_refs};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_f2_wire::page_ops::{page_init_part, page_seal, page_set_used};

const FIRST: usize = SIFT_PAGE_DATA_OFFSET + SIFT_L0_SLAB_HDR_SIZE;
const OPEN_REFS: u16 = SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_REV | SIFT_L0_SLAB_NOCRC_OPEN;

fn slab(flags: u16, rows: usize, body: &[u8]) -> [u8; BLCKSZ] {
    let mut page = [0; BLCKSZ];
    page_init_part(&mut page, SiftPageType::L0Slab as u16, 1, 1);
    let mut header = L0SlabPageHeader::of(&page);
    (header.magic, header.flags, header.page_rows) = (SIFT_L0_SLAB_MAGIC, flags, rows as u16);
    header.encode(&mut page[SIFT_PAGE_DATA_OFFSET..FIRST]);
    page[FIRST..FIRST + body.len()].copy_from_slice(body);
    page_set_used(&mut page, (SIFT_L0_SLAB_HDR_SIZE + body.len()) as u32);
    page
}

fn heap_refs(rows: usize) -> Vec<L0HeapRef> {
    (0..rows).map(|i| L0HeapRef { block: 70_000 + i as u32, offset: 1 + i as u16, flags: 0, xmin: 900 }).collect()
}

fn ref_page(flags: u16, refs: &[L0HeapRef]) -> [u8; BLCKSZ] {
    let mut body = vec![0; refs.len() * SIFT_L0_HREF_WIRE_SIZE];
    refs.iter().zip(body.chunks_exact_mut(SIFT_L0_HREF_WIRE_SIZE)).for_each(|(r, raw)| r.encode(raw));
    slab(flags, refs.len(), &body)
}

fn batch(flags: u16, bytes: u32, fill: u8) -> Vec<u8> {
    let mut batch = vec![fill; bytes as usize];
    batch[2..4].copy_from_slice(&flags.to_le_bytes());
    batch[4..8].copy_from_slice(&bytes.to_le_bytes());
    batch
}

fn read(body: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let page = slab(SIFT_L0_SLAB_REV, 0, body);
    SlabBatches::of(&page).unwrap().map(|b| b.map(<[u8]>::to_vec).map_err(|e| format!("{e:?}"))).collect()
}

#[test]
fn batches_come_one_after_the_other() {
    let batches = [batch(1, 48, 3), batch(1, 24, 5), batch(1, 160, 7)];
    assert_eq!(read(&batches.concat()).unwrap(), batches);
    assert!(read(&[]).unwrap().is_empty());
}

#[test]
fn a_batch_that_does_not_fit_its_page_ends_the_read_with_an_error() {
    let mut long = batch(1, 48, 3);
    long[4..8].copy_from_slice(&56u32.to_le_bytes());
    let mut odd = batch(1, 48, 3);
    odd[4..8].copy_from_slice(&44u32.to_le_bytes());
    let mut empty = batch(1, 48, 3);
    empty[4..8].fill(0);
    for (bad, why) in [(long, "56 bytes"), (odd, "44 bytes"), (empty, "0 bytes"), (vec![1; 4], "truncated")] {
        let page = slab(SIFT_L0_SLAB_REV, 0, &[batch(1, 48, 3), bad].concat());
        let mut batches = SlabBatches::of(&page).unwrap();
        assert!(batches.next().unwrap().is_ok());
        let error = format!("{:?}", batches.next().unwrap().unwrap_err());
        assert!(error.contains(why), "{error}");
        assert!(batches.next().is_none());
    }
}

#[test]
fn a_page_that_ends_before_its_header_or_after_itself_has_no_batches() {
    let mut page = slab(SIFT_L0_SLAB_REV, 0, &[]);
    for lower in [SIFT_PAGE_DATA_OFFSET as u16 + 8, BLCKSZ as u16 + 8] {
        page[12..14].copy_from_slice(&lower.to_le_bytes());
        assert!(SlabBatches::of(&page).is_err());
    }
}

#[test]
fn references_are_read_back_in_order_up_to_a_full_page() {
    for rows in [0, 1, 7, SIFT_L0_HEAPREF_CAP] {
        let refs = heap_refs(rows);
        let page = ref_page(OPEN_REFS, &refs);
        assert_eq!(check_ref_page(&page), Ok(()));
        assert_eq!(slab_refs(&page).unwrap().collect::<Vec<_>>(), refs);
    }
}

#[test]
fn a_page_cannot_say_it_has_more_references_than_fit() {
    for rows in [SIFT_L0_HEAPREF_CAP + 1, usize::from(u16::MAX)] {
        assert!(slab_refs(&slab(OPEN_REFS, rows, &[])).is_err());
    }
}

#[test]
fn a_sealed_reference_page_needs_its_checksum() {
    let mut page = ref_page(OPEN_REFS & !SIFT_L0_SLAB_NOCRC_OPEN | SIFT_L0_SLAB_SEALED, &heap_refs(3));
    page_seal(&mut page);
    assert_eq!(check_ref_page(&page), Ok(()));
    page[FIRST + 1] ^= 1;
    assert_eq!(check_ref_page(&page), Err("the checksum of the sealed page is wrong"));
}

#[test]
fn each_fault_of_a_reference_page_is_named() {
    let damaged = |damage: &dyn Fn(&mut [u8; BLCKSZ])| {
        let mut page = ref_page(OPEN_REFS, &heap_refs(3));
        damage(&mut page);
        check_ref_page(&page).unwrap_err()
    };
    let no_address = [L0HeapRef { block: 1, offset: 0, flags: 0, xmin: 900 }];
    let reserved = [L0HeapRef { block: 1, offset: 1, flags: 0x8000, xmin: 900 }];
    let cases = [
        (damaged(&|page| page[14..16].fill(0)), "not laid out"),
        (damaged(&|page| page[SIFT_PAGE_DATA_OFFSET] ^= 1), "not a slab page"),
        (damaged(&|page| page_set_used(page, 80)), "do not end where"),
        (damaged(&|page| page[FIRST - SIFT_L0_SLAB_HDR_SIZE + 8] = 1), "has a checksum"),
        (check_ref_page(&ref_page(SIFT_L0_SLAB_REV, &[])).unwrap_err(), "not a heap-reference page"),
        (check_ref_page(&ref_page(OPEN_REFS | SIFT_L0_SLAB_SHARD_DIR, &[])).unwrap_err(), "not a heap-reference page"),
        (check_ref_page(&ref_page(OPEN_REFS & !SIFT_L0_SLAB_NOCRC_OPEN, &[])).unwrap_err(), "has a checksum"),
        (check_ref_page(&ref_page(OPEN_REFS, &no_address)).unwrap_err(), "no address"),
        (check_ref_page(&ref_page(OPEN_REFS, &reserved)).unwrap_err(), "reserved flag"),
    ];
    for (found, wanted) in cases {
        assert!(found.contains(wanted), "{found} is not {wanted}");
    }
}
