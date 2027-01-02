use crate::pg::{planner_node, required_node};
use crate::plan::fields::{child, field};
use crate::plan::host::client::{arr_rw, list_node, node_tags, read, struct_size};
use crate::plan::host::invoke::{caught, live, raw};
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};

use crate::plan::host::{inlines, inspect, operations, pg};
use crate::plan::order::bsort::OwnedBlockSort;
use crate::plan::pb::misc::cut_of_rs;
use sift_abi::PgNode;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg as pg_type;
use sift_pg_sys::pg::ActiveSnapshotSet;
use sift_pg_sys::pg::check_enable_rls;
pub(crate) mod lazy;
use crate::hooks::sift_agg_exec_detach_bypassed;
use crate::plan::host::externs::{
    CreateStandaloneExprContext, ExecInitQual, ScanKeyInit, index_getnext_slot, index_rescan,
};
use crate::plan::host::fields::*;
use crate::plan::node::datum::sift_agg_result_put;
use crate::plan::node::direct;
use crate::plan::scope::route_plan::sift_agg_route_keys;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{
    BufFileClose, BufFileCreateTemp, BufFileReadExact, BufFileSeek, BufFileTell, BufFileWrite,
    ExecDropSingleTupleTableSlot, FreeExprContext, GetActiveSnapshot, MemoryContextDelete, cstring_to_text_with_len,
    fmgr_info_cxt, index_close, index_endscan, try_index_open,
};
unsafe extern "C" {
    pub fn CreateTupleDescCopy(td: *mut sift_abi::PgTupleDesc) -> *mut sift_abi::PgTupleDesc;
    pub fn ExecTypeFromTL(tl: *mut c_void) -> *mut c_void;
    pub fn ExecBuildProjectionInfo(
        tl: *mut c_void,
        ec: *mut c_void,
        sl: *mut sift_abi::HostSlot,
        ps: *mut c_void,
        td: *mut c_void,
    ) -> *mut c_void;
    pub fn ReScanExprContext(ec: *mut c_void);
    pub fn RelationGetIndexExpressions(rel: *mut c_void) -> *mut c_void;
    pub fn RelationGetIndexPredicate(rel: *mut c_void) -> *mut c_void;
    pub fn PrepareSortSupportFromOrderingOp(op: u32, ssup: *mut c_void);
    pub fn getRTEPermissionInfo(list: *mut c_void, rte: *mut c_void) -> *mut c_void;
}
pub fn star_build(a: &mut crate::plan::host::operations::ApStarBuild) -> Result<bool, SiftError> {
    unsafe {
        let sub = a.action;
        let ga = a.context;
        match sub {
            1 if a.kind == 0 => {
                let cx = raw!((*ga.cast::<sift_pg_agg_exec::generic::eval::CAggGenAggHead>()).cx.cast::<PgNode>());
                let f = super::aggregate::functions(a);
                let ptm = required_node::<pg_type::ExprContext>(&cx)?.ecxt_per_tuple_memory();
                let _mcxt = crate::plan::host::invoke::mcxt_switch!(ptm);
                a.action = pg::copy_datum(a.final_fn, i64::from(f.tbyval), i64::from(f.tlen))?;
                Ok(true)
            }
            5 if a.kind < 0 => {
                a.action = raw!((*a.aggregate.cast::<sift_pg_agg_exec::group::abi::CSiftAggGroup>()).nsets() as u64);
                Ok(true)
            }
            6 if a.kind == 1 => {
                let as_p = pg::make_or_copy(41, ptr::null_mut())?;
                let (state, ctx) = { (PgRef::from_raw(as_p), PgRef::from_raw(a.aggregate.cast())) };
                crate::plan::fields::agg_state_set_tmpcontext(state, ctx);
                a.aggregate = as_p.cast();
                Ok(true)
            }
            6 if a.kind == 2 => {
                let cut = cut_of_rs(crate::plan::host::invoke::opt_ref!(a.aggregate));
                a.action = u64::from(cut.kind) | (u64::from(cut.n as u32) << 32);
                Ok(true)
            }
            6 if a.kind == 3 => {
                let st = a.aggregate;
                let is_cs = node_tags(st.cast_const().cast(), false).2 == 35; // CustomScanState
                if !is_cs {
                    a.action = 0;
                    return Ok(true);
                }
                let pl = child!(&st.cast(), PlanState, plan).as_ptr();
                let has_sp = ((inspect::method_flags(required_node(&pl.cast())?) >> 2) & 1) != 0;
                if !has_sp {
                    a.action = 0;
                    return Ok(true);
                }
                let state = sift_pg_agg_exec::abi::state::agg_state_tail(st.cast());
                if state.spec.is_null() || state.nsources != 1 || state.sources.is_null() {
                    a.action = 0;
                    return Ok(true);
                }
                let spec = &*state.spec;
                if spec.nord <= 0 {
                    a.action = 0;
                    return Ok(true);
                }
                let pa = (*state.sources).ops.as_ref().map_or(ptr::null_mut(), |ops| ops.preagg.cast_mut().cast());
                a.action = u64::from(pg::keeps_cubes(pa, spec.relid, spec.is_table)?);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
pub fn star_exec(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    unsafe {
        let sub = a.action;
        let [p0, p1, p2, p3] = [a.state, a.input, a.context.cast(), a.output];
        match sub {
            0 => {
                {
                    pg_try_call(|| match a.kind {
                        0 => a.state = BufFileCreateTemp(false).cast(),
                        1 => BufFileClose(p0.cast()),
                        2 => {
                            let (mut file, mut offset): (c_int, i64) = (0, 0);
                            BufFileTell(p0.cast(), &raw mut file, &raw mut offset);
                            *a = crate::plan::host::operations::ApStarExec::default()
                                .with_u(&[u64::from(file.cast_unsigned()), offset as u64]);
                        }
                        3 => a.action = u64::from(BufFileSeek(p0.cast(), a.value as i32, a.flags as i64, 0) != 0),
                        4 => BufFileWrite(p0.cast(), p1.cast(), a.flags as usize),
                        _ => BufFileReadExact(p0.cast(), p1.cast(), a.flags as usize),
                    })
                }?;
                Ok(true)
            }
            1 if a.kind != 11 && a.kind != 14 => {
                match a.kind {
                    1..=6 => {
                        {
                            pg_try_call(|| match a.kind {
                                1 => a.state = CreateTupleDescCopy(p0.cast()).cast(),
                                2 => a.state = ExecTypeFromTL(p0.cast()).cast(),
                                3 => {
                                    let td = crate::plan::fields::field!(
                                        &a.slot.cast(),
                                        TupleTableSlot,
                                        tts_tuple_descriptor
                                    );
                                    a.state =
                                        ExecBuildProjectionInfo(p0.cast(), p1.cast(), p2.cast(), p3.cast(), td.cast())
                                            .cast();
                                }
                                4 => a.state = CreateStandaloneExprContext().cast(),
                                5 => ReScanExprContext(p0.cast()),
                                _ => FreeExprContext(p0.cast(), true),
                            })
                        }?;
                    }
                    7 => {
                        let ea = pg::eval_switch(a.state.cast(), a.input.cast())?;
                        a.action = ea.value;
                        a.value = ea.is_null;
                    }
                    8 => {
                        let fi = pg::context_zero(a.state.cast(), struct_size(SZ_FMGRINFO))?;
                        caught!(fmgr_info_cxt, (a.value) as u32, fi.cast(), p0.cast())?;
                        a.state = fi.cast();
                    }
                    10 => a.action = u64::from(direct::fn_call2_coll(p0.cast(), a.value as u32, a.flags, a.count)?),
                    12 => match direct::bsort_next_raw(p0.cast())? {
                        Some((raw, _len)) => {
                            a.action = 1;
                            a.state = raw.cast();
                        }
                        None => {
                            a.action = 0;
                            a.state = ptr::null_mut();
                        }
                    },
                    15 => {
                        let expr = crate::plan::host::invoke::need(
                            crate::plan::host::invoke::live!(
                                a.context.cast::<sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr>()
                            ),
                            "missing CSiftAggPgExpr",
                        )?;
                        let rcx = expr.result_cx;
                        let ec = expr.econtext.cast();
                        let cx = if !rcx.is_null() {
                            rcx
                        } else {
                            required_node::<pg_type::ExprContext>(&ec)?.ecxt_per_tuple_memory().cast()
                        };
                        let _mcxt = crate::plan::host::invoke::mcxt_switch!(cx);
                        caught!(sift_agg_result_put, a.value as u32, p0.cast(), a.flags as u16, a.count as usize)?;
                    }
                    16 => {
                        a.state = {
                            let n = (a.index & 0xffff) as usize;
                            OwnedBlockSort::begin_tuple(
                                McxtRef::from_raw(p0.cast()),
                                &*p1.cast(),
                                opt_slice(p2.cast(), n),
                                opt_slice(p3.cast(), n),
                                opt_slice(a.slot.cast(), n),
                                opt_slice(a.plan.cast(), n),
                                (a.index >> 16) as u64,
                                -1,
                                false,
                            )?
                            .handle()
                            .as_ptr()
                        }
                        .cast()
                    }
                    _ => {
                        a.state = crate::plan::node::direct::bsort_begin_raw(
                            p0.cast(),
                            a.value,
                            (!p1.is_null()).then(|| raw!(sift_pg_agg_abi::pwt_pg_leaves::fn_ptr(p1.cast()))),
                            p2.cast(),
                        )?
                        .cast()
                    }
                }
                Ok(true)
            }
            _ => return scan_shapes(a),
        }
    }
}
pub fn scan_shapes(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    unsafe {
        let sub = a.action;
        let [p0, _, p2, p3] = [a.state, a.input, a.context.cast(), a.output];
        match sub {
            2 => {
                match a.kind {
                    0 => {
                        let ps = a.state;
                        let pl = if !ps.is_null() {
                            child!(&ps.cast(), PlanState, plan).as_ptr()
                        } else {
                            core::ptr::null_mut()
                        };
                        let kind: u64 = if ps.is_null()
                            || child!(&ps.cast(), PlanState, init_plan).is_some()
                            || !child!(&ps.cast(), PlanState, sub_plan).is_none()
                            || child!(&pl.cast(), Plan, init_plan).is_some()
                        {
                            0
                        } else {
                            match node_tags(ps.cast_const().cast(), false).2 {
                                40 => 1,
                                36 => 2,
                                39 => 3,
                                37 => 4,
                                _ => 0,
                            }
                        };
                        if kind == 0 {
                            a.action = 0;
                            return Ok(true);
                        }
                        let heap = required_node::<pg_type::ScanState>(&ps.cast())?.ss_current_relation();
                        let scanrelid = field!(&pl.cast(), Scan, scanrelid) as u64;
                        let es = child!(&ps.cast(), PlanState, state).as_ptr();
                        let rte = if !heap.is_null() {
                            let rtbl = child!(&es, EState, es_range_table).as_ptr();
                            list_node(rtbl.cast(), scanrelid as i64 - 1)
                        } else {
                            ptr::null_mut()
                        };
                        let vo = if !rte.is_null() && field!(&rte.cast(), RangeTblEntry, perminfoindex) as u64 > 0 {
                            let perms = child!(&es.cast(), EState, es_rteperminfos).as_ptr();
                            let pi = (caught!(getRTEPermissionInfo, perms.cast(), rte.cast())?).cast::<PgNode>();
                            field!(&pi, RTEPermissionInfo, check_as_user) as u64
                        } else {
                            0
                        };
                        let relid = live!(heap.cast::<pg_type::RelationData>()).map_or(0, |r| u64::from(r.rd_id));
                        let bad = heap.is_null()
                            || read::rte_kind(planner_node(&rte)) != 0
                            || field!(&rte.cast(), RangeTblEntry, security_barrier)
                            || !child!(&rte.cast(), RangeTblEntry, security_quals).is_none()
                            || pg_try_call(|| {
                                check_enable_rls(relid as u32, vo as u32, true) == 2
                                    || (vo != 0 && check_enable_rls(relid as u32, 0, true) == 2)
                            })?;
                        if bad {
                            a.action = 0;
                        } else {
                            let td = (*heap.cast::<pg_type::RelationData>()).rd_att;
                            let tl = child!(&pl.cast(), Plan, targetlist).as_ptr();
                            *a = crate::plan::host::operations::ApStarExec::default()
                                .ptrs((heap, td, tl))
                                .with_u(&[kind | (scanrelid << 8) | (((-7i32) as u32 as u64) << 32)]);
                        }
                    }
                    1 => {
                        if p0.is_null()
                            || child!(&a.state.cast(), PlanState, init_plan).is_some()
                            || !child!(&a.state.cast(), PlanState, sub_plan).is_none()
                        {
                            a.action = 0;
                        } else {
                            match node_tags(a.state.cast_const().cast(), false).2 {
                                38 => {
                                    let rel = crate::plan::s1::exec::records::index_relation_node(PgRef::from_raw(
                                        a.state.cast(),
                                    ));
                                    *a = crate::plan::host::operations::ApStarExec::default()
                                        .ptrs((rel.as_ptr(),))
                                        .with_u(&[1])
                                }
                                tag @ (49 | 50) => {
                                    let kind = if tag == 49 { 2 } else { 3 };
                                    let (plans, nplans) =
                                        crate::plan::fields::bitmap_plan_array(PgRef::from_raw(a.state.cast()));
                                    *a = crate::plan::host::operations::ApStarExec::default()
                                        .ptrs((plans.as_ptr(),))
                                        .with_u(&[kind, nplans])
                                }
                                _ => a.action = 0,
                            }
                        }
                    }
                    2 => {
                        let ix = a.state;
                        let rel = crate::plan::host::invoke::need(
                            crate::plan::host::invoke::live!(ix.cast::<pg_type::RelationData>()),
                            "missing RelationData",
                        )?;
                        let host = &*ix.cast::<sift_abi::HostRel>();
                        let index = crate::plan::host::invoke::need(host.index(), "scan keys require an index")?;
                        let (iopt, icoll, opf) = (
                            rel.rd_indoption.cast::<PgNode>(),
                            rel.rd_indcollation.cast::<PgNode>(),
                            rel.rd_opfamily.cast::<PgNode>(),
                        );
                        let mut r1 = crate::plan::host::operations::ApScopeCatalog {
                            action: 1,
                            object: ix.cast(),
                            kind: 1,
                            ..Default::default()
                        };
                        operations::pg_scope_catalog(&mut r1)?;
                        let (ex, pr) = pg_try_call(|| {
                            (
                                RelationGetIndexExpressions(p0.cast()).cast::<PgNode>(),
                                RelationGetIndexPredicate(p0.cast()).cast::<PgNode>(),
                            )
                        })?;
                        *a = crate::plan::host::operations::ApStarExec::default()
                            .ptrs((r1.object, iopt, icoll, opf, ex))
                            .with_u(&[
                                (index.keys as u64)
                                    | (u64::from(host.access_method() == 403 && index.valid && index.ready) << 32),
                                0,
                                u64::from(index.valid && pr.is_null()),
                            ]);
                    }
                    3 => {
                        let ix = a.state;
                        let rel = crate::plan::host::invoke::need(
                            crate::plan::host::invoke::live!(ix.cast::<pg_type::RelationData>()),
                            "missing RelationData",
                        )?;
                        let opf = arr_rw(rel.rd_opfamily.cast(), 4, a.value, false, 0);
                        let opc = arr_rw(rel.rd_opcintype.cast(), 4, a.value, false, 0);
                        let oa = pg::family_member(opf, opc, a.flags, a.count as i64)?;
                        let mut opr = oa;
                        if opr == 0 {
                            let o2 = pg::family_member(opf, a.flags, a.flags, a.count as i64)?;
                            opr = o2;
                        }
                        if opr != 0 {
                            let oc = pg::operator_info(opr)?;
                            a.action = oc.function;
                        } else {
                            a.action = 0;
                        }
                    }
                    _ => {
                        let fs = crate::plan::host::invoke::live!(
                            a.state.cast::<sift_pg_agg_exec::abi::win_topn::CSiftAggScanSrc>()
                        );
                        let f_ix = fs.map_or(ptr::null_mut(), |s| s.index.cast::<PgNode>());
                        let sc = fs
                            .and_then(|s| crate::plan::host::invoke::live!(s.ops))
                            .map_or(ptr::null_mut(), |o| o.scope.cast_mut().cast::<PgNode>());
                        let can_probe =
                            crate::plan::host::invoke::live!(sc.cast::<crate::plan::abi::scope::CSiftScopeOpsPrefix>())
                                .is_some_and(|s| !s.probe_members.is_null());
                        let sm = if !f_ix.is_null() && can_probe && u64::from(caught!(ActiveSnapshotSet)?) != 0 {
                            (caught!(
                                try_index_open,
                                a.value as u32,
                                sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw()
                            )?)
                            .cast::<PgNode>()
                        } else {
                            ptr::null_mut()
                        };
                        if sm.is_null() {
                            a.action = 0;
                            return Ok(true);
                        }
                        let mut kbuf = [0i64; 64];
                        let mut skeys: *mut i64 = ptr::null_mut();
                        let base = a.input;
                        let cty = planner_node::<pg_type::Const>(&base.cast()).map_or(0, |v| v.consttype() as u64);
                        let cv = planner_node::<pg_type::Const>(&base.cast()).map_or(0, |v| v.constvalue() as u64);
                        let nk = (caught!(
                            sift_agg_route_keys,
                            (cty) as u32,
                            cv,
                            kbuf.as_mut_ptr().cast(),
                            (64) as i32,
                            (&raw mut skeys).cast(),
                        )?) as i64 as u64 as i64;
                        let ok = if nk > 0 {
                            let snap = pg_try_call(|| {
                                if ActiveSnapshotSet() {
                                    (GetActiveSnapshot()).cast::<PgNode>()
                                } else {
                                    ptr::null_mut()
                                }
                            })?;
                            crate::plan::host::pg::probe_members(
                                sc,
                                f_ix,
                                sm,
                                a.index as i32,
                                snap,
                                skeys.cast(),
                                nk as i32,
                                p2.cast(),
                                a.flags as i32,
                                p3.cast(),
                            )?
                        } else {
                            false
                        };
                        if ok {
                            inlines::pgstat_count_index_scan(PgRef::from_raw(sm.cast()))?;
                        }
                        caught!(index_close, sm.cast(), 0)?;
                        if !skeys.is_null() && skeys != kbuf.as_mut_ptr() {
                            let _ = pg::free(skeys.cast())?;
                        }
                        a.action = u64::from(ok);
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
