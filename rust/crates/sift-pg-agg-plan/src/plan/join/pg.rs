//! Rust wrapper over `src/host_pg/agg_plan_pg_join.c` (`sift_jpg_op`), shared
//! `#[repr(C)]` mirrors for join planning/execution structs, and `pg_rs_call`
//! boundary helpers guaranteeing zero `siglongjmp` across Rust stack frames.

use crate::pg::externs::sift_host_pg_mcxt_create_small;
use crate::plan::host::join as join_host;
pub use crate::plan::join::runtime::jpg;
pub use crate::plan::join::runtime::jpg_in;
pub use crate::plan::join::runtime::jpg4;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::run_ffi;
use crate::plan::abi::join::SIFT_STAR_MAX_KEYS;
use sift_pg_base::pg::frame::pg_rs_call;

/// PostgreSQL OID constants shared across join planners & executors.
pub use crate::plan::consts::OID_BOOL;
pub use crate::plan::consts::OID_DATE;
pub use crate::plan::consts::OID_INT4;
pub use crate::plan::consts::OID_INT8;
pub use crate::plan::consts::OID_JSONB;
pub use crate::plan::consts::OID_TEXT;
pub use crate::plan::consts::OID_TIMESTAMP;
pub use crate::plan::consts::OID_TIMESTAMPTZ;
pub const OID_INT4RANGE: u32 = 3904;
pub use crate::plan::consts::OID_DATERANGE;
pub use crate::plan::consts::OID_TSRANGE;
pub use crate::plan::consts::OID_TSTZRANGE;
pub const OID_INT8RANGE: u32 = 3926;

pub use crate::abi::consts::C_COLLATION_OID;
pub use sift_abi::pg::FIRST_NORMAL_OID;
pub const TEXT_EQUAL_OP: u32 = 98;
pub use crate::abi::consts::F_JSONB_BUILD_ARRAY_ANY;
pub use crate::plan::consts::F_JSONB_EQ;

pub use crate::plan::consts::AGG_REFUSE_JOIN as SIFT_AGG_REFUSE_JOIN;
pub use crate::plan::consts::INDEX_VAR;
/// PostgreSQL special varno constants (`nodes/primnodes.h`, PG 16+ signed negative values).
pub use crate::plan::consts::INNER_VAR;
pub use crate::plan::consts::OUTER_VAR;
pub use crate::plan::consts::SIFT_AGG_ARM_SINGLE;
pub use crate::plan::consts::SIFT_AGG_PGX_RELID;
pub use crate::plan::consts::SIFT_AGG_REFUSE_JSON_ORDER;
pub use crate::plan::consts::SIFT_AGG_XFLAG_VATT_ATTNO as SIFT_AGG_XFLAG_VATT;
pub const SAGG_RCAT_EVAL_ORDER: u32 = 1;

pub use crate::abi::consts::SVD_PG_EXPR;
/// `SiftAggDeriveKind` discriminants (`src/agg/engine.h`).
pub use crate::plan::consts::SVD_ARITH;
pub use crate::plan::consts::SVD_NUM_EXPR;

/// C-ABI mirror of `SiftAggGuardDim` (`src/agg/ffi.h`).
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

pub use crate::plan::abi::unnest::CSiftAggExistsSplit;

/// C-ABI mirror of `SiftBatchFilter` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBatchFilter {
    pub node: *mut c_void,
    pub state: *mut c_void,
    pub mask: [u64; SIFT_VEC_WORDS],
}

/// C-ABI mirror of `SiftLookupReads` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLookupReads {
    pub read: f64,
    pub loaded: f64,
    pub index_scans: f64,
    pub probes: f64,
}

/// C-ABI mirror of `SiftAggFoundFact` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFoundFact {
    pub ops: *const c_void,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub snap: *mut sift_abi::HostSnap,
}

/// C-ABI mirror of `SiftAggFoundStats` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggFoundStats {
    pub proofs: u32,
    pub keys: u64,
    pub probes: u64,
    pub why: *const c_char,
}

pub use crate::abi::sift_types::CSiftAggKey;

