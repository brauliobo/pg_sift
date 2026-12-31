//! Reads and checks the free space map of a relation (`src/core/f2/fsm/check.c`).

use sift_f2_wire::caps::{SIFT_COMPAT_FSM_STRUCT_Q, SIFT_ROCOMPAT_FSM_CHAIN, SIFT_ROCOMPAT_FSM_ROOT_V2};
use sift_f2_wire::page::{BLCKSZ, SIFT_FSM_BLKNO, SIFT_METAPAGE_BLKNO};
use sift_host::{BlockNo, ExtentRange, Host, RelHandle, SiftError, check_interrupts};

use crate::pages::{FsmListPage, FsmMetaBlock0, FsmRootPage};
use crate::quarantine::quarantine_note;
use crate::slab::{SlabDirectory, slab_free_count};
use crate::slab_reclaim::slabs_idle;
use crate::struct_queue::walk_struct_queue;
use crate::wire::{SIFT_FSM_CLASS_QUEUE, SIFT_FSM_NCLASSES, SiftFsmExtent, SiftFsmRootV2, class_blocks};

/// Statistics returned by `FsmReader::check_with` and `FsmReader::stats_fast` (`SiftFsmStats`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FsmStats {
    pub class_blocks: [u64; SIFT_FSM_NCLASSES],
    pub class_extents: [u32; SIFT_FSM_NCLASSES],
    pub meta_free: u64,
    pub meta_total: u64,
    pub struct_pending_blocks: u64,
    pub meta_idle: u64,
    pub quarantine_blocks: u64,
    pub tail_blocks: u64,
    pub quarantine_extents: u32,
    pub pages: u32,
}

/// The free space map of `rel`.
#[derive(Debug)]
pub struct FsmReader<'a, H: Host> {
    host: &'a H,
    rel: RelHandle,
}

impl<'a, H: Host> FsmReader<'a, H> {
    pub fn new(host: &'a H, rel: RelHandle) -> Self {
        Self { host, rel }
    }

    pub fn read_meta(&self) -> Result<FsmMetaBlock0, SiftError> {
        let mut buf = [0u8; BLCKSZ];
        self.host.read_page(self.rel, SIFT_METAPAGE_BLKNO, &mut buf)?;
        FsmMetaBlock0::decode(&buf)
    }

    pub fn read_root(&self) -> Result<FsmRootPage, SiftError> {
        let mut buf = [0u8; BLCKSZ];
        self.host.read_page(self.rel, SIFT_FSM_BLKNO, &mut buf)?;
        FsmRootPage::decode(&buf)
    }

    fn read_list_page(&self, blk: BlockNo, expected_class: u16) -> Result<FsmListPage, SiftError> {
        let mut buf = [0u8; BLCKSZ];
        self.host.read_page(self.rel, blk.as_u32(), &mut buf)?;
        FsmListPage::decode(&buf, expected_class)
    }

    pub fn load_slab_dir(&self, root: &FsmRootPage) -> Result<SlabDirectory, SiftError> {
        let hw = self.read_meta()?.high_water;
        self.load_slab_dir_with_hw(root, hw)
    }

    fn load_slab_dir_with_hw(&self, root: &FsmRootPage, high_water: u32) -> Result<SlabDirectory, SiftError> {
        SlabDirectory::load(self.host, self.rel, root, high_water.max(16) as usize)
    }

    fn walk_list(
        &self,
        head: BlockNo,
        size_class: u16,
        max_pages: usize,
    ) -> Result<(Vec<SiftFsmExtent>, Vec<BlockNo>), SiftError> {
        let mut out = Vec::new();
        let mut pages = Vec::new();
        let mut cur = head;
        while cur.is_valid() {
            if pages.len() >= max_pages {
                return Err(
                    SiftError::corrupt_index("An allocator list loops.").with_detail(format!("class {size_class}"))
                );
            }
            let list = self.read_list_page(cur, size_class)?;
            out.extend_from_slice(&list.entries);
            pages.push(cur);
            cur = BlockNo::new(list.next_blk);
        }
        Ok((out, pages))
    }

    /// O(1) fast statistics from Block 1 (`sift_fsm_stats_fast`).
    pub fn stats_fast(&self) -> Result<FsmStats, SiftError> {
        let root = self.read_root()?;
        let mut st = FsmStats {
            quarantine_blocks: root.meta.quarantine_blocks,
            struct_pending_blocks: root.struct_queue.blocks,
            quarantine_extents: root.meta.quarantine_extents,
            meta_free: u64::from(root.meta.meta_free_count),
            ..FsmStats::default()
        };
        for k in 0..SIFT_FSM_NCLASSES {
            st.class_extents[k] = root.meta.class_free_extents[k];
            st.class_blocks[k] = u64::from(root.meta.class_free_extents[k]) * u64::from(class_blocks(k));
        }
        for s in &root.slabs {
            st.meta_total += u64::from(s.nblocks);
        }
        Ok(st)
    }

