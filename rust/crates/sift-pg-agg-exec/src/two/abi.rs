use crate::abi::spec::CSiftAggSpec;
use crate::shared::externs as pg;
use crate::shared::externs::sift_tgv_two_state_tail;
use crate::shared::plan::bridge_ast::AstBridgeOp;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgBitmapset, PgExprContext, PgList, SiftErrBuf, SiftStatus};
pub const TWO_DIM_INNER: c_int = 0;
pub const TWO_DIM_SPINE_LEFT: c_int = 1;
pub const TWO_DIM_LEFT: c_int = 2;
pub const TWO_DIM_SEMI: c_int = 3;
pub const TWO_DIM_ANTI: c_int = 4;
pub const TWO_ARM_PG: u32 = 0;
pub const TWO_ARM_SCOPE: u32 = 1;
pub use crate::abi::par::TWO_ARM_STORED;
pub const TWO_ARM_RAW: u32 = 3;
pub use crate::abi::spec::SIFT_AGG_XELEM_COLS;
pub use crate::abi::win_topn::CTwoArm;
pub use crate::consts::SIFT_AGG_MAX_KEYS;
pub use sift_pg_base::abi::agg_types::STWO_KEY_CONST;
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
/// C-ABI mirror of `TwoDim` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoDim {
    pub rel: *mut HostRel,
    pub rels: *mut PgBitmapset,
    pub path: *mut sift_abi::handles::Path,
    pub kind: c_int,
    pub cell_keys: *mut sift_abi::PgList,
    pub spine_keys: *mut PgList,
    pub ops: *mut PgList,
    pub colls: *mut PgList,
    pub null_safe: *mut PgList,
    pub match_quals: *mut sift_abi::PgList,
}
/// C-ABI mirror of `TwoPlan` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoPlan {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub input: *mut sift_abi::HostRelOptInfo,
    pub rel: *mut sift_abi::HostRelOptInfo,
    pub srti: u32,
    pub ndims: c_int,
    pub dim: *mut CTwoDim,
    pub post_quals: *mut sift_abi::PgList,
    pub ncols: c_int,
    pub narms: c_int,
    pub arm_capacity: c_int,
    pub arm: *mut CTwoArm,
    pub spec: *mut CSiftAggSpec,
    pub inputs: *mut PgList,
    pub dist_bases: *mut sift_abi::PgList,
    pub scan_tlist: *mut PgList,
    pub group_exprs: *mut PgList,
    pub sorted: bool,
    pub sort: *mut sift_abi::PgList,
    pub sort_clauses: *mut PgList,
    pub why_code: u32,
    pub why: *mut c_char,
    pub candidate: bool,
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
/// (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CTwoStateTail {
    pub spec: *mut CSiftAggSpec,
    pub inputs: *mut PgList,
    pub labels: *mut c_void,
    pub sort: *mut c_void,
    pub dims: *mut PgList,
    pub ndims: c_int,
    pub dim_kind: *mut c_int,
    pub dim_off: *mut c_int,
    pub dim_ncols: *mut c_int,
    pub dim_slot: *mut sift_abi::HostSlot,
    pub post: *mut c_void,
    pub post_cx: *mut HostMemCtx,
    pub fold_cx: *mut PgExprContext,
    pub hash_cx: *mut PgExprContext,
    pub arms: *mut PgList,
    pub gcx: *mut HostMemCtx,
    pub group: *mut c_void,
    pub arm_groups: *mut *mut c_void,
    pub n_arm_groups: c_int,
    pub arm_group_at: c_int,
    pub jexpr_cache: *mut *mut *mut c_void,
    pub sorted: *mut sift_abi::handles::Tuplesortstate,
    pub sorted_slot: *mut c_void,
    pub id_attno: c_int,
    pub disjoint_arms: *mut PgBitmapset,
    pub stored_arms: *mut c_void,
    pub disjoint_folds: c_int,
    pub arm_id_attnos: *mut PgList,
    pub cells: u64,
    pub preagg_grans: u64,
    pub stored_preagg_arms: c_int,
    pub streamed: c_int,
    pub stream_parallel_batches: u64,
    pub inner_peak_bytes: u64,
    pub inner_budget_bytes: u64,
    pub inner_spill_count: u64,
    pub inner_spill_bytes: u64,
    pub inner_spill_parts: u64,
    pub scope_served: bool,
    pub scope_dirty: bool,
    pub ran: bool,
    pub fallback_reason: *const c_char,
}
#[inline]
pub unsafe fn state_tail<'a>(st: *mut sift_abi::PgCustomScanState) -> &'a mut CTwoStateTail {
    unsafe { &mut *sift_tgv_two_state_tail(st).cast::<CTwoStateTail>() }
}
#[inline]
unsafe fn root_call(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    eb: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    let mut out = [0u64; 8];
    let st = unsafe { crate::host::sift_agg_root_pg_cb(op, a, b, c, out.as_mut_ptr(), eb) };
    check(st)?;
    Ok(out[0])
}
pub unsafe fn pg_lappend(
    l: *mut PgList,
    datum: *mut u8,
    eb: *mut SiftErrBuf,
) -> Result<*mut PgList, SiftStatus> {
    Ok(unsafe {
        root_call(
            AstBridgeOp::ListAppend as u32,
            l as usize as u64,
            datum as usize as u64,
            0,
            eb,
        )
    }? as usize as *mut PgList)
}
pub unsafe fn pg_lappend_int(
    l: *mut PgList,
    val: c_int,
    eb: *mut SiftErrBuf,
) -> Result<*mut PgList, SiftStatus> {
    let list =
        unsafe { super::ops::append_int(l, val).map_err(|e| crate::guard::write_error(eb, &e)) }?;
    Ok(list)
}
pub unsafe fn pg_lappend_oid(
    l: *mut PgList,
    val: u32,
    eb: *mut SiftErrBuf,
) -> Result<*mut PgList, SiftStatus> {
    let list =
        unsafe { super::ops::append_oid(l, val).map_err(|e| crate::guard::write_error(eb, &e)) }?;
    Ok(list)
}
pub unsafe fn pg_list_copy(
    l: *const PgList,
    eb: *mut SiftErrBuf,
) -> Result<*mut PgList, SiftStatus> {
    Ok(
        unsafe { root_call(AstBridgeOp::ListCopy as u32, l as usize as u64, 0, 0, eb) }? as usize
            as *mut PgList,
    )
}
pub unsafe fn pg_list_concat(
    a: *mut u8,
    b: *const u8,
    eb: *mut SiftErrBuf,
) -> Result<*mut PgList, SiftStatus> {
    Ok(unsafe {
        root_call(
            AstBridgeOp::ListConcat as u32,
            a as usize as u64,
            b as usize as u64,
            0,
            eb,
        )
    }? as usize as *mut PgList)
}
pub unsafe fn pg_list_free(l: *mut PgList) {
    if !l.is_null() {
        let _ = unsafe {
            root_call(
                AstBridgeOp::ListFree as u32,
                l as usize as u64,
                0,
                0,
                ptr::null_mut(),
            )
        };
    }
}
pub unsafe fn pg_list_member(
    l: *const PgList,
    datum: *const u8,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let contains = unsafe {
        super::ops::list_contains(l.cast_mut(), datum.cast_mut().cast())
            .map_err(|e| crate::guard::write_error(eb, &e))
    }?;
    Ok(contains)
}
pub unsafe fn pg_bms_is_member(x: c_int, a: *const PgBitmapset) -> bool {
    if a.is_null() {
        return false;
    }
    unsafe {
        root_call(
            AstBridgeOp::BmsOp as u32,
            x as i64 as u64,
            a as usize as u64,
            crate::shared::plan::bridge_ast::BMS_IS_MEMBER,
            ptr::null_mut(),
        )
    }
    .unwrap_or(0)
        != 0
}
pub unsafe fn pg_bms_add_member(
    a: *mut PgBitmapset,
    x: c_int,
    eb: *mut SiftErrBuf,
) -> Result<*mut PgBitmapset, SiftStatus> {
    Ok(unsafe {
        root_call(
            AstBridgeOp::BmsOp as u32,
            a as usize as u64,
            x as i64 as u64,
            crate::shared::plan::bridge_ast::BMS_ADD_MEMBER,
            eb,
        )
    }? as usize as *mut PgBitmapset)
}
pub unsafe fn pg_bms_del_member(
    members: *mut PgBitmapset,
    member: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut PgBitmapset, SiftStatus> {
    unsafe {
        crate::abi::pg_leaves::c_try(|| crate::shared::externs::bms_del_member(members, member))
            .map_err(|e| crate::guard::write_error(err, &e))
    }
}
pub unsafe fn pg_bms_num_members(a: *const PgBitmapset) -> c_int {
    if a.is_null() {
        return 0;
    }
    unsafe {
        root_call(
            AstBridgeOp::BmsOp as u32,
            a as usize as u64,
            0,
            crate::shared::plan::bridge_ast::BMS_NUM_MEMBERS,
            ptr::null_mut(),
        )
    }
    .unwrap_or(0) as i32
}
pub unsafe fn pg_bms_next_member(a: *const PgBitmapset, prev: c_int) -> c_int {
    if a.is_null() {
        return -2;
    }
    unsafe {
        root_call(
            AstBridgeOp::BmsNext as u32,
            a as usize as u64,
            prev as i64 as u64,
            0,
            ptr::null_mut(),
        )
    }
    .unwrap_or((-2i64) as u64) as i64 as i32
}
pub unsafe fn pg_bms_is_subset(a: *const PgBitmapset, b: *const PgBitmapset) -> bool {
    unsafe {
        root_call(
            AstBridgeOp::BmsOp as u32,
            a as usize as u64,
            b as usize as u64,
            crate::shared::plan::bridge_ast::BMS_IS_SUBSET,
            ptr::null_mut(),
        )
    }
    .unwrap_or(0)
        != 0
}
pub unsafe fn pg_bms_free(a: *mut PgBitmapset) {
    if !a.is_null() {
        let _ = unsafe {
            root_call(
                AstBridgeOp::BmsOp as u32,
                a as usize as u64,
                0,
                crate::shared::plan::bridge_ast::BMS_FREE,
                ptr::null_mut(),
            )
        };
    }
}
pub unsafe fn pg_equal(
    a: *const u8,
    b: *const u8,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    Ok(unsafe {
        root_call(
            AstBridgeOp::EqualNodes as u32,
            a as usize as u64,
            b as usize as u64,
            0,
            eb,
        )
    }? != 0)
}
pub unsafe fn pg_expr_type_info(
    n: *const u8,
    eb: *mut SiftErrBuf,
) -> Result<(u32, u32, i32, u32), SiftStatus> {
    use crate::abi::pg_sys::{exprCollation, exprType, exprTypmod, getBaseType};
    unsafe {
        crate::abi::pg_leaves::c_try(|| {
            let expr = n.cast_mut();
            let ty = exprType(expr.cast());
            let base = getBaseType(ty);
            let collation = exprCollation(expr.cast());
            (ty, base, exprTypmod(expr.cast()), collation)
        })
        .map_err(|e| crate::guard::write_error(eb, &e))
    }
}
pub unsafe fn pg_strip_relabel(n: *const u8, eb: *mut SiftErrBuf) -> Result<*const u8, SiftStatus> {
    Ok((unsafe {
        root_call(
            AstBridgeOp::StripRelabel as u32,
            n as usize as u64,
            0,
            0,
            eb,
        )
    }? as usize as *const u8)
        .cast())
}
pub unsafe fn pg_strip_nulling(n: *const u8, eb: *mut SiftErrBuf) -> Result<*mut u8, SiftStatus> {
    let mut stripped = core::ptr::null_mut();
    unsafe {
        super::abi::check(pg::sift_two_pg_strip(
            (n.cast_mut()).cast(),
            &mut stripped,
            eb,
        ))
    }?;
    Ok(stripped.cast())
}
pub unsafe fn pg_pull_vars(
    n: *const u8,
    include_aggs: bool,
    eb: *mut SiftErrBuf,
) -> Result<*mut PgList, SiftStatus> {
    let layout = sift_pg_base::sys::pg_layout();
    let flags = layout.pvc_recurse_placeholders
        | if include_aggs {
            layout.pvc_include_aggregates
        } else {
            layout.pvc_recurse_aggregates | layout.pvc_recurse_windowfuncs
        };
    unsafe {
        crate::abi::pg_leaves::c_try(|| {
            crate::abi::pg_sys::pull_var_clause(n.cast_mut().cast(), flags)
        })
        .map_err(|e| crate::guard::write_error(eb, &e))
    }
}
pub unsafe fn pg_exec_proc_node(
    arm: *mut u8,
    eb: *mut SiftErrBuf,
) -> Result<Option<*mut u8>, SiftStatus> {
    let mut has_row = false;
    let mut tuple_slot = core::ptr::null_mut();
    unsafe {
        super::abi::check(pg::sift_two_pg_next(
            &mut has_row,
            arm.cast(),
            &mut tuple_slot,
            eb,
        ))
    }?;
    Ok(has_row.then_some(tuple_slot.cast()))
}
pub(super) fn check(status: SiftStatus) -> Result<(), SiftStatus> {
    if status.is_ok() { Ok(()) } else { Err(status) }
}
pub(super) fn output<T>(f: impl FnOnce(&mut *mut T) -> SiftStatus) -> Result<*mut T, SiftStatus> {
    let mut ptr = ptr::null_mut();
    check(f(&mut ptr))?;
    Ok(ptr)
}
pub unsafe fn pg_hash_next(
    hash: *mut crate::two::hash::CTwoHash,
    eb: *mut SiftErrBuf,
) -> Result<*mut sift_abi::HostSlot, SiftStatus> {
    match unsafe { super::hash::two_hash_next(hash) } {
        Ok(s) => Ok(s),
        Err(e) => Err(unsafe { crate::guard::write_error(eb, &e) }),
    }
}
pub unsafe fn pg_hash_probe_each<F>(
    hash: *mut crate::two::hash::CTwoHash,
    cell: *mut u8,
    eb: *mut SiftErrBuf,
    mut on_match: F,
) -> Result<(), SiftStatus>
where
    F: FnMut(*mut u8) -> Result<(), SiftStatus>,
{
    unsafe {
        check(crate::common::status(
            super::hash::two_hash_probe(hash, cell.cast()),
            eb,
        ))?;
        loop {
            let sp = pg_hash_next(hash, eb)?;
            if sp.is_null() {
                break;
            }
            on_match(sp.cast())?;
        }
        Ok(())
    }
}
pub unsafe fn two_pg_ptr_call<F>(f: F) -> *mut u8
where
    F: FnOnce(*mut SiftErrBuf) -> Result<*mut u8, SiftStatus>,
{
    let mut out: *mut u8 = ptr::null_mut();
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| match f(eb) {
            Ok(p) => {
                out = p;
                SiftStatus::Ok
            }
            Err(st) => st,
        });
    }
    out
}
#[derive(Default)]
pub(super) struct Variable {
    pub is_variable: bool,
    pub level: i64,
    pub attribute: i64,
    pub nulling_relations: *mut u8,
    pub relation: u64,
}
pub(super) unsafe fn variable(node: *const sift_abi::PgNode) -> Result<Variable, SiftStatus> {
    let mut var = Variable::default();
    if !node.is_null()
        && unsafe { sift_pg_base::sys::pg_node_tag(node.cast()) }
            == sift_pg_base::sys::pg_layout().t_var
    {
        let v = node.cast::<sift_pg_base::sys::Var>();
        var.is_variable = true;
        var.level = i64::from(unsafe { sift_pg_base::sys::pg_var_levelsup(v) });
        var.attribute = i64::from(unsafe { sift_pg_base::sys::pg_var_attno(v) });
        var.relation = u64::from(unsafe { sift_pg_base::sys::pg_var_no(v) } as u32);
        var.nulling_relations = unsafe { sift_pg_base::sys::pg_var_nulling(v) }.cast();
    }
    Ok(var)
}
pub(super) unsafe fn scan_slots(state: *mut u8) -> Result<(*mut u8, *mut u8), SiftStatus> {
    let plans = unsafe { sift_pg_base::sys::pg_css_custom_ps(state.cast()) };
    let descriptor = unsafe {
        sift_pg_base::sys::pg_slot_desc(sift_pg_base::sys::pg_scanstate_slot(state.cast()))
    };
    Ok((plans.cast(), descriptor.cast()))
}
