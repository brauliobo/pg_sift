use crate::abi::spec::CSiftAggSpec;
use crate::shared::externs as pg;
use crate::shared::externs::sift_tgv_two_state_tail;
use crate::shared::plan::bridge_ast::AstBridgeOp;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgBitmapset, PgExprContext, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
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
    pub path: *mut sift_pg_base::sys::pg::Path,
    pub kind: c_int,
    pub cell_keys: *mut PgList,
    pub spine_keys: *mut PgList,
    pub ops: *mut PgList,
    pub colls: *mut PgList,
    pub null_safe: *mut PgList,
    pub match_quals: *mut PgList,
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
    pub post_quals: *mut PgList,
    pub ncols: c_int,
    pub narms: c_int,
    pub arm_capacity: c_int,
    pub arm: *mut CTwoArm,
    pub spec: *mut CSiftAggSpec,
    pub inputs: *mut PgList,
    pub dist_bases: *mut PgList,
    pub scan_tlist: *mut PgList,
    pub group_exprs: *mut PgList,
    pub sorted: bool,
    pub sort: *mut PgList,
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
    pub sorted: *mut sift_pg_base::sys::pg::Tuplesortstate,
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
pub type TwoState<'a> = sift_pg_base::pg::borrow::PgRef<'a, sift_abi::PgCustomScanState>;