pub fn mcxt_create_small(parent: u64, name: &CStr) -> Result<u64, SiftError> {
    let out: *mut sift_abi::HostMemCtx =
        sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            // SAFETY: `sift_host_pg_mcxt_create_small` is `SIFT_HOST_TRY`-guarded.
            unsafe {
                sift_host_pg_mcxt_create_small(
                    p_u64(parent),
                    name.as_ptr(),
                    core::ptr::from_mut(output),
                    eb,
                )
            }
        })?;
    Ok(u64_pm(out))
}

pub fn mcxt_reset(cx: u64) -> Result<(), SiftError> {
    if cx != 0 {
        // SAFETY: `sift_host_pg_mcxt_reset` is `SIFT_HOST_TRY`-guarded.
        unsafe { host_result!(crate::pg::externs::sift_host_pg_mcxt_reset(p_u64(cx))) }?;
    }
    Ok(())
}

pub fn mcxt_delete(cx: u64) -> Result<(), SiftError> {
    if cx != 0 {
        // SAFETY: `sift_host_pg_mcxt_delete` is `SIFT_HOST_TRY`-guarded.
        unsafe { host_result!(crate::pg::externs::sift_host_pg_mcxt_delete(p_u64(cx))) }?;
    }
    Ok(())
}

/// Shared `CustomScan` pipeline batch pump: pulls rows via `next_slot`, evaluates
/// `node`'s qual & projection, and appends passing slots into `out`.
pub fn pump_pipe_batch<F>(
    node: u64,
    out: &mut crate::plan::join::batch_pipe::CSiftPipeBatch,
    mut next_slot: F,
) -> Result<u64, SiftError>
where
    F: FnMut(u64) -> Result<u64, SiftError>,
{
    let ecxt = join_host::structs::tail::plan_state(node)?[3];
    let ps1 = join_host::structs::tail::state_exprs(node, 0)?;
    // SAFETY: `out` is initialized.
    unsafe { crate::plan::join::batch_pipe::sift_pipe_batch_reset(out) };
    while usize::from(out.nrows) < sift_abi::agg::SIFT_VEC_LEN {
        let slot = next_slot(ecxt)?;
        if slot == 0 {
            break;
        }
        join_host::finish_node(ecxt, slot, 3, &[])?[0];
        if ps1[1] != 0 && join_host::execute_node(ps1[1], ecxt, 5, &[])?[0] == 0 {
            continue;
        }
        let proj = if ps1[2] != 0 {
            join_host::execute_node(ps1[2], 0, 6, &[])?[0]
        } else {
            slot
        };
        crate::plan::join::batch_pipe::pipe_batch_append_slot(out, proj)?;
    }
    if out.nrows == 0 {
        return Ok(0);
    }
    // SAFETY: `out` is valid.
    unsafe { crate::plan::join::batch_pipe::sift_pipe_batch_finalize(out) };
    Ok(1)
}

/// Runs `f` across a PostgreSQL `SiftFfiFrame` boundary with zero live `Drop` locals
/// on the Rust stack if `sift_pg_raise_status` longjmps.
#[inline]
pub fn pg_call(f: impl FnOnce() -> Result<(), SiftError>) {
    // SAFETY: `run_ffi` drops all Rust locals before returning to `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| run_ffi(eb, f)) };
}

