//! C-ABI FFI cutover for `src/col/f2/agg/colstat.c` (`col/f2/agg/colstat.h`):
//! - Visibility map helpers (`sift_agg_vis_*`, `sift_agg_vet_f2_row`)
//! - Spec predicate `sift_agg_spec_minmax_only`
//! - Backend per-part column totals cache (`sift_agg_colstat_{forget,begin,offer,note,end}`)

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_colstat_alloc_slots, sift_f2e_pg_colstat_batch_info,
    sift_f2e_pg_colstat_batch_leaf_view, sift_f2e_pg_colstat_cache_commit,
    sift_f2e_pg_colstat_combine_acc, sift_f2e_pg_colstat_register_cache,
    sift_f2e_pg_colstat_rel_locator, sift_f2e_pg_vet_f2_row, sift_f2e_pg_vis_ask_index,
    sift_f2e_pg_vis_ask_index_ver, sift_f2e_pg_vis_fence, sift_f2e_pg_vis_free,
    sift_f2e_pg_vis_init, sift_f2e_pg_vis_open_fields, sift_f2e_pg_vis_part,
    sift_f2e_pg_vis_part_settled, sift_f2e_pg_vis_range_all_visible, sift_f2e_pg_vis_set_sparse,
    sift_f2e_pg_vis_trusted, sift_f2e_pg_vis_vet_heap,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};

use sift_f2_agg::colstat::{
    ColTotalsAcc, STAT_SLOTS, count_live_words, dedup_agg_leaves, is_minmax_only_agg,
    is_totals_agg_eligible, stat_slot_index,
};

use crate::f2e_f2agg_ffi::agg_totals::CAggAcc;
use crate::f2e_f2agg_ffi::{slice_from_raw_mut_opt, slice_from_raw_opt};
use sift_abi::agg::{SAGG_COUNT_STAR, SIFT_VEC_LEN};

use sift_abi::SiftErrBuf;
pub use sift_abi::ffi::CRelFileLocator;

/// Extracted `SiftAggSpec` summary for `colstat.rs`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColstatSpecInfo {
    pub plain: bool,
    pub naggs: c_int,
    pub count_only: bool,
}

/// Extracted `SiftAggCall` summary for `colstat.rs`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColstatAggInfo {
    pub kind: u32,
    pub fclause: u32,
    pub nxcols: c_int,
    pub derive: c_int,
    pub jleaf: c_int,
    pub scale: c_int,
    pub typid: u32,
    pub attno: i16,
    pub agg_class: u32,
}

/// Extracted `SiftPartDesc` summary for `colstat.rs`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColstatPartInfo {
    pub part_gen: u64,
    pub nrows: u64,
    pub header_blk: u32,
    pub tid_min: u64,
    pub tid_max: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct ColTotals {
    nn: u64,
    sum_lo: u64,
    sum_hi: i64,
    min: i64,
    max: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct StatEnt {
    rel: CRelFileLocator,
    part_gen: u64,
    nrows: u64,
    used: u64,
    header_blk: u32,
    leaf: c_int,
    tot: ColTotals,
}

/// Opaque C struct `AggColStat` (`src/col/f2/agg/colstat.h`).
#[repr(C)]
#[derive(Debug)]
pub struct AggColStat {
    spec: *const c_void,
    group: *mut c_void,
    rel: CRelFileLocator,
    naggs: c_int,
    nleaf: c_int,
    leaf: *mut c_int,
    at: *mut c_int,
    agg_kinds: *mut u32,
    part_gen: u64,
    part_nrows: u64,
    part_header_blk: u32,
    whole: bool,
    rows: u64,
    tot: *mut ColTotals,
    known: *mut ColTotals,
}

static STAT_SLOTS_PTR: AtomicPtr<StatEnt> = AtomicPtr::new(ptr::null_mut());
static STAT_CX: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static STAT_TICK: AtomicU64 = AtomicU64::new(0);
static STAT_REGISTERED: AtomicBool = AtomicBool::new(false);

/// Initialize an `AggVisMap`.
///
/// # Safety
/// `m` must be a valid writable pointer; `cx` must be a valid `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vis_init(m: *mut c_void, cx: *mut c_void) {
    // SAFETY: delegated to PG hook.
    unsafe { sift_f2e_pg_vis_init(m, cx) };
}

