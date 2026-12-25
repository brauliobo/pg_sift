//! Rust wrapper over `src/host_pg/agg_plan_pg_join.c` (`sift_jpg_op`), shared
//! `#[repr(C)]` mirrors for join planning/execution structs, and `pg_rs_call`
//! boundary helpers guaranteeing zero `siglongjmp` across Rust stack frames.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::{host_try, run_ffi};
use crate::r3_apc_ffi::join_abi::SIFT_STAR_MAX_KEYS;
use crate::r3_f2_pc_ffi::pg_rs_call;

/// PostgreSQL OID constants shared across join planners & executors.
pub const OID_BOOL: u32 = 16;
pub const OID_INT8: u32 = 20;
pub const OID_INT4: u32 = 23;
pub const OID_TEXT: u32 = 25;
pub const OID_DATE: u32 = 1082;
pub const OID_TIMESTAMP: u32 = 1114;
pub const OID_TIMESTAMPTZ: u32 = 1184;
pub const OID_JSONB: u32 = 3802;
pub const OID_INT4RANGE: u32 = 3904;
pub const OID_TSRANGE: u32 = 3908;
pub const OID_TSTZRANGE: u32 = 3910;
pub const OID_DATERANGE: u32 = 3912;
pub const OID_INT8RANGE: u32 = 3926;

pub use sift_abi::pg::FIRST_NORMAL_OID;
pub const C_COLLATION_OID: u32 = 950;
pub const TEXT_EQUAL_OP: u32 = 98;
pub const F_JSONB_EQ: u32 = 4043;
pub const F_JSONB_BUILD_ARRAY_ANY: u32 = 3271;
pub const BTREE_AM_OID: u32 = 403;

/// PostgreSQL special varno constants (`nodes/primnodes.h`, PG 16+ signed negative values).
pub const INNER_VAR: u32 = (-1i32) as u32;
pub const OUTER_VAR: u32 = (-2i32) as u32;
pub const INDEX_VAR: u32 = (-3i32) as u32;
pub const SIFT_AGG_PGX_RELID: u32 = 1;
pub const SIFT_AGG_XFLAG_VATT: i16 = 0x3000;
pub const SIFT_AGG_ARM_SINGLE: &[u8] = b"single\0";
pub const SIFT_AGG_REFUSE_JOIN: u32 = 9;
pub const SIFT_AGG_REFUSE_JSON_ORDER: u32 = 12;
pub const SAGG_RCAT_EVAL_ORDER: u32 = 1;

/// `SiftAggDeriveKind` discriminants (`src/agg/engine.h`).
pub const SVD_ARITH: u32 = 5;
pub const SVD_NUM_EXPR: u32 = 6;
pub const SVD_PG_EXPR: u32 = 7;

/// C-ABI mirror of `SiftAggGuardDim` (`src/agg/join/pairs.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggGuardDim {
    pub rels: *mut c_void,
    pub mode: u32,
    pub has_on: bool,
    pub nkeys: c_int,
    pub keys: [*const c_void; SIFT_STAR_MAX_KEYS],
    pub null_safe: u32,
}

/// C-ABI mirror of `SiftAggExistsSplit` (`src/agg/exists_plan.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggExistsSplit {
    pub sp: *const c_void,
    pub inner: *const c_void,
    pub cx: *const c_void,
}

/// C-ABI mirror of `SiftBatchFilter` (`src/agg/join/batch_pipe.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBatchFilter {
    pub node: *mut c_void,
    pub state: *mut c_void,
    pub mask: [u64; SIFT_VEC_WORDS],
}

/// C-ABI mirror of `SiftLookupReads` (`src/agg/join/lookup.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLookupReads {
    pub read: f64,
    pub loaded: f64,
    pub index_scans: f64,
    pub probes: f64,
}

/// C-ABI mirror of `SiftAggFoundFact` (`src/agg/join/found.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFoundFact {
    pub ops: *const c_void,
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub snap: *mut c_void,
}

