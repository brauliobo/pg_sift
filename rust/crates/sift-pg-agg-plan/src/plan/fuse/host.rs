use super::api::CFuseCtx;
use super::exec_safety::{
    CPlanRaiseWalk, sift_agg_fuse_plan_exec_unconditional, sift_agg_fuse_plan_may_raise,
    sift_agg_fuse_session_dependent,
};
use crate::abi::consts::SIFT_AGG_JMEMBER_VATT;
use crate::ile::safety::{
    agg_aggref_raises, agg_node_may_raise, agg_planned_expr_may_raise, agg_planned_virtual_expr_may_raise_opt,
    agg_sort_raises, agg_type_user_compared,
};
use crate::plan::abi::unnest::{pgexpr_item_zero, vatt_col};
use crate::plan::host::inlines::sift_agg_vatt_is_json;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_exec::abi::win_topn::{CSiftAggScanSrc, CSiftStoreOps};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg;

const FUSE_STRING_AGG_TEXT_TEXT: u32 = 3538;
const FUSE_STRING_AGG_BYTEA_BYTEA: u32 = 3545;
const FUSE_PERCENTILE_DISC_FLOAT8_ANYELEMENT: u32 = 3972;
const FUSE_PERCENTILE_CONT_FLOAT8_FLOAT8: u32 = 3974;
const AGGKIND_ORDERED_SET: c_char = b'o' as c_char;
const FLOAT8OID: u32 = 701;
const SAGG_SRC_ATTR: u32 = 0;
const FUSE_ACCESS_SHARE_LOCK: c_int = 1;

struct FuseBmsGuard(*mut pg::Bitmapset);
impl Drop for FuseBmsGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: allocated by `bms_add_member`.
            unsafe { pg::bms_free(self.0) };
        }
    }
}

struct FuseRelGuard(*mut pg::RelationData);
impl Drop for FuseRelGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: opened with `AccessShareLock`.
            let _ = unsafe { pg_try_call(|| pg::relation_close(self.0, FUSE_ACCESS_SHARE_LOCK)) };
        }
    }
}

unsafe fn ints_to_bms(vals: &[i32]) -> *mut pg::Bitmapset {
    let mut b = ptr::null_mut();
    // SAFETY: `bms_add_member` allocates/extends a PG `Bitmapset` in `CurrentMemoryContext`.
    unsafe {
        for &v in vals {
            b = pg::bms_add_member(b, v);
        }
    }
    b
}

unsafe fn fuse_expr_may_raise(root: *mut pg::PlannerInfo, n: *const pg::Node) -> bool {
    if n.is_null() {
        return false;
    }
    // SAFETY: `root` is null or a live `PlannerInfo` and `n` is a live PG `Node`.
    unsafe {
        if !root.is_null() {
            agg_planned_expr_may_raise(root.cast(), n.cast_mut().cast())
        } else {
            agg_node_may_raise(PgRef::from_raw(n.cast_mut())) || pg::contain_subplans(n.cast_mut())
        }
    }
}

unsafe fn fuse_virtual_expr_may_raise(root: *mut pg::PlannerInfo, n: *const pg::Node) -> bool {
    if n.is_null() {
        return false;
    }
    // SAFETY: `root` is null or a live `PlannerInfo` and `n` is a live PG `Node`.
    unsafe { agg_planned_virtual_expr_may_raise_opt(PgRef::from_raw(root), PgRef::from_raw(n.cast_mut()), false) }
}