/// Fence visibility map checks against `manifest_ver`.
///
/// # Safety
/// `m`, `index`, and `snap` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vis_fence(
    m: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    manifest_ver: u64,
) {
    // SAFETY: delegated to PG hook.
    unsafe {
        sift_f2e_pg_vis_fence(
            m,
            index,
            snap,
            manifest_ver,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    };
}

/// Open and fence an `AggVisMap` for an aggregate vetter.
///
/// # Safety
/// `m` and `v` must be valid pointers; `index` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vis_open(m: *mut c_void, v: *mut c_void, index: *mut c_void) {
    let mut heap: *mut c_void = ptr::null_mut();
    let mut snap: *mut c_void = ptr::null_mut();
    let mut cur_cx: *mut c_void = ptr::null_mut();
    // SAFETY: valid pointers from C caller.
    unsafe {
        sift_f2e_pg_vis_open_fields(v, &mut heap, &mut snap, &mut cur_cx);
        sift_agg_vis_init(m, cur_cx);
        if index.is_null() || heap.is_null() {
            return;
        }
        let ver = sift_agg_vis_ask_index_ver(v, index);
        sift_agg_vis_fence(m, index, snap, ver);
        crate::r3_aex_ffi::vet::sift_agg_vet_fence(v.cast(), Some(sift_agg_vis_trusted), m);
    }
}

/// Bind the visibility map guard to part `d`.
///
/// # Safety
/// `m` must be valid; `d` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vis_part(m: *mut c_void, d: *const c_void) {
    // SAFETY: delegated to PG hook.
    unsafe { sift_f2e_pg_vis_part(m, d, SiftErrBuf::uninit_header().as_mut_ptr()) };
}

/// Return true if the visibility map is still fenced and current.
///
/// # Safety
/// `arg` must point to a valid `AggVisMap`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vis_trusted(arg: *mut c_void) -> bool {
    // SAFETY: delegated to PG hook.
    unsafe { sift_f2e_pg_vis_trusted(arg, SiftErrBuf::uninit_header().as_mut_ptr()) }
}

/// Toggle sparse lazy VM probing on `m`.
///
/// # Safety
/// `m` must point to a valid `AggVisMap`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vis_set_sparse(m: *mut c_void, sparse: bool) {
    // SAFETY: delegated to PG hook.
    unsafe { sift_f2e_pg_vis_set_sparse(m, sparse) };
}

/// Query index delete awareness into vetter `v`.
///
/// # Safety
/// `v` and `index` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vis_ask_index(v: *mut c_void, index: *mut c_void) {
    // SAFETY: delegated to PG hook.
    unsafe { sift_f2e_pg_vis_ask_index(v, index, SiftErrBuf::uninit_header().as_mut_ptr()) };
}

/// Query index delete awareness and return manifest version.
///
/// # Safety
/// `v` and `index` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vis_ask_index_ver(v: *mut c_void, index: *mut c_void) -> u64 {
    // SAFETY: delegated to PG hook.
    unsafe { sift_f2e_pg_vis_ask_index_ver(v, index, SiftErrBuf::uninit_header().as_mut_ptr()) }
}

/// Return true when part `d`'s inserts settled before `v->heard_xmin`.
///
/// # Safety
/// `v` must be valid; `d` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vis_part_settled(v: *const c_void, d: *const c_void) -> bool {
    // SAFETY: delegated to PG hook.
    unsafe { sift_f2e_pg_vis_part_settled(v, d) }
}

/// Vet a single row at `addr` using VM cache or heap fetch.
///
/// # Safety
/// `v`, `guard`, `vm_blk`, and `vm_visible` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vet_f2_row(
    v: *mut c_void,
    guard: *mut c_void,
    vm_blk: *mut u32,
    vm_visible: *mut bool,
    addr: u64,
) -> bool {
    // SAFETY: delegated to PG hook.
    unsafe {
        sift_f2e_pg_vet_f2_row(
            v,
            guard,
            vm_blk,
            vm_visible,
            addr,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    }
}

/// Return true if all heap pages in `[tid_min, tid_max]` are all-visible and fenced.
///
/// # Safety
/// `m`, `heap`, and `d` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vis_range_all_visible(
    m: *mut c_void,
    heap: *mut c_void,
    d: *const c_void,
    tid_min: u64,
    tid_max: u64,
    sparse_max: u32,
) -> bool {
    // SAFETY: delegated to PG hook.
    unsafe {
        sift_f2e_pg_vis_range_all_visible(
            m,
            heap,
            d,
            tid_min,
            tid_max,
            sparse_max,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    }
}

/// Return true if all heap pages of part `d` are all-visible.
///
/// # Safety
/// `m`, `heap`, and `d` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vis_part_all_visible(
    m: *mut c_void,
    heap: *mut c_void,
    d: *const c_void,
) -> bool {
    // SAFETY: `d` is a valid `SiftPartDesc`.
    unsafe {
        let pd = &*d.cast::<crate::f2d_storage_ffi::abi_structs::CSiftPartDesc>();
        sift_agg_vis_range_all_visible(m, heap, d, pd.tid_min, pd.tid_max, 256)
    }
}

