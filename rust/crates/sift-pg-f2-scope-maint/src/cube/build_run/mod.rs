use crate::cube::abi::{RustScopeBuild, Section};
use crate::f2::cube::abi::{
    KeyAccC, NodeRecC, SIFT_MEM_POOL_MAX_INLINE, SIFT_SCOPE_POOL_INLINE, SIFT_SCOPE_SPILL_BLK, SIFT_SCOPE_SPILL_SLOTS,
    SIFT_SCOPE_TOPK_CAP, SIFT_SMETA_CLUSTERED, SIFT_SMETA_ENTITY_MONTH, SiftBuildSpecSnapC, SiftBuildViewC,
    SiftMonthMapAccC, SiftScopeCubeAccC, SiftScopeDayEntryC, SiftScopeDayTableC, SiftScopeLeafAggC,
    SiftScopeMonthEntryC, SiftScopeMonthTableC, SiftScopeNewestC, SiftScopePoolBudgetC, SiftScopePoolC,
    SiftScopeShapeC, SiftTopKHeapC, SiftTopKOrderC, sift_f2a_allocset_exact_create, sift_f2a_bld_mem_used,
    sift_f2a_bld_phase_visit, sift_f2a_bld_progress_phase, sift_f2a_bld_register_run_cb, sift_f2a_bld_run_init_pg,
    sift_f2a_bld_scope_pool_inline_limit, sift_f2a_bld_spec_snap, sift_f2a_mcxt_delete, sift_f2a_mcxt_mem_allocated,
    sift_f2a_mcxt_reset, sift_f2a_mcxt_reset_release, sift_f2a_progress_build_count, sift_f2a_temp_file_limit,
};
use crate::f2::cube::build_end::{sift_rs_f2a_sbld_emit, sift_rs_f2a_sbld_l2_from_nodes};
use crate::f2::cube::build_l1::{
    sift_rs_f2a_sbld_encode_l1_node, sift_rs_f2a_sbld_fold_l1_to_l2, sift_sbld_release_open_l1,
    sift_sbld_release_written,
};
use crate::f2::cube::build_time::sift_rs_f2a_sbld_time_cut;
use crate::f2::cube::common::{em_min_rows, try_regrow_in};
use crate::f2::cube::cube::{
    scube_init_group_inner, sift_rs_f2a_scube_merge, sift_rs_f2a_smonth_merge_cube, sift_smonth_init,
};
use crate::f2::cube::cubewire::{sift_rs_f2a_scube_dump, sift_rs_f2a_scube_undump};
use crate::f2::cube::dayblock::sift_sday_init;
use crate::f2::cube::ent_month::{sift_em_set_shard, sift_em_share, sift_rs_f2a_em_begin};
use crate::f2::cube::ent_month_part::sift_em_live;
use crate::f2::cube::evict::{
    BLCKSZ, ST_BETWEEN_GRANULES, ST_PEAK_LIVE, ST_RUNS, ST_SPLIT_GRANULES, bld_spec, bld_view, sbld_hard_cap,
    sbld_l1_meas_only, sbld_l1_shape, sbld_node_at, sbld_track_pcontrib, sift_rs_f2a_sbld_drop_l2_run,
    sift_rs_f2a_sbld_ensure_excl, sift_rs_f2a_sbld_evict_if_over, sift_rs_f2a_sbld_measure,
    sift_rs_f2a_sbld_over_budget, sift_rs_f2a_sbld_room, sift_rs_f2a_sbld_unspill, step_note,
};
use crate::f2::cube::heap::sift_topk_offer_excl;
use crate::f2::cube::mpost::sift_rs_f2a_mpost_init;
use crate::f2::cube::pairmap::spm_key_of_res;
use crate::f2::cube::palloc_in;
use crate::f2::cube::part_contrib::sift_rs_f2a_sbld_pcontrib_flush_key;
use crate::f2::cube::pool::{
    sift_rs_f2a_scpool_append_section, sift_rs_f2a_scpool_init_blk, sift_rs_f2a_scpool_init_entries,
    sift_scpool_attach_budget, sift_scpool_close, sift_scpool_read_slots, sift_scpool_section,
};
use crate::f2::cube::route::sift_rs_f2a_homes_init;
use crate::f2::cube::topk::sift_rs_f2a_mmap_add;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_pg_base::zero::FromZeros;
const KEYS_INIT: u32 = 64;
const RUN_POOL_BLK: u32 = 32 * 1024;
const RING_ADAPT_KEYS: u32 = 16;
const RING_BIG_KEY_ROWS: u64 = 2000;
const RING_DEPTH_EXTRA: u32 = 12;
const SIFT_SCOPE_POOL_INLINE_MAX: u64 = 32 << 20;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct RawHead {
    ord: u32,
    len: u32,
}
sift_pg_f2_storage::records! { RawHead { ord, len } }
#[repr(C)]
#[derive(Copy, Clone)]
struct RawKey {
    member_total: u64,
    spill_file: i32,
    spill_pad: i32,
    spill_off: i64,
    narrivals: u32,
    spill_arrival: u32,
    nnodes: u32,
    has_null_time: u8,
    l2_from_l1: u8,
    has_excl: u8,
    pad0: u8,
}
sift_pg_base::from_zeros!(RawKey);
sift_pg_f2_storage::records! { RawKey {member_total,spill_file,spill_pad,spill_off,narrivals,spill_arrival,nnodes,has_null_time,l2_from_l1,has_excl,pad0} }
#[derive(Debug)]
pub struct RawCursors {
    sec: Section<'static>,
    off: Vec<u64>,
    end: Vec<u64>,
    head: Vec<RawHead>,
    heap: sift_f2_cube::run_merge::RunMergeHeap,
}
#[derive(Debug)]
pub struct SiftSbldRawIterState {
    owner: *mut sift_abi::handles::SiftRsOwned,
    c: RawCursors,
}
struct RawRd {
    p: *const u8,
    end: *const u8,
}
#[inline]
fn sbld_pool_limit(v: &SiftBuildViewC, sp: &SiftBuildSpecSnapC) -> u64 {
    unsafe {
        let tfl = sift_f2a_temp_file_limit();
        let def = if tfl == 0 { (*v.budget) as u64 } else { ((*v.room) / 8) as u64 }.max(BLCKSZ as u64);
        if tfl != 0 && sp.pool_limit > 0 { sp.pool_limit.min(def).max(BLCKSZ as u64) } else { def }
    }
}
#[inline]
fn sbld_merge_pool_limit(v: &SiftBuildViewC, sp: &SiftBuildSpecSnapC) -> u64 {
    unsafe { sbld_pool_limit(v, sp).max(*v.budget as u64) }
}
#[inline]
fn merge_fan_in(v: &SiftBuildViewC, sp: &SiftBuildSpecSnapC) -> u32 {
    let lim = sbld_merge_pool_limit(v, sp);
    sift_scpool_read_slots(lim, RUN_POOL_BLK).max(2)
}
unsafe fn raw_pool_init(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    p: &mut SiftScopePoolC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pool_limit = sbld_pool_limit(v, sp);
        let fan = merge_fan_in(v, sp);
        let st = sift_rs_f2a_scpool_init_blk(p, sift_pg_base::pg::context(v.run_cx), pool_limit, RUN_POOL_BLK, fan);
        if st.is_ok() {
            sift_scpool_attach_budget(p, *v.pool_budget_ptr);
        }
        st
    }
}
#[inline]
unsafe fn raw_pool_at<'a>(v: &SiftBuildViewC, idx: u32) -> &'a mut SiftScopePoolC {
    unsafe { if idx == 0 { &mut *v.raw0 } else { &mut *v.raw1 } }
}
pub unsafe fn sift_rs_f2a_sbld_state_begin(b: &mut RustScopeBuild) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (v, sp) = {
            let v = bld_view(b);
            let sp = bld_spec(&v);
            (v, sp)
        };
        {
            let used = sift_f2a_bld_mem_used(b);
            let room = sift_rs_f2a_sbld_room(b, used);
            *v.room = room;
            *v.env_cap = room;
            *v.acc_limit = room / 2;
            *v.acc_room = room / 2;
            *v.local_pool_budget =
                SiftScopePoolBudgetC { used: 0, peak: 0, limit: room as u64, live_cx: ptr::null_mut() };
            let pb = if !sp.pool_budget.is_null() { sp.pool_budget } else { v.local_pool_budget };
            *v.pool_budget_ptr = pb;
            if (&*pb).live_cx.is_null() {
                (&mut *pb).live_cx = v.mcxt;
            }
        }
        let pool_limit = sbld_pool_limit(&v, &sp);
        sift_rs_f2a_scpool_init_blk(
            &mut *v.l0pool,
            sift_pg_base::pg::context(v.run_cx),
            pool_limit,
            SIFT_SCOPE_SPILL_BLK,
            1,
        )?;
        sift_rs_f2a_scpool_init_entries(&mut *v.entries_pool, sift_pg_base::pg::context(v.run_cx))?;
        if sift_f2a_temp_file_limit() == 0 {
            (&mut *v.entries_pool).limit = (*v.budget as u64).max((&*v.entries_pool).limit);
        }
        sift_rs_f2a_scpool_init_blk(
            &mut *v.l1pool,
            sift_pg_base::pg::context(v.run_cx),
            pool_limit,
            SIFT_SCOPE_SPILL_BLK,
            SIFT_SCOPE_SPILL_SLOTS,
        )?;
        {
            let pb = *v.pool_budget_ptr;
            sift_scpool_attach_budget(&mut *v.l0pool, pb);
            sift_scpool_attach_budget(&mut *v.entries_pool, pb);
            sift_scpool_attach_budget(&mut *v.l1pool, pb);
        }
        if (sp.flags & SIFT_SMETA_CLUSTERED) != 0 {
            sift_rs_f2a_homes_init(
                &mut *v.homes,
                sift_pg_base::pg::context(v.run_cx),
                (*v.pool_budget_ptr).cast::<c_void>(),
            )?;
        }
        if sp.key_shard_id == 0 {
            sift_rs_f2a_mpost_init(v.mpost, sift_pg_base::pg::context(v.run_cx), *v.pool_budget_ptr)?;
        }
        if (sp.flags & SIFT_SMETA_ENTITY_MONTH) != 0 {
            let bin_cut = if sp.bin_cut_ptr.is_null() {
                None
            } else {
                Some(sift_pg_base::guard::opt_slice(sp.bin_cut_ptr, crate::f2::cube::abi::SIFT_SCOPE_MEAS_CAP as usize))
            };
            let mut em =
                sift_rs_f2a_em_begin(sift_pg_base::pg::context(v.run_cx), sp.shape, bin_cut, (*v.room) / 8, sp.nrows)?;
            let em_ref = em.as_mut();
            *v.em_ptr = em.as_ptr();
            if !sp.map_meas.is_null() && core::ptr::read_unaligned(sp.map_meas.cast::<u16>()) > 0 {
                em_ref.map_sparse = true;
                if sp.nrows > 0 {
                    let min_rows = em_min_rows(true, em_ref.shape.ndims);
                    em_ref.max_entries = (sp.nrows / min_rows).min(u64::from(u32::MAX)) as u32;
                }
            }
            if !sp.em_dropped.is_null() {
                sift_em_share(em_ref, sp.em_dropped, sp.em_hll);
            }
            if sp.key_shard_n > 1 {
                sift_em_set_shard(em_ref, sp.key_shard_id, sp.key_shard_n);
            }
        }
        raw_pool_init(&v, &sp, &mut b.raw[0])?;
        sift_f2a_bld_register_run_cb(b)?;
        sift_rs_f2a_sbld_run_begin(b)
    }
}
pub unsafe fn sift_rs_f2a_scope_build_em_live(b: &RustScopeBuild) -> bool {
    unsafe { sift_em_live(b.em.as_ref()) }
}
unsafe fn sift_rs_f2a_sbld_run_begin(b: &mut RustScopeBuild) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(b.acc_cx);
        sift_f2a_bld_run_init_pg(b)?;
        b.nactive = 0;
        b.open = Default::default();
        b.open_small = Default::default();
        b.l2m_heap = Default::default();
        b.resize_keys(0, KEYS_INIT)?;
        b.live = 0;
        b.open_live = 0;
        b.l2m_live = 0;
        b.nodes = ptr::null_mut();
        b.nnodes = 0;
        b.capnodes = 0;
        b.run_granules = 0;
        Ok(())
    }
}
#[derive(Clone, Copy)]
pub(crate) struct KeyId(u32);