unsafe fn gen_agg_raises(root: *mut pg::PlannerInfo, a: *const pg::Aggref, rv: bool) -> bool {
    // SAFETY: `a` is a live PG `Aggref` node.
    unsafe {
        let ar = &*a;
        let bad = if rv {
            fuse_expr_may_raise(root, ar.args.cast())
                || fuse_expr_may_raise(root, ar.aggdirectargs.cast())
                || fuse_expr_may_raise(root, ar.aggfilter.cast())
        } else {
            fuse_virtual_expr_may_raise(root, ar.args.cast())
                || fuse_virtual_expr_may_raise(root, ar.aggdirectargs.cast())
                || fuse_virtual_expr_may_raise(root, ar.aggfilter.cast())
        };
        if bad
            || agg_sort_raises(PgListRef::from_raw(ar.aggorder.cast()), PgListRef::from_raw(ar.args.cast()))
            || agg_sort_raises(PgListRef::from_raw(ar.aggdistinct.cast()), PgListRef::from_raw(ar.args.cast()))
        {
            return true;
        }
        if ar.aggfnoid == FUSE_STRING_AGG_TEXT_TEXT || ar.aggfnoid == FUSE_STRING_AGG_BYTEA_BYTEA {
            return false;
        }
        if (ar.aggfnoid == FUSE_PERCENTILE_CONT_FLOAT8_FLOAT8 || ar.aggfnoid == FUSE_PERCENTILE_DISC_FLOAT8_ANYELEMENT)
            && ar.aggkind == AGGKIND_ORDERED_SET
        {
            let dargs = PgListRef::<pg::Node>::from_raw(ar.aggdirectargs.cast());
            if dargs.len() == 1
                && let Some(first) = dargs.iter().next().flatten()
            {
                let nd = first.as_ptr();
                if (*nd).type_ == pg::NodeTag::T_Const {
                    let c = &*nd.cast::<pg::Const>();
                    if !c.constisnull && c.consttype == FLOAT8OID {
                        let v = f64::from_bits(c.constvalue as u64);
                        if !v.is_nan() && (0.0..=1.0).contains(&v) {
                            return false;
                        }
                    }
                }
            }
        }
        agg_aggref_raises(PgRef::from_raw(a.cast_mut().cast()))
    }
}

unsafe fn unwrap_list_first(q: *const pg::Node) -> *const pg::Node {
    // SAFETY: `q` is a live PG `Node`; if `T_List`, returns its first element.
    unsafe {
        if (*q).type_ == pg::NodeTag::T_List {
            PgListRef::<pg::Node>::from_raw(q.cast_mut().cast())
                .iter()
                .next()
                .flatten()
                .map_or(ptr::null(), |n| n.as_ptr().cast_const())
        } else {
            q
        }
    }
}

pub(super) fn fuse_raises(
    kind: i64,
    root: crate::pg::NodeOpt<'_>,
    node: crate::pg::NodeOpt<'_>,
    written: bool,
) -> Result<[bool; 2], SiftError> {
    // SAFETY: `root` and `node` are null or valid PG planner nodes.
    unsafe {
        pg_try_call(|| {
            let r = root.as_ptr().cast::<pg::PlannerInfo>();
            let nd = node.as_ptr().cast::<pg::Node>().cast_const();
            let mut bad = false;
            let mut dr = false;
            match kind {
                0 => bad = fuse_expr_may_raise(r, nd),
                1 => bad = fuse_virtual_expr_may_raise(r, nd),
                3 => {
                    for a in PgListRef::<pg::Aggref>::from_raw(nd.cast_mut().cast()).iter().flatten() {
                        bad |= gen_agg_raises(r, a.as_ptr(), written);
                    }
                }
                4 => {
                    for tq in PgListRef::<pg::List>::from_raw(nd.cast_mut().cast()).iter().flatten() {
                        let elems = PgListRef::<pg::Node>::from_raw(tq.as_ptr().cast());
                        let mut it = elems.iter();
                        let first = it.next().flatten();
                        let second = it.next().flatten();
                        let third = it.next().flatten();
                        if let Some(s) = second {
                            bad |= fuse_expr_may_raise(r, s.as_ptr());
                        }
                        if let Some(f) = first {
                            for ql in PgListRef::<pg::List>::from_raw(f.as_ptr().cast()).iter().flatten() {
                                for q in PgListRef::<pg::Node>::from_raw(ql.as_ptr().cast()).iter().flatten() {
                                    bad |= fuse_virtual_expr_may_raise(r, unwrap_list_first(q.as_ptr()));
                                }
                            }
                        }
                        if let Some(t) = third {
                            for al in PgListRef::<pg::List>::from_raw(t.as_ptr().cast()).iter().flatten() {
                                for q in PgListRef::<pg::Node>::from_raw(al.as_ptr().cast()).iter().flatten() {
                                    bad |= fuse_virtual_expr_may_raise(r, unwrap_list_first(q.as_ptr()));
                                }
                            }
                        }
                    }
                }
                5 => {
                    for q in PgListRef::<pg::Node>::from_raw(nd.cast_mut().cast()).iter().flatten() {
                        bad |= fuse_virtual_expr_may_raise(r, unwrap_list_first(q.as_ptr()));
                    }
                }
                6 => {
                    for it in PgListRef::<pg::List>::from_raw(nd.cast_mut().cast()).iter().flatten() {
                        let first = PgListRef::<pg::Node>::from_raw(it.as_ptr().cast())
                            .iter()
                            .next()
                            .flatten()
                            .map_or(ptr::null_mut(), |n| n.as_ptr());
                        if !first.is_null()
                            && agg_planned_virtual_expr_may_raise_opt(PgRef::from_raw(r), PgRef::from_raw(first), true)
                        {
                            bad = true;
                        } else if fuse_virtual_expr_may_raise(r, first) {
                            dr = true;
                        }
                    }
                }
                _ => {}
            }
            [bad, dr]
        })
    }
}