/// Runs `f` returning a `Copy` value `T` across `pg_rs_call`.
#[inline]
pub fn pg_call_ret<T: Copy>(default: T, f: impl FnOnce() -> Result<T, SiftError>) -> T {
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

#[inline]
pub fn u64_p<T>(p: *const T) -> u64 {
    p as usize as u64
}

#[inline]
pub fn u64_pm<T>(p: *mut T) -> u64 {
    p as usize as u64
}

#[inline]
pub fn p_u64<T>(v: u64) -> *mut T {
    v as usize as *mut T
}

#[inline]
pub fn pc_u64<T>(v: u64) -> *const T {
    v as usize as *const T
}

// ---- Common PG List / Bitmapset / AST / Cost helpers ----

pub fn list_len(l: u64) -> Result<usize, SiftError> {
    if l == 0 {
        return Ok(0);
    }
    Ok(join_host::list_item(l, 0, 0)?[0] as usize)
}

pub fn list_nth(l: u64, idx: usize) -> Result<u64, SiftError> {
    join_host::list_item(l, idx as u64, 1).map(|v| v[0])
}

pub fn list_nth_oid(l: u64, idx: usize) -> Result<u32, SiftError> {
    Ok(join_host::list_item(l, idx as u64, 2)?[0] as u32)
}

pub fn list_nth_int(l: u64, idx: usize) -> Result<i32, SiftError> {
    Ok(join_host::list_item(l, idx as u64, 3)?[0] as i64 as i32)
}

pub fn list_append(l: u64, item: u64) -> Result<u64, SiftError> {
    join_host::append_list(l, item, 0).map(|v| v[0])
}

pub fn list_append_int(l: u64, val: i32) -> Result<u64, SiftError> {
    join_host::append_list(l, val as i64 as u64, 1).map(|v| v[0])
}

pub fn list_append_unique_ptr(l: u64, item: u64) -> Result<u64, SiftError> {
    join_host::append_list(l, item, 3).map(|v| v[0])
}

pub fn list_concat_copy(a: u64, b: u64) -> Result<u64, SiftError> {
    join_host::combine_lists(a, b, 0).map(|v| v[0])
}

pub fn list_concat_unique_ptr(a: u64, b: u64) -> Result<u64, SiftError> {
    join_host::combine_lists(a, b, 1).map(|v| v[0])
}

pub fn list_concat(a: u64, b: u64) -> Result<u64, SiftError> {
    join_host::combine_lists(a, b, 2).map(|v| v[0])
}

pub fn list_copy(a: u64) -> Result<u64, SiftError> {
    join_host::combine_lists(a, 0, 3).map(|v| v[0])
}

pub fn list_member_ptr(l: u64, item: u64) -> Result<bool, SiftError> {
    Ok(join_host::list_contains(l, item, 0)?[0] != 0)
}

pub fn list_member_oid(l: u64, oid: u32) -> Result<bool, SiftError> {
    Ok(join_host::list_contains(l, u64::from(oid), 1)?[0] != 0)
}

pub fn list_member(l: u64, item: u64) -> Result<bool, SiftError> {
    Ok(join_host::list_contains(l, item, 2)?[0] != 0)
}

pub fn list_free(l: u64) -> Result<(), SiftError> {
    if l != 0 {
        join_host::release_list(l, 0)?[0];
    }
    Ok(())
}

pub fn list_make_ptrs(items: &[u64]) -> Result<u64, SiftError> {
    join_host::complex::bitmap(0, 0, 0, items).map(|v| v[0])
}

pub fn list_make_ints(items: &[i32]) -> Result<u64, SiftError> {
    let vals: Vec<u64> = items.iter().map(|&x| x as i64 as u64).collect();
    join_host::complex::bitmap(0, 0, 1, &vals).map(|v| v[0])
}

pub fn bms_members(bms: u64) -> Result<Vec<u32>, SiftError> {
    let mut out = Vec::new();
    if bms == 0 {
        return Ok(out);
    }
    let mut base = 0u32;
    loop {
        let ch = join_host::complex::bitmap(bms, u64::from(base), 3, &[])?;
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

pub fn bms_from_u32s(ids: &[u32]) -> Result<u64, SiftError> {
    let vals: Vec<u64> = ids.iter().map(|&x| u64::from(x)).collect();
    join_host::complex::bitmap(0, 0, 2, &vals).map(|v| v[0])
}

pub fn bms_add(bms: u64, m: i32) -> Result<u64, SiftError> {
    join_host::change_bitmap(bms, m as u64, 0).map(|v| v[0])
}

pub fn bms_del(bms: u64, m: i32) -> Result<u64, SiftError> {
    join_host::change_bitmap(bms, m as u64, 1).map(|v| v[0])
}

pub fn bms_copy(bms: u64) -> Result<u64, SiftError> {
    join_host::change_bitmap(bms, 0, 2).map(|v| v[0])
}

pub fn bms_union(a: u64, b: u64) -> Result<u64, SiftError> {
    join_host::change_bitmap(a, b, 3).map(|v| v[0])
}

pub fn bms_intersect(a: u64, b: u64) -> Result<u64, SiftError> {
    join_host::change_bitmap(a, b, 4).map(|v| v[0])
}

pub fn bms_singleton(m: u32) -> Result<u64, SiftError> {
    join_host::change_bitmap(u64::from(m), 0, 6).map(|v| v[0])
}

pub fn bms_overlap(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(join_host::test_bitmap(a, b, 0)?[0] != 0)
}

pub fn bms_is_subset(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(join_host::test_bitmap(a, b, 1)?[0] != 0)
}

pub fn bms_equal(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(join_host::test_bitmap(a, b, 2)?[0] != 0)
}

pub fn bms_is_member(bms: u64, m: u32) -> Result<bool, SiftError> {
    Ok(join_host::test_bitmap(bms, u64::from(m), 3)?[0] != 0)
}

pub fn bms_num_members(bms: u64) -> Result<usize, SiftError> {
    Ok(join_host::test_bitmap(bms, 0, 4)?[0] as usize)
}

pub fn bms_free(bms: u64) -> Result<(), SiftError> {
    if bms != 0 {
        join_host::release_list(bms, 1)?[0];
    }
    Ok(())
}

pub fn bms_mask_u64x4(bms: u64) -> Result<[u64; 4], SiftError> {
    let mut w = [0u64; 4];
    for r in bms_members(bms)? {
        if r < 256 {
            w[(r >> 6) as usize] |= 1u64 << (r & 63);
        }
    }
    Ok(w)
}

pub fn pg_node_tag(n: u64) -> Result<u32, SiftError> {
    Ok(join_host::node_kind(n)?[0] as u32)
}

pub fn pg_equal(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(join_host::expression(a, b, 0)?[0] != 0)
}

pub fn pg_copy_object(n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    join_host::expression(n, 0, 1).map(|v| v[0])
}

pub fn pg_node_to_string(n: u64) -> Result<String, SiftError> {
    let p = join_host::expression(n, 0, 2)?[0];
    if p == 0 {
        return Ok(String::new());
    }
    // SAFETY: `nodeToString` returns a valid NUL-terminated palloc'd C string.
    let s = unsafe { CStr::from_ptr(pc_u64::<c_char>(p)) }
        .to_string_lossy()
        .into_owned();
    join_host::finish_slot(p, 0, 6, &[])?[0];
    Ok(s)
}

pub fn pg_expr_type(n: u64) -> Result<u32, SiftError> {
    Ok(join_host::structs::expression_type(n)?[0] as u32)
}

pub fn pg_expr_type_mod_coll(n: u64) -> Result<(u32, i32, u32), SiftError> {
    let o = join_host::structs::expression_type(n)?;
    Ok((o[0] as u32, o[1] as i64 as i32, o[2] as u32))
}

pub fn pg_var_info(v: u64) -> Result<(u32, i16, u32, u32, i32, u32, bool), SiftError> {
    let o = join_host::structs::variable(v)?;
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

pub fn pg_pull_varnos(root: u64, n: u64) -> Result<u64, SiftError> {
    join_host::variables(root, n, 0).map(|v| v[0])
}

pub fn pg_pull_var_clause(n: u64) -> Result<u64, SiftError> {
    join_host::variables(n, 0, 1).map(|v| v[0])
}

pub fn pg_plain_var(n: u64) -> Result<u64, SiftError> {
    join_host::ext::plain_var(n, 0, 0).map(|v| v[0])
}

pub fn pg_strip_relabel(n: u64) -> Result<u64, SiftError> {
    join_host::ext::plain_var(n, 0, 1).map(|v| v[0])
}

pub fn pg_cfi(check_stack: bool) -> Result<(), SiftError> {
    join_host::ext::tail::count(u64::from(check_stack))?[0];
    Ok(())
}

/// Reads a nullable C string pointer as `&str`.
///
/// # Safety
/// `p` must be null or point to a valid NUL-terminated C string.
pub unsafe fn opt_cstr<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: caller upholds `p` validity.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

/// Snapshot of PostgreSQL cost & planner GUCs.
#[derive(Copy, Clone, Debug)]
pub struct PgCostGucs {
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

pub fn pg_cost_gucs() -> Result<PgCostGucs, SiftError> {
    let g0 = crate::plan::host::snapshot::planner_settings();
    let g6 = crate::plan::host::snapshot::path_settings();
    Ok(PgCostGucs {
        seq_page_cost: g0.seq_cost,
        cpu_tuple_cost: g0.tuple_cost,
        cpu_operator_cost: g0.operator_cost,
        cpu_index_tuple_cost: g0.index_cost,
        disable_cost: g6.disable_cost,
        enable_sort: (g6.flags & 1) != 0,
        enable_hashjoin: ((g0.flags >> 11) & 1) != 0,
        enable_mergejoin: ((g6.flags >> 1) & 1) != 0,
        enable_nestloop: ((g0.flags >> 8) & 1) != 0,
        sift_enable_agg: (g0.flags & 1) != 0,
        sift_planning_without_sift_agg: ((g0.flags >> 6) & 1) != 0,
        max_parallel_workers_per_gather: g0.max_workers as i32,
        blcksz: g0.block_size as u32,
        planner_epoch: g6.flags >> 32,
    })
}

/// Owns a heap-allocated Rust `Box<T>` inside a PG `MemoryContext` via `sift_rs_own`
/// (through `SIFT_HOST_TRY`-guarded `sift_jpg_op`), ensuring zero leaks even on ERROR.
pub fn pg_own_box<T>(cx: u64, val: T) -> Result<(*mut T, *mut c_void), SiftError> {
    unsafe extern "C" fn drop_t<T>(p: *mut c_void) {
        if !p.is_null() {
            // SAFETY: `p` was created by `Box::into_raw` in `pg_own_box::<T>`.
            drop(unsafe { Box::from_raw(p.cast::<T>()) });
        }
    }
    let raw = Box::into_raw(Box::new(val));
    let drop_fn: unsafe extern "C" fn(*mut c_void) = drop_t::<T>;
    match join_host::ext::tail::own(cx, u64_pm(raw), 0, &[drop_fn as usize as u64]).map(|v| v[0]) {
        Ok(slot) => Ok((raw, p_u64(slot))),
        Err(e) => {
            // SAFETY: `sift_rs_own` failed (e.g. OOM); reclaim `raw` before propagating error.
            drop(unsafe { Box::from_raw(raw) });
            Err(e)
        }
    }
}

/// Drops a `pg_own_box` slot immediately (e.g. in `EndCustomScan`), disarming the context callback.
pub fn pg_drop_owned_slot(slot: *mut sift_abi::HostSlot) -> Result<(), SiftError> {
    if !slot.is_null() {
        join_host::ext::tail::own(u64_pm(slot), 0, 1, &[])?[0];
    }
    Ok(())
}

/// Shared `EndCustomScan` teardown: clears `st->rs`, runs `cleanup(scan_slot, state_ptr)`
/// returning the `own_slot`, and drops the owned box.
pub fn cscan_end_owned<T, F>(node: u64, cleanup: F) -> Result<u64, SiftError>
where
    F: FnOnce(u64, *mut T) -> Result<*mut c_void, SiftError>,
{
    let cs = join_host::structs::tail::update_state(node, 0, 0)?;
    if cs[2] != 0 {
        let slot = cleanup(cs[0], p_u64::<T>(cs[2]))?;
        join_host::structs::tail::update_state(node, 0, 2)?[0];
        pg_drop_owned_slot(slot.cast())?;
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
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut sift_abi::PgList,
    clauses: *mut sift_abi::PgList,
    custom_plans: *mut sift_abi::PgList,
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
                0 => crate::plan::join::hash_exec::join_plan_path(r, rl, b, tl, cl, cp)?,
                1 => crate::plan::join::asof_exec::asof_plan_path(r, rl, b, tl, cl, cp)?,
                2 => crate::plan::join::batch_agg::bagg_plan_path(r, rl, b, tl, cl, cp)?,
                3 => crate::plan::join::push::exec::push_plan_path(r, rl, b, tl, cl, cp)?,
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
                0 => crate::plan::join::hash_exec::join_cscan_exec(op, n, pa, pb, flags)?,
                1 => crate::plan::join::asof_exec::exec::asof_cscan_exec(op, n, pa, pb, flags)?,
                2 => crate::plan::join::batch_agg::exec::bagg_cscan_exec(op, n, pa, pb, flags)?,
                3 => crate::plan::join::push::exec::push_cscan_exec(op, n, pa, pb, flags)?,
                _ => 0,
            };
            sift_pg_base::guard::write_opt(out, val);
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
                1 => crate::plan::join::plan::lookup::cb_join_compile(ctx, a)?,
                2 => {
                    crate::plan::join::plan::lookup::cb_join_add(ctx, a)?;
                    0
                }
                3 => crate::plan::join::hash_exec::cb_gjoin_filter(ctx, a)?,
                4 => {
                    crate::plan::join::hash_exec::cb_jpar_build(ctx, a != 0, b)?;
                    0
                }
                5 => crate::plan::join::asof_exec::exec::cb_dim_next(ctx, a)?,
                6 => {
                    crate::plan::join::asof_exec::exec::cb_dim_retain(ctx, a)?;
                    0
                }
                7 => crate::plan::join::push::exec::cb_push_group_next(ctx, a)?,
                8 => crate::plan::join::hash_exec::cb_join_batch_next(ctx, a)?,
                9 => {
                    crate::plan::join::hash_exec::cb_join_batch_reset(ctx)?;
                    0
                }
                10 => crate::plan::join::batch_agg::exec::cb_bagg_batch_next(ctx, a)?,
                11 => {
                    crate::plan::join::batch_agg::exec::cb_bagg_batch_reset(ctx)?;
                    0
                }
                12 => {
                    sift_col_api::agg_join::rels::reset_plan_rels_if(u64_pm(ctx));
                    0
                }
                13 => {
                    crate::plan::join::batch_pipe::batch_reg_forget(ctx.cast());
                    0
                }
                14 => {
                    crate::plan::join::shared_dim::shared_dim_forget(ctx);
                    0
                }
                15 => cb_expr_mutate_dispatch(ctx, a)?,
                16 => cb_expr_walk_dispatch(ctx, a)?,
                17 => crate::plan::join::lookup_found::cb_lookup_reads_walk(ctx, a)?,
                _ => 0,
            };
            sift_pg_base::guard::write_opt(out, val);
            Ok(())
        })
    }
}

/// Tagged context header for generic `expression_tree_mutator` / `expression_tree_walker` callbacks.
#[repr(C)]
#[derive(Debug)]
pub struct ExprCbHeader {
    pub kind: u32,
}

fn cb_expr_mutate_dispatch(ctx: *mut c_void, node: u64) -> Result<u64, SiftError> {
    if ctx.is_null() {
        return Ok(node);
    }
    // SAFETY: every mutator context begins with `ExprCbHeader`.
    let kind = unsafe { (*ctx.cast::<ExprCbHeader>()).kind };
    match kind {
        1 => crate::hooks::cb_mutate_pair_var(ctx, node),
        2 => crate::hooks::cb_mutate_unnulled(node),
        3 => crate::hooks::cb_mutate_subst_vars(ctx, node),
        4 => crate::hooks::cb_mutate_strip_covered(ctx, node),
        5 => crate::hooks::cb_mutate_subst_values(ctx, node),
        6 => crate::hooks::cb_mutate_pgexpr_fact_var(ctx, node),
        7 => crate::plan::join::hash_exec::cb_mutate_remap_join_vars(ctx, node),
        8 => crate::plan::join::batch_agg::cb_mutate_remap_outer(ctx, node),
        9 => crate::plan::join::push::cb_mutate_strip_safe_now(ctx, node),
        10 => crate::plan::join::shared_dim::cb_mutate_rewrite_expr(ctx, node),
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
        1 => crate::hooks::cb_walk_subplan_may_vary(ctx, node)?,
        2 => crate::plan::join::batch_pipe::cb_walk_outer_cols(ctx, node)?,
        3 => crate::plan::join::batch_agg::cb_walk_vars_in_target(ctx, node)?,
        4 => crate::plan::join::batch_agg::cb_walk_collect_aggs(ctx, node)?,
        5 => crate::plan::join::shared_dim::cb_walk_unsafe_private(node)?,
        _ => false,
    };
    Ok(u64::from(hit))
}