/// C-ABI mirror of `SiftAggFoundStats` (`src/agg/join/found.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggFoundStats {
    pub proofs: u32,
    pub keys: u64,
    pub probes: u64,
    pub why: *const c_char,
}

/// C-ABI mirror of `SiftAggKey` (`src/agg/unique_key.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggKey {
    pub expr: *const c_void,
    pub opno: u32,
    pub collid: u32,
    pub null_safe: bool,
}

impl Default for CSiftAggKey {
    fn default() -> Self {
        Self {
            expr: ptr::null(),
            opno: 0,
            collid: 0,
            null_safe: false,
        }
    }
}

unsafe extern "C" {
    fn sift_jpg_op(
        op: u32,
        a: u64,
        b: u64,
        c: u64,
        inp: *const u64,
        nin: c_int,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_host_pg_mcxt_create_small(
        parent: *mut c_void,
        name: *const c_char,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub(crate) fn mcxt_create_small(parent: u64, name: &CStr) -> Result<u64, SiftError> {
    let mut out: *mut c_void = ptr::null_mut();
    host_try(|eb| {
        // SAFETY: `sift_host_pg_mcxt_create_small` is `SIFT_HOST_TRY`-guarded.
        unsafe { sift_host_pg_mcxt_create_small(p_u64(parent), name.as_ptr(), &mut out, eb) }
    })?;
    Ok(u64_pm(out))
}

pub(crate) fn mcxt_reset(cx: u64) -> Result<(), SiftError> {
    if cx != 0 {
        host_try(|eb| {
            // SAFETY: `sift_host_pg_mcxt_reset` is `SIFT_HOST_TRY`-guarded.
            unsafe { crate::f2a_cube_ffi::abi::sift_host_pg_mcxt_reset(p_u64(cx), eb) }
        })?;
    }
    Ok(())
}

pub(crate) fn mcxt_delete(cx: u64) -> Result<(), SiftError> {
    if cx != 0 {
        host_try(|eb| {
            // SAFETY: `sift_host_pg_mcxt_delete` is `SIFT_HOST_TRY`-guarded.
            unsafe { crate::f2a_cube_ffi::abi::sift_host_pg_mcxt_delete(p_u64(cx), eb) }
        })?;
    }
    Ok(())
}

/// Shared `CustomScan` pipeline batch pump: pulls rows via `next_slot`, evaluates
/// `node`'s qual & projection, and appends passing slots into `out`.
pub(crate) fn pump_pipe_batch<F>(
    node: u64,
    out: &mut crate::r3_ajsp_ffi::join_batch_pipe::CSiftPipeBatch,
    mut next_slot: F,
) -> Result<u64, SiftError>
where
    F: FnMut(u64) -> Result<u64, SiftError>,
{
    let ecxt = jpg4(82, node, 0, 0, &[])?[3];
    let ps1 = jpg4(83, node, 0, 0, &[])?;
    // SAFETY: `out` is initialized.
    unsafe { crate::r3_ajsp_ffi::join_batch_pipe::sift_pipe_batch_reset(out) };
    while usize::from(out.nrows) < sift_abi::agg::SIFT_VEC_LEN {
        let slot = next_slot(ecxt)?;
        if slot == 0 {
            break;
        }
        jpg(106, ecxt, slot, 3)?;
        if ps1[1] != 0 && jpg(100, ps1[1], ecxt, 5)? == 0 {
            continue;
        }
        let proj = if ps1[2] != 0 {
            jpg(100, ps1[2], 0, 6)?
        } else {
            slot
        };
        crate::r3_ajsp_ffi::join_batch_pipe::pipe_batch_append_slot(out, proj)?;
    }
    if out.nrows == 0 {
        return Ok(0);
    }
    // SAFETY: `out` is valid.
    unsafe { crate::r3_ajsp_ffi::join_batch_pipe::sift_pipe_batch_finalize(out) };
    Ok(1)
}

/// Runs `f` across a PostgreSQL `SiftFfiFrame` boundary with zero live `Drop` locals
/// on the Rust stack if `sift_pg_raise_status` longjmps.
#[inline]
pub(crate) fn pg_call(f: impl FnOnce() -> Result<(), SiftError>) {
    // SAFETY: `run_ffi` drops all Rust locals before returning to `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| run_ffi(eb, f)) };
}

/// Runs `f` returning a `Copy` value `T` across `pg_rs_call`.
#[inline]
pub(crate) fn pg_call_ret<T: Copy>(default: T, f: impl FnOnce() -> Result<T, SiftError>) -> T {
    let mut ret = default;
    // SAFETY: `ret` is `Copy` (no `Drop`); `f` drops all locals inside `run_ffi`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            run_ffi(eb, || {
                ret = f()?;
                Ok(())
            })
        });
    }
    ret
}

