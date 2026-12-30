use sift_f2_l0::l0_wire::{L0ShardDirData, SIFT_L0_SHARD_DIR_MAGIC, SIFT_L0_SLAB_HDR_SIZE};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};

const DIR: usize = SIFT_PAGE_DATA_OFFSET + SIFT_L0_SLAB_HDR_SIZE;
const NSHARDS: usize = 4;

fn directory() -> [u8; BLCKSZ] {
    let mut page = [0; BLCKSZ];
    page[DIR..DIR + 4].copy_from_slice(&SIFT_L0_SHARD_DIR_MAGIC.to_le_bytes());
    page[DIR + 4..DIR + 6].copy_from_slice(&(NSHARDS as u16).to_le_bytes());
    page[DIR + 72..DIR + 76].copy_from_slice(&70_000u32.to_le_bytes());
    page[DIR + 76..DIR + 80].copy_from_slice(&5u32.to_le_bytes());
    page[DIR + 104..DIR + 136].fill(0xFF);
    page
}

fn refusal(page: &[u8; BLCKSZ]) -> String {
    L0ShardDirData::decode(page, 42).expect_err("the directory is refused").to_string()
}

#[test]
fn a_directory_tells_the_rows_of_each_shard() {
    let dir = L0ShardDirData::decode(&directory(), 42).unwrap();
    assert_eq!((usize::from(dir.nshards), dir.slab_rows), (NSHARDS, [70_000, 5, 0, 0, 0, 0, 0, 0]));
}

#[test]
fn a_directory_with_a_chain_of_deletes_is_refused() {
    for shard in 0..NSHARDS {
        for (offset, bytes) in [(104 + shard * 4, 7u32.to_le_bytes().to_vec()), (136 + shard * 2, vec![1, 0])] {
            let mut page = directory();
            page[DIR + offset..DIR + offset + bytes.len()].copy_from_slice(&bytes);
            let message = refusal(&page);
            let want = format!("sift: the L0 directory at block 42 names a chain of deletes for shard {shard}");
            assert!(message.contains(&want), "{message}");
        }
    }
}

#[test]
fn a_page_that_is_no_directory_is_refused() {
    let mut page = directory();
    page[DIR] ^= 1;
    assert!(refusal(&page).contains("block 42 does not start with its magic number"));
    let mut page = directory();
    page[DIR + 4] = 9;
    assert!(refusal(&page).contains("block 42 names 9 shards, past the 8 a directory holds"));
}
