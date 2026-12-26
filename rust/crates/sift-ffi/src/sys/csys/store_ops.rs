//! Live C-ABI cutover for `src/core/store/ops.c` (deleted).
//!
//! Manages the multi-format `SiftStoreOps` provider registry and computes
//! cross-format capability intersections (`sift_store_caps_intersect`) for
//! partitioned tables spanning multiple storage formats.

use crate::bm25::status::status_ok;
pub(crate) use crate::sys::crt::host::store_host::{
    sift_store_host_call_owns_rel, sift_store_host_catalog_am, sift_store_host_mcxt_alloc,
    sift_store_host_note_foreign_probe, sift_store_host_raise_invariant,
    sift_store_host_raise_no_owner, sift_store_host_relid_relam,
};
use crate::try_status;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

pub const SIFT_STORE_OPS_MAX: usize = 8;

pub(crate) type OwnsRelFn = unsafe extern "C" fn(u32, bool) -> bool;

/// Exact C-ABI mirror of `SiftOrderOps` in `src/core/store/ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct COrderOps {
    pub sorted_by: *const c_void,
    pub lead_att: *const c_void,
    pub scan_rows: *const c_void,
    pub rows_end: *const c_void,
    pub rows_serves: u8,
    pub walk_rows: *const c_void,
    pub topn_open: *const c_void,
}

/// Exact C-ABI mirror of `SiftZoneOps` in `src/core/store/ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CZoneOps {
    pub table_text: bool,
    pub table_star: bool,
    pub table_json: bool,
    pub batch_cols: c_int,
    pub in_keys_max: u32,
    pub compile_quals: *const c_void,
    pub bind_quals: *const c_void,
    pub quals_keys: *const c_void,
    pub scan_table: *const c_void,
    pub scan_run: *const c_void,
    pub scan_arms: *const c_void,
}

/// Exact C-ABI mirror of `SiftJsonbOps` in `src/core/store/ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CJsonbOps {
    pub key_leaf: *const c_void,
    pub member_leaf: *const c_void,
    pub key_exists: bool,
    pub key_presence: bool,
    pub exact_values: bool,
    pub array_length: bool,
    pub unnest_keys: bool,
    pub paths_plan_cheap: *const c_void,
    pub paths_exact: *const c_void,
    pub recordset_exact: *const c_void,
    pub float8_paths_bounded: *const c_void,
    pub int_casts: bool,
    pub doc_presence: bool,
    pub row_quals: bool,
    pub path_casts: bool,
    pub raise_after_quals: bool,
    pub raise_after_filter: bool,
    pub raise_in_groups: bool,
    pub unnest_raise_rows: bool,
    pub tests_raise_in_groups: bool,
    pub streams: bool,
    pub where_flags: bool,
    pub table_elems: bool,
    pub path_declared: *const c_void,
    pub unnest_run: *const c_void,
    pub unnest_arms: *const c_void,
    pub unnest_two_level: *const c_void,
    pub unnest_two_level_multi: *const c_void,
    pub two_lookup_distinct_ok: *const c_void,
    pub two_gran_set_new: *const c_void,
    pub two_scope_eligible: *const c_void,
    pub two_stream_specs: *const c_void,
    pub two_scope_level: *const c_void,
    pub unnest_par: *const c_void,
}

/// Exact C-ABI mirror of `SiftScopeOps` in `src/core/store/ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeOps {
    pub readable: *const c_void,
    pub readiness: *const c_void,
    pub derived_readiness: *const c_void,
    pub nscopes: *const c_void,
    pub layout: *const c_void,
    pub derived_layout: *const c_void,
    pub excl_ok: *const c_void,
    pub ring_col: *const c_void,
    pub key_codes: *const c_void,
    pub exec: *const c_void,
    pub key_members: *const c_void,
    pub upper_paths: *const c_void,
    pub topk_paths: *const c_void,
    pub route_key: *const c_void,
    pub route_member: *const c_void,
    pub key_rows: *const c_void,
    pub topk_window_in_reach: *const c_void,
    pub members_covered: *const c_void,
    pub key_summary_state: *const c_void,
    pub route_share_est: *const c_void,
    pub build_router: *const c_void,
    pub build_member_router: *const c_void,
    pub router_nparts: *const c_void,
    pub router_counts: *const c_void,
    pub router_equal: *const c_void,
    pub router_intersect: *const c_void,
    pub probe_members: *const c_void,
}