/// Invokes a `SIFT_HOST_TRY`-guarded PG leaf op in `src/host_pg/agg_plan_pg_join.c`.
#[inline]
pub(crate) fn jpg4(op: u32, a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    host_try(|eb| {
        // SAFETY: `sift_jpg_op` is `SIFT_HOST_TRY`-wrapped; `inp` and `out` match lengths.
        unsafe {
            sift_jpg_op(
                op,
                a,
                b,
                c,
                inp.as_ptr(),
                inp.len() as c_int,
                out.as_mut_ptr(),
                eb,
            )
        }
    })?;
    Ok(out)
}

#[inline]
pub(crate) fn jpg_in(op: u32, a: u64, b: u64, c: u64, inp: &[u64]) -> Result<u64, SiftError> {
    Ok(jpg4(op, a, b, c, inp)?[0])
}

#[inline]
pub(crate) fn jpg(op: u32, a: u64, b: u64, c: u64) -> Result<u64, SiftError> {
    Ok(jpg4(op, a, b, c, &[])?[0])
}

#[inline]
pub(crate) fn u64_p<T>(p: *const T) -> u64 {
    p as usize as u64
}

#[inline]
pub(crate) fn u64_pm<T>(p: *mut T) -> u64 {
    p as usize as u64
}

#[inline]
pub(crate) fn p_u64<T>(v: u64) -> *mut T {
    v as usize as *mut T
}

#[inline]
pub(crate) fn pc_u64<T>(v: u64) -> *const T {
    v as usize as *const T
}

// ---- Common PG List / Bitmapset / AST / Cost helpers ----

pub(crate) fn list_len(l: u64) -> Result<usize, SiftError> {
    if l == 0 {
        return Ok(0);
    }
    Ok(jpg(1, l, 0, 0)? as usize)
}

pub(crate) fn list_nth(l: u64, idx: usize) -> Result<u64, SiftError> {
    jpg(1, l, idx as u64, 1)
}

pub(crate) fn list_nth_oid(l: u64, idx: usize) -> Result<u32, SiftError> {
    Ok(jpg(1, l, idx as u64, 2)? as u32)
}

pub(crate) fn list_nth_int(l: u64, idx: usize) -> Result<i32, SiftError> {
    Ok(jpg(1, l, idx as u64, 3)? as i64 as i32)
}

pub(crate) fn list_append(l: u64, item: u64) -> Result<u64, SiftError> {
    jpg(2, l, item, 0)
}

pub(crate) fn list_append_int(l: u64, val: i32) -> Result<u64, SiftError> {
    jpg(2, l, val as i64 as u64, 1)
}

pub(crate) fn list_append_unique_ptr(l: u64, item: u64) -> Result<u64, SiftError> {
    jpg(2, l, item, 3)
}

pub(crate) fn list_concat_copy(a: u64, b: u64) -> Result<u64, SiftError> {
    jpg(3, a, b, 0)
}

