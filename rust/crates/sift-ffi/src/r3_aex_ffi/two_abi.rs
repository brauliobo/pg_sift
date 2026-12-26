//! Shared C-ABI mirrors (`CTwoArm`, `CTwoDim`, `CTwoPlan`, `CTwoStateTail`) and
//! thin PG leaf wrappers for Two-Level Aggregate (`r3_aex_ffi::two_*_api`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::agg_abi::CSiftAggSpec;
use crate::tgv_host::{
    CTgvIo, TWO_OP_BMS, TWO_OP_CAT, TWO_OP_LIST, TWO_OP_NODE, sift_tgv_two_op,
    sift_tgv_two_state_tail,
};

pub(super) const TWO_DIM_INNER: c_int = 0;
pub(super) const TWO_DIM_SPINE_LEFT: c_int = 1;
pub(super) const TWO_DIM_LEFT: c_int = 2;
pub(super) const TWO_DIM_SEMI: c_int = 3;
pub(super) const TWO_DIM_ANTI: c_int = 4;

pub(super) const TWO_ARM_PG: u32 = 0;
pub(super) const TWO_ARM_SCOPE: u32 = 1;
pub(super) const TWO_ARM_STORED: u32 = 2;
pub(super) const TWO_ARM_RAW: u32 = 3;

pub(super) const SIFT_AGG_MAX_KEYS: usize = 32;
pub(super) const SIFT_AGG_XELEM_COLS: usize = 16;

pub(super) const STWO_KEY_CONST: u8 = 9;

/// C-ABI mirror of `TwoArm` (`src/agg/two/plan_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CTwoArm {
    pub(super) rel: *mut c_void,
    pub(super) sub: *mut c_void,
    pub(super) cols: *mut c_void,
    pub(super) id: *mut c_void,
    pub(super) path: *mut c_void,
}

impl Default for CTwoArm {
    fn default() -> Self {
        Self {
            rel: ptr::null_mut(),
            sub: ptr::null_mut(),
            cols: ptr::null_mut(),
            id: ptr::null_mut(),
            path: ptr::null_mut(),
        }
    }
}

/// C-ABI mirror of `TwoDim` (`src/agg/two/plan_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CTwoDim {
    pub(super) rel: *mut c_void,
    pub(super) rels: *mut c_void,
    pub(super) path: *mut c_void,
    pub(super) kind: c_int,
    pub(super) cell_keys: *mut c_void,
    pub(super) spine_keys: *mut c_void,
    pub(super) ops: *mut c_void,
    pub(super) colls: *mut c_void,
    pub(super) null_safe: *mut c_void,
    pub(super) match_quals: *mut c_void,
}

/// C-ABI mirror of `TwoPlan` (`src/agg/two/plan_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CTwoPlan {
    pub(super) root: *mut c_void,
    pub(super) input: *mut c_void,
    pub(super) rel: *mut c_void,
    pub(super) srti: u32,
    pub(super) ndims: c_int,
    pub(super) dim: *mut CTwoDim,
    pub(super) post_quals: *mut c_void,
    pub(super) ncols: c_int,
    pub(super) narms: c_int,
    pub(super) arm_capacity: c_int,
    pub(super) arm: *mut CTwoArm,
    pub(super) spec: *mut CSiftAggSpec,
    pub(super) inputs: *mut c_void,
    pub(super) dist_bases: *mut c_void,
    pub(super) scan_tlist: *mut c_void,
    pub(super) group_exprs: *mut c_void,
    pub(super) sorted: bool,
    pub(super) sort: *mut c_void,
    pub(super) sort_clauses: *mut c_void,
    pub(super) why_code: u32,
    pub(super) why: *mut c_char,
    pub(super) candidate: bool,
}

impl Default for CTwoPlan {
    fn default() -> Self {
        Self {
            root: ptr::null_mut(),
            input: ptr::null_mut(),
            rel: ptr::null_mut(),
            srti: 0,
            ndims: 0,
            dim: ptr::null_mut(),
            post_quals: ptr::null_mut(),
            ncols: 0,
            narms: 0,
            arm_capacity: 0,
            arm: ptr::null_mut(),
            spec: ptr::null_mut(),
            inputs: ptr::null_mut(),
            dist_bases: ptr::null_mut(),
            scan_tlist: ptr::null_mut(),
            group_exprs: ptr::null_mut(),
            sorted: false,
            sort: ptr::null_mut(),
            sort_clauses: ptr::null_mut(),
            why_code: 0,
            why: ptr::null_mut(),
            candidate: false,
        }
    }
}

