//! Live Rust replacement for `src/col/f2/cube/build_run.c`.
//!
//! Run lifecycle, key directory management, key-table serialization/folding,
//! run cutting, multi-way run merging, and raw run iteration.

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2::cube::abi::{
    KeyAccC, NodeRecC, SIFT_MEM_POOL_MAX_INLINE, SIFT_SCOPE_POOL_INLINE, SIFT_SCOPE_SPILL_BLK,
    SIFT_SCOPE_SPILL_SLOTS, SIFT_SCOPE_TOPK_CAP, SIFT_SMETA_CLUSTERED, SIFT_SMETA_ENTITY_MONTH,
    SiftBuildSpecSnapC, SiftBuildViewC, SiftMonthMapAccC, SiftScopeCubeAccC, SiftScopeDayEntryC,
    SiftScopeDayTableC, SiftScopeLeafAggC, SiftScopeMonthEntryC, SiftScopeMonthTableC,
    SiftScopeNewestC, SiftScopePoolBudgetC, SiftScopePoolC, SiftScopeSectionC, SiftScopeShapeC,
    SiftTopKHeapC, SiftTopKOrderC, StringInfoDataC, sift_f2a_allocset_exact_create,
    sift_f2a_bld_key_index_insert, sift_f2a_bld_mem_used, sift_f2a_bld_phase_visit,
    sift_f2a_bld_progress_phase, sift_f2a_bld_register_run_cb, sift_f2a_bld_run_init_pg,
    sift_f2a_bld_scope_pool_inline_limit, sift_f2a_bld_spec_snap, sift_f2a_bytes_view,
    sift_f2a_mcxt_delete, sift_f2a_mcxt_mem_allocated, sift_f2a_mcxt_reset,
    sift_f2a_mcxt_reset_release, sift_f2a_mcxt_switch, sift_f2a_progress_build_count,
    sift_f2a_temp_file_limit,
};
use crate::f2::cube::build_end::{sift_rs_f2a_sbld_emit, sift_rs_f2a_sbld_l2_from_nodes};
use crate::f2::cube::build_l1::{
    sift_rs_f2a_sbld_encode_l1_node, sift_rs_f2a_sbld_fold_l1_to_l2, sift_sbld_release_open_l1,
};
use crate::f2::cube::build_time::sift_rs_f2a_sbld_time_cut;
use crate::f2::cube::cube::{
    scube_init_group_inner, sift_rs_f2a_scube_merge, sift_rs_f2a_smonth_merge_cube,
    sift_scube_free, sift_smonth_init,
};
use crate::f2::cube::cubewire::{sift_rs_f2a_scube_dump, sift_rs_f2a_scube_undump};
use crate::f2::cube::dayblock::{
    sift_rs_f2a_l1_days_read, sift_rs_f2a_l1_days_write, sift_sday_init,
};
use crate::f2::cube::ent_month::{sift_em_set_shard, sift_em_share, sift_rs_f2a_em_begin};
use crate::f2::cube::ent_month_part::sift_em_live;
use crate::f2::cube::evict::{
    BLCKSZ, ST_BETWEEN_GRANULES, ST_PEAK_LIVE, ST_RUNS, ST_SPLIT_GRANULES, bld_spec, bld_view,
    sbld_hard_cap, sbld_l1_meas_only, sbld_l1_shape, sbld_node_at, sbld_track_pcontrib,
    sift_rs_f2a_sbld_drop_l2_run, sift_rs_f2a_sbld_ensure_excl, sift_rs_f2a_sbld_evict_if_over,
    sift_rs_f2a_sbld_measure, sift_rs_f2a_sbld_over_budget, sift_rs_f2a_sbld_room,
    sift_rs_f2a_sbld_unspill, strinfo_append, strinfo_init,
};
use crate::f2::cube::heap::{sift_mheap_grow, sift_mheap_init, sift_topk_offer_excl};
use crate::f2::cube::mpost::sift_rs_f2a_mpost_init;
use crate::f2::cube::pairmap::spm_key_of_res;
use crate::f2::cube::part_contrib::sift_rs_f2a_sbld_pcontrib_flush_key;
use crate::f2::cube::pool::{
    sift_rs_f2a_scpool_append, sift_rs_f2a_scpool_append_section, sift_rs_f2a_scpool_init_blk,
    sift_rs_f2a_scpool_init_entries, sift_rs_f2a_scpool_seal, sift_scpool_attach_budget,
    sift_scpool_close, sift_scpool_read_slots, sift_scpool_section,
};
use crate::f2::cube::route::sift_rs_f2a_homes_init;
use crate::f2::cube::topk::sift_rs_f2a_mmap_add;
use crate::f2::cube::{palloc, palloc_in, pfree, repalloc_or_alloc, set_err};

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
    has_null_time: bool,
    l2_from_l1: bool,
    has_excl: bool,
    pad0: u8,
}

