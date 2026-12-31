//! The pages of a slab that several writers fill: its directory, and the chains of batches or references of its shards.
use sift_abi::bytes::{put_u16_at, put_u32_at, put_u64_at, u32_at};
use sift_abi::xid::fxid_older;
use sift_f2_manifest::col_delta_helpers::xid_fxid_at;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, page_seal, page_set_used};

use crate::l0_wire::{
    L0ShardDirData, L0SlabPageHeader, SIFT_L0_DIR_PD_PAGES, SIFT_L0_HEAPREF_CAP, SIFT_L0_HREF_WIRE_SIZE,
    SIFT_L0_SHARD_DIR_SIZE, SIFT_L0_SLAB_HDR_SIZE, SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_NOCRC_OPEN, SIFT_L0_SLAB_SEALED,
    SIFT_L0_SLAB_SHARD_DIR, shard_slab_format_raw,
};
use crate::wire::{FIRST_NORMAL_XID, INVALID_BLOCK_NO, INVALID_FULL_XID};

const REF_XMIN_OFF: usize = 8;

impl L0SlabPageHeader {
    pub fn put(&self, page: &mut [u8; BLCKSZ]) {
        self.encode(&mut page[SIFT_PAGE_DATA_OFFSET..]);
    }
}

/// Closes a page of a chain to more rows.
pub fn seal_slab_page(page: &mut [u8; BLCKSZ]) {
    let mut header = L0SlabPageHeader::of(page);
    header.flags = (header.flags | SIFT_L0_SLAB_SEALED) & !SIFT_L0_SLAB_NOCRC_OPEN;
    header.put(page);
    page_seal(page);
}

/// Starts a page of a chain after the page at `prev`; `refs` when it is for references and not for batches.
pub fn format_shard_page(page: &mut [u8; BLCKSZ], refs: bool, prev: u32, chain_pages: u16, chain_rows: u32) {
    shard_slab_format_raw(page, prev, chain_pages, chain_rows);
    if refs {
        let mut header = L0SlabPageHeader::of(page);
        header.flags |= SIFT_L0_SLAB_HEAPREF;
        header.put(page);
    }
}

/// How many references a page still takes.
pub fn ref_page_room(page: &[u8; BLCKSZ]) -> usize {
    SIFT_L0_HEAPREF_CAP.saturating_sub(usize::from(L0SlabPageHeader::of(page).page_rows))
}

/// Adds references, in their form on the page, for which there is room. `next` is the next transaction.
pub fn add_refs(page: &mut [u8; BLCKSZ], refs: &[u8], next: u64) {
    let mut header = L0SlabPageHeader::of(page);
    let at = SIFT_L0_SLAB_HDR_SIZE + usize::from(header.page_rows) * SIFT_L0_HREF_WIRE_SIZE;
    page[SIFT_PAGE_DATA_OFFSET + at..][..refs.len()].copy_from_slice(refs);
    for one in refs.chunks_exact(SIFT_L0_HREF_WIRE_SIZE) {
        let xmin = u32_at(one, REF_XMIN_OFF);
        if xmin >= FIRST_NORMAL_XID {
            let xid = xid_fxid_at(next, xmin);
            header.min_xid = fxid_older(header.min_xid, xid);
            if header.max_xid == INVALID_FULL_XID || xid > header.max_xid {
                header.max_xid = xid;
            }
        }
    }
    let count = refs.len() / SIFT_L0_HREF_WIRE_SIZE;
    header.page_rows += count as u16;
    header.chain_rows += count as u32;
    header.put(page);
    page_set_used(page, at + refs.len());
}

impl L0ShardDirData {
    /// A directory without chains; `draining` is the one whose rows are being flushed.
    pub fn empty(nshards: usize, dir_gen: u64, draining: u32, flags: u16) -> Self {
        let dir_flags = flags | SIFT_L0_DIR_PD_PAGES;
        Self { nshards: nshards as u16, dir_flags, dir_gen, draining_slab_blk: draining, ..Self::default() }
    }

    /// The last page of the chain of each shard.
    pub fn tails(&self) -> &[u32] {
        &self.slab_tail[..usize::from(self.nshards)]
    }

    /// Starts the page of a directory. No transaction older than `oldest` has rows in it.
    pub fn format(&self, page: &mut [u8; BLCKSZ], oldest: u64) {
        shard_slab_format_raw(page, INVALID_BLOCK_NO, 1, 0);
        let mut header = L0SlabPageHeader::of(page);
        (header.flags, header.min_xid) = (SIFT_L0_SLAB_SHARD_DIR, oldest);
        header.put(page);
        self.put(page);
        page_set_used(page, SIFT_L0_SLAB_HDR_SIZE + SIFT_L0_SHARD_DIR_SIZE);
    }

    /// Writes the directory on its page.
    pub fn put(&self, page: &mut [u8; BLCKSZ]) {
        let to = &mut page[SIFT_PAGE_DATA_OFFSET + SIFT_L0_SLAB_HDR_SIZE..];
        put_u32_at(to, 0, self.dir_magic);
        put_u16_at(to, 4, self.nshards);
        put_u16_at(to, 6, self.dir_flags);
        put_u64_at(to, 8, self.dir_gen);
        put_u32_at(to, 16, self.draining_slab_blk);
        put_u32_at(to, 20, self.pad);
        for s in 0..self.slab_tail.len() {
            put_u32_at(to, 24 + s * 4, self.slab_tail[s]);
            put_u16_at(to, 56 + s * 2, self.slab_pages[s]);
            put_u32_at(to, 72 + s * 4, self.slab_rows[s]);
            put_u32_at(to, 104 + s * 4, self.reserved_blk[s]);
            put_u16_at(to, 136 + s * 2, self.reserved_pages[s]);
        }
    }
}