/// C-ABI mirror of the fields of `TwoState` immediately following `CustomScanState css`
/// (`src/agg/two/exec_int.h`).
#[repr(C)]
#[derive(Debug)]
pub(crate) struct CTwoStateTail {
    pub(crate) spec: *mut CSiftAggSpec,
    pub(crate) inputs: *mut c_void,
    pub(crate) labels: *mut c_void,
    pub(crate) sort: *mut c_void,
    pub(crate) dims: *mut c_void,
    pub(crate) ndims: c_int,
    pub(crate) dim_kind: *mut c_int,
    pub(crate) dim_off: *mut c_int,
    pub(crate) dim_ncols: *mut c_int,
    pub(crate) dim_slot: *mut c_void,
    pub(crate) post: *mut c_void,
    pub(crate) post_cx: *mut c_void,
    pub(crate) fold_cx: *mut c_void,
    pub(crate) hash_cx: *mut c_void,
    pub(crate) arms: *mut c_void,
    pub(crate) gcx: *mut HostMemCtx,
    pub(crate) group: *mut c_void,
    pub(crate) arm_groups: *mut *mut c_void,
    pub(crate) n_arm_groups: c_int,
    pub(crate) arm_group_at: c_int,
    pub(crate) jexpr_cache: *mut *mut *mut c_void,
    pub(crate) sorted: *mut c_void,
    pub(crate) sorted_slot: *mut c_void,
    pub(crate) id_attno: c_int,
    pub(crate) disjoint_arms: *mut c_void,
    pub(crate) stored_arms: *mut c_void,
    pub(crate) disjoint_folds: c_int,
    pub(crate) arm_id_attnos: *mut c_void,
    pub(crate) cells: u64,
    pub(crate) preagg_grans: u64,
    pub(crate) stored_preagg_arms: c_int,
    pub(crate) streamed: c_int,
    pub(crate) stream_parallel_batches: u64,
    pub(crate) inner_peak_bytes: u64,
    pub(crate) inner_budget_bytes: u64,
    pub(crate) inner_spill_count: u64,
    pub(crate) inner_spill_bytes: u64,
    pub(crate) inner_spill_parts: u64,
    pub(crate) scope_served: bool,
    pub(crate) scope_dirty: bool,
    pub(crate) ran: bool,
    pub(crate) fallback_reason: *const c_char,
}

#[inline]
pub(crate) unsafe fn state_tail<'a>(st: *mut c_void) -> &'a mut CTwoStateTail {
    // SAFETY: `sift_tgv_two_state_tail` returns `&((TwoState *) st)->spec`.
    unsafe { &mut *sift_tgv_two_state_tail(st).cast::<CTwoStateTail>() }
}

#[inline]
pub(super) unsafe fn two_call(
    op: u32,
    io: &mut CTgvIo,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    #[cfg(feature = "host-pg")]
    if let Some(res) = unsafe { super::two_ops::try_two_direct(op, io, eb) } {
        return res;
    }
    // SAFETY: `sift_tgv_two_op` wraps all PG calls in `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_two_op(op, io, eb) };
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(st)
    }
}

// ---- Compact PG List / BMS / Node helpers reusing `sift_agg_root_pg_cb` ----

#[inline]
unsafe fn root_call(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    eb: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    let mut out = [0u64; 8];
    // SAFETY: `sift_agg_root_pg_cb` wraps all PG operations in `SIFT_HOST_TRY`.
    let st = unsafe {
        crate::r3_apv_ffi::ast_bridge::sift_agg_root_pg_cb(op, a, b, c, out.as_mut_ptr(), eb)
    };
    if st == SiftStatus::Ok {
        Ok(out[0])
    } else {
        Err(st)
    }
}

pub(super) unsafe fn pg_list_len(
    l: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    if l.is_null() {
        return Ok(0);
    }
    Ok(unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_LIST_LEN,
            l as usize as u64,
            0,
            0,
            eb,
        )
    }? as c_int)
}

pub(super) unsafe fn pg_list_nth(
    l: *const c_void,
    idx: c_int,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    Ok(unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_LIST_NTH,
            l as usize as u64,
            idx as u64,
            0,
            eb,
        )
    }? as usize as *mut c_void)
}

pub(super) unsafe fn pg_list_nth_int(
    l: *const c_void,
    idx: c_int,
    eb: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    Ok(unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_LIST_NTH_INT,
            l as usize as u64,
            idx as u64,
            0,
            eb,
        )
    }? as c_int)
}