pub(crate) fn list_concat_unique_ptr(a: u64, b: u64) -> Result<u64, SiftError> {
    jpg(3, a, b, 1)
}

pub(crate) fn list_concat(a: u64, b: u64) -> Result<u64, SiftError> {
    jpg(3, a, b, 2)
}

pub(crate) fn list_copy(a: u64) -> Result<u64, SiftError> {
    jpg(3, a, 0, 3)
}

pub(crate) fn list_member_ptr(l: u64, item: u64) -> Result<bool, SiftError> {
    Ok(jpg(4, l, item, 0)? != 0)
}

pub(crate) fn list_member_oid(l: u64, oid: u32) -> Result<bool, SiftError> {
    Ok(jpg(4, l, u64::from(oid), 1)? != 0)
}

pub(crate) fn list_member(l: u64, item: u64) -> Result<bool, SiftError> {
    Ok(jpg(4, l, item, 2)? != 0)
}

pub(crate) fn list_free(l: u64) -> Result<(), SiftError> {
    if l != 0 {
        jpg(7, l, 0, 0)?;
    }
    Ok(())
}

pub(crate) fn list_make_ptrs(items: &[u64]) -> Result<u64, SiftError> {
    jpg_in(500, 0, 0, 0, items)
}

pub(crate) fn list_make_ints(items: &[i32]) -> Result<u64, SiftError> {
    let vals: Vec<u64> = items.iter().map(|&x| x as i64 as u64).collect();
    jpg_in(500, 0, 0, 1, &vals)
}

pub(crate) fn bms_members(bms: u64) -> Result<Vec<u32>, SiftError> {
    let mut out = Vec::new();
    if bms == 0 {
        return Ok(out);
    }
    let mut base = 0u32;
    loop {
        let ch = jpg4(500, bms, u64::from(base), 3, &[])?;
        for (wi, &w) in ch[..3].iter().enumerate() {
            let mut bits = w;
            while bits != 0 {
                let tz = bits.trailing_zeros();
                out.push(base + (wi as u32) * 64 + tz);
                bits &= bits - 1;
            }
        }
        if ch[3] == 0 {
            break;
        }
        base = ch[3] as u32;
    }
    Ok(out)
}

pub(crate) fn bms_from_u32s(ids: &[u32]) -> Result<u64, SiftError> {
    let vals: Vec<u64> = ids.iter().map(|&x| u64::from(x)).collect();
    jpg_in(500, 0, 0, 2, &vals)
}

pub(crate) fn bms_add(bms: u64, m: i32) -> Result<u64, SiftError> {
    jpg(5, bms, m as u64, 0)
}

pub(crate) fn bms_del(bms: u64, m: i32) -> Result<u64, SiftError> {
    jpg(5, bms, m as u64, 1)
}

pub(crate) fn bms_copy(bms: u64) -> Result<u64, SiftError> {
    jpg(5, bms, 0, 2)
}

pub(crate) fn bms_union(a: u64, b: u64) -> Result<u64, SiftError> {
    jpg(5, a, b, 3)
}

pub(crate) fn bms_intersect(a: u64, b: u64) -> Result<u64, SiftError> {
    jpg(5, a, b, 4)
}

pub(crate) fn bms_singleton(m: u32) -> Result<u64, SiftError> {
    jpg(5, u64::from(m), 0, 6)
}

pub(crate) fn bms_overlap(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(jpg(6, a, b, 0)? != 0)
}

pub(crate) fn bms_is_subset(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(jpg(6, a, b, 1)? != 0)
}

pub(crate) fn bms_equal(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(jpg(6, a, b, 2)? != 0)
}

pub(crate) fn bms_is_member(bms: u64, m: u32) -> Result<bool, SiftError> {
    Ok(jpg(6, bms, u64::from(m), 3)? != 0)
}

pub(crate) fn bms_num_members(bms: u64) -> Result<usize, SiftError> {
    Ok(jpg(6, bms, 0, 4)? as usize)
}