    /// Walks every list, quarantine page, structural queue page and slab chain page against caller-locked snapshots of
    /// Block 0 and Block 1, asserting all Format 2 FSM invariants (`sift_fsm_check`).
    pub fn check_with(&self, meta: &FsmMetaBlock0, root: &FsmRootPage) -> Result<FsmStats, SiftError> {
        let mut st = FsmStats::default();
        let mut all: Vec<ExtentRange> = Vec::new();
        let mut list_pages: Vec<BlockNo> = Vec::new();

        for k in 0..SIFT_FSM_NCLASSES {
            check_interrupts(self.host)?;
            let (entries, pages) =
                self.walk_list(BlockNo::new(root.meta.class_head[k]), k as u16, meta.high_water.max(16) as usize)?;
            if entries.len() != root.meta.class_free_extents[k] as usize {
                return Err(SiftError::corrupt_index(format!(
                    "Class {k} lists {} extents, the root counts {}.",
                    entries.len(),
                    root.meta.class_free_extents[k]
                )));
            }
            for e in &entries {
                if e.nblocks != class_blocks(k) || e.start < meta.meta_slab_end {
                    return Err(SiftError::corrupt_index(format!(
                        "A free extent of class {k} is {} blocks at block {}.",
                        e.nblocks, e.start
                    )));
                }
                st.class_blocks[k] += u64::from(e.nblocks);
                all.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
            }
            st.class_extents[k] = entries.len() as u32;
            list_pages.extend(pages);
        }

        let (queue, qpages) = self.walk_list(
            BlockNo::new(root.meta.quarantine_head),
            SIFT_FSM_CLASS_QUEUE,
            meta.high_water.max(16) as usize,
        )?;
        list_pages.extend(qpages);
        if queue.len() != root.meta.quarantine_extents as usize {
            return Err(SiftError::corrupt_index(format!(
                "The queue lists {} extents, the root counts {}.",
                queue.len(),
                root.meta.quarantine_extents
            )));
        }
        let mut qsummary = SiftFsmRootV2::default();
        for e in &queue {
            st.quarantine_blocks += u64::from(e.nblocks);
            quarantine_note(&mut qsummary, e.fence);
            all.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
        }
        if st.quarantine_blocks != root.meta.quarantine_blocks {
            return Err(SiftError::corrupt_index(format!(
                "The queue holds {} blocks, the root counts {}.",
                st.quarantine_blocks, root.meta.quarantine_blocks
            )));
        }
        if qsummary.quarantine_min_count != root.root_v2.quarantine_min_count
            || qsummary.quarantine_min_safexid != root.root_v2.quarantine_min_safexid
        {
            return Err(SiftError::corrupt_index("The allocator root disagrees with the quarantine horizons.")
                .with_detail(format!(
                    "expected ({}, {}), root ({}, {})",
                    qsummary.quarantine_min_safexid,
                    qsummary.quarantine_min_count,
                    root.root_v2.quarantine_min_safexid,
                    root.root_v2.quarantine_min_count
                )));
        }

        let (struct_entries, spages) = walk_struct_queue(self.host, self.rel, root, meta.high_water.max(16) as usize)?;
        list_pages.extend(spages);
        for e in &struct_entries {
            all.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
        }
        st.struct_pending_blocks = root.struct_queue.blocks;

        if (meta.common.compat_flags & SIFT_COMPAT_FSM_STRUCT_Q) == 0 {
            return Err(SiftError::corrupt_index("The structural queue format disagrees with the metapage."));
        }
        if (meta.common.ro_compat_flags & SIFT_ROCOMPAT_FSM_ROOT_V2) == 0 {
            return Err(SiftError::corrupt_index("The allocator root version disagrees with the metapage."));
        }

        let dir = self.load_slab_dir_with_hw(root, meta.high_water)?;
        let has_chain_flag = (meta.common.ro_compat_flags & SIFT_ROCOMPAT_FSM_CHAIN) != 0;
        if has_chain_flag != (dir.npages() > 1) {
            return Err(SiftError::corrupt_index(format!(
                "The root names {} chain pages, metapage flag={has_chain_flag}.",
                dir.npages() - 1
            )));
        }
        let mut freebits = 0u64;
        for k in 0..dir.total_slabs() {
            let s = dir.slab_at(root, k);
            freebits += u64::from(slab_free_count(s));
            st.meta_total += u64::from(s.nblocks);
        }
        if freebits != u64::from(root.meta.meta_free_count) {
            return Err(SiftError::corrupt_index(format!(
                "The slabs have {freebits} free blocks, the root counts {}.",
                root.meta.meta_free_count
            )));
        }

        sift_host::sort::sort_by_key(&mut all[..], |e| e.start.as_u32());
        for i in 0..all.len() {
            let end = u64::from(all[i].start.as_u32()) + u64::from(all[i].nblocks);
            if end > u64::from(meta.high_water)
                || (i > 0
                    && u64::from(all[i - 1].start.as_u32()) + u64::from(all[i - 1].nblocks)
                        > u64::from(all[i].start.as_u32()))
            {
                return Err(SiftError::corrupt_index(format!(
                    "Free or queued extents overlap or pass the high-water mark at block {}.",
                    all[i].start.as_u32()
                )));
            }
        }
        let mut tail_end = meta.high_water;
        for e in all.iter().rev() {
            if e.start.as_u32() + e.nblocks == tail_end {
                st.tail_blocks += u64::from(e.nblocks);
                tail_end = e.start.as_u32();
            } else {
                break;
            }
        }
        st.meta_free = freebits;
        for idle in slabs_idle(root, BlockNo::new(meta.high_water), false, true) {
            st.meta_idle += u64::from(idle.nblocks);
        }
        st.quarantine_extents = queue.len() as u32;
        st.pages = (list_pages.len() + dir.npages() - 1) as u32;
        Ok(st)
    }
}
