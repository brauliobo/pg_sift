use crate::abi::agg::CSiftHugeBytes;
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::common::agg_col_class;
use crate::consts::{SAGG_C_BOOL, SAGG_C_I32, SAGG_C_I64, SAGG_COUNT_DISTINCT, SIFT_AGG_MAX_DERIVE};
use crate::filter::pivot::CSiftFilterMasks;
use crate::group::compact::CompactGroups;
use crate::group::fast::{CSiftInlineKey16, CSiftWideBatch};
use crate::group::lock::{CSiftLockSet, CSiftPackSpec};
use crate::shared::exec::CSiftAggBudget;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::acc::Acc;
use sift_abi::handles::SiftCompact;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_vec::{VEC_LEN, VEC_WORDS};
pub const SIFT_FUSED_MAX_ARMS: usize = 64;
pub const SIFT_AGG_MAX_FILTERS: usize = 64;
pub use sift_pg_base::abi::agg_types::SIFT_SEL_SLACK;
pub type SiftAggDistPutFn = unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void, u32);
pub type SiftAggDistFusedPutFn = unsafe extern "C" fn(*mut c_void, u32, u32, *const CSiftAggSlot64, u64, u64);
pub use crate::abi::vec::CSiftRadixShape;
/// C-ABI mirror of `SiftMemTracker` (`src/core/memtrack.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftMemTracker {
    pub name: *const c_char,
    pub root_cx: *mut HostMemCtx,
    pub cls: u32,
    pub budget: usize,
    pub soft_limit: usize,
    pub hard_limit: usize,
    pub peak_bytes: usize,
    pub checks: u64,
    pub sample_mask: u32,
    pub sample_cnt: u32,
    pub last_used: usize,
    pub admitted_bytes: usize,
    pub admit_denied: bool,
    pub owns_cx: bool,
    pub parent: *mut CSiftMemTracker,
    pub base: usize,
}
pub use crate::abi::agg::CSiftTextArena;
pub use crate::abi::vec::CSiftBytes;
#[repr(C)]
#[derive(Debug)]
pub(crate) struct DictSlot {
    pub(crate) seen: Option<crate::leaf::dist::DictCounter>,
    pub mixed: bool,
    pub direct: bool,
    pub direct_n: u64,
}
/// C-ABI mirror of `AggCodeSlot` (`src/agg/gen/gen.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggCodeSlot {
    pub slot: *mut CSiftAggSlot64,
    pub hash: u64,
}
/// C-ABI mirror of `AggDistState` (`src/agg/gen/gen.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CAggDistState {
    pub phase: u32,
    pub(crate) dist: Option<crate::leaf::dist::DistinctCounter>,
    pub(crate) dict: *mut DictSlot,
    pub flat: *mut *mut c_void,
    pub flat_moved: *mut bool,
    pub gflat: *mut *mut c_void,
    pub tier: *mut u32,
    pub dpairs: *mut *mut c_void,
    pub tiered: *mut *mut c_void,
    pub fused: *mut *mut c_void,
    pub(crate) fused_spill: *mut Option<crate::leaf::dist::FusedSpill>,
    pub fused_moved: *mut bool,
}
sift_pg_base::from_zeros!(CAggDistState);
/// C-ABI mirror of `AggSet` (`src/agg/gen/gen.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CAggSet {
    pub owner: *mut CSiftAggGroup,
    pub mask: u32,
    pub nk: c_int,
    pub kidx: [c_int; SIFT_AGG_MAX_KEYS],
    pub wide: bool,
    pub packed: bool,
    pub pack: CSiftPackSpec,
    pub ht: CSiftSaltedHT,
    pub tlht: *mut c_void,
    pub tlht_bucket: u32,
    pub plain: *mut Acc,
    pub plain_row: bool,
    pub emit_at: u64,
    pub emitted: bool,
    pub shape: CSiftRadixShape,
    pub spill: *mut c_void,
    pub dstate: CAggDistState,
    pub it: *mut c_void,
    pub out: *const CSiftSaltedHT,
    cmp: *mut SiftCompact,
    pub cmp_off: bool,
    pub lock: CSiftLockSet,
    pub frozen: bool,
    pub last_ng: u16,
    pub last_n: u16,
    pub gid_skip: u8,
}
impl CAggSet {
    pub const fn is_compact(&self) -> bool {
        !self.cmp.is_null()
    }
    /// The compact table that the set has until something comes that it cannot hold.
    pub fn compact(&self) -> Option<&CompactGroups> {
        // SAFETY: `own_compact` was promised a table that this set owns.
        unsafe { self.cmp.cast::<CompactGroups>().as_ref() }
    }
    pub fn compact_mut(&mut self) -> Option<&mut CompactGroups> {
        // SAFETY: as in `compact`.
        unsafe { self.cmp.cast::<CompactGroups>().as_mut() }
    }
    /// # Safety
    /// `groups` is NULL or a table that nothing else refers to; it lives until [`take_compact`](Self::take_compact).
    pub(super) const unsafe fn own_compact(&mut self, groups: *mut CompactGroups) {
        self.cmp = groups.cast();
    }
    pub(super) const fn take_compact(&mut self) -> *mut CompactGroups {
        core::mem::replace(&mut self.cmp, ptr::null_mut()).cast()
    }
}
/// C-ABI mirror of `AggDistBatch` (`src/agg/gen/gen.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggDistBatch {
    pub gid: [u32; VEC_LEN],
    pub val: [u64; VEC_LEN],
    pub row: [u16; VEC_LEN],
}
/// C-ABI mirror of `AggFusedGroup` (`src/agg/gen/gen.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggFusedGroup {
    pub narms: c_int,
    pub aggs: [c_int; SIFT_FUSED_MAX_ARMS],
    pub dslots: [u32; SIFT_FUSED_MAX_ARMS],
    pub unfiltered_mask: u64,
    pub fclause_mask: u64,
    pub clause_arms: [u64; SIFT_AGG_MAX_FILTERS],
    pub multi_vec: bool,
}
/// C-ABI mirror of `SiftAggGroup` (`src/agg/gen/gen.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggGroup {
    pub spec: *const CSiftAggSpec,
    pub gkeys: *mut c_void,
    pub codes_in_flight: bool,
    pub merge_cells: bool,
    pub cx: *mut HostMemCtx,
    nsets: c_int,
    set: *mut CAggSet,
    pub fold: c_int,
    pub fold_off: bool,
    pub fold_owed: bool,
    pub cur: c_int,
    pub stride: u32,
    pub off: *mut u32,
    pub dist_off: u32,
    ndist: c_int,
    dagg: *mut c_int,
    pub dvalued: *mut u64,
    pub dvalued_words: u32,
    pub dist_only: bool,
    pub dist_count_pieces: u64,
    pub dist_done: bool,
    pub dslot: *mut c_int,
    nfused: c_int,
    fused_plan: *mut CAggFusedGroup,
    pub dfused: *mut c_int,
    pub dfused_arm: *mut c_int,
    pub dist_budget: u64,
    pub dist_peak_bytes: u64,
    pub dist_spill_puts: u64,
    pub dist_spill_bytes: u64,
    pub dist_spill_parts: u64,
    pub peak_bytes: u64,
    pub budget: u64,
    pub local_budget: CSiftAggBudget,
    pub exec_budget: *mut CSiftAggBudget,
    pub tracked_group: u64,
    pub tracked_dist: u64,
    pub mt: CSiftMemTracker,
    pub desc: *mut sift_abi::PgTupleDesc,
    pub spilled: bool,
    pub may_overflow: bool,
    pub spill_overflow: bool,
    pub merge_raises: bool,
    pub used_twolevel: bool,
    pub own_recs: bool,
    pub kbuf: CSiftHugeBytes,
    pub wb: CSiftWideBatch,
    pub dkey: CSiftBytes,
    pub dist_put: Option<SiftAggDistPutFn>,
    pub dist_arg: *mut c_void,
    pub dist_fused_put: Option<SiftAggDistFusedPutFn>,
    pub pkey: CSiftBytes,
    pub nfilters: c_int,
    pub clause: *mut crate::filter::eval::CSiftClause,
    pub fmasks: *mut CSiftFilterMasks,
    pub filter_cached: bool,
    pub filter_sliced: bool,
    pub filter_n_raw: u16,
    pub filter_mask: [u64; VEC_WORDS],
    pub filter_all_true: u64,
    pub filters_active: bool,
    pub dclause: [u64; SIFT_AGG_MAX_DERIVE],
    pub sel: [u16; VEC_LEN + SIFT_SEL_SLACK],
    pub hash: [u64; VEC_LEN],
    pub ikey: [CSiftInlineKey16; VEC_LEN],
    pub slots: [*mut CSiftAggSlot64; VEC_LEN],
    pub dbatch: *mut CAggDistBatch,
    pub code_slots: *mut CAggCodeSlot,
    pub code_epoch: *mut u32,
    pub code_cap: u32,
    pub code_epoch_cur: u32,
    pub tx: CSiftTextArena,
    pub r#gen: *mut crate::generic::eval::CAggGen,
    pub bulk: *mut c_void,
    pub frozen: bool,
    pub rows: *mut c_void,
    pub row_prepare: *const c_void,
    pub row_prepare_arg: *mut c_void,
}
impl CSiftAggGroup {
    #[inline]
    pub const fn nsets(&self) -> c_int {
        self.nsets
    }
    /// The grouping sets.
    #[inline]
    pub fn sets(&self) -> &[CAggSet] {
        // SAFETY: `own_sets` got the array.
        unsafe { opt_slice(self.set, self.nsets.max(0) as usize) }
    }
    #[inline]
    pub fn sets_mut(&mut self) -> &mut [CAggSet] {
        // SAFETY: as in `sets`, and the group is borrowed for writing.
        unsafe { opt_slice_mut(self.set, self.nsets.max(0) as usize) }
    }
    /// The address of a set, for a writer that uses the group beside it. Valid as long as the group.
    #[inline]
    pub const fn set_ptr(&self, at: usize) -> *mut CAggSet {
        self.set.wrapping_add(at)
    }
    /// # Safety
    /// `set` has `n` initialized sets that live as long as the group and belong to it alone.
    pub const unsafe fn own_sets(&mut self, set: *mut CAggSet, n: c_int) {
        (self.set, self.nsets) = (set, n);
    }
    #[inline]
    pub const fn ndist(&self) -> c_int {
        self.ndist
    }
    /// The aggregate of each distinct slot.
    #[inline]
    pub fn daggs(&self) -> &[c_int] {
        // SAFETY: `own_daggs` got the array.
        unsafe { opt_slice(self.dagg, self.ndist.max(0) as usize) }
    }
    /// # Safety
    /// `dagg` has `n` initialized values that live as long as the group and belong to it alone.
    pub const unsafe fn own_daggs(&mut self, dagg: *mut c_int, n: c_int) {
        (self.dagg, self.ndist) = (dagg, n);
    }
    #[inline]
    pub const fn nfused(&self) -> c_int {
        self.nfused
    }

