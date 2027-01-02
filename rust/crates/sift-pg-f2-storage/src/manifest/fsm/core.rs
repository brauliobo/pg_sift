use crate::manifest::{CSiftExtent, CSiftTailCoarse};
use sift_f2_fsm::coalesce::{self, coalesce_extents, cut_into_classes};
use sift_f2_fsm::pages::FsmRootPage;
use sift_f2_fsm::quarantine::{TailCoarse, tail_enough};
use sift_f2_fsm::wire::{SIFT_FSM_NCLASSES, SiftFsmExtent, class_floor};
use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, ExtentRange, SiftError};

pub fn sift_fsm_class_floor(nblocks: u64) -> usize {
    class_floor(nblocks.max(1))
}

pub fn sift_fsm_build_root(page: &mut [u8; BLCKSZ], slab_start: u32) -> Result<(), SiftError> {
    FsmRootPage::build_initial(BlockNo::new(slab_start)).encode_into(page, true).map(|_| ())
}

pub extern "C" fn sift_fsm_tail_enough(blocks: u64, total: u32, relocated: bool) -> bool {
    tail_enough(blocks, total, relocated)
}

pub(crate) fn tail_coarse(c: &CSiftTailCoarse) -> TailCoarse {
    TailCoarse {
        reusable: c.reusable,
        quarantine: c.quarantine,
        meta_free: c.meta_free,
        struct_pending: c.struct_pending,
        beyond_hw: c.beyond_hw,
        total: c.total,
    }
}

pub extern "C" fn sift_fsm_tail_coarse_eligible(coarse: Option<&CSiftTailCoarse>, hw: u32, relocated: bool) -> bool {
    coarse.is_some_and(|coarse| tail_coarse(coarse).eligible(hw, relocated))
}

pub(crate) fn ranges(extents: &[CSiftExtent]) -> Result<Vec<ExtentRange>, SiftError> {
    extents.iter().map(|e| ExtentRange::new(BlockNo::new(e.start), e.nblocks)).collect()
}

/// Checks that released extents are ranges of blocks and do not overlap.
pub fn release_guard_check_batch(extents: &[CSiftExtent]) -> Result<Vec<ExtentRange>, SiftError> {
    let range = |e: &CSiftExtent| {
        let bad = || {
            SiftError::corrupt_index(format!(
                "A release of {} blocks at block {} is not a range of blocks that can be freed.",
                e.nblocks, e.start
            ))
        };
        if e.nblocks == 0 {
            return Err(bad());
        }
        ExtentRange::new(BlockNo::new(e.start), e.nblocks).map_err(|_| bad())
    };
    let ranges = extents.iter().map(range).collect::<Result<Vec<_>, _>>()?;
    coalesce::release_guard_check_batch(&ranges)?;
    Ok(ranges)
}

/// Joins neighboring extents and cuts them into the sizes of the free lists.
pub fn coalesce_into_classes(extents: &[SiftFsmExtent]) -> Result<[Vec<SiftFsmExtent>; SIFT_FSM_NCLASSES], SiftError> {
    let mut by_class: [Vec<SiftFsmExtent>; SIFT_FSM_NCLASSES] = core::array::from_fn(|_| Vec::new());
    let listed = extents.iter().filter(|e| e.nblocks > 0);
    let ranges = listed.map(|e| ExtentRange::new(BlockNo::new(e.start), e.nblocks)).collect::<Result<Vec<_>, _>>()?;
    for run in coalesce_extents(ranges)? {
        for (cls, piece) in cut_into_classes(run) {
            by_class[cls].push(SiftFsmExtent { start: piece.start.as_u32(), nblocks: 1 << cls, fence: 0 });
        }
    }
    Ok(by_class)
}