pub(crate) fn bms_free(bms: u64) -> Result<(), SiftError> {
    if bms != 0 {
        jpg(7, bms, 0, 1)?;
    }
    Ok(())
}

pub(crate) fn bms_mask_u64x4(bms: u64) -> Result<[u64; 4], SiftError> {
    let mut w = [0u64; 4];
    for r in bms_members(bms)? {
        if r < 256 {
            w[(r >> 6) as usize] |= 1u64 << (r & 63);
        }
    }
    Ok(w)
}

pub(crate) fn pg_node_tag(n: u64) -> Result<u32, SiftError> {
    Ok(jpg(10, n, 0, 0)? as u32)
}

pub(crate) fn pg_equal(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(jpg(11, a, b, 0)? != 0)
}

pub(crate) fn pg_copy_object(n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    jpg(11, n, 0, 1)
}

pub(crate) fn pg_node_to_string(n: u64) -> Result<String, SiftError> {
    let p = jpg(11, n, 0, 2)?;
    if p == 0 {
        return Ok(String::new());
    }
    // SAFETY: `nodeToString` returns a valid NUL-terminated palloc'd C string.
    let s = unsafe { CStr::from_ptr(pc_u64::<c_char>(p)) }
        .to_string_lossy()
        .into_owned();
    jpg(107, p, 0, 6)?;
    Ok(s)
}

pub(crate) fn pg_expr_type(n: u64) -> Result<u32, SiftError> {
    Ok(jpg4(30, n, 0, 0, &[])?[0] as u32)
}

pub(crate) fn pg_expr_type_mod_coll(n: u64) -> Result<(u32, i32, u32), SiftError> {
    let o = jpg4(30, n, 0, 0, &[])?;
    Ok((o[0] as u32, o[1] as i64 as i32, o[2] as u32))
}

pub(crate) fn pg_var_info(v: u64) -> Result<(u32, i16, u32, u32, i32, u32, bool), SiftError> {
    let o = jpg4(31, v, 0, 0, &[])?;
    Ok((
        o[0] as u32,
        (o[0] >> 32) as i32 as i16,
        o[1] as u32,
        (o[1] >> 32) as u32,
        o[2] as i32,
        (o[2] >> 32) as u32,
        o[3] != 0,
    ))
}

pub(crate) fn pg_pull_varnos(root: u64, n: u64) -> Result<u64, SiftError> {
    jpg(13, root, n, 0)
}

pub(crate) fn pg_pull_var_clause(n: u64) -> Result<u64, SiftError> {
    jpg(13, n, 0, 1)
}

pub(crate) fn pg_plain_var(n: u64) -> Result<u64, SiftError> {
    jpg(123, n, 0, 0)
}

pub(crate) fn pg_strip_relabel(n: u64) -> Result<u64, SiftError> {
    jpg(123, n, 0, 1)
}

pub(crate) fn pg_cfi(check_stack: bool) -> Result<(), SiftError> {
    jpg(154, u64::from(check_stack), 0, 0)?;
    Ok(())
}

/// Reads a nullable C string pointer as `&str`.
///
/// # Safety
/// `p` must be null or point to a valid NUL-terminated C string.
pub(crate) unsafe fn opt_cstr<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: caller upholds `p` validity.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

/// Snapshot of PostgreSQL cost & planner GUCs.
#[derive(Copy, Clone, Debug)]
pub(crate) struct PgCostGucs {
    pub seq_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub disable_cost: f64,
    pub enable_sort: bool,
    pub enable_hashjoin: bool,
    pub enable_mergejoin: bool,
    pub enable_nestloop: bool,
    pub sift_enable_agg: bool,
    pub sift_planning_without_sift_agg: bool,
    pub max_parallel_workers_per_gather: i32,
    pub blcksz: u32,
    pub planner_epoch: u64,
}