/// Return true if part `d` requires no heap visibility checks.
///
/// # Safety
/// `m` and `v` must be valid; `d` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vis_part_visible(
    m: *mut c_void,
    v: *const c_void,
    d: *const c_void,
) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: `m`, `v`, `d` are valid pointers.
    unsafe {
        if sift_agg_vis_part_settled(v, d) {
            return true;
        }
        let heap = sift_f2e_pg_vis_vet_heap(v);
        sift_agg_vis_part_all_visible(m, heap, d)
    }
}

/// Release resources owned by `AggVisMap`.
///
/// # Safety
/// `m` must point to a valid `AggVisMap`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vis_free(m: *mut c_void) {
    // SAFETY: delegated to PG hook.
    unsafe { sift_f2e_pg_vis_free(m) };
}

#[inline]
fn totals_of(a: &CColstatAggInfo) -> bool {
    is_totals_agg_eligible(
        a.kind, a.fclause, a.nxcols, a.derive, a.jleaf, a.scale, a.typid,
    )
}

/// Return true if `spec` is an ungrouped plain integer `MIN`/`MAX`-only aggregate.
///
/// # Safety
/// `spec` must point to a valid `SiftAggSpec`.
pub(crate) unsafe fn spec_minmax_only_impl(spec: *const c_void) -> bool {
    let mut si = CColstatSpecInfo::default();
    // SAFETY: `spec` is valid.
    unsafe { crate::f2e_f2agg_ffi::colstat_spec_info(spec, &mut si) };
    if !si.plain {
        return false;
    }
    for j in 0..si.naggs {
        let mut a = CColstatAggInfo::default();
        // SAFETY: `j < si.naggs`.
        unsafe { crate::f2e_f2agg_ffi::colstat_agg_info(spec, j, &mut a) };
        if !is_minmax_only_agg(a.kind, a.fclause, a.jleaf, a.scale, a.agg_class, a.typid) {
            return false;
        }
    }
    true
}

unsafe extern "C" fn stat_oldest(_ctx: *mut c_void) -> u64 {
    if !STAT_SLOTS_PTR.load(Ordering::Relaxed).is_null() {
        STAT_TICK.load(Ordering::Relaxed)
    } else {
        u64::MAX
    }
}

unsafe extern "C" fn stat_evict_one(_ctx: *mut c_void) -> bool {
    let p = STAT_SLOTS_PTR.swap(ptr::null_mut(), Ordering::Relaxed);
    if p.is_null() {
        return false;
    }
    let cx = STAT_CX.swap(ptr::null_mut(), Ordering::Relaxed);
    if !cx.is_null() {
        // SAFETY: `cx` was created by `sift_cache_create_context`.
        unsafe { crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context(cx) };
    }
    true
}

unsafe fn stat_slot(rel: &CRelFileLocator, part_gen: u64, leaf: c_int) -> *mut StatEnt {
    let slot_idx = stat_slot_index(rel.rel_number, part_gen, leaf);
    let mut base = STAT_SLOTS_PTR.load(Ordering::Relaxed);
    if base.is_null() {
        let mut cx: *mut c_void = ptr::null_mut();
        // SAFETY: allocates `STAT_SLOTS * sizeof(StatEnt)` inside PG cache context.
        let p = unsafe {
            sift_f2e_pg_colstat_alloc_slots(
                STAT_SLOTS * size_of::<StatEnt>(),
                &mut cx,
                SiftErrBuf::uninit_header().as_mut_ptr(),
            )
        };
        if p.is_null() {
            return ptr::null_mut();
        }
        base = p.cast::<StatEnt>();
        STAT_CX.store(cx, Ordering::Relaxed);
        STAT_SLOTS_PTR.store(base, Ordering::Relaxed);
        if !STAT_REGISTERED.swap(true, Ordering::Relaxed) {
            // SAFETY: registers static callbacks with PG cache registry.
            unsafe { sift_f2e_pg_colstat_register_cache(stat_oldest, stat_evict_one) };
        }
    }
    // SAFETY: calls `sift_cache_tick()`.
    STAT_TICK.store(
        crate::r3_core_ffi::cachebudget_evict::sift_cache_tick(),
        Ordering::Relaxed,
    );
    // SAFETY: `slot_idx < STAT_SLOTS`.
    unsafe { base.add(slot_idx) }
}