pub(super) fn two_state<'a>(node: &'a sift_abi::PgCustomScanState) -> Result<TwoState<'a>, SiftError> {
    unsafe { TwoState::from_raw(node) }.ok_or_else(|| SiftError::invariant("missing two-level scan state"))
}
#[inline]
pub fn state_tail<'a>(st: TwoState<'a>) -> &'a mut CTwoStateTail {
    unsafe { &mut *sift_tgv_two_state_tail(st.as_ptr()).cast::<CTwoStateTail>() }
}
#[inline]
fn root_call(op: u32, a: u64, b: u64, c: u64) -> Result<u64, SiftError> {
    Ok(crate::host::root_pg_call(op, a, b, c)?[0])
}
pub fn pg_lappend(l: Option<&mut PgList>, datum: *mut u8) -> Result<*mut PgList, SiftError> {
    let l = l.map_or(0, |p| ptr::from_mut(p) as usize as u64);
    Ok(crate::abi::pg_leaves::u64_p(root_call(AstBridgeOp::ListAppend as u32, l, datum as usize as u64, 0)?))
}
pub fn pg_lappend_int(l: Option<&mut PgList>, val: c_int) -> Result<*mut PgList, SiftError> {
    super::ops::append_int(l, val)
}
pub fn pg_lappend_oid(l: Option<&mut PgList>, val: u32) -> Result<*mut PgList, SiftError> {
    super::ops::append_oid(l, val)
}
pub fn pg_list_copy(l: Option<&PgList>) -> Result<*mut PgList, SiftError> {
    let l = l.map_or(0, |p| ptr::from_ref(p) as usize as u64);
    Ok(crate::abi::pg_leaves::u64_p(root_call(AstBridgeOp::ListCopy as u32, l, 0, 0)?))
}
pub fn pg_list_concat(a: Option<&PgList>, b: Option<&PgList>) -> Result<*mut PgList, SiftError> {
    let a = a.map_or(0, |p| ptr::from_ref(p) as usize as u64);
    let b = b.map_or(0, |p| ptr::from_ref(p) as usize as u64);
    Ok(crate::abi::pg_leaves::u64_p(root_call(AstBridgeOp::ListConcat as u32, a, b, 0)?))
}
pub fn pg_list_free(l: Option<&mut PgList>) {
    if let Some(l) = l {
        pg_bms_call(AstBridgeOp::ListFree, ptr::from_mut(l) as usize as u64, 0, 0, 0);
    }
}
pub fn pg_list_member(l: Option<&PgList>, datum: Option<&sift_abi::PgNode>) -> Result<bool, SiftError> {
    super::ops::list_contains(l, datum)
}
fn pg_bms_call(op: AstBridgeOp, a: u64, b: u64, sub: u64, def: u64) -> u64 {
    unsafe {
        sift_pg_base::pg::frame::global::result_out(def, |out| {
            *out = root_call(op as u32, a, b, sub)?;
            Ok(())
        })
    }
}
pub fn pg_bms_is_member(x: c_int, a: Option<&PgBitmapset>) -> bool {
    let Some(a) = a else {
        return false;
    };
    pg_bms_call(
        AstBridgeOp::BmsOp,
        x as i64 as u64,
        ptr::from_ref(a) as usize as u64,
        crate::shared::plan::bridge_ast::BMS_IS_MEMBER,
        0,
    ) != 0
}
pub fn pg_bms_add_member(a: Option<&mut PgBitmapset>, x: c_int) -> Result<*mut PgBitmapset, SiftError> {
    let a = a.map_or(0, |p| ptr::from_mut(p) as usize as u64);
    Ok(crate::abi::pg_leaves::u64_p(root_call(
        AstBridgeOp::BmsOp as u32,
        a,
        x as i64 as u64,
        crate::shared::plan::bridge_ast::BMS_ADD_MEMBER,
    )?))
}
pub fn pg_bms_del_member(members: Option<&mut PgBitmapset>, member: c_int) -> Result<*mut PgBitmapset, SiftError> {
    let members = members.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe { crate::abi::pg_leaves::c_try(|| crate::shared::externs::bms_del_member(members, member)) }
}
pub fn pg_bms_num_members(a: Option<&PgBitmapset>) -> c_int {
    let Some(a) = a else {
        return 0;
    };
    pg_bms_call(
        AstBridgeOp::BmsOp,
        ptr::from_ref(a) as usize as u64,
        0,
        crate::shared::plan::bridge_ast::BMS_NUM_MEMBERS,
        0,
    ) as i32
}
pub fn pg_bms_next_member(a: Option<&PgBitmapset>, prev: c_int) -> c_int {
    let Some(a) = a else {
        return -2;
    };
    pg_bms_call(AstBridgeOp::BmsNext, ptr::from_ref(a) as usize as u64, prev as i64 as u64, 0, (-2i64) as u64) as i64
        as i32
}
pub fn pg_bms_is_subset(a: Option<&PgBitmapset>, b: Option<&PgBitmapset>) -> bool {
    let a = a.map_or(0, |p| ptr::from_ref(p) as usize as u64);
    let b = b.map_or(0, |p| ptr::from_ref(p) as usize as u64);
    pg_bms_call(AstBridgeOp::BmsOp, a, b, crate::shared::plan::bridge_ast::BMS_IS_SUBSET, 0) != 0
}
pub fn pg_bms_free(a: Option<&mut PgBitmapset>) {
    if let Some(a) = a {
        pg_bms_call(
            AstBridgeOp::BmsOp,
            ptr::from_mut(a) as usize as u64,
            0,
            crate::shared::plan::bridge_ast::BMS_FREE,
            0,
        );
    }
}
pub fn pg_equal(a: Option<&sift_abi::PgNode>, b: Option<&sift_abi::PgNode>) -> Result<bool, SiftError> {
    let a = a.map_or(0, |p| ptr::from_ref(p) as usize as u64);
    let b = b.map_or(0, |p| ptr::from_ref(p) as usize as u64);
    Ok(root_call(AstBridgeOp::EqualNodes as u32, a, b, 0)? != 0)
}
pub fn pg_expr_type_info(n: Option<&sift_abi::PgNode>) -> Result<(u32, u32, i32, u32), SiftError> {
    use crate::abi::pg_sys::{exprCollation, exprType, exprTypmod, getBaseType};
    let expr = n.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe {
        crate::abi::pg_leaves::c_try(|| {
            let ty = exprType(expr.cast());
            let base = getBaseType(ty);
            let collation = exprCollation(expr.cast());
            (ty, base, exprTypmod(expr.cast()), collation)
        })
    }
}
pub fn pg_strip_relabel(n: Option<&sift_abi::PgNode>) -> Result<*const u8, SiftError> {
    let n = n.map_or(0, |p| ptr::from_ref(p) as usize as u64);
    let node = root_call(AstBridgeOp::StripRelabel as u32, n, 0, 0)?;
    Ok(crate::abi::pg_leaves::u64_p(node))
}
pub fn pg_strip_nulling(n: Option<&sift_abi::PgNode>) -> Result<*mut u8, SiftError> {
    let n = n.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    let mut stripped = core::ptr::null_mut();
    crate::guard::call_host(|eb| unsafe { pg::sift_two_pg_strip(n, &mut stripped, eb) })?;
    Ok(stripped.cast())
}
pub fn pg_pull_vars(n: Option<&sift_abi::PgNode>, include_aggs: bool) -> Result<*mut PgList, SiftError> {
    let n = n.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    let layout = sift_pg_base::sys::pg_layout();
    let flags = layout.pvc_recurse_placeholders
        | if include_aggs {
            layout.pvc_include_aggregates
        } else {
            layout.pvc_recurse_aggregates | layout.pvc_recurse_windowfuncs
        };
    unsafe { crate::abi::pg_leaves::c_try(|| crate::abi::pg_sys::pull_var_clause(n, flags)) }
}
pub fn pg_exec_proc_node(arm: &mut sift_pg_base::sys::pg::PlanState) -> Result<Option<*mut u8>, SiftError> {
    let mut has_row = false;
    let mut tuple_slot = core::ptr::null_mut();
    crate::guard::call_host(|eb| unsafe {
        pg::sift_two_pg_next(&mut has_row, ptr::from_mut(arm).cast(), &mut tuple_slot, eb)
    })?;
    Ok((has_row && !tuple_slot.is_null()).then_some(tuple_slot.cast()))
}
pub(super) fn output<T>(f: impl FnOnce(&mut *mut T, *mut SiftErrBuf) -> SiftStatus) -> Result<*mut T, SiftError> {
    let mut ptr = ptr::null_mut();
    crate::guard::call_host(|eb| f(&mut ptr, eb))?;
    Ok(ptr)
}
pub use super::hash::two_hash_next as pg_hash_next;
pub fn pg_hash_probe_each<F>(
    hash: &mut crate::two::hash::CTwoHash,
    cell: &sift_abi::HostSlot,
    mut on_match: F,
) -> Result<(), SiftError>
where
    F: FnMut(*mut u8) -> Result<(), SiftError>,
{
    unsafe {
        super::hash::two_hash_probe(hash, cell.as_ptr())?;
        loop {
            let sp = pg_hash_next(hash)?;
            if sp.is_null() {
                break;
            }
            on_match(sp.cast())?;
        }
        Ok(())
    }
}
pub fn two_pg_ptr_call<F>(f: F) -> *mut u8
where
    F: FnOnce() -> Result<*mut u8, SiftError>,
{
    crate::common::pg_run(ptr::null_mut(), f)
}
#[derive(Default)]
pub(super) struct Variable {
    pub is_variable: bool,
    pub level: i64,
    pub attribute: i64,
    pub nulling_relations: *mut u8,
    pub relation: u64,
}
pub(super) fn variable(node: Option<&sift_abi::PgNode>) -> Variable {
    let mut var = Variable::default();
    let Some(node) = node else {
        return var;
    };
    unsafe {
        if sift_pg_base::sys::pg_node_tag(ptr::from_ref(node).cast()) == sift_pg_base::sys::pg_layout().t_var {
            let v = ptr::from_ref(node).cast::<sift_pg_base::sys::Var>();
            var.is_variable = true;
            var.level = i64::from(sift_pg_base::sys::pg_var_levelsup(v));
            var.attribute = i64::from(sift_pg_base::sys::pg_var_attno(v));
            var.relation = u64::from(sift_pg_base::sys::pg_var_no(v) as u32);
            var.nulling_relations = sift_pg_base::sys::pg_var_nulling(v).cast();
        }
    }
    var
}
pub(super) fn scan_slots(state: TwoState<'_>) -> (*mut u8, *mut u8) {
    unsafe {
        let plans = sift_pg_base::sys::pg_css_custom_ps(state.as_ptr().cast());
        let descriptor = sift_pg_base::sys::pg_slot_desc(sift_pg_base::sys::pg_scanstate_slot(state.as_ptr().cast()));
        (plans.cast(), descriptor.cast())
    }
}