#[derive(Debug)]
pub struct RawCursors {
    sec: SiftScopeSectionC,
    off: Vec<u64>,
    end: Vec<u64>,
    head: Vec<RawHead>,
}

/// Opaque iterator for `sift_sbld_raw_open` / `next` / `close`.
#[derive(Debug)]
pub struct SiftSbldRawIterState {
    c: RawCursors,
}

struct RawRd {
    p: *const u8,
    end: *const u8,
}

#[inline]
unsafe fn sbld_pool_limit(v: &SiftBuildViewC, sp: &SiftBuildSpecSnapC) -> u64 {
    // SAFETY: reads `temp_file_limit`, `budget`, `room`.
    let tfl = unsafe { sift_f2a_temp_file_limit() };
    let def = if tfl == 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        (unsafe { *v.budget }) as u64
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        (unsafe { *v.room } / 8) as u64
    }
    .max(BLCKSZ as u64);
    if tfl != 0 && sp.pool_limit > 0 {
        sp.pool_limit.min(def).max(BLCKSZ as u64)
    } else {
        def
    }
}

#[inline]
unsafe fn sbld_merge_pool_limit(v: &SiftBuildViewC, sp: &SiftBuildSpecSnapC) -> u64 {
    // SAFETY: reads `budget`.
    unsafe { sbld_pool_limit(v, sp).max(*v.budget as u64) }
}

#[inline]
unsafe fn merge_fan_in(v: &SiftBuildViewC, sp: &SiftBuildSpecSnapC) -> u32 {
    // SAFETY: computes read slots from merge pool limit.
    let lim = unsafe { sbld_merge_pool_limit(v, sp) };
    sift_scpool_read_slots(lim, RUN_POOL_BLK).max(2)
}

unsafe fn raw_pool_init(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    p: *mut SiftScopePoolC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes raw pool with budget attachment.
    let pool_limit = unsafe { sbld_pool_limit(v, sp) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let fan = unsafe { merge_fan_in(v, sp) };
    let st =
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_f2a_scpool_init_blk(p, v.run_cx, pool_limit, RUN_POOL_BLK, fan, err) };
    if st.is_ok() {
        // SAFETY: attaches pool budget.
        unsafe { sift_scpool_attach_budget(p, *v.pool_budget_ptr) };
    }
    st
}

#[inline]
fn raw_pool_at(v: &SiftBuildViewC, idx: u32) -> *mut SiftScopePoolC {
    if idx == 0 { v.raw0 } else { v.raw1 }
}