pub(crate) fn pg_cost_gucs() -> Result<PgCostGucs, SiftError> {
    let a = jpg4(74, 0, 0, 0, &[])?;
    let b = jpg4(75, 0, 0, 0, &[])?;
    let fl = b[2];
    Ok(PgCostGucs {
        seq_page_cost: f64::from_bits(a[0]),
        cpu_tuple_cost: f64::from_bits(a[1]),
        cpu_operator_cost: f64::from_bits(a[2]),
        cpu_index_tuple_cost: f64::from_bits(a[3]),
        disable_cost: f64::from_bits(b[0]),
        enable_sort: (fl & 1) != 0,
        enable_hashjoin: (fl & 2) != 0,
        enable_mergejoin: (fl & 4) != 0,
        enable_nestloop: (fl & 8) != 0,
        sift_enable_agg: (fl & 16) != 0,
        sift_planning_without_sift_agg: (fl & 32) != 0,
        max_parallel_workers_per_gather: (fl >> 16) as u32 as i32,
        blcksz: b[3] as u32,
        planner_epoch: b[3] >> 32,
    })
}

/// Owns a heap-allocated Rust `Box<T>` inside a PG `MemoryContext` via `sift_rs_own`
/// (through `SIFT_HOST_TRY`-guarded `sift_jpg_op`), ensuring zero leaks even on ERROR.
pub(crate) fn pg_own_box<T>(cx: u64, val: T) -> Result<(*mut T, *mut c_void), SiftError> {
    unsafe extern "C" fn drop_t<T>(p: *mut c_void) {
        if !p.is_null() {
            // SAFETY: `p` was created by `Box::into_raw` in `pg_own_box::<T>`.
            drop(unsafe { Box::from_raw(p.cast::<T>()) });
        }
    }
    let raw = Box::into_raw(Box::new(val));
    let drop_fn: unsafe extern "C" fn(*mut c_void) = drop_t::<T>;
    match jpg_in(155, cx, u64_pm(raw), 0, &[drop_fn as usize as u64]) {
        Ok(slot) => Ok((raw, p_u64(slot))),
        Err(e) => {
            // SAFETY: `sift_rs_own` failed (e.g. OOM); reclaim `raw` before propagating error.
            drop(unsafe { Box::from_raw(raw) });
            Err(e)
        }
    }
}

/// Drops a `pg_own_box` slot immediately (e.g. in `EndCustomScan`), disarming the context callback.
pub(crate) fn pg_drop_owned_slot(slot: *mut c_void) -> Result<(), SiftError> {
    if !slot.is_null() {
        jpg(155, u64_pm(slot), 0, 1)?;
    }
    Ok(())
}

/// Shared `EndCustomScan` teardown: clears `st->rs`, runs `cleanup(scan_slot, state_ptr)`
/// returning the `own_slot`, and drops the owned box.
pub(crate) fn cscan_end_owned<T, F>(node: u64, cleanup: F) -> Result<u64, SiftError>
where
    F: FnOnce(u64, *mut T) -> Result<*mut c_void, SiftError>,
{
    let cs = jpg4(94, node, 0, 0, &[])?;
    if cs[2] != 0 {
        let slot = cleanup(cs[0], p_u64::<T>(cs[2]))?;
        jpg(94, node, 0, 2)?;
        pg_drop_owned_slot(slot)?;
    }
    Ok(0)
}

