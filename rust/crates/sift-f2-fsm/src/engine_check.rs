//! Diagnostics & integrity verification on [`FsmEngine`]: `check`,
//! `stats_fast`, `quarantine_peek`, and `tail_blocker` (`src/core/f2/fsm/check.c`).

use sift_f2_wire::caps::{
    SIFT_COMPAT_FSM_STRUCT_Q, SIFT_ROCOMPAT_FSM_CHAIN, SIFT_ROCOMPAT_FSM_ROOT_V2,
};
use sift_host::{BlockNo, ExtentRange, Host, SiftError, check_interrupts};

use crate::engine::FsmEngine;
use crate::lifecycle::{BlockLifecycleHooks, FsmStats};
use crate::quarantine::quarantine_note;
use crate::slab::slab_free_count;
use crate::slab_reclaim::slabs_idle;
use crate::struct_queue::walk_struct_queue;
use crate::wire::{SIFT_FSM_CLASS_QUEUE, SIFT_FSM_NCLASSES, SiftFsmRootV2, class_blocks};

impl<H: Host, L: BlockLifecycleHooks> FsmEngine<'_, H, L> {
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
            st.class_blocks[k] =
                u64::from(root.meta.class_free_extents[k]) * u64::from(class_blocks(k));
        }
        for s in &root.slabs {
            st.meta_total += u64::from(s.nblocks);
        }
        Ok(st)
    }

    /// Walks every list, quarantine page, structural queue page, and slab chain page,
    /// asserting all Format 2 FSM invariants (`sift_fsm_check`).
    pub fn check(&self) -> Result<FsmStats, SiftError> {
        let meta = self.read_meta()?;
        let root = self.read_root()?;
        let mut st = FsmStats::default();
        let mut all: Vec<ExtentRange> = Vec::new();
        let mut list_pages: Vec<BlockNo> = Vec::new();

        for k in 0..SIFT_FSM_NCLASSES {
            check_interrupts(self.host)?;
            let (entries, pages) = self.walk_list(
                BlockNo::new(root.meta.class_head[k]),
                k as u16,
                meta.high_water.max(16) as usize,
            )?;
            if entries.len() != root.meta.class_free_extents[k] as usize {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Class {k} lists {} extents, the root counts {}.",
                        entries.len(),
                        root.meta.class_free_extents[k]
                    ),
                    detail: String::new(),
                });
            }
            for e in &entries {
                if e.nblocks != class_blocks(k) || e.start < meta.meta_slab_end {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "A free extent of class {k} is {} blocks at block {}.",
                            e.nblocks, e.start
                        ),
                        detail: String::new(),
                    });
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
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The queue lists {} extents, the root counts {}.",
                    queue.len(),
                    root.meta.quarantine_extents
                ),
                detail: String::new(),
            });
        }
        let mut qsummary = SiftFsmRootV2::default();
        for e in &queue {
            st.quarantine_blocks += u64::from(e.nblocks);
            quarantine_note(&mut qsummary, e.fence);
            all.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
        }
        if st.quarantine_blocks != root.meta.quarantine_blocks {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The queue holds {} blocks, the root counts {}.",
                    st.quarantine_blocks, root.meta.quarantine_blocks
                ),
                detail: String::new(),
            });
        }
        if qsummary.quarantine_min_count != root.root_v2.quarantine_min_count
            || qsummary.quarantine_min_safexid != root.root_v2.quarantine_min_safexid
        {
            return Err(SiftError::CorruptIndex {
                msg: "The allocator root disagrees with the quarantine horizons.".to_owned(),
                detail: format!(
                    "expected ({}, {}), root ({}, {})",
                    qsummary.quarantine_min_safexid,
                    qsummary.quarantine_min_count,
                    root.root_v2.quarantine_min_safexid,
                    root.root_v2.quarantine_min_count
                ),
            });
        }

        let (struct_entries, spages) =
            walk_struct_queue(self.host, self.rel, &root, meta.high_water.max(16) as usize)?;
        list_pages.extend(spages);
        for e in &struct_entries {
            all.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
        }
        st.struct_pending_blocks = root.struct_queue.blocks;

        if (meta.common.compat_flags & SIFT_COMPAT_FSM_STRUCT_Q) == 0 {
            return Err(SiftError::CorruptIndex {
                msg: "The structural queue format disagrees with the metapage.".to_owned(),
                detail: String::new(),
            });
        }
        if (meta.common.ro_compat_flags & SIFT_ROCOMPAT_FSM_ROOT_V2) == 0 {
            return Err(SiftError::CorruptIndex {
                msg: "The allocator root version disagrees with the metapage.".to_owned(),
                detail: String::new(),
            });
        }

        let dir = self.load_slab_dir(&root)?;
        let has_chain_flag = (meta.common.ro_compat_flags & SIFT_ROCOMPAT_FSM_CHAIN) != 0;
        if has_chain_flag != (dir.npages() > 1) {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The root names {} chain pages, metapage flag={has_chain_flag}.",
                    dir.npages() - 1
                ),
                detail: String::new(),
            });
        }
        let mut freebits = 0u64;
        for k in 0..dir.total_slabs() {
            let s = dir.slab_at(&root, k);
            freebits += u64::from(slab_free_count(s));
            st.meta_total += u64::from(s.nblocks);
        }
        if freebits != u64::from(root.meta.meta_free_count) {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The slabs have {freebits} free blocks, the root counts {}.",
                    root.meta.meta_free_count
                ),
                detail: String::new(),
            });
        }

        all.sort_by_key(|e| e.start.as_u32());
        for i in 0..all.len() {
            let end = u64::from(all[i].start.as_u32()) + u64::from(all[i].nblocks);
            if end > u64::from(meta.high_water)
                || (i > 0
                    && u64::from(all[i - 1].start.as_u32()) + u64::from(all[i - 1].nblocks)
                        > u64::from(all[i].start.as_u32()))
            {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Free or queued extents overlap or pass the high-water mark at block {}.",
                        all[i].start.as_u32()
                    ),
                    detail: String::new(),
                });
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
        for idle in slabs_idle(&root, BlockNo::new(meta.high_water), false, self.is_index) {
            st.meta_idle += u64::from(idle.nblocks);
        }
        st.quarantine_extents = queue.len() as u32;
        st.pages = (list_pages.len() + dir.npages() - 1) as u32;
        Ok(st)
    }
}