/// FFI entrypoint for `sift_sbld_state_begin`.
///
/// # Safety
/// `b` must be valid.
pub unsafe fn sift_rs_f2a_sbld_state_begin(
    b: *mut crate::cube::abi::RustScopeBuild,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view and spec.
    let (v, sp) = unsafe {
        let v = bld_view(b);
        let sp = bld_spec(&v);
        (v, sp)
    };
    // SAFETY: initializes run-lifetime room/limits and pool budget.
    unsafe {
        let used = sift_f2a_bld_mem_used(b);
        let room = sift_rs_f2a_sbld_room(b, used);
        *v.room = room;
        *v.env_cap = room;
        *v.acc_limit = room / 2;
        *v.acc_room = room / 2;
        *v.local_pool_budget = SiftScopePoolBudgetC {
            used: 0,
            peak: 0,
            limit: room as u64,
            live_cx: ptr::null_mut(),
        };
        let pb = if !sp.pool_budget.is_null() {
            sp.pool_budget
        } else {
            v.local_pool_budget
        };
        *v.pool_budget_ptr = pb;
        if (*pb).live_cx.is_null() {
            (*pb).live_cx = v.mcxt;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let pool_limit = unsafe { sbld_pool_limit(&v, &sp) };
    // SAFETY: initializes L0, entries, and L1 pools.
    crate::try_status!(unsafe {
        sift_rs_f2a_scpool_init_blk(v.l0pool, v.run_cx, pool_limit, SIFT_SCOPE_SPILL_BLK, 1, err)
    });
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    crate::try_status!(unsafe { sift_rs_f2a_scpool_init_entries(v.entries_pool, v.run_cx, err) });
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { sift_f2a_temp_file_limit() } == 0 {
        // SAFETY: updates `entries_pool.limit`.
        unsafe { (*v.entries_pool).limit = (*v.budget as u64).max((*v.entries_pool).limit) };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe {
        sift_rs_f2a_scpool_init_blk(
            v.l1pool,
            v.run_cx,
            pool_limit,
            SIFT_SCOPE_SPILL_BLK,
            SIFT_SCOPE_SPILL_SLOTS,
            err,
        )
    });
    // SAFETY: attaches pool budget to L0, entries, and L1 pools.
    unsafe {
        let pb = *v.pool_budget_ptr;
        sift_scpool_attach_budget(v.l0pool, pb);
        sift_scpool_attach_budget(v.entries_pool, pb);
        sift_scpool_attach_budget(v.l1pool, pb);
    }
    if (sp.flags & SIFT_SMETA_CLUSTERED) != 0 {
        // SAFETY: initializes entity homes.
        crate::try_status!(unsafe {
            sift_rs_f2a_homes_init(
                v.homes,
                v.run_cx,
                (*v.pool_budget_ptr).cast::<c_void>(),
                err,
            )
        });
    }
    if sp.key_shard_id == 0 {
        // SAFETY: initializes member postings accumulator.
        crate::try_status!(unsafe {
            sift_rs_f2a_mpost_init(v.mpost, v.run_cx, *v.pool_budget_ptr, err)
        });
    }
    if (sp.flags & SIFT_SMETA_ENTITY_MONTH) != 0 {
        let mut em = ptr::null_mut();
        // SAFETY: begins entity-month accumulator.
        crate::try_status!(unsafe {
            sift_rs_f2a_em_begin(
                v.run_cx,
                sp.shape,
                sp.bin_cut_ptr,
                (*v.room) / 8,
                sp.nrows,
                &mut em,
                err,
            )
        });
        // SAFETY: stores `em` and configures shared abort/sharding.
        unsafe {
            *v.em_ptr = em;
            if !sp.em_dropped.is_null() {
                sift_em_share(em, sp.em_dropped, sp.em_hll);
            }
            if sp.key_shard_n > 1 {
                sift_em_set_shard(em, sp.key_shard_id, sp.key_shard_n);
            }
        }
    }
    // SAFETY: initializes raw[0], registers run reset callback, and begins first run.
    crate::try_status!(unsafe { raw_pool_init(&v, &sp, v.raw0, err) });
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2a_bld_register_run_cb(b) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_rs_f2a_sbld_run_begin(b, err) }
}

/// FFI entrypoint for `sift_scope_build_em_live`.
///
/// # Safety
/// `b` may be null or a valid `SiftScopeBuild`.
pub unsafe fn sift_rs_f2a_scope_build_em_live(b: *const crate::cube::abi::RustScopeBuild) -> bool {
    if b.is_null() {
        return false;
    }
    // SAFETY: checks `em` liveness.
    unsafe {
        let v = bld_view(b.cast_mut());
        sift_em_live(*v.em_ptr)
    }
}

/// FFI entrypoint for `sift_sbld_run_begin`.
///
/// # Safety
/// `b` must be valid.
pub unsafe fn sift_rs_f2a_sbld_run_begin(
    b: *mut crate::cube::abi::RustScopeBuild,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view and switches into `acc_cx`.
    let v = unsafe { bld_view(b) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old = unsafe { sift_f2a_mcxt_switch(v.acc_cx) };
    // SAFETY: initializes `key_index` and `excl_cx` in PG.
    let st = unsafe { sift_f2a_bld_run_init_pg(b, err) };
    if st.is_ok() {
        // SAFETY: allocates run arrays and initializes max-heaps.
        unsafe {
            *v.nactive = 0;
            *v.capkeys = KEYS_INIT;
            let cap = KEYS_INIT as usize;
            *v.keys_ptr = palloc(size_of::<*mut KeyAccC>() * cap, false).cast::<*mut KeyAccC>();
            *v.open_size_ptr = palloc(size_of::<usize>() * cap, true).cast::<usize>();
            *v.l2m_size_ptr = palloc(size_of::<usize>() * cap, true).cast::<usize>();
            sift_mheap_init(v.open, KEYS_INIT, *v.open_size_ptr);
            sift_mheap_init(v.open_small, KEYS_INIT, *v.open_size_ptr);
            sift_mheap_init(v.l2m_heap, KEYS_INIT, *v.l2m_size_ptr);
            *v.live = 0;
            *v.open_live = 0;
            *v.l2m_live = 0;
            *v.nodes_ptr = ptr::null_mut();
            *v.nnodes = 0;
            *v.capnodes = 0;
            *v.run_granules = 0;
        }
    }
    // SAFETY: restores memory context.
    unsafe { sift_f2a_mcxt_switch(old) };
    st
}

unsafe fn keys_grow(v: &SiftBuildViewC) {
    // SAFETY: doubles key arrays and grows heaps.
    unsafe {
        let old_cap = *v.capkeys as usize;
        let cap = old_cap * 2;
        *v.keys_ptr = repalloc_or_alloc(
            (*v.keys_ptr).cast::<c_void>(),
            size_of::<*mut KeyAccC>() * cap,
        )
        .cast::<*mut KeyAccC>();
        let new_open = repalloc_or_alloc(
            (*v.open_size_ptr).cast::<c_void>(),
            size_of::<usize>() * cap,
        )
        .cast::<usize>();
        ptr::write_bytes(new_open.add(old_cap), 0, cap - old_cap);
        *v.open_size_ptr = new_open;
        let new_l2m =
            repalloc_or_alloc((*v.l2m_size_ptr).cast::<c_void>(), size_of::<usize>() * cap)
                .cast::<usize>();
        ptr::write_bytes(new_l2m.add(old_cap), 0, cap - old_cap);
        *v.l2m_size_ptr = new_l2m;
        sift_mheap_grow(v.open, cap as u32, new_open);
        sift_mheap_grow(v.open_small, cap as u32, new_open);
        sift_mheap_grow(v.l2m_heap, cap as u32, new_l2m);
        *v.capkeys = cap as u32;
    }
}

/// FFI entrypoint for `sift_sbld_key_new`.
///
/// # Safety
/// `b` and `out` must be valid.
pub unsafe fn sift_rs_f2a_sbld_key_new(
    b: *const crate::cube::abi::RustScopeBuild,
    ord: u32,
    out: &mut *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view and spec.
    let (v, sp) = unsafe {
        let v = bld_view(b.cast_mut());
        let sp = bld_spec(&v);
        (v, sp)
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nrings = unsafe { *v.nrings } as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ring_order = unsafe { *v.ring_order_ptr };
    let mut sk = 0i64;
    // SAFETY: resolves scope key for `ord`.
    crate::try_status!(unsafe { spm_key_of_res(&*v.pm, ord, &mut sk, err) });
    // SAFETY: allocates zeroed `KeyAcc` and ring headers in `CurrentMemoryContext`.
    let k = unsafe { palloc(size_of::<KeyAccC>(), true) }.cast::<KeyAccC>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ring = unsafe { palloc(size_of::<SiftTopKHeapC>() * nrings, true) }.cast::<SiftTopKHeapC>();
    for q in 0..nrings {
        // SAFETY: `q < nrings`.
        unsafe {
            *ring.add(q) = SiftTopKHeapC {
                e: ptr::null_mut(),
                n: 0,
                cap: 0,
                depth: *v.depth.add(q),
                dropped: false,
                invalid: false,
                excl_bits: 0,
                order: ring_order.cast::<SiftTopKOrderC>(),
            };
        }
    }
    // SAFETY: initializes key fields and accumulators.
    unsafe {
        (*k).ring = ring;
        (*k).ord = ord;
        (*k).scope_key = sk;
        (*k).spill_file = -1;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe {
        scube_init_group_inner(&mut (*k).l1_all, sbld_l1_shape(&sp), err)
    });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe { scube_init_group_inner(&mut (*k).l2_all, sp.shape, err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_smonth_init(&mut (*k).l1_months);
        sift_smonth_init(&mut (*k).l2_months);
        sift_sday_init(&mut (*k).l1_days);
        sift_sday_init(&mut (*k).l2_days);
        *out = k;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_key_acc`.
///
/// # Safety
/// `b` and `out` must be valid.
pub unsafe fn sift_rs_f2a_sbld_key_acc(
    b: *mut crate::cube::abi::RustScopeBuild,
    ord: u32,
    out: &mut *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view and spec.
    let (v, sp) = unsafe {
        let v = bld_view(b);
        let sp = bld_spec(&v);
        (v, sp)
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut idx = unsafe { *v.nactive };
    let mut found = false;
    // SAFETY: looks up or inserts `ord` in `b.key_index`.
    crate::try_status!(unsafe { sift_f2a_bld_key_index_insert(b, ord, &mut idx, &mut found, err) });
    if found {
        // SAFETY: `idx < nactive`.
        unsafe { *out = *(*v.keys_ptr).add(idx as usize) };
        return SiftStatus::Ok;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { *v.nactive == *v.capkeys } {
        // SAFETY: grows key arrays.
        unsafe { keys_grow(&v) };
    }
    let mut k = ptr::null_mut();
    // SAFETY: constructs new `KeyAcc`.
    crate::try_status!(unsafe { sift_rs_f2a_sbld_key_new(b, ord, &mut k, err) });
    // SAFETY: stores new key at `idx` and advances `nactive`.
    unsafe {
        *v.nactive = idx + 1;
        *(*v.keys_ptr).add(idx as usize) = k;
        (*k).idx = idx;
        if *v.nruns > 0 && !sbld_l1_meas_only(&sp) && !sbld_track_pcontrib(&v, &sp) {
            (*k).l2_from_l1 = true;
        }
        *out = k;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_ring_depth`.
///
/// # Safety
/// `spec` must be valid.
pub unsafe fn sift_rs_f2a_scope_ring_depth(
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    nkeys: u32,
    ring: u32,
) -> u32 {
    let mut sp = MaybeUninit::<SiftBuildSpecSnapC>::zeroed();
    // SAFETY: snapshots `spec`.
    let sp = unsafe {
        sift_f2a_bld_spec_snap(spec, sp.as_mut_ptr());
        sp.assume_init()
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
    if sp.nrows / u64::from(nkeys) >= RING_BIG_KEY_ROWS {
        32
    } else {
        16
    }
}

/// FFI entrypoint for `sift_scope_inline_pool_cap`.
pub fn sift_rs_f2a_scope_inline_pool_cap(maint_eighth: u64) -> u64 {
    // SAFETY: reads `scope_pool_inline` limit and `temp_file_limit`.
    let (lim, tfl) = unsafe {
        (
            sift_f2a_bld_scope_pool_inline_limit(),
            sift_f2a_temp_file_limit(),
        )
    };
    let capped = if tfl != 0 {
        maint_eighth.min(SIFT_SCOPE_POOL_INLINE_MAX)
    } else {
        maint_eighth
    };
    let floor = SIFT_SCOPE_POOL_INLINE.min((maint_eighth.saturating_mul(4)).max(BLCKSZ as u64));
    let raw = if lim != SIFT_SCOPE_POOL_INLINE {
        lim
    } else {
        floor.max(capped)
    };
    raw.min(SIFT_MEM_POOL_MAX_INLINE)
}

/// FFI entrypoint for `sift_scope_build_key_bytes`.
pub fn sift_rs_f2a_scope_build_key_bytes(shape: SiftScopeShapeC, timed: bool) -> usize {
    let leaves = size_of::<SiftScopeLeafAggC>() * usize::from(shape.nmeas);
    size_of::<KeyAccC>()
        + 2 * leaves
        + if timed {
            2 * (size_of::<SiftScopeMonthEntryC>() + leaves + size_of::<SiftScopeDayEntryC>())
        } else {
            0
        }
}

/// FFI entrypoint for `sift_scope_build_reports_granule`.
///
/// # Safety
/// `b` must be valid.
pub unsafe fn sift_rs_f2a_scope_build_reports_granule(
    b: *const crate::cube::abi::RustScopeBuild,
    gidx: u32,
) -> bool {
    // SAFETY: reads spec snapshot.
    let sp = unsafe {
        let v = bld_view(b.cast_mut());
        bld_spec(&v)
    };
    sp.key_shard_n <= 1 || (gidx % sp.key_shard_n) == sp.key_shard_id
}

/// FFI entrypoint for `sift_sbld_cut_if_full`.
///
/// # Safety
/// `b` must be valid.
pub unsafe fn sift_rs_f2a_sbld_cut_if_full(
    b: *mut crate::cube::abi::RustScopeBuild,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view and spec.
    let (v, sp) = unsafe {
        let v = bld_view(b);
        let sp = bld_spec(&v);
        (v, sp)
    };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { *v.nactive == 0 } || !unsafe { sift_rs_f2a_sbld_runs_allowed(b) } {
        return SiftStatus::Ok;
    }
    // SAFETY: updates `peak_live` and checks room/budget.
    let need = unsafe {
        let peak = v.stats_core.add(ST_PEAK_LIVE);
        *peak = (*peak).max(*v.live as u64);
        *v.live >= *v.acc_room || sift_rs_f2a_sbld_over_budget(b)
    };
    if !need {
        return SiftStatus::Ok;
    }
    let mut over = false;
    // SAFETY: attempts eviction first.
    crate::try_status!(unsafe { sift_rs_f2a_sbld_evict_if_over(b, &mut over, err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let hard = unsafe { sbld_hard_cap(b, &v, &sp) };
    let cut = over
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        || (unsafe { sift_f2a_mcxt_mem_allocated(v.mcxt, true) } > hard
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            && unsafe { sift_f2a_mcxt_mem_allocated(v.acc_cx, true) }
                >= (hard / 2).min(512 * 1024));
    if cut {
        // SAFETY: cuts run.
        return unsafe { sift_rs_f2a_sbld_run_cut(b, err) };
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_runs_allowed`.
///
/// # Safety
/// `b` may be ignored.
pub unsafe fn sift_rs_f2a_sbld_runs_allowed(_b: *const crate::cube::abi::RustScopeBuild) -> bool {
    // SAFETY: checks `temp_file_limit`.
    unsafe { sift_f2a_temp_file_limit() != 0 }
}

/* ---- Key record serialization & folding ---- */

pub(crate) mod codec;
pub(crate) mod merge;

pub use merge::*;

use codec::{fold_key, fold_key_body, put_key, rd_bytes};