/// Dispatches `CustomPathMethods::PlanCustomPath` (`kind`: 0=join, 1=asof, 2=bagg, 3=push).
///
/// # Safety
/// All pointers are valid PG planner pointers for the duration of the call.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_join_cscan_plan(
    kind: u32,
    root: *mut c_void,
    rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    clauses: *mut c_void,
    custom_plans: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `err` is valid writable `SiftErrBuf` from `SIFT_RS_CALL`.
    unsafe {
        run_ffi(err, || {
            let (r, rl, b, tl, cl, cp) = (
                u64_pm(root),
                u64_pm(rel),
                u64_pm(best),
                u64_pm(tlist),
                u64_pm(clauses),
                u64_pm(custom_plans),
            );
            let plan = match kind {
                0 => crate::r3_ajsp_ffi::join_hash_exec::join_plan_path(r, rl, b, tl, cl, cp)?,
                1 => crate::agg2_planner_ffi::join_asof_exec_ffi::asof_plan_path(
                    r, rl, b, tl, cl, cp,
                )?,
                2 => crate::agg2_planner_ffi::join_batch_agg_ffi::bagg_plan_path(
                    r, rl, b, tl, cl, cp,
                )?,
                3 => crate::flip6_planner::join_push_ffi::push_plan_path(r, rl, b, tl, cl, cp)?,
                _ => 0,
            };
            if !out.is_null() {
                *out = p_u64(plan);
            }
            Ok(())
        })
    }
}

/// Dispatches `CustomExecMethods` callbacks (`kind`: 0=join, 1=asof, 2=bagg, 3=push).
///
/// # Safety
/// All pointers are valid PG executor pointers for the duration of the call.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_join_cscan_exec(
    kind: u32,
    op: u32,
    node: *mut c_void,
    a: *mut c_void,
    b: *mut c_void,
    flags: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `err` is valid writable `SiftErrBuf` from `SIFT_RS_CALL`.
    unsafe {
        run_ffi(err, || {
            let (n, pa, pb) = (u64_pm(node), u64_pm(a), u64_pm(b));
            let val = match kind {
                0 => crate::r3_ajsp_ffi::join_hash_exec::join_cscan_exec(op, n, pa, pb, flags)?,
                1 => crate::agg2_planner_ffi::join_asof_exec_ffi::asof_cscan_exec(
                    op, n, pa, pb, flags,
                )?,
                2 => crate::agg2_planner_ffi::join_batch_agg_ffi::bagg_cscan_exec(
                    op, n, pa, pb, flags,
                )?,
                3 => crate::flip6_planner::join_push_ffi::push_cscan_exec(op, n, pa, pb, flags)?,
                _ => 0,
            };
            if !out.is_null() {
                *out = val;
            }
            Ok(())
        })
    }
}

/// Dispatches C->Rust function-pointer callbacks (fact compile/add, gjoin filter, jpar build,
/// asof dim_next/retain, push group_next, batch next/reset, mcxt reset, expr walk/mutate, ps walk).
///
/// # Safety
/// All pointers are valid for the active callback invocation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_join_cb_dispatch(
    kind: u32,
    ctx: *mut c_void,
    a: u64,
    b: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `err` is valid writable `SiftErrBuf` from `SIFT_RS_CALL`.
    unsafe {
        run_ffi(err, || {
            let val = match kind {
                1 => crate::flip6_planner::join_plan_ffi::cb_join_compile(ctx, a)?,
                2 => {
                    crate::flip6_planner::join_plan_ffi::cb_join_add(ctx, a)?;
                    0
                }
                3 => crate::r3_ajsp_ffi::join_hash_exec::cb_gjoin_filter(ctx, a)?,
                4 => {
                    crate::r3_ajsp_ffi::join_hash_exec::cb_jpar_build(ctx, a != 0, b)?;
                    0
                }
                5 => crate::agg2_planner_ffi::join_asof_exec_ffi::cb_dim_next(ctx, a)?,
                6 => {
                    crate::agg2_planner_ffi::join_asof_exec_ffi::cb_dim_retain(ctx, a)?;
                    0
                }
                7 => crate::flip6_planner::join_push_ffi::cb_push_group_next(ctx, a)?,
                8 => crate::r3_ajsp_ffi::join_hash_exec::cb_join_batch_next(ctx, a)?,
                9 => {
                    crate::r3_ajsp_ffi::join_hash_exec::cb_join_batch_reset(ctx)?;
                    0
                }
                10 => crate::agg2_planner_ffi::join_batch_agg_ffi::cb_bagg_batch_next(ctx, a)?,
                11 => {
                    crate::agg2_planner_ffi::join_batch_agg_ffi::cb_bagg_batch_reset(ctx)?;
                    0
                }
                12 => {
                    sift_col_api::agg_join::rels_ops::reset_plan_rels_if(u64_pm(ctx));
                    0
                }
                13 => {
                    crate::r3_ajsp_ffi::join_batch_pipe::batch_reg_forget(ctx);
                    0
                }
                14 => {
                    crate::agg2_planner_ffi::join_shared_dim_ffi::shared_dim_forget(ctx);
                    0
                }
                15 => cb_expr_mutate_dispatch(ctx, a)?,
                16 => cb_expr_walk_dispatch(ctx, a)?,
                17 => crate::r3_ajsp_ffi::join_lookup_found::cb_lookup_reads_walk(ctx, a)?,
                _ => 0,
            };
            if !out.is_null() {
                *out = val;
            }
            Ok(())
        })
    }
}

