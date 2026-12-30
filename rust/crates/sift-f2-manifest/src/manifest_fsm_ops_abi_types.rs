//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `EmptyVictim` in `src/core/f2/fsm/slab_reclaim.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CRsEmptyVictim {
    pub start: u32,
    pub nblocks: u32,
    pub owner_blk: u32,
    pub prev_blk: u32,
    pub lone_host: bool,
    pub nslabs_after: u32,
}

/// C-ABI mirror of `SuffixVictim` in `src/core/f2/fsm/slab_reclaim.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CRsSuffixVictim {
    pub start: u32,
    pub old_nblocks: u32,
    pub keep: u32,
    pub owner_blk: u32,
    pub nslabs: u32,
}

/// C-ABI mirror of `HostMovePlan` in `src/core/f2/fsm/slab_reclaim.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CRsHostMovePlan {
    pub owner_blk: u32,
    pub prev_blk: u32,
    pub target_start: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CRsStructDrainEval {
    pub kind: u8,
    pub freshly_fenced: bool,
    pub has_fence: bool,
    pub _pad: u8,
    pub through: u64,
    pub fence_epoch: u64,
    pub fence_lsn: u64,
}

impl From<&CRsHostMovePlan> for sift_f2_fsm::slab_reclaim::HostMovePlan {
    fn from(p: &CRsHostMovePlan) -> Self {
        Self {
            owner_blk: sift_host::BlockNo::new(p.owner_blk),
            prev_blk: sift_host::BlockNo::new(p.prev_blk),
            target_start: sift_host::BlockNo::new(p.target_start),
        }
    }
}
