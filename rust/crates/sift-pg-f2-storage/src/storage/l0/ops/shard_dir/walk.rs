use core::array;
use core::iter::Take;

use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SIFT_RS_BLCKSZ};
use sift_f2_l0::l0_wire::{
    L0HeapRef, L0ShardDirData, L0SlabPageHeader, SIFT_L0_SHARD_ABS_MAX, SIFT_L0_SLAB_REV, l0_slab_sum_ok,
    slab_page_is_href, slab_page_lsn,
};
use sift_f2_l0::slab_read::{SlabBatches, check_ref_page, slab_refs};
use sift_host::SiftError;

use crate::abi::consts::SIFT_PT_L0_SLAB;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::delvec::CChainStamp;
use crate::f2::storage::l0::ops::slab::BufGuard;
use crate::f2::storage::l0::uniq::CL0HeapRef;
use crate::f2::storage::part::base::format_abi::sift_r3_pf_page_expect_try;

impl From<L0HeapRef> for CL0HeapRef {
    fn from(L0HeapRef { block, offset, flags, xmin }: L0HeapRef) -> Self {
        Self { ctid: CItemPointerData::new(block, offset), flags, xmin }
    }
}

/// A page of a slab, which others cannot change until it is dropped.
pub(crate) struct SlabPage {
    pub(crate) blk: u32,
    pub(crate) header: L0SlabPageHeader,
    part_id: u32,
    buf: BufGuard,
}

impl SlabPage {
    pub(crate) fn read(rel: &HostRel, part_id: u32, blk: u32) -> Result<Self, SiftError> {
        let buf = BufGuard::read_share(rel, blk)?;
        let host_rel = ptr::from_ref(rel).cast_mut();
        // SAFETY: the relation is open and the page locked.
        unsafe { sift_r3_pf_page_expect_try(host_rel, buf.page_ptr(), blk, SIFT_PT_L0_SLAB, 0, part_id) }?;
        Ok(Self { blk, header: L0SlabPageHeader::of(buf.page()), part_id, buf })
    }

    pub(crate) fn bytes(&self) -> &[u8; SIFT_RS_BLCKSZ] {
        self.buf.page()
    }

    pub(crate) fn directory(&self) -> Result<L0ShardDirData, SiftError> {
        L0ShardDirData::decode(self.bytes(), self.blk)
    }

    fn damaged(&self, why: &str) -> SiftError {
        let Self { blk, part_id, .. } = self;
        corrupt_err(format!("Block {blk}: the slab of partition {part_id} is damaged{why}."))
    }

    /// Refuses a page whose checksum is wrong.
    pub(crate) fn check(&self) -> Result<(), SiftError> {
        if l0_slab_sum_ok(self.bytes(), true) { Ok(()) } else { Err(self.damaged("")) }
    }

    /// Whether the rows of the slab are references to a heap.
    pub(crate) fn holds_refs(&self) -> bool {
        slab_page_is_href(self.bytes())
    }

    /// The batches of the page; a directory has none.
    pub(crate) fn batches(&self) -> Result<impl Iterator<Item = Result<&[u8], SiftError>>, SiftError> {
        let batches = (!self.header.is_dir()).then(|| SlabBatches::of(self.bytes())).transpose()?;
        Ok(batches.into_iter().flatten())
    }

    pub(crate) fn refs(&self) -> Result<impl DoubleEndedIterator<Item = CL0HeapRef>, SiftError> {
        Ok(slab_refs(self.bytes())?.map(CL0HeapRef::from))
    }

    pub(crate) fn add_to(&self, stamp: &mut CChainStamp) {
        stamp.add_page(slab_page_lsn(self.bytes()), self.header.page_rows, self.header.max_xid);
    }
}

/// The links of a chain that were followed, to see that it does not come back to one of its pages.
#[derive(Copy, Clone, Debug, Default)]
struct Links {
    followed: u32,
    seen: u32,
}

impl Links {
    fn follow(&mut self, part_id: u32, blk: u32) -> Result<(), SiftError> {
        if self.followed > 0 {
            if self.seen == blk {
                return Err(corrupt_err(format!("Block {blk}: cycle in the L0 slab chain of partition {part_id}.")));
            }
            sift_pg_base::pg::check_interrupts()?;
        }
        if self.followed == 0 || self.followed.is_power_of_two() {
            self.seen = blk;
        }
        self.followed += 1;
        Ok(())
    }
}

/// The pages of the slab at a block, each one locked until it is dropped: a chain from its last page to its first, or a
/// directory and the chains of its shards. The directories which still drain come after it.
pub(crate) struct SlabWalk<'r> {
    rel: &'r HostRel,
    part_id: u32,
    anchor: u32,
    draining: bool,
    anchors: Links,
    tails: Take<array::IntoIter<u32, SIFT_L0_SHARD_ABS_MAX>>,
    next: u32,
    links: Links,
}

impl<'r> SlabWalk<'r> {
    pub(crate) fn new(rel: &'r HostRel, part_id: u32, anchor: u32) -> Self {
        let tails = [INVALID_BLOCK_NUMBER; SIFT_L0_SHARD_ABS_MAX].into_iter().take(0);
        let (anchors, links) = (Links::default(), Links::default());
        Self { rel, part_id, anchor, draining: true, anchors, tails, next: INVALID_BLOCK_NUMBER, links }
    }