    /// # Safety
    /// The separately allocated plan must remain live and immutable for the batch.
    pub(super) unsafe fn with_fused_group<T>(
        &mut self,
        f: i32,
        run: impl FnOnce(&mut Self, &CAggFusedGroup) -> T,
    ) -> T {
        let plan = self.fused_plan;
        unsafe { run(self, &*plan.add(f as usize)) }
    }
    /// The groups of distinct counts that share a column.
    #[inline]
    pub fn fused_groups(&self) -> &[CAggFusedGroup] {
        // SAFETY: `own_fused_groups` got the array.
        unsafe { opt_slice(self.fused_plan, self.nfused.max(0) as usize) }
    }
    /// # Safety
    /// `plan` has `n` initialized values that live as long as the group and belong to it alone.
    pub const unsafe fn own_fused_groups(&mut self, plan: *mut CAggFusedGroup, n: c_int) {
        (self.fused_plan, self.nfused) = (plan, n);
    }
}
#[inline]
pub const fn group_dist_tiers(g: &CSiftAggGroup) -> bool {
    !g.dist_done && g.dist_count_pieces == 0
}
#[inline]
pub fn call_fusable(a: &CSiftAggCall) -> bool {
    let cls = agg_col_class(a.arg.typid, a.arg.scale);
    a.kind == SAGG_COUNT_DISTINCT && a.nxcols == 0 && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL)
}