#[inline]
fn stat_is(e: &StatEnt, rel: &CRelFileLocator, pi: &CColstatPartInfo, leaf: c_int) -> bool {
    e.used != 0
        && e.part_gen == pi.part_gen
        && e.leaf == leaf
        && e.header_blk == pi.header_blk
        && e.nrows == pi.nrows
        && e.rel == *rel
}

/// Invalidate cached column totals for relation `rel`.
///
/// # Safety
/// `rel` may be null or point to a valid `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_colstat_forget(rel: *const CRelFileLocator) {
    let base = STAT_SLOTS_PTR.load(Ordering::Relaxed);
    if base.is_null() || rel.is_null() {
        return;
    }
    // SAFETY: `rel` is valid and `base` owns `STAT_SLOTS` initialized entries.
    let (target, slots) = unsafe { (*rel, slice_from_raw_mut_opt(base, STAT_SLOTS)) };
    for s in slots {
        if s.rel == target {
            s.used = 0;
        }
    }
}

/// Begin a per-part column-totals collector for `spec`, or return null if ineligible.
///
/// # Safety
/// `spec`, `g`, `index`, `first`, and `cx` must be valid pointers.
pub(crate) unsafe fn colstat_begin_impl(
    spec: *const c_void,
    g: *mut c_void,
    index: *mut c_void,
    first: *const c_int,
    cx: *mut c_void,
) -> *mut AggColStat {
    let mut si = CColstatSpecInfo::default();
    // SAFETY: `spec` is valid.
    unsafe { crate::f2e_f2agg_ffi::colstat_spec_info(spec, &mut si) };
    if !si.plain || si.count_only {
        return ptr::null_mut();
    }
    let naggs = si.naggs.max(0) as usize;
    let mut raw_leaves = Vec::with_capacity(naggs);
    let mut kinds = Vec::with_capacity(naggs);
    for j in 0..si.naggs {
        let mut a = CColstatAggInfo::default();
        // SAFETY: `j < si.naggs`.
        unsafe { crate::f2e_f2agg_ffi::colstat_agg_info(spec, j, &mut a) };
        if !totals_of(&a) {
            return ptr::null_mut();
        }
        kinds.push(a.kind);
        let lf = if a.kind == SAGG_COUNT_STAR {
            -1
        } else {
            // SAFETY: `a.attno` indexes `first`.
            unsafe { *first.offset(a.attno as isize) }
        };
        raw_leaves.push(lf);
    }
    let n = naggs.max(1);
    // SAFETY: allocates inside PG `cx` so PG cleans up on context delete.
    unsafe {
        let cs = crate::f2e_f2agg_ffi::host_alloc_in(cx.cast(), size_of::<AggColStat>(), 8, true)
            .cast::<AggColStat>();
        if cs.is_null() {
            return ptr::null_mut();
        }
        #[inline]
        unsafe fn alloc_arr<T>(cx: *mut c_void, n: usize, align: usize) -> *mut T {
            // SAFETY: caller passes a valid PG memory context.
            unsafe {
                crate::f2e_f2agg_ffi::host_alloc_in(cx.cast(), n * size_of::<T>(), align, false)
            }
            .cast::<T>()
        }
        let leaf = alloc_arr::<c_int>(cx, n, 8);
        let at = alloc_arr::<c_int>(cx, n, 8);
        let agg_kinds = alloc_arr::<u32>(cx, n, 8);
        let tot = alloc_arr::<ColTotals>(cx, n, 32);
        let known = alloc_arr::<ColTotals>(cx, n, 32);
        if leaf.is_null() || at.is_null() || agg_kinds.is_null() || tot.is_null() || known.is_null()
        {
            return ptr::null_mut();
        }
        let mut loc = CRelFileLocator::default();
        sift_f2e_pg_colstat_rel_locator(index, &mut loc);
        let cs_ref = &mut *cs;
        cs_ref.spec = spec;
        cs_ref.group = g;
        cs_ref.rel = loc;
        cs_ref.naggs = si.naggs;
        cs_ref.leaf = leaf;
        cs_ref.at = at;
        cs_ref.agg_kinds = agg_kinds;
        cs_ref.tot = tot;
        cs_ref.known = known;
        let kinds_out = slice_from_raw_mut_opt(agg_kinds, naggs);
        kinds_out.copy_from_slice(&kinds);
        let leaf_sl = slice_from_raw_mut_opt(leaf, naggs);
        let at_sl = slice_from_raw_mut_opt(at, naggs);
        cs_ref.nleaf = dedup_agg_leaves(&raw_leaves, leaf_sl, at_sl) as c_int;
        cs
    }
}