    /// Without the directories which drain.
    pub(crate) fn only_active(self) -> Self {
        Self { draining: false, ..self }
    }

    fn next_page(&mut self) -> Result<Option<SlabPage>, SiftError> {
        if self.next == INVALID_BLOCK_NUMBER
            && let Some(tail) = self.tails.find(|&tail| tail != INVALID_BLOCK_NUMBER)
        {
            (self.next, self.links) = (tail, Links::default());
        }
        if self.next == INVALID_BLOCK_NUMBER {
            return self.next_anchor();
        }
        self.links.follow(self.part_id, self.next)?;
        let page = SlabPage::read(self.rel, self.part_id, self.next)?;
        if page.header.is_dir() {
            return Err(page.damaged(": a directory is linked as a page of a chain"));
        }
        self.next = page.header.link_blk;
        Ok(Some(page))
    }

    fn next_anchor(&mut self) -> Result<Option<SlabPage>, SiftError> {
        let blk = self.anchor;
        if blk == INVALID_BLOCK_NUMBER {
            return Ok(None);
        }
        self.anchors.follow(self.part_id, blk)?;
        let page = SlabPage::read(self.rel, self.part_id, blk)?;
        self.anchor = INVALID_BLOCK_NUMBER;
        if page.header.is_dir() {
            let dir = page.directory()?;
            self.tails = dir.slab_tail.into_iter().take(usize::from(dir.nshards));
            if self.draining {
                self.anchor = dir.draining_slab_blk;
            }
        } else {
            self.links = Links::default();
            self.links.follow(self.part_id, blk)?;
            self.next = page.header.link_blk;
        }
        Ok(Some(page))
    }
}

impl Iterator for SlabWalk<'_> {
    type Item = Result<SlabPage, SiftError>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_page().transpose()
    }
}

/// The last page of every chain with rows in the slab at `anchor`.
pub(crate) fn slab_heads(rel: &HostRel, part_id: u32, anchor: u32) -> Result<Vec<u32>, SiftError> {
    let (mut heads, mut anchors, mut blk) = (Vec::new(), Links::default(), anchor);
    while blk != INVALID_BLOCK_NUMBER {
        anchors.follow(part_id, blk)?;
        let page = SlabPage::read(rel, part_id, blk)?;
        if !page.header.is_dir() {
            heads.push(blk);
            break;
        }
        let dir = page.directory()?;
        drop(page);
        for &tail in &dir.slab_tail[..usize::from(dir.nshards)] {
            if SlabPage::read(rel, part_id, tail)?.header.chain_rows != 0 {
                heads.push(tail);
            }
        }
        blk = dir.draining_slab_blk;
    }
    Ok(heads)
}

/// What the slab at `anchor` holds now.
pub fn slab_stamp(rel: &HostRel, part_id: u32, anchor: u32) -> Result<CChainStamp, SiftError> {
    let mut stamp = CChainStamp::default();
    for page in SlabWalk::new(rel, part_id, anchor) {
        let page = page?;
        page.check()?;
        page.add_to(&mut stamp);
    }
    Ok(stamp)
}

/// What a slab holds, as its page at `head` says.
#[derive(Copy, Clone, Debug)]
pub struct SlabKind {
    pub directory: bool,
    pub refs: bool,
}

impl SlabKind {
    pub fn of(rel: &HostRel, part_id: u32, head: u32) -> Result<Self, SiftError> {
        let page = SlabPage::read(rel, part_id, head)?;
        Ok(Self { directory: page.header.is_dir(), refs: page.holds_refs() })
    }
}

/// How many rows the slab at `head` holds.
pub fn slab_rows(rel: &HostRel, part_id: u32, head: u32) -> Result<u64, SiftError> {
    let mut rows = 0;
    for page in SlabWalk::new(rel, part_id, head) {
        let page = page?;
        page.check()?;
        let header = &page.header;
        if page.blk == head && !header.is_dir() && header.flags & SIFT_L0_SLAB_REV != 0 {
            return Ok(u64::from(header.chain_rows));
        }
        rows += u64::from(header.page_rows);
    }
    Ok(rows)
}

/// The heap references of a slab and the pages they are on, both from the oldest to the newest.
#[derive(Debug)]
pub(crate) struct SlabRefs {
    pub(crate) refs: Vec<CL0HeapRef>,
    pub(crate) pages: Vec<u32>,
}

impl SlabRefs {
    pub(crate) fn read(rel: &HostRel, part_id: u32, head: u32) -> Result<Self, SiftError> {
        let (mut refs, mut pages) = (Vec::new(), Vec::new());
        for page in SlabWalk::new(rel, part_id, head) {
            let page = page?;
            pages.push(page.blk);
            if !page.header.is_dir() {
                check_ref_page(page.bytes()).map_err(|why| page.damaged(&format!(": {why}")))?;
                refs.extend(page.refs()?.rev());
            }
        }
        refs.reverse();
        pages.reverse();
        Ok(Self { refs, pages })
    }

    pub(crate) fn tids(&self) -> Vec<u64> {
        self.refs.iter().map(|r| r.ctid.to_u64()).collect()
    }
}
