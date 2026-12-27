//! Sharded L0 Slab Chains (`L0SD`), `FsmL0Store` adapter over `FsmEngine` + `XlogGuard`,
//! lock-striped `L0GroupCommit` batching, directory scan, and two-phase CoW flush/retire
//! matching `src/col/f2/l0/{shard_dir,shard_retire,group_commit}.{h,c}`.

use std::sync::atomic::{AtomicU64, Ordering};

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons};
use sift_f2_wire::page::BLCKSZ;
use sift_host::{AllocatedExtent, Host, RelHandle, SiftError};

/// Storage adapter connecting `L0ShardDir` to `FsmEngine` + `XlogGuard` + `BlockLifecycleHooks`.
#[derive(Debug)]
pub struct FsmL0Store<'a, H: Host, L: BlockLifecycleHooks> {
    pub fsm: &'a FsmEngine<'a, H, L>,
    pub host: &'a H,
    pub lifecycle: &'a L,
    pub rel: RelHandle,
    pub part_id: u32,
    pub horizons: FsmHorizons,
    next_gen: AtomicU64,
}

impl<'a, H: Host, L: BlockLifecycleHooks> FsmL0Store<'a, H, L> {
    pub fn new(
        fsm: &'a FsmEngine<'a, H, L>,
        host: &'a H,
        lifecycle: &'a L,
        rel: RelHandle,
        part_id: u32,
        horizons: FsmHorizons,
    ) -> Self {
        Self {
            fsm,
            host,
            lifecycle,
            rel,
            part_id,
            horizons,
            next_gen: AtomicU64::new(1),
        }
    }

    pub(crate) fn next_gen(&self) -> u64 {
        self.next_gen.fetch_add(1, Ordering::Relaxed)
    }

    pub fn alloc_page(&self) -> Result<(AllocatedExtent, u64), SiftError> {
        let ext = self.fsm.alloc_meta_page(&self.horizons)?;
        Ok((ext, self.next_gen()))
    }

    pub fn read_page(&self, blk: u32) -> Result<[u8; BLCKSZ], SiftError> {
        let mut buf = [0u8; BLCKSZ];
        self.host.read_page(self.rel, blk, &mut buf)?;
        Ok(buf)
    }
}