impl RustScopeBuild {
    unsafe fn resize_keys(&mut self, old: u32, cap: u32) -> Result<(), sift_host::SiftError> {
        unsafe {
            let count = cap as usize;
            let keys = if old == 0 { ptr::null_mut() } else { self.keys.cast() };
            self.keys = try_regrow_in(
                sift_pg_base::pg::context(ptr::null_mut()),
                keys,
                size_of::<core::ptr::NonNull<KeyAccC>>() * count,
                false,
            )?
            .as_ptr()
            .cast();
            let resize_sizes = |sizes: &mut *mut usize| -> Result<(), sift_host::SiftError> {
                let prev = if old == 0 { ptr::null_mut() } else { (*sizes).cast() };
                *sizes = try_regrow_in(
                    sift_pg_base::pg::context(ptr::null_mut()),
                    prev,
                    size_of::<usize>() * count,
                    old == 0,
                )?
                .as_ptr()
                .cast();
                if old > 0 {
                    sift_pg_base::zero::zero_slice((*sizes).add(old as usize), count - old as usize);
                }
                Ok(())
            };
            resize_sizes(&mut self.open_size)?;
            self.open.size = self.open_size;
            self.open_small.size = self.open_size;
            resize_sizes(&mut self.l2m_size)?;
            self.l2m_heap.size = self.l2m_size;
            self.open.grow(cap)?;
            self.open_small.grow(cap)?;
            self.l2m_heap.grow(cap)?;
            self.capkeys = cap;
            Ok(())
        }
    }