pub(super) unsafe fn pg_list_nth_oid(
    l: *const c_void,
    idx: c_int,
    eb: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    Ok(unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_LIST_NTH_OID,
            l as usize as u64,
            idx as u64,
            0,
            eb,
        )
    }? as u32)
}

pub(super) unsafe fn pg_lappend(
    l: *mut c_void,
    datum: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    Ok(unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_LIST_APPEND,
            l as usize as u64,
            datum as usize as u64,
            0,
            eb,
        )
    }? as usize as *mut c_void)
}

pub(super) unsafe fn pg_lappend_int(
    l: *mut c_void,
    val: c_int,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 5;
    io.p[0] = l;
    io.i[1] = i64::from(val);
    unsafe { two_call(TWO_OP_LIST, &mut io, eb) }?;
    Ok(io.p[0])
}

pub(super) unsafe fn pg_lappend_oid(
    l: *mut c_void,
    val: u32,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 6;
    io.p[0] = l;
    io.u[0] = u64::from(val);
    unsafe { two_call(TWO_OP_LIST, &mut io, eb) }?;
    Ok(io.p[0])
}

pub(super) unsafe fn pg_list_copy(
    l: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    Ok(unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_LIST_COPY,
            l as usize as u64,
            0,
            0,
            eb,
        )
    }? as usize as *mut c_void)
}

pub(super) unsafe fn pg_list_concat(
    a: *mut c_void,
    b: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    Ok(unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_LIST_CONCAT,
            a as usize as u64,
            b as usize as u64,
            0,
            eb,
        )
    }? as usize as *mut c_void)
}

pub(super) unsafe fn pg_list_free(l: *mut c_void) {
    if !l.is_null() {
        let _ = unsafe {
            root_call(
                crate::r3_apv_ffi::ast_bridge::OP_LIST_FREE,
                l as usize as u64,
                0,
                0,
                ptr::null_mut(),
            )
        };
    }
}

pub(super) unsafe fn pg_list_member(
    l: *const c_void,
    datum: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 10;
    io.p[0] = l.cast_mut();
    io.p[1] = datum.cast_mut();
    unsafe { two_call(TWO_OP_LIST, &mut io, eb) }?;
    Ok(io.b[0])
}

pub(super) unsafe fn pg_bms_is_member(x: c_int, a: *const c_void) -> bool {
    if a.is_null() {
        return false;
    }
    unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_BMS_OP,
            x as i64 as u64,
            a as usize as u64,
            crate::r3_apv_ffi::ast_bridge::BMS_IS_MEMBER,
            ptr::null_mut(),
        )
    }
    .unwrap_or(0)
        != 0
}

pub(super) unsafe fn pg_bms_add_member(
    a: *mut c_void,
    x: c_int,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    Ok(unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_BMS_OP,
            a as usize as u64,
            x as i64 as u64,
            crate::r3_apv_ffi::ast_bridge::BMS_ADD_MEMBER,
            eb,
        )
    }? as usize as *mut c_void)
}

pub(super) unsafe fn pg_bms_del_member(a: *mut c_void, x: c_int) -> *mut c_void {
    let mut io = CTgvIo::default();
    io.i[0] = 2;
    io.i[1] = i64::from(x);
    io.p[0] = a;
    let _ = unsafe { two_call(TWO_OP_BMS, &mut io, ptr::null_mut()) };
    io.p[0]
}

pub(super) unsafe fn pg_bms_num_members(a: *const c_void) -> c_int {
    if a.is_null() {
        return 0;
    }
    unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_BMS_OP,
            a as usize as u64,
            0,
            crate::r3_apv_ffi::ast_bridge::BMS_NUM_MEMBERS,
            ptr::null_mut(),
        )
    }
    .unwrap_or(0) as c_int
}

pub(super) unsafe fn pg_bms_next_member(a: *const c_void, prev: c_int) -> c_int {
    if a.is_null() {
        return -2;
    }
    unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_BMS_NEXT,
            a as usize as u64,
            prev as i64 as u64,
            0,
            ptr::null_mut(),
        )
    }
    .unwrap_or((-2i64) as u64) as i64 as c_int
}

pub(super) unsafe fn pg_bms_is_subset(a: *const c_void, b: *const c_void) -> bool {
    unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_BMS_OP,
            a as usize as u64,
            b as usize as u64,
            crate::r3_apv_ffi::ast_bridge::BMS_IS_SUBSET,
            ptr::null_mut(),
        )
    }
    .unwrap_or(0)
        != 0
}

