use crate::f2::manifest::fsm::rt_release::release;
use crate::f2::storage::l0::ops::pg::calls::next_fxid;
use crate::f2::storage::l0::ops::shard_dir::walk::SlabWalk;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftExtent;
use sift_abi::handles::SiftL0GroupCommit;
use sift_host::SiftError;
const RELEASE_PAGES: usize = 128;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CL0Totals {
    pub rows: u64,
    pub pages: u32,
}
pub use crate::f2::storage::l0::uniq::CL0ShardDirData;
const _: () = assert!(core::mem::size_of::<CL0Totals>() == 16);
use crate::f2::storage::build::hooks::sift_f2d_l0_gc_init;
/* ---- 1. l0/group_commit.c ---- */
pub extern "C" fn sift_l0_gc_init(gc: &mut SiftL0GroupCommit) {
    unsafe { sift_f2d_l0_gc_init(core::ptr::from_mut(gc).cast()) };
}
/* ---- 2. l0/shard_retire.c ---- */
/// Gives the pages of the slab at `anchor` back, with those of the directories which drain if `draining`.
pub(crate) fn dir_release(rel: &HostRel, part_id: u32, anchor: u32, draining: bool) -> Result<(), SiftError> {
    let walk = SlabWalk::new(rel, part_id, anchor);
    let mut walk = if draining { walk } else { walk.only_active() }.map(|page| page.map(|page| page.blk));
    loop {
        let blocks = walk.by_ref().take(RELEASE_PAGES).collect::<Result<Vec<_>, _>>()?;
        if blocks.is_empty() {
            return Ok(());
        }
        release_pages(rel, &blocks)?;
    }
}

pub(crate) fn release_pages(rel: &HostRel, blocks: &[u32]) -> Result<(), SiftError> {
    let pages: Vec<_> = blocks.iter().map(|&start| CSiftExtent { start, nblocks: 1 }).collect();
    release(rel, &pages, next_fxid())
}