unsafe fn fold_totals(cs: &AggColStat, nrows: u64, tot: *const ColTotals) {
    let naggs = cs.naggs.max(0) as usize;
    let nleaf = cs.nleaf.max(0) as usize;
    // SAFETY: slices match `naggs` and `nleaf`.
    let (kinds, ats, tots) = unsafe {
        (
            slice_from_raw_opt(cs.agg_kinds.cast_const(), naggs),
            slice_from_raw_opt(cs.at.cast_const(), naggs),
            slice_from_raw_opt(tot, nleaf),
        )
    };
    for j in 0..naggs {
        let t_opt = (ats[j] >= 0).then(|| {
            let t = tots[ats[j] as usize];
            ColTotalsAcc {
                nn: t.nn,
                sum_lo: t.sum_lo,
                sum_hi: t.sum_hi,
                min: t.min,
                max: t.max,
            }
        });
        let (n, v0, v1) = ColTotalsAcc::to_acc_fields(t_opt, kinds[j], nrows);
        let acc = CAggAcc { n, v0, v1, aux: 0 };
        // SAFETY: combines into `cs.group->set[0].plain[j]`.
        unsafe { sift_f2e_pg_colstat_combine_acc(cs.spec, cs.group, j as c_int, &acc) };
    }
}

unsafe fn keep_part(cs: &mut AggColStat) {
    if !cs.whole {
        return;
    }
    // SAFETY: `cs.tot` has `cs.nleaf` entries.
    unsafe { fold_totals(cs, cs.rows, cs.tot) };
    if cs.rows != cs.part_nrows {
        return;
    }
    let nleaf = cs.nleaf.max(0) as usize;
    // SAFETY: `cs.leaf` and `cs.tot` cover `nleaf` entries.
    let (leaves, tots) = unsafe {
        (
            slice_from_raw_opt(cs.leaf.cast_const(), nleaf),
            slice_from_raw_opt(cs.tot.cast_const(), nleaf),
        )
    };
    for (&lf, &tot) in leaves.iter().zip(tots.iter()) {
        // SAFETY: accesses backend cache slot and updates it.
        unsafe {
            let e = stat_slot(&cs.rel, cs.part_gen, lf);
            if e.is_null() {
                return;
            }
            *e = StatEnt {
                rel: cs.rel,
                part_gen: cs.part_gen,
                nrows: cs.part_nrows,
                used: crate::r3_core_ffi::cachebudget_evict::sift_cache_tick(),
                header_blk: cs.part_header_blk,
                leaf: lf,
                tot,
            };
        }
    }
    // SAFETY: checks backend cache budget and evicts on overflow.
    unsafe {
        if !sift_f2e_pg_colstat_cache_commit() {
            let _ = stat_evict_one(ptr::null_mut());
        }
    }
}