pub(super) fn fuse_ordering(
    ord_expr: *const pg::List,
    idx: usize,
    sortop: u32,
    fallback_ty: u32,
) -> Result<(u32, u32, bool), SiftError> {
    // SAFETY: `ord_expr` is null or a live PG `List` of expression nodes.
    unsafe {
        pg_try_call(|| {
            let ex = PgListRef::<pg::Node>::from_raw(ord_expr.cast_mut().cast())
                .iter()
                .nth(idx)
                .flatten()
                .map_or(ptr::null(), |n| n.as_ptr().cast_const());
            let ty = if !ex.is_null() { pg::exprType(ex) } else { fallback_ty };
            let opcode = if sortop != 0 { pg::get_opcode(sortop) } else { 0 };
            let user_compared = ty != 0 && agg_type_user_compared(ty);
            (opcode, ty, user_compared)
        })
    }
}

pub(super) fn fuse_arm(ctx: &CFuseCtx, check_arm: bool, has_ext: bool) -> Result<([bool; 4], u32), SiftError> {
    // SAFETY: `ctx` holds live spec/arm handles for this check.
    unsafe {
        let s = &*ctx.spec;
        let has_ops = s.relid != 0 && !crate::hooks::store_ops_for_oid(s.relid, s.is_table)?.is_null();
        let mut flags = [has_ops, has_ext, false, false];
        let mut cursor = 0u32;
        if !ctx.arm.is_null() {
            let (sess, custom_raise, has_planned, is_cursor) = pg_try_call(|| {
                let arm_ps = ctx.arm;
                let es = (*arm_ps).state;
                let planned = if !es.is_null() { (*es).es_plannedstmt } else { ptr::null_mut() };
                let mut w = CPlanRaiseWalk {
                    estate: es.cast(),
                    planned: planned.cast(),
                    target_mask: 0,
                    reject_volatile: false,
                    allow_cte_subplan: false,
                    visiting: ptr::null_mut(),
                    sub_memo: ptr::null_mut(),
                };
                let sess = sift_agg_fuse_session_dependent(PgRef::from_raw(arm_ps));
                let mut custom_raise = false;
                if !sess && !s.may_raise && (*(*arm_ps).plan).type_ == pg::NodeTag::T_CustomScan && !s.ext.is_null() {
                    let cplans = (*(*arm_ps).plan.cast::<pg::CustomScan>()).custom_plans;
                    for cp in PgListRef::<pg::Plan>::from_raw(cplans.cast()).iter().flatten() {
                        custom_raise |= sift_agg_fuse_plan_may_raise(&mut w, Some(cp), 0);
                    }
                }
                let is_cursor =
                    super::api::sift_agg_fuse_cursor_exec(es.cast::<sift_abi::PgExecutorState>().as_ref(), ctx.eflags);
                (sess, custom_raise, !planned.is_null(), u32::from(is_cursor))
            })?;
            flags[1] = sess;
            flags[2] = custom_raise;
            flags[3] = has_planned;
            cursor = is_cursor;
        }
        let _ = check_arm;
        Ok((flags, cursor))
    }
}