/// Exact C-ABI mirror of `SiftHybridOps` in `src/core/store/ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHybridOps {
    pub numeric_keys: bool,
    pub facet_docvalues: bool,
    pub scan: *const c_void,
    pub survey: *const c_void,
    pub table_has_preds: *const c_void,
    pub fold_begin: *const c_void,
    pub fold_cols: *const c_void,
    pub fold_batch_scored: *const c_void,
    pub fold_end: *const c_void,
    pub can_hybrid: *const c_void,
    pub open_hybrid: *const c_void,
    pub batch_scores: *const c_void,
}

/// Exact C-ABI mirror of `SiftStoreOps` in `src/core/store/ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStoreOps {
    pub name: *const c_char,
    pub any_am: bool,
    pub owns_rel: Option<OwnsRelFn>,
    pub schema: *const c_void,
    pub stats: *const c_void,
    pub open: *const c_void,
    pub leaf_holds: *const c_void,
    pub card_view: *const c_void,
    pub cached_open: *const c_void,
    pub range_prune: *const c_void,
    pub card_leaf: *const c_void,
    pub delta: *const c_void,
    pub order: *const COrderOps,
    pub preagg: *const c_void,
    pub scope: *const CScopeOps,
    pub hybrid: *const CHybridOps,
    pub gpu: *const c_void,
    pub zone: *const CZoneOps,
    pub dict: *const c_void,
    pub par: *const c_void,
    pub jsonb: *const CJsonbOps,
    pub conn: *const c_void,
}

struct OpsRegistry {
    ops: [*const CStoreOps; SIFT_STORE_OPS_MAX],
    len: usize,
    any_am: bool,
}

impl OpsRegistry {
    const fn new() -> Self {
        Self {
            ops: [ptr::null(); SIFT_STORE_OPS_MAX],
            len: 0,
            any_am: false,
        }
    }

    fn refresh_any_am(&mut self) {
        self.any_am = false;
        for i in 0..self.len {
            // SAFETY: registered `CStoreOps` pointers live for the backend's lifetime (or until unregistered).
            if unsafe { (*self.ops[i]).any_am } {
                self.any_am = true;
                return;
            }
        }
    }
}

thread_local! {
    static STORE_OPS: RefCell<OpsRegistry> = const { RefCell::new(OpsRegistry::new()) };
}

/// Core FFI entry for `sift_store_ops_register`.
///
/// # Safety
/// `ops` must be a valid static/long-lived `SiftStoreOps` pointer; `err` valid.
pub(crate) unsafe extern "C" fn sift_rs_store_ops_register(
    ops: *const CStoreOps,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let valid = if ops.is_null() {
        false
    } else {
        // SAFETY: `ops` is non-null.
        let o = unsafe { &*ops };
        let order_ok = if o.order.is_null() {
            true
        } else {
            // SAFETY: `o.order` is non-null.
            let ord = unsafe { &*o.order };
            !ord.sorted_by.is_null() && !ord.lead_att.is_null()
        };
        !o.name.is_null()
            && o.owns_rel.is_some()
            && !o.schema.is_null()
            && !o.stats.is_null()
            && !o.open.is_null()
            && !o.leaf_holds.is_null()
            && order_ok
    };
    if !valid {
        // SAFETY: raises invariant error inside `SIFT_HOST_TRY`.
        return unsafe {
            sift_store_host_raise_invariant(
                c"sift: incomplete SiftStoreOps registration".as_ptr(),
                err,
            )
        };
    }

    let overflow = STORE_OPS.with(|cell| {
        let mut reg = cell.borrow_mut();
        for i in 0..reg.len {
            if reg.ops[i] == ops {
                return false;
            }
        }
        if reg.len >= SIFT_STORE_OPS_MAX {
            return true;
        }
        let idx = reg.len;
        reg.ops[idx] = ops;
        reg.len += 1;
        // SAFETY: `ops` is non-null.
        if unsafe { (*ops).any_am } {
            reg.any_am = true;
        }
        false
    });

    if overflow {
        // SAFETY: raises invariant error inside `SIFT_HOST_TRY`.
        return unsafe {
            sift_store_host_raise_invariant(c"sift: too many SiftStoreOps providers".as_ptr(), err)
        };
    }
    SiftStatus::Ok
}