pub(super) unsafe fn pg_bms_free(a: *mut c_void) {
    if !a.is_null() {
        let _ = unsafe {
            root_call(
                crate::r3_apv_ffi::ast_bridge::OP_BMS_OP,
                a as usize as u64,
                0,
                crate::r3_apv_ffi::ast_bridge::BMS_FREE,
                ptr::null_mut(),
            )
        };
    }
}

pub(super) unsafe fn pg_equal(
    a: *const c_void,
    b: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    Ok(unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_EQUAL_NODES,
            a as usize as u64,
            b as usize as u64,
            0,
            eb,
        )
    }? != 0)
}

pub(super) unsafe fn pg_expr_type_info(
    n: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<(u32, u32, i32, u32), SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 2; // exprType, getBaseType(exprType), exprTypmod, exprCollation
    io.p[0] = n.cast_mut();
    unsafe { two_call(TWO_OP_NODE, &mut io, eb) }?;
    Ok((
        io.u[0] as u32,
        io.u[1] as u32,
        io.i[1] as i32,
        io.u[2] as u32,
    ))
}

pub(super) unsafe fn pg_strip_relabel(
    n: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<*const c_void, SiftStatus> {
    Ok(unsafe {
        root_call(
            crate::r3_apv_ffi::ast_bridge::OP_STRIP_RELABEL,
            n as usize as u64,
            0,
            0,
            eb,
        )
    }? as usize as *const c_void)
}

pub(super) unsafe fn pg_strip_nulling(
    n: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 4;
    io.p[0] = n.cast_mut();
    unsafe { two_call(TWO_OP_NODE, &mut io, eb) }?;
    Ok(io.p[1])
}

pub(super) unsafe fn pg_cat_op(
    sub: i64,
    u0: u64,
    u1: u64,
    eb: *mut SiftErrBuf,
) -> Result<CTgvIo, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = sub;
    io.u[0] = u0;
    io.u[1] = u1;
    unsafe { two_call(TWO_OP_CAT, &mut io, eb) }?;
    Ok(io)
}

pub(super) unsafe fn pg_node_op(
    sub: i64,
    n: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<CTgvIo, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = sub;
    io.p[0] = n.cast_mut();
    unsafe { two_call(TWO_OP_NODE, &mut io, eb) }?;
    Ok(io)
}

pub(super) unsafe fn pg_pull_vars(
    n: *const c_void,
    include_aggs: bool,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    Ok(unsafe { pg_node_op(if include_aggs { 11 } else { 5 }, n, eb) }?.p[1])
}

pub(super) unsafe fn pg_exec_proc_node(
    arm: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<Option<*mut c_void>, SiftStatus> {
    let mut pio = CTgvIo::default();
    pio.i[0] = 4;
    pio.p[0] = arm;
    unsafe { two_call(crate::tgv_host::TWO_OP_EXEC, &mut pio, eb) }?;
    Ok(pio.b[0].then_some(pio.p[1]))
}

pub(super) unsafe fn pg_hash_next(
    hash: *mut super::two_hash::CTwoHash,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut nio = CTgvIo::default();
    nio.i[0] = 8;
    nio.p[0] = hash.cast();
    unsafe { two_call(crate::tgv_host::TWO_OP_EXEC, &mut nio, eb) }?;
    Ok(nio.p[1])
}

pub(super) unsafe fn pg_hash_probe_each<F>(
    hash: *mut super::two_hash::CTwoHash,
    cell: *mut c_void,
    eb: *mut SiftErrBuf,
    mut on_match: F,
) -> Result<(), SiftStatus>
where
    F: FnMut(*mut c_void) -> Result<(), SiftStatus>,
{
    let mut hio = CTgvIo::default();
    hio.i[0] = 7;
    hio.p[0] = hash.cast();
    hio.p[1] = cell;
    unsafe { two_call(crate::tgv_host::TWO_OP_EXEC, &mut hio, eb) }?;
    loop {
        let sp = unsafe { pg_hash_next(hash, eb) }?;
        if sp.is_null() {
            break;
        }
        on_match(sp)?;
    }
    Ok(())
}

pub(super) unsafe fn two_pg_ptr_call<F>(f: F) -> *mut c_void
where
    F: FnOnce(*mut SiftErrBuf) -> Result<*mut c_void, SiftStatus>,
{
    let mut out: *mut c_void = ptr::null_mut();
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        crate::tgv_host::tgv_pg_rs_call(ptr::null_mut(), |eb| match f(eb) {
            Ok(p) => {
                out = p;
                SiftStatus::Ok
            }
            Err(st) => st,
        });
    }
    out
}