/// Tagged context header for generic `expression_tree_mutator` / `expression_tree_walker` callbacks.
#[repr(C)]
pub(crate) struct ExprCbHeader {
    pub kind: u32,
}

fn cb_expr_mutate_dispatch(ctx: *mut c_void, node: u64) -> Result<u64, SiftError> {
    if ctx.is_null() {
        return Ok(node);
    }
    // SAFETY: every mutator context begins with `ExprCbHeader`.
    let kind = unsafe { (*ctx.cast::<ExprCbHeader>()).kind };
    match kind {
        1 => crate::tbc_rest_ffi::agg_join_ffi::cb_mutate_pair_var(ctx, node),
        2 => crate::tbc_rest_ffi::agg_join_ffi::cb_mutate_unnulled(node),
        3 => crate::tbc_rest_ffi::agg_join_ffi::cb_mutate_subst_vars(ctx, node),
        4 => crate::tbc_rest_ffi::agg_join_ffi::cb_mutate_strip_covered(ctx, node),
        5 => crate::tbc_rest_ffi::agg_join_ffi::cb_mutate_subst_values(ctx, node),
        6 => crate::tbc_rest_ffi::agg_join_ffi::cb_mutate_pgexpr_fact_var(ctx, node),
        7 => crate::r3_ajsp_ffi::join_hash_exec::cb_mutate_remap_join_vars(ctx, node),
        8 => crate::agg2_planner_ffi::join_batch_agg_ffi::cb_mutate_remap_outer(ctx, node),
        9 => crate::flip6_planner::join_push_ffi::cb_mutate_strip_safe_now(ctx, node),
        10 => crate::agg2_planner_ffi::join_shared_dim_ffi::cb_mutate_rewrite_expr(ctx, node),
        _ => Ok(node),
    }
}

fn cb_expr_walk_dispatch(ctx: *mut c_void, node: u64) -> Result<u64, SiftError> {
    if ctx.is_null() {
        return Ok(0);
    }
    // SAFETY: every walker context begins with `ExprCbHeader`.
    let kind = unsafe { (*ctx.cast::<ExprCbHeader>()).kind };
    let hit = match kind {
        1 => crate::tbc_rest_ffi::agg_join_ffi::cb_walk_subplan_may_vary(ctx, node)?,
        2 => crate::r3_ajsp_ffi::join_batch_pipe::cb_walk_outer_cols(ctx, node)?,
        3 => crate::agg2_planner_ffi::join_batch_agg_ffi::cb_walk_vars_in_target(ctx, node)?,
        4 => crate::agg2_planner_ffi::join_batch_agg_ffi::cb_walk_collect_aggs(ctx, node)?,
        5 => crate::agg2_planner_ffi::join_shared_dim_ffi::cb_walk_unsafe_private(node)?,
        _ => false,
    };
    Ok(u64::from(hit))
}