/// Unregisters a previously registered `SiftStoreOps` provider.
///
/// # Safety
/// `ops` may be any pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_ops_unregister(ops: *const CStoreOps) {
    STORE_OPS.with(|cell| {
        let mut reg = cell.borrow_mut();
        for i in 0..reg.len {
            if reg.ops[i] == ops {
                for j in (i + 1)..reg.len {
                    reg.ops[j - 1] = reg.ops[j];
                }
                reg.len -= 1;
                let last = reg.len;
                reg.ops[last] = ptr::null();
                reg.refresh_any_am();
                return;
            }
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_store_ops_may_own(relam: u32, is_table: bool) -> bool {
    // SAFETY: reads `sift_catalog()->tbl_am` or `col_am`.
    let cat_am = unsafe { sift_store_host_catalog_am(is_table) };
    if relam != 0 && relam == cat_am {
        return true;
    }
    STORE_OPS.with(|cell| cell.borrow().any_am)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_store_ops_any() -> bool {
    STORE_OPS.with(|cell| cell.borrow().len > 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_store_ops_any_am() -> bool {
    STORE_OPS.with(|cell| cell.borrow().any_am)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_store_ops_count() -> c_int {
    STORE_OPS.with(|cell| cell.borrow().len as c_int)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_store_ops_at(i: c_int) -> *const CStoreOps {
    STORE_OPS.with(|cell| {
        let reg = cell.borrow();
        if i < 0 || (i as usize) >= reg.len {
            ptr::null()
        } else {
            reg.ops[i as usize]
        }
    })
}

/// Core FFI entry for `sift_store_ops_for_oid`.
///
/// # Safety
/// `out_ops` and `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_store_ops_for_oid(
    relid: u32,
    is_table: bool,
    out_ops: *mut *const CStoreOps,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `out_ops`.
    unsafe { *out_ops = ptr::null() };
    if relid == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: looks up relation AM OID from syscache.
    let relam = unsafe { sift_store_host_relid_relam(relid) };
    if !sift_store_ops_may_own(relam, is_table) {
        if !is_table {
            // SAFETY: updates foreign probe test counter.
            unsafe { sift_store_host_note_foreign_probe() };
        }
        return SiftStatus::Ok;
    }
    // Snapshot registered providers so `owns_rel` can safely re-enter without borrowing `STORE_OPS`.
    let (snapshot, len) = STORE_OPS.with(|cell| {
        let reg = cell.borrow();
        (reg.ops, reg.len)
    });
    for &p in &snapshot[..len] {
        // SAFETY: `p` is a valid registered `CStoreOps`.
        let Some(owns_fn) = (unsafe { (*p).owns_rel }) else {
            continue;
        };
        let mut owned = false;
        // SAFETY: calls `owns_rel` inside `SIFT_HOST_TRY`.
        try_status!(unsafe {
            sift_store_host_call_owns_rel(owns_fn, relid, is_table, &mut owned, err)
        });
        if owned {
            // SAFETY: caller provides writable `out_ops`.
            unsafe { *out_ops = p };
            return SiftStatus::Ok;
        }
    }
    SiftStatus::Ok
}

/// Core FFI entry for `sift_store_ops_require`.
///
/// # Safety
/// `out_ops` and `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_store_ops_require(
    relid: u32,
    is_table: bool,
    out_ops: *mut *const CStoreOps,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `sift_rs_store_ops_for_oid`.
    try_status!(unsafe { sift_rs_store_ops_for_oid(relid, is_table, out_ops, err) });
    // SAFETY: `out_ops` is valid.
    if unsafe { *out_ops }.is_null() {
        // SAFETY: raises `ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE` inside `SIFT_HOST_TRY`.
        return unsafe { sift_store_host_raise_no_owner(relid, err) };
    }
    SiftStatus::Ok
}

#[inline]
fn both_ptr<T>(a: *const T, b: *const T) -> *const T {
    if !b.is_null() { a } else { ptr::null() }
}

unsafe fn alloc_copy<T: Copy>(
    cx: *mut c_void,
    val: T,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let mut raw: *mut c_void = ptr::null_mut();
    // SAFETY: allocates in PG `MemoryContext cx` inside `SIFT_HOST_TRY`.
    status_ok(unsafe { sift_store_host_mcxt_alloc(cx, core::mem::size_of::<T>(), &mut raw, err) })?;
    let typed = raw as *mut T;
    // SAFETY: `typed` points to newly allocated `size_of::<T>()` bytes.
    unsafe { ptr::write(typed, val) };
    Ok(typed)
}

unsafe fn order_intersect(
    a: *const COrderOps,
    b: *const COrderOps,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*const COrderOps, SiftStatus> {
    if a == b || a.is_null() || b.is_null() {
        return Ok(if a == b { a } else { ptr::null() });
    }
    // SAFETY: both `a` and `b` are non-null.
    let (ar, br) = unsafe { (&*a, &*b) };
    let mut o = *ar;
    o.scan_rows = both_ptr(ar.scan_rows, br.scan_rows);
    o.rows_serves = if !o.scan_rows.is_null() {
        ar.rows_serves & br.rows_serves
    } else {
        0
    };
    o.topn_open = both_ptr(ar.topn_open, br.topn_open);
    // SAFETY: allocates `COrderOps` in `cx`.
    unsafe { alloc_copy(cx, o, err) }.map(|p| p as *const COrderOps)
}

unsafe fn zone_intersect(
    a: *const CZoneOps,
    b: *const CZoneOps,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*const CZoneOps, SiftStatus> {
    if a == b || a.is_null() || b.is_null() {
        return Ok(if a == b { a } else { ptr::null() });
    }
    // SAFETY: both `a` and `b` are non-null.
    let (ar, br) = unsafe { (&*a, &*b) };
    let mut o = *ar;
    o.table_text = ar.table_text && br.table_text;
    o.table_star = ar.table_star && br.table_star;
    o.table_json = ar.table_json && br.table_json;
    o.batch_cols = if ar.batch_cols == 0 {
        br.batch_cols
    } else if br.batch_cols == 0 {
        ar.batch_cols
    } else {
        ar.batch_cols.min(br.batch_cols)
    };
    o.in_keys_max = ar.in_keys_max.min(br.in_keys_max);
    o.scan_table = both_ptr(ar.scan_table, br.scan_table);
    o.scan_run = both_ptr(ar.scan_run, br.scan_run);
    o.scan_arms = both_ptr(ar.scan_arms, br.scan_arms);
    // SAFETY: allocates `CZoneOps` in `cx`.
    unsafe { alloc_copy(cx, o, err) }.map(|p| p as *const CZoneOps)
}

unsafe fn jsonb_intersect(
    a: *const CJsonbOps,
    b: *const CJsonbOps,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*const CJsonbOps, SiftStatus> {
    if a == b || a.is_null() || b.is_null() {
        return Ok(if a == b { a } else { ptr::null() });
    }
    // SAFETY: both `a` and `b` are non-null.
    let (ar, br) = unsafe { (&*a, &*b) };
    let mut o = *ar;
    o.key_exists = ar.key_exists && br.key_exists;
    o.key_presence = ar.key_presence && br.key_presence;
    o.exact_values = ar.exact_values && br.exact_values;
    o.array_length = ar.array_length && br.array_length;
    o.unnest_keys = ar.unnest_keys && br.unnest_keys;
    o.int_casts = ar.int_casts && br.int_casts;
    o.doc_presence = ar.doc_presence && br.doc_presence;
    o.row_quals = ar.row_quals && br.row_quals;
    o.path_casts = ar.path_casts && br.path_casts;
    o.raise_after_quals = ar.raise_after_quals && br.raise_after_quals;
    o.raise_after_filter = ar.raise_after_filter && br.raise_after_filter;
    o.raise_in_groups = ar.raise_in_groups && br.raise_in_groups;
    o.unnest_raise_rows = ar.unnest_raise_rows && br.unnest_raise_rows;
    o.tests_raise_in_groups = ar.tests_raise_in_groups && br.tests_raise_in_groups;
    o.streams = ar.streams && br.streams;
    o.where_flags = ar.where_flags && br.where_flags;
    o.table_elems = ar.table_elems && br.table_elems;
    o.paths_plan_cheap = both_ptr(ar.paths_plan_cheap, br.paths_plan_cheap);
    o.paths_exact = both_ptr(ar.paths_exact, br.paths_exact);
    o.float8_paths_bounded = both_ptr(ar.float8_paths_bounded, br.float8_paths_bounded);
    o.unnest_run = both_ptr(ar.unnest_run, br.unnest_run);
    o.unnest_arms = both_ptr(ar.unnest_arms, br.unnest_arms);
    o.unnest_two_level = both_ptr(ar.unnest_two_level, br.unnest_two_level);
    o.unnest_two_level_multi = both_ptr(ar.unnest_two_level_multi, br.unnest_two_level_multi);
    o.two_lookup_distinct_ok = both_ptr(ar.two_lookup_distinct_ok, br.two_lookup_distinct_ok);
    o.two_gran_set_new = both_ptr(ar.two_gran_set_new, br.two_gran_set_new);
    o.unnest_par = both_ptr(ar.unnest_par, br.unnest_par);
    // SAFETY: allocates `CJsonbOps` in `cx`.
    unsafe { alloc_copy(cx, o, err) }.map(|p| p as *const CJsonbOps)
}

unsafe fn scope_intersect(
    a: *const CScopeOps,
    b: *const CScopeOps,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*const CScopeOps, SiftStatus> {
    if a == b || a.is_null() || b.is_null() {
        return Ok(if a == b { a } else { ptr::null() });
    }
    // SAFETY: both `a` and `b` are non-null.
    let (ar, br) = unsafe { (&*a, &*b) };
    let mut o = *ar;
    o.readiness = both_ptr(ar.readiness, br.readiness);
    o.derived_layout = both_ptr(ar.derived_layout, br.derived_layout);
    o.excl_ok = both_ptr(ar.excl_ok, br.excl_ok);
    o.ring_col = both_ptr(ar.ring_col, br.ring_col);
    o.exec = both_ptr(ar.exec, br.exec);
    o.key_members = both_ptr(ar.key_members, br.key_members);
    o.upper_paths = both_ptr(ar.upper_paths, br.upper_paths);
    o.topk_paths = both_ptr(ar.topk_paths, br.topk_paths);
    o.route_key = both_ptr(ar.route_key, br.route_key);
    o.route_member = both_ptr(ar.route_member, br.route_member);
    o.key_rows = both_ptr(ar.key_rows, br.key_rows);
    o.topk_window_in_reach = both_ptr(ar.topk_window_in_reach, br.topk_window_in_reach);
    o.members_covered = both_ptr(ar.members_covered, br.members_covered);
    o.key_summary_state = both_ptr(ar.key_summary_state, br.key_summary_state);
    o.build_router = both_ptr(ar.build_router, br.build_router);
    o.build_member_router = both_ptr(ar.build_member_router, br.build_member_router);
    o.router_nparts = both_ptr(ar.router_nparts, br.router_nparts);
    o.router_counts = both_ptr(ar.router_counts, br.router_counts);
    o.router_equal = both_ptr(ar.router_equal, br.router_equal);
    o.router_intersect = both_ptr(ar.router_intersect, br.router_intersect);
    // SAFETY: allocates `CScopeOps` in `cx`.
    unsafe { alloc_copy(cx, o, err) }.map(|p| p as *const CScopeOps)
}

unsafe fn hybrid_intersect(
    a: *const CHybridOps,
    b: *const CHybridOps,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*const CHybridOps, SiftStatus> {
    if a == b || a.is_null() || b.is_null() {
        return Ok(if a == b { a } else { ptr::null() });
    }
    // SAFETY: both `a` and `b` are non-null.
    let (ar, br) = unsafe { (&*a, &*b) };
    let mut o = *ar;
    o.numeric_keys = ar.numeric_keys && br.numeric_keys;
    o.scan = both_ptr(ar.scan, br.scan);
    o.survey = both_ptr(ar.survey, br.survey);
    o.table_has_preds = both_ptr(ar.table_has_preds, br.table_has_preds);
    o.fold_begin = both_ptr(ar.fold_begin, br.fold_begin);
    o.fold_cols = both_ptr(ar.fold_cols, br.fold_cols);
    o.fold_batch_scored = both_ptr(ar.fold_batch_scored, br.fold_batch_scored);
    o.fold_end = both_ptr(ar.fold_end, br.fold_end);
    o.can_hybrid = both_ptr(ar.can_hybrid, br.can_hybrid);
    o.open_hybrid = both_ptr(ar.open_hybrid, br.open_hybrid);
    o.batch_scores = both_ptr(ar.batch_scores, br.batch_scores);
    // SAFETY: allocates `CHybridOps` in `cx`.
    unsafe { alloc_copy(cx, o, err) }.map(|p| p as *const CHybridOps)
}

/// Core FFI entry for `sift_store_caps_intersect`.
///
/// # Safety
/// `a`, `b` may be null or valid; `cx`, `out_ops`, and `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_store_caps_intersect(
    a: *const CStoreOps,
    b: *const CStoreOps,
    cx: *mut c_void,
    out_ops: *mut *const CStoreOps,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if a == b || a.is_null() || b.is_null() {
        // SAFETY: caller provides writable `out_ops`.
        unsafe { *out_ops = if a == b { a } else { ptr::null() } };
        return SiftStatus::Ok;
    }
    // SAFETY: both `a` and `b` are non-null.
    let (ar, br) = unsafe { (&*a, &*b) };
    let mut o = *ar;
    // SAFETY: each helper allocates in `cx` via `SIFT_HOST_TRY`.
    let res = (|| -> Result<*const CStoreOps, SiftStatus> {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        o.order = unsafe { order_intersect(ar.order, br.order, cx, err) }?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        o.zone = unsafe { zone_intersect(ar.zone, br.zone, cx, err) }?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        o.jsonb = unsafe { jsonb_intersect(ar.jsonb, br.jsonb, cx, err) }?;
        o.preagg = both_ptr(ar.preagg, br.preagg);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        o.scope = unsafe { scope_intersect(ar.scope, br.scope, cx, err) }?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        o.hybrid = unsafe { hybrid_intersect(ar.hybrid, br.hybrid, cx, err) }?;
        o.gpu = both_ptr(ar.gpu, br.gpu);
        o.dict = both_ptr(ar.dict, br.dict);
        o.par = both_ptr(ar.par, br.par);
        o.conn = both_ptr(ar.conn, br.conn);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { alloc_copy(cx, o, err) }?;
        Ok(p as *const CStoreOps)
    })();
    match res {
        Ok(p) => {
            // SAFETY: caller provides writable `out_ops`.
            unsafe { *out_ops = p };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