unsafe fn spec_vatt_col(s: &CSiftAggSpec, attno: c_int, typid: u32, scale: c_int) -> CSiftAggCol {
    if attno >= SIFT_AGG_JMEMBER_VATT {
        let at = ((attno - SIFT_AGG_JMEMBER_VATT) / 2) as usize;
        // SAFETY: `attno` encodes a valid `jmembers` index in `s.jmembers`.
        unsafe {
            let members = PgListRef::<pg::List>::from_raw(s.jmembers.cast());
            let m = members.iter().nth(at).flatten().map_or(ptr::null(), |n| n.as_ptr().cast_const());
            let elems = PgListRef::<pg::Integer>::from_raw(m.cast_mut().cast());
            let mut it = elems.iter();
            let a0 = it.next().flatten().map_or(0, |v| (*v.as_ptr()).ival);
            let a1 = it.next().flatten().map_or(0, |v| (*v.as_ptr()).ival);
            let a2 = it.next().flatten().map_or(0, |v| (*v.as_ptr()).ival);
            CSiftAggCol {
                attno: a0,
                typid: a2 as u32,
                scale: 0,
                jleaf: a1 + 1,
                jmember: (at + 1) as c_int,
                jtype: false,
                jsonb_cast: (attno - SIFT_AGG_JMEMBER_VATT) % 2 == 1,
                jint: false,
                src: 0,
                dim: 0,
                slot: 0,
                derive: 0,
                collid: 0,
            }
        }
    } else {
        vatt_col(attno, attno, typid, scale)
    }
}

pub(super) fn fuse_derived(ctx: &CFuseCtx, derive_idx: usize, dst: &mut [CSiftAggCol]) -> Result<usize, SiftError> {
    // SAFETY: `ctx.spec` is a live `CSiftAggSpec` and `derive_idx` is in bounds of `spec.derive`.
    unsafe {
        let s = &*ctx.spec;
        let mut it = pgexpr_item_zero();
        pg_try_call(|| {
            crate::plan::s1::exports::sift_agg_pgexpr_item(
                ctx.spec.cast(),
                &raw const s.derive[derive_idx],
                (&raw mut it).cast(),
            );
            let mut n = 0usize;
            for c in 0..it.nin.max(0) as usize {
                if n >= dst.len() {
                    break;
                }
                let col = &it.col[c];
                if col.src == SAGG_SRC_ATTR && sift_agg_vatt_is_json(i64::from(col.attno)) {
                    dst[n] = spec_vatt_col(s, col.attno, col.typid, col.scale);
                    n += 1;
                }
            }
            n
        })
    }
}

pub(super) fn fuse_paths(
    ctx: &CFuseCtx,
    src_idx: i32,
    f8_leaves: &[i32],
    exact_leaves: &[i32],
) -> Result<[bool; 4], SiftError> {
    type CheapFn = unsafe extern "C" fn(*mut HostRel, bool) -> bool;
    type BoundedFn = unsafe extern "C" fn(*mut HostRel, bool, *const pg::Bitmapset, f64) -> bool;
    type ExactFn = unsafe extern "C" fn(*mut HostRel, bool, *const pg::Bitmapset) -> bool;

    // SAFETY: `ctx` holds live `spec` and (when `src_idx >= 0`) `sources` array.
    unsafe {
        let s = &*ctx.spec;
        let ops: *const CSiftStoreOps = if src_idx < 0 {
            crate::hooks::store_ops_for_oid(s.relid, s.is_table)?.cast()
        } else {
            (*ctx.sources.cast::<CSiftAggScanSrc>().add(src_idx as usize)).ops
        };
        let (is_tbl, host_rel): (bool, *mut HostRel) = if src_idx < 0 {
            (s.is_table, pg_try_call(|| pg::relation_open(s.relid, FUSE_ACCESS_SHARE_LOCK))?.cast())
        } else {
            let src = &*ctx.sources.cast::<CSiftAggScanSrc>().add(src_idx as usize);
            (src.index.is_null(), if !src.index.is_null() { src.index } else { src.heap })
        };

        let _rel_guard = FuseRelGuard(if src_idx < 0 { host_rel.cast() } else { ptr::null_mut() });

        let (f8b, exb) = pg_try_call(|| (ints_to_bms(f8_leaves), ints_to_bms(exact_leaves)))?;
        let _f8_guard = FuseBmsGuard(f8b);
        let _ex_guard = FuseBmsGuard(exb);

        let jsonb = if !ops.is_null() { (*ops).jsonb } else { ptr::null() };
        let not_cheap = if src_idx < 0 && !jsonb.is_null() && !(*jsonb).paths_plan_cheap.is_null() {
            let f: CheapFn = core::mem::transmute((*jsonb).paths_plan_cheap);
            !pg_try_call(|| f(host_rel, is_tbl))?
        } else {
            false
        };
        let has_f8 = !jsonb.is_null() && !(*jsonb).float8_paths_bounded.is_null();
        let mut f8_ok = true;
        let mut ex_ok = true;
        if !not_cheap {
            let cp = crate::hooks::sift_col_plan_begin();
            struct PlanEndGuard(bool);
            impl Drop for PlanEndGuard {
                fn drop(&mut self) {
                    crate::hooks::sift_col_plan_end(self.0);
                }
            }
            let _plan_guard = PlanEndGuard(cp);
            pg_try_call(|| {
                if !f8b.is_null() && has_f8 {
                    let f: BoundedFn = core::mem::transmute((*jsonb).float8_paths_bounded);
                    f8_ok = f(host_rel, is_tbl, f8b, f64::from_bits(0x58F0_0000_0000_0000));
                }
                if !exb.is_null() && (f8b.is_null() || (has_f8 && f8_ok)) {
                    ex_ok = !jsonb.is_null() && !(*jsonb).paths_exact.is_null() && {
                        let f: ExactFn = core::mem::transmute((*jsonb).paths_exact);
                        f(host_rel, is_tbl, exb)
                    };
                }
            })?;
        }
        Ok([not_cheap, has_f8, f8_ok, ex_ok])
    }
}