/// Offer part `d` to the column-totals cache; returns true if answered from cache.
///
/// # Safety
/// `cs` and `d` must be valid pointers.
pub(crate) unsafe fn colstat_offer_impl(
    cs: *mut AggColStat,
    d: *const c_void,
    whole: bool,
) -> bool {
    // SAFETY: `cs` and `d` are valid.
    let cs = unsafe { &mut *cs };
    // SAFETY: `d` is a valid `SiftPartDesc`; flushes previous part if any.
    let pi = unsafe {
        let pd = &*d.cast::<crate::f2d_storage_ffi::abi_structs::CSiftPartDesc>();
        keep_part(cs);
        CColstatPartInfo {
            part_gen: pd.part_gen,
            nrows: pd.nrows,
            header_blk: pd.header_blk,
            tid_min: pd.tid_min,
            tid_max: pd.tid_max,
        }
    };
    cs.whole = false;

    let nleaf = cs.nleaf.max(0) as usize;
    // SAFETY: `cs.leaf`, `cs.known`, and `cs.tot` cover `nleaf` entries.
    let (leaves, knowns, tots) = unsafe {
        (
            slice_from_raw_opt(cs.leaf.cast_const(), nleaf),
            slice_from_raw_mut_opt(cs.known, nleaf),
            slice_from_raw_mut_opt(cs.tot, nleaf),
        )
    };
    let mut known = whole;
    for (&lf, known_slot) in leaves.iter().zip(knowns.iter_mut()) {
        if !known {
            break;
        }
        // SAFETY: probes cache slot and refreshes LRU tick on hit.
        unsafe {
            let e = stat_slot(&cs.rel, pi.part_gen, lf);
            if e.is_null() {
                known = false;
                break;
            }
            let er = &mut *e;
            known = stat_is(er, &cs.rel, &pi, lf);
            if known {
                er.used = crate::r3_core_ffi::cachebudget_evict::sift_cache_tick();
                *known_slot = er.tot;
            }
        }
    }
    if known {
        // SAFETY: `cs.known` holds cached totals.
        unsafe { fold_totals(cs, pi.nrows, cs.known) };
        return true;
    }
    cs.part_gen = pi.part_gen;
    cs.part_nrows = pi.nrows;
    cs.part_header_blk = pi.header_blk;
    cs.whole = whole;
    cs.rows = 0;
    let empty = ColTotalsAcc::empty();
    for t in tots {
        *t = ColTotals {
            nn: empty.nn,
            sum_lo: empty.sum_lo,
            sum_hi: empty.sum_hi,
            min: empty.min,
            max: empty.max,
        };
    }
    false
}

/// Accumulate live integer values from batch `b` into `cs`; returns live count or `u64::MAX`.
///
/// # Safety
/// `cs` and `b` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_colstat_note(cs: *mut AggColStat, b: *const c_void) -> u64 {
    // SAFETY: `cs` is valid.
    let cs = unsafe { &mut *cs };
    if !cs.whole {
        return u64::MAX;
    }
    let mut part_gen = 0u64;
    let mut has_part = false;
    let mut n: c_int = 0;
    let mut live_ptr: *const u64 = ptr::null();
    // SAFETY: `b` is valid.
    unsafe {
        sift_f2e_pg_colstat_batch_info(b, &mut part_gen, &mut has_part, &mut n, &mut live_ptr);
    }
    if !has_part || part_gen != cs.part_gen {
        return u64::MAX;
    }
    let n_usize = n.max(0) as usize;
    let words = n_usize.div_ceil(64);
    // SAFETY: `live_ptr` covers `words` u64s; `cs.leaf` and `cs.tot` cover `cs.nleaf` entries.
    let (live_sl, leaves, tots) = unsafe {
        (
            slice_from_raw_opt(live_ptr, words),
            slice_from_raw_opt(cs.leaf.cast_const(), cs.nleaf.max(0) as usize),
            slice_from_raw_mut_opt(cs.tot, cs.nleaf.max(0) as usize),
        )
    };
    let live = count_live_words(live_sl, n_usize);
    cs.rows += live;
    for (&lf, tk) in leaves.iter().zip(tots.iter_mut()) {
        let mut ints: *const i64 = ptr::null();
        let mut isnull: *const bool = ptr::null();
        // SAFETY: extracts `b->views[lf]` with `n_usize` rows.
        let (x_sl, nl_sl) = unsafe {
            sift_f2e_pg_colstat_batch_leaf_view(b, lf, &mut ints, &mut isnull);
            (
                slice_from_raw_opt(ints, n_usize),
                slice_from_raw_opt(isnull, n_usize),
            )
        };
        let mut acc = ColTotalsAcc {
            nn: tk.nn,
            sum_lo: tk.sum_lo,
            sum_hi: tk.sum_hi,
            min: tk.min,
            max: tk.max,
        };
        let mut off = 0usize;
        while off < n_usize {
            let chunk = SIFT_VEC_LEN.min(n_usize - off);
            acc.accumulate_slice(x_sl, nl_sl, live_sl, off, chunk);
            off += SIFT_VEC_LEN;
        }
        tk.nn = acc.nn;
        tk.sum_lo = acc.sum_lo;
        tk.sum_hi = acc.sum_hi;
        tk.min = acc.min;
        tk.max = acc.max;
    }
    live
}

/// Flush and finish the column-totals collector.
///
/// # Safety
/// `cs` must point to a valid `AggColStat`.
pub(crate) unsafe fn colstat_end_impl(cs: *mut AggColStat) {
    // SAFETY: `cs` is valid.
    let cs = unsafe { &mut *cs };
    // SAFETY: flushes final part if any.
    unsafe { keep_part(cs) };
    cs.whole = false;
}