    pub(crate) unsafe fn key_id(&mut self, ord: u32) -> Result<KeyId, sift_host::SiftError> {
        unsafe {
            let idx = self.nactive;
            if let Some(existing) = self.key_index.insert(self.acc_cx, ord, idx)? {
                return Ok(KeyId(existing));
            }
            if idx == self.capkeys {
                self.resize_keys(self.capkeys, self.capkeys * 2)?;
            }
            let v = bld_view(self);
            let sp = bld_spec(&v);
            let mut k = new_key(&v, &sp, ord)?;
            self.nactive = idx + 1;
            self.keys.add(idx as usize).write(k);
            k.as_mut().idx = idx;
            if self.nruns > 0 && !sbld_l1_meas_only(&sp) && !sbld_track_pcontrib(&v, &sp) {
                k.as_mut().l2_from_l1 = true;
            }
            Ok(KeyId(idx))
        }
    }
    pub(crate) unsafe fn key_ptr(&self, id: KeyId) -> core::ptr::NonNull<KeyAccC> {
        unsafe {
            let keys = sift_pg_base::guard::opt_slice(self.keys, self.nactive as usize);
            keys[id.0 as usize]
        }
    }
}
unsafe fn new_key(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    ord: u32,
) -> Result<core::ptr::NonNull<KeyAccC>, sift_host::SiftError> {
    unsafe {
        let nrings = (*v.nrings) as usize;
        let (ring_order, mut sk) = (*v.ring_order_ptr, 0i64);
        spm_key_of_res(&*v.pm, ord, &mut sk)?;
        let k = &mut *sift_pg_base::pg::alloc_typed::<KeyAccC>(1, true)?;
        let ring = sift_pg_base::pg::alloc_typed::<SiftTopKHeapC>(nrings, true)?;
        let ring_s = sift_pg_base::guard::opt_slice_mut(ring, nrings);
        let depth_s = sift_pg_base::guard::opt_slice(v.depth, nrings);
        for q in 0..nrings {
            ring_s[q] = SiftTopKHeapC {
                e: ptr::null_mut(),
                n: 0,
                cap: 0,
                depth: depth_s[q],
                dropped: false,
                invalid: false,
                excl_bits: 0,
                order: ring_order.cast::<SiftTopKOrderC>(),
            };
        }
        k.ring = ring;
        k.ord = ord;
        k.scope_key = sk;
        k.spill_file = -1;
        scube_init_group_inner(&mut k.l1_all, sbld_l1_shape(sp))?;
        scube_init_group_inner(&mut k.l2_all, sp.shape)?;
        sift_smonth_init(&mut k.l1_months);
        sift_smonth_init(&mut k.l2_months);
        sift_sday_init(&mut k.l1_days);
        sift_sday_init(&mut k.l2_days);
        Ok(core::ptr::NonNull::from(k))
    }
}
pub unsafe fn sift_rs_f2a_scope_ring_depth(spec: &crate::cube::abi::SiftScopeBuildSpecC, nkeys: u32, ring: u32) -> u32 {
    let mut sp: SiftBuildSpecSnapC = FromZeros::new_zeroed();
    let sp = unsafe {
        sift_f2a_bld_spec_snap(spec, &mut sp);
        sp
    };
    if sp.topk != 0 {
        return u32::from(sp.topk);
    }
    if sp.nrows == 0 || nkeys < RING_ADAPT_KEYS {
        return SIFT_SCOPE_TOPK_CAP as u32;
    }
    if ring > 0 {
        return RING_DEPTH_EXTRA;
    }
    if sp.nrows / u64::from(nkeys) >= RING_BIG_KEY_ROWS { 32 } else { 16 }
}
pub fn sift_rs_f2a_scope_inline_pool_cap(maint_eighth: u64) -> u64 {
    let (lim, tfl) = unsafe { (sift_f2a_bld_scope_pool_inline_limit(), sift_f2a_temp_file_limit()) };
    let capped = if tfl != 0 { maint_eighth.min(SIFT_SCOPE_POOL_INLINE_MAX) } else { maint_eighth };
    let floor = SIFT_SCOPE_POOL_INLINE.min((maint_eighth.saturating_mul(4)).max(BLCKSZ as u64));
    let raw = if lim != SIFT_SCOPE_POOL_INLINE { lim } else { floor.max(capped) };
    raw.min(SIFT_MEM_POOL_MAX_INLINE)
}
pub fn sift_rs_f2a_scope_build_key_bytes(shape: SiftScopeShapeC, timed: bool) -> usize {
    let leaves = size_of::<SiftScopeLeafAggC>() * usize::from(shape.nmeas);
    size_of::<KeyAccC>()
        + 2 * leaves
        + if timed { 2 * (size_of::<SiftScopeMonthEntryC>() + leaves + size_of::<SiftScopeDayEntryC>()) } else { 0 }
}
pub fn sift_rs_f2a_scope_build_reports_granule(b: &RustScopeBuild, gidx: u32) -> bool {
    let sp = &b.spec;
    sp.key_shard_n <= 1 || (gidx % sp.key_shard_n) == sp.key_shard_id
}
pub unsafe fn sift_rs_f2a_sbld_cut_if_full(b: &mut RustScopeBuild) -> Result<(), sift_host::SiftError> {
    unsafe {
        if b.nactive == 0 || !sift_rs_f2a_sbld_runs_allowed(&*b) {
            return Ok(());
        }
        let need = {
            let peak = &mut b.stats_core[ST_PEAK_LIVE];
            *peak = core::cmp::max(*peak, b.live as u64);
            b.live >= b.acc_room || sift_rs_f2a_sbld_over_budget(b)
        };
        if !need {
            return Ok(());
        }
        let mut over = false;
        sift_rs_f2a_sbld_evict_if_over(b, &mut over)?;
        let hard = sbld_hard_cap(b);
        let cut = over
            || (sift_f2a_mcxt_mem_allocated(sift_pg_base::pg::context(b.mcxt), true) > hard
                && sift_f2a_mcxt_mem_allocated(sift_pg_base::pg::context(b.acc_cx), true)
                    >= (hard / 2).min(512 * 1024));
        if cut {
            return sift_rs_f2a_sbld_run_cut(b);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sbld_runs_allowed(_b: &crate::cube::abi::RustScopeBuild) -> bool {
    unsafe { sift_f2a_temp_file_limit() != 0 }
}
/* ---- Key record serialization & folding ---- */
pub(crate) mod codec;
pub(crate) mod merge;
use codec::{fold_key, fold_key_body, rd_bytes, write_key};
pub use merge::*;