pub(super) fn fuse_unconditional(ctx: &CFuseCtx, raise_mask: u8, check_siblings: bool) -> Result<bool, SiftError> {
    // SAFETY: `ctx` holds live `arm`/`estate`/`arm_plan` handles.
    unsafe {
        pg_try_call(|| {
            let es: *mut pg::EState = if !ctx.arm.is_null() { (*ctx.arm).state } else { ctx.estate.cast() };
            let planned = if !es.is_null() { (*es).es_plannedstmt } else { ptr::null_mut() };
            if planned.is_null() {
                return false;
            }
            let mut w = CPlanRaiseWalk {
                estate: es.cast(),
                planned: planned.cast(),
                target_mask: raise_mask,
                reject_volatile: false,
                allow_cte_subplan: false,
                visiting: ptr::null_mut(),
                sub_memo: ptr::null_mut(),
            };
            let target = if !ctx.arm.is_null() { (*ctx.arm).plan.cast_const() } else { ctx.arm_plan };
            sift_agg_fuse_plan_exec_unconditional(
                &mut w,
                PgRef::from_raw((*planned).planTree),
                PgRef::from_raw(target.cast_mut()),
                raise_mask,
                check_siblings,
            )
        })
    }
}

pub(super) fn fuse_compatible(ctx: &CFuseCtx) -> Result<bool, SiftError> {
    // SAFETY: `ctx.spec` and `ctx.fact` are live handles for compatibility check.
    unsafe {
        pg_try_call(|| {
            let s = &*ctx.spec;
            let x = &*s.ext;
            let fact = &*ctx.fact.cast::<CSiftAggScanSrc>();
            let rel: *mut pg::RelationData = if !fact.index.is_null() { fact.index.cast() } else { fact.heap.cast() };
            let fact_relid = (*rel).rd_id;
            let fact_is_tbl = fact.index.is_null();
            let has_exact = !(*(*fact.ops).jsonb).recordset_exact.is_null();
            let fact_ext = &*(*fact.spec).ext;
            s.relid == fact_relid
                && s.is_table == fact_is_tbl
                && has_exact
                && pg::equal(x.elem_names.cast(), fact_ext.elem_names.cast())
        })
    }
}

pub(super) fn fuse_exact(ctx: &CFuseCtx, leaves: &[i32]) -> Result<bool, SiftError> {
    type RecordsetExactFn = unsafe extern "C" fn(*mut HostRel, bool, c_int, *const pg::Bitmapset) -> bool;
    // SAFETY: `ctx.spec` and `ctx.fact` are live handles with `recordset_exact` hook populated.
    unsafe {
        let s = &*ctx.spec;
        let x = &*s.ext;
        let fact = &*ctx.fact.cast::<CSiftAggScanSrc>();
        let paths = pg_try_call(|| ints_to_bms(leaves))?;
        let _guard = FuseBmsGuard(paths);
        let rel = if !fact.index.is_null() { fact.index } else { fact.heap };
        let f: RecordsetExactFn = core::mem::transmute((*(*fact.ops).jsonb).recordset_exact);
        pg_try_call(|| f(rel, s.is_table, x.elem.group_leaf, paths))
    }
}
