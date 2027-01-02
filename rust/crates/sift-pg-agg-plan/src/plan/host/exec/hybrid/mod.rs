pub use crate::hooks::key_value;
use crate::pg::required_node;
use crate::plan::host::invoke::caught;
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_base::abi::shared_types::CSiftColSchema;

use crate::plan::fields::{child, set_fields};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};

use crate::plan::host::client::{arr_rw, struct_size};
use crate::plan::host::{inspect, invoke, pg, snapshot};
use crate::plan::node::direct::tuplestore_gettupleslot;
use sift_abi::PgNode;
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as pg_type;
#[cfg(feature = "host-pg")]
pub mod tail;
use crate::hooks::{
    group_int_datum, runtime_ext_sift_mem_allocset_create as sift_mem_allocset_create, sift_agg_par_admit,
    sift_agg_par_dsm_block, sift_agg_par_dsm_size, sift_agg_par_engine_end, sift_agg_par_engine_make,
    sift_agg_par_launched, sift_agg_par_radix_parts, sift_agg_par_run_end, sift_agg_par_run_new,
    sift_agg_par_shape_fill, sift_arr_query_add, sift_col_numeric_key_fits, sift_col_rel, sift_dir_export,
    sift_hybrid_b_chunk, sift_hybrid_b_chunk_pages, sift_hybrid_b_emit, sift_hybrid_begin, sift_hybrid_set_batch_check,
    sift_hybrid_set_limit, sift_index_dir_export, sift_iter_begin, sift_iter_ranges, sift_mem_commit,
    sift_mem_raw_bytes, sift_par_get_bind, sift_par_init, sift_par_reinit, sift_par_set_bind, sift_plan_recheck,
    sift_rank_begin, sift_rank_feedback, sift_rank_next, sift_rank_ties, sift_shared_dir, sift_state_close,
    sift_state_open, sift_state_open_dir, sift_state_open_shared, sift_vis_fetch,
};
use crate::plan::host::externs::{ExecIndexBuildScanKeys, deparse_expression, sift_ap_s1_cb};
use crate::plan::host::fields::*;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_col_am::preds::{SK_ISNULL, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL};
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{
    BuildIndexInfo, MemoryContextReset, PredicateLockRelation, dsa_free, dsa_get_address, dsm_find_mapping,
    sift_agg_par_dsm_init, sift_agg_par_dsm_reinit, sift_rs_own, sift_rs_owned_drop, sift_vis_nblocks,
    tuplestore_begin_heap, tuplestore_end, tuplestore_puttupleslot,
};
use sift_pg_base::abi::consts_shared::{SIFT_ARR_INT4, SIFT_ARR_TEXT};
unsafe extern "C" {
    pub fn dsa_allocate_extended(area: *mut sift_abi::PgDsaArea, sz: usize, fl: c_int) -> u64;
    pub fn make_ands_explicit(l: *mut c_void) -> *mut c_void;
    pub fn set_deparse_context_plan(dc: *mut c_void, pl: *mut c_void, anc: *mut c_void) -> *mut c_void;
    pub fn array_iterate(it: *mut c_void, val: *mut u64, isnull: *mut bool) -> bool;
    pub fn array_free_iterator(it: *mut c_void);
    pub fn addRTEPermissionInfo(list: *mut *mut c_void, rte: *mut c_void) -> *mut c_void;
    pub fn setup_simple_rel_arrays(r: *mut c_void);
    pub fn build_simple_rel(r: *mut c_void, relid: c_int, parent: *mut c_void) -> *mut c_void;
    pub fn estimate_expression_value(r: *mut c_void, node: *mut c_void) -> *mut c_void;
}
#[repr(C)]
#[derive(Debug)]
pub struct ColView {
    kind: u32,
    i: *const i64,
    f: *const f64,
    s: *const *const c_void,
    slen: *const u32,
    isnull: *const bool,
    tag: *const u8,
}
#[repr(C)]
#[derive(Debug)]
pub struct ApColValue {
    v: u64,
    len: u32,
}
#[inline]
pub fn tid_of_key(k: u64) -> [u16; 3] {
    let blk = (k >> 16) as u32;
    let off = (k & 0xFFFF) as u16;
    [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off]
}
#[inline]
pub fn key_of_tid(t: [u16; 3]) -> u64 {
    let blk = ((u32::from(t[0])) << 16) | u32::from(t[1]);
    ((u64::from(blk)) << 16) | u64::from(t[2])
}
use crate::plan::host::operations::ApStarExec;
use crate::plan::hybrid::bitmask::CSiftMatchKeys;
use core::cell::Cell;
use sift_abi::handles::{SiftAggParShape, SiftAggScanStats, SiftPar, SiftStoreSchema, SiftVis};
use sift_pg_agg_exec::abi::par::{CSiftAggParEngine, CSiftAggParOwner};
#[repr(C)]
pub(crate) struct HybridFields<'a> {
    rs: &'a Cell<*mut PgNode>,
    rs_owned: &'a Cell<*mut PgNode>,
    iinfo: &'a Cell<*mut sift_pg_sys::pg::IndexInfo>,
    heapslot: &'a Cell<*mut sift_abi::HostSlot>,
    tsch: PgRef<'a, SiftStoreSchema>,
    owner: PgRef<'a, CSiftAggParOwner>,
    shape: PgRef<'a, SiftAggParShape>,
    eng: PgRef<'a, CSiftAggParEngine>,
    store: *mut PgNode,
    fstats: PgRef<'a, SiftAggScanStats>,
    par: PgRef<'a, SiftPar>,
    vmbuf: &'a Cell<c_int>,
    matches: PgRef<'a, CSiftMatchKeys>,
    pub(crate) vis: PgRef<'a, SiftVis>,
    out_tid: &'a Cell<[u16; 3]>,
    sb_pages: u64,
}
unsafe extern "C" {
    fn sift_ap_hybrid_fields<'a>(shell: *mut u8) -> HybridFields<'a>;
}
impl crate::plan::hybrid::state::HybShell<'_> {
    pub(crate) fn fields(&self) -> HybridFields<'_> {
        // SAFETY: the shell keeps its embedded fields live through the borrow.
        unsafe { sift_ap_hybrid_fields(self.node().as_ptr().cast()) }
    }
}
impl ApStarExec {
    fn hybrid_fields(&self) -> HybridFields<'_> {
        // SAFETY: hybrid actions borrow the embedded fields of the live scan state.
        unsafe { sift_ap_hybrid_fields(self.state) }
    }
}
pub fn handle(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    if a.action != 4 {
        return Ok(false);
    }
    let k = a.kind;
    let [p0, p1, p2, p3] = [a.state, a.input, a.context.cast(), a.output];
    match k {
        1 => {
            let hp = a.hybrid_fields();
            if !a.input.is_null() {
                let qcx = required_node::<pg_type::EState>(&a.context.cast())?.es_query_cxt();
                let own = crate::plan::host::invoke::caught!(
                    sift_rs_own,
                    qcx.cast(),
                    p1.cast(),
                    crate::plan::hybrid::state::hyb_state_drop,
                )?;
                hp.rs.set(a.input.cast());
                hp.rs_owned.set(own.cast());
            } else {
                let cur = hp.rs_owned.get();
                if !cur.is_null() {
                    crate::plan::host::invoke::caught!(sift_rs_owned_drop, cur.cast())?;
                }
                hp.rs_owned.set(ptr::null_mut());
                hp.rs.set(ptr::null_mut());
            }
            Ok(true)
        }
        2 => {
            let hp = a.hybrid_fields();
            let tsch = hp.tsch.as_ptr();
            let ops = pg::store_ops(a.value, a.flags != 0)?;
            if a.flags != 0 {
                let schema = invoke::need(
                    invoke::live!(ops.cast::<CSiftStoreOps>()).and_then(|o| o.schema),
                    "store has no schema",
                )?;
                invoke::caught!(schema, a.value as u32, true, tsch.cast())?;
            }
            let af: *mut i32 = if a.flags != 0 {
                unsafe {
                    (*tsch.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreSchema>()).att_first.cast_mut().cast()
                }
            } else {
                ptr::null_mut()
            };
            let rid = pg::index_relation(a.value, 1)?;
            *a = crate::plan::host::operations::ApStarExec::default().ptrs((ops, af)).with_u(&[rid]);
            Ok(true)
        }
        3 => {
            let hp = a.hybrid_fields();
            let ii = (caught!(BuildIndexInfo, p1.cast())?).cast::<PgNode>();
            let hs = pg::table_slot(p2.cast())?;
            hp.iinfo.set(ii.cast());
            hp.heapslot.set(hs.cast());
            let es = child!(&a.state.cast(), PlanState, state).as_ptr();
            let qcx = required_node::<pg_type::EState>(&es)?.es_query_cxt();
            let ec1 = pg::expr_context(es.cast())?;
            let ec2 = pg::expr_context(es.cast())?;
            let mcx = (caught!(sift_mem_allocset_create, qcx.cast(), c"sift hybrid scan".as_ptr().cast_mut())?)
                .cast::<PgNode>();
            *a = crate::plan::host::operations::ApStarExec::default().ptrs((ec1, ec2, hs, mcx));
            Ok(true)
        }
        4 => {
            let (sk, rt, nk, nrt) = build_scan_keys(p0.cast(), p1.cast(), p2.cast(), true)?;
            *a = crate::plan::host::operations::ApStarExec::default()
                .ptrs((sk, rt))
                .with_u(&[(nk as u32 as u64) | ((nrt as u32 as u64) << 32), struct_size(SZ_SCANKEYDATA)]);
            Ok(true)
        }
        5 => {
            let sk = unsafe {
                if a.count != 0 {
                    &*(*p1.cast::<pg_type::IndexRuntimeKeyInfo>().add(a.value as usize)).scan_key
                } else {
                    &*p1.cast::<pg_type::ScanKeyData>().add(a.value as usize)
                }
            };
            let flags = sk.sk_flags as u32;
            let att = sk.sk_attno as u64;
            let sub = sk.sk_subtype;
            let arg = sk.sk_argument as u64;
            let sz = if flags & (SK_SEARCHARRAY | SK_ISNULL) == SK_SEARCHARRAY {
                pg::array_info(arg)?.count as u64
            } else {
                0
            };
            let ix = a.context;
            let ty = if !ix.is_null() {
                let relation_attr = inspect::relation_attr(unsafe { sift_pg_base::pg::planner::live(ix)? }, att as i64);
                relation_attr.ty as u32
            } else {
                0
            };
            let ex = if ix.is_null() || flags & (SK_ISNULL | SK_SEARCHNULL | SK_SEARCHNOTNULL | SK_SEARCHARRAY) != 0 {
                true
            } else if ty == 1700 {
                let cr = (caught!(sift_col_rel, p2.cast())?).cast::<sift_pg_col::am::index_options::CSiftColRel>();
                let (first_ptr, schema) = unsafe { ((*cr).first.cast(), (*cr).schema.cast()) };
                let first = arr_rw(first_ptr, 4, att, false, 1);
                let col = invoke::need(
                    invoke::live!(schema as *const CSiftColSchema<sift_abi::ffi::CSiftColDef>)
                        .and_then(|s| s.col(first as usize)),
                    "missing numeric key",
                )?;
                invoke::caught!(sift_col_numeric_key_fits, i32::from(col.scale), arg as usize)?
            } else if ty == 700 || ty == 701 {
                let eff = if sub != 0 { sub as u32 } else { ty };
                let fv = if eff == 700 { f64::from(f32::from_bits(arg as u32)) } else { f64::from_bits(arg) };
                !fv.is_nan()
            } else {
                true
            };
            *a = crate::plan::host::operations::ApStarExec::default().with_u(&[u64::from(flags), sz, u64::from(ex)]);
            Ok(true)
        }
        6 => {
            let cr = (caught!(sift_col_rel, p1.cast())?).cast::<sift_pg_col::am::index_options::CSiftColRel>();
            let schema = unsafe { (*cr).schema }.cast::<CSiftColSchema<sift_abi::ffi::CSiftColDef>>();
            let d = invoke::need(invoke::live!(schema).and_then(|s| s.col(a.value as usize)), "missing column")?;
            let (fl, ty, scale, lanes) = (u64::from(d.flags), d.col_type, u64::from(d.scale), d.lanes);
            let arrlen_h = ty == 19 && lanes == 3 && (fl & 0x0004) == 0;
            let num_ok = if a.flags == 1700 && ty == 7 && lanes <= 1 {
                let relid = u64::from(
                    crate::plan::host::invoke::need(
                        crate::plan::host::invoke::live!(a.input.cast::<pg_type::RelationData>()),
                        "missing RelationData",
                    )?
                    .rd_id,
                );
                let ops = pg::store_ops(relid, false)?;
                invoke::live!(ops.cast::<CSiftStoreOps>())
                    .and_then(|ops| invoke::live!(ops.hybrid))
                    .is_some_and(|hy| hy.numeric_keys)
            } else {
                false
            };
            *a = crate::plan::host::operations::ApStarExec::default()
                .with_u(&[(fl & 0xFFFF) | (u64::from(arrlen_h) << 16) | (u64::from(num_ok) << 17), scale]);
            Ok(true)
        }
        7 => {
            let ty = a.value;
            let eff_ty = if ty == 1043 { 25 } else { ty };
            caught!(key_value, eff_ty as u32, -1, a.flags as usize, p1.cast())?;
            if ty == 25 || ty == 1043 {
                let cv = unsafe { &mut *a.input.cast::<ApColValue>() };
                let dst = pg::context_alloc(a.context.cast(), u64::from(cv.len.max(1)))?;
                unsafe {
                    sift_pg_base::guard::copy_opt(crate::pg::u64_const::<u8>(cv.v), dst.cast::<u8>(), cv.len as usize)
                };
                cv.v = (dst) as usize as u64;
            }
            Ok(true)
        }
        8 if a.value != 0 => {
            let aq = unsafe { &mut *a.context.cast::<sift_pg_base::abi::shared_types::CSiftArrQuery>() };
            if a.value == 1 {
                let (mut val, mut nu) = (0u64, false);
                if u64::from(caught!(array_iterate, p1.cast(), (&raw mut val).cast(), (&raw mut nu).cast())?) == 0 {
                    a.action = 0;
                } else if nu {
                    aq.has_null = true;
                    *a = crate::plan::host::operations::ApStarExec::default().with_u(&[1]);
                } else {
                    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(a.slot.cast()) };
                    let kd = u64::from(aq.kind);
                    let added = if kd == u64::from(SIFT_ARR_TEXT) {
                        let ta = pg::packed_bytes(val)?;
                        u64::from(unsafe { sift_arr_query_add(p2.cast(), ta.data.cast(), ta.len as u32, 0, p3.cast()) })
                    } else {
                        let iv = if kd == u64::from(SIFT_ARR_INT4) { val as i32 as i64 } else { val as i64 };
                        u64::from(unsafe { sift_arr_query_add(p2.cast(), ptr::null_mut(), 0, iv as i64, p3.cast()) })
                    };
                    a.action = 1;
                    a.value = u64::from(added == 0);
                }
            } else {
                caught!(array_free_iterator, p1.cast())?;
                let (n, hn) = (u64::from(aq.n), u64::from(aq.has_null));
                if a.flags == 0 && n > 0 {
                    let seen = pg::context_zero(a.output.cast(), n * 4)?;
                    aq.seen = seen.cast();
                }
                *a =
                    crate::plan::host::operations::ApStarExec::default().with_u(&[n, hn, struct_size(SZ_SIFTARRQUERY)]);
            }
            Ok(true)
        }
        9 if a.value == 0 => {
            let cx = hybrid_context(c"sift hybrid bound selectivity")?.as_ptr().cast::<PgNode>();
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
            let mk = |id: u64| -> Result<*mut PgNode, SiftError> { pg::make_or_copy(id, ptr::null_mut()) };
            let q = mk(1)?; // Query
            let glob = mk(39)?; // PlannerGlobal
            let r = mk(35)?; // PlannerInfo
            let jd = mk(40)?; // JoinDomain
            let rte = mk(2)?; // RangeTblEntry
            let jds = pg::list1(jd)?;
            let state = a.state.cast();
            let plan = required_node::<pg_type::PlanState>(&state)?;
            let bp = plan.state().map(|es| es.es_param_list_info()).unwrap_or_default();
            set_fields!(glob, PlannerGlobal, boundParams = bp);
            set_fields!(
                r,
                PlannerInfo,
                parse = q.cast(),
                glob = glob.cast(),
                query_level = 1,
                planner_cxt = cx.cast(),
                wt_param_id = -1,
                join_domains = jds.cast()
            );
            let relid = u64::from(
                crate::plan::host::invoke::need(
                    crate::plan::host::invoke::live!(a.input.cast::<pg_type::RelationData>()),
                    "missing RelationData",
                )?
                .rd_id,
            );
            set_fields!(
                rte,
                RangeTblEntry,
                rtekind = pg_type::RTEKind(0),
                relid = relid as _,
                relkind = b'r' as _,
                rellockmode = 1,
                inFromCl = true
            );
            let rtbl = pg::list1(rte)?;
            set_fields!(q, Query, commandType = pg_type::CmdType(1), rtable = rtbl.cast());
            unsafe {
                pg_try_call(|| {
                    addRTEPermissionInfo((&raw mut (*q.cast::<pg_type::Query>()).rteperminfos).cast(), rte.cast());
                    setup_simple_rel_arrays(r.cast());
                    build_simple_rel(r.cast(), 1, ptr::null_mut());
                })
            }?;
            let cl_cp = pg::make_or_copy(0, a.context.cast())?;
            let est = crate::plan::host::invoke::caught!(estimate_expression_value, r.cast(), cl_cp.cast())
                .map(|p| p.cast())?;
            let sel = pg::clauselist_selectivity(r.cast(), est, 1, 0, ptr::null_mut())?;
            drop(_mcxt);
            pg::delete_context(cx.cast())?;
            a.rows = sel;
            Ok(true)
        }
        9 if a.value == 1 => {
            let hp = a.hybrid_fields();
            let par = hp.par.as_ptr();
            let es = child!(&a.state.cast(), PlanState, state).as_ptr();
            let dsa = required_node::<pg_type::EState>(&es)?.es_query_dsa().cast::<PgNode>();
            let par = unsafe { &mut *par.cast::<sift_pg_bm25::parallel::CSiftPar>() };
            if a.flags == 3 {
                par.sh = p2.cast();
                par.area = dsa.cast();
            } else {
                let sbp = hp.sb_pages;
                let nblk = (caught!(sift_vis_nblocks, p3.cast())?) as u64;
                let nsb = (nblk + sbp - 1) / sbp;
                let tmp = hybrid_context(c"sift hybrid par dir")?.as_ptr().cast::<PgNode>();
                let (ist, blob, _mcxt) = unsafe {
                    let mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tmp.cast());
                    let ist = crate::plan::host::invoke::caught!(sift_state_open, a.slot.cast(), tmp.cast())?;
                    let dir = (*ist.cast::<sift_pg_bm25::dispatch::eval::CSiftIndexState>()).dir;
                    let b = sift_dir_export(&*dir.cast(), &*tmp.cast())?;
                    (ist, b, mcxt)
                };
                let sh_p = if a.flags == 2 { par.sh } else { p2.cast() };
                par.sh = sh_p;
                par.area = dsa.cast();
                let nw = crate::plan::host::invoke::need(
                    crate::plan::host::invoke::live!(a.input.cast::<pg_type::ParallelContext>()),
                    "missing ParallelContext",
                )?
                .nworkers;
                unsafe {
                    pg_try_call(|| {
                        if a.flags == 2 {
                            sift_par_reinit(sh_p.cast(), dsa.cast(), nw as i32, nsb as u32);
                        } else {
                            sift_par_init(sh_p.cast(), nw as i32, nsb as u32);
                        }
                        sift_par_set_bind(sh_p.cast(), dsa.cast(), blob.as_ptr().cast(), blob.len());
                        sift_state_close(ist.cast());
                    })
                }?;
                drop(_mcxt);
                pg::delete_context(tmp.cast())?;
            }
            Ok(true)
        }
        9 if a.value == 2 && a.flags != 0 => {
            let es = child!(&a.state.cast(), PlanState, state).as_ptr();
            let dsa = required_node::<pg_type::EState>(&es)?.es_query_dsa().cast::<PgNode>();
            if a.flags == 1 {
                if a.count != 0 && !dsa.is_null() {
                    caught!(dsa_free, dsa.cast(), a.count as u64)?;
                }
            } else {
                a.state = if a.count != 0 && !dsa.is_null() {
                    ((caught!(dsa_get_address, dsa.cast(), a.count)?).cast::<PgNode>()).cast()
                } else {
                    ptr::null_mut()
                };
            }
            Ok(true)
        }
        9 if a.value == 3 => {
            let hp = a.hybrid_fields();
            let (owner, eng) = (hp.owner.as_ptr(), hp.eng.as_ptr());
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(a.slot.cast()) };
            crate::plan::host::invoke::caught!(
                sift_agg_par_launched,
                owner.cast(),
                a.slot.cast(),
                (&raw mut (*a.input.cast::<sift_pg_agg_exec::abi::par::CSiftAggParDsmHdr>()).mem_budget).cast(),
            )?;
            let mut run = a.output;
            if run.is_null() {
                let ec = child!(&a.state.cast(), PlanState, ps_expr_context).as_ptr();
                let ptm = required_node::<pg_type::ExprContext>(&ec.cast())?.ecxt_per_tuple_memory();
                let es = child!(&a.state.cast(), PlanState, state).as_ptr();
                let snap = required_node::<pg_type::EState>(&es.cast())?.es_snapshot();
                crate::plan::host::invoke::caught!(
                    sift_agg_par_engine_make,
                    eng.cast(),
                    a.plan.cast(),
                    a.slot.cast(),
                    ptm.cast(),
                    a.keys.cast(),
                    p1.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    snap.cast(),
                )?;
                unsafe {
                    let eng_ref = &mut *eng.cast::<sift_pg_agg_exec::abi::par::CSiftAggParEngine>();
                    core::ptr::from_mut(&mut eng_ref.scan_morsel).cast::<*mut PgNode>().write(s1_cb(27).as_ptr());
                    eng_ref.scan_unmatched = None;
                }
                run = crate::plan::host::invoke::caught!(sift_agg_par_run_new, p1.cast(), eng.cast(), ptr::null_mut())?
                    .cast();
            }
            a.output = run;
            Ok(false)
        }
        _ => return tail::handle_part(a),
    }
}
pub(crate) fn build_scan_keys(
    p0: *mut PgNode,
    p1: *mut PgNode,
    p2: *mut PgNode,
    arrays: bool,
) -> Result<(*mut PgNode, *mut PgNode, c_int, c_int), SiftError> {
    let (mut sk, mut rt, mut ak) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
    let (mut nk, mut nrt, mut na): (c_int, c_int, c_int) = (0, 0, 0);
    caught!(
        ExecIndexBuildScanKeys,
        p0.cast(),
        p1.cast(),
        p2.cast(),
        false,
        (&raw mut sk).cast(),
        (&raw mut nk).cast(),
        (&raw mut rt).cast(),
        (&raw mut nrt).cast(),
        if arrays { (&raw mut ak).cast() } else { ptr::null_mut() },
        if arrays { (&raw mut na).cast() } else { ptr::null_mut() },
    )?;
    Ok((sk.cast(), rt.cast(), nk, nrt))
}
fn hybrid_context<'pg>(name: &core::ffi::CStr) -> Result<Option<PgRef<'pg, sift_abi::HostMemCtx>>, SiftError> {
    let context = snapshot::planner_settings().current_context;
    Ok(unsafe {
        PgRef::from_raw(
            ({
                pg_try_call(|| (sift_mem_allocset_create(context.cast(), name.as_ptr().cast_mut())).cast::<PgNode>())
            }?)
            .cast(),
        )
    })
}
pub(super) fn s1_cb<'pg>(idx: u32) -> crate::pg::NodeOpt<'pg> {
    // SAFETY: `sift_ap_s1_cb` returns a static callback/method pointer for `idx`.
    unsafe { PgRef::from_raw(sift_ap_s1_cb(idx)) }
}
pub fn typealign(al: usize, len: usize) -> usize {
    (len + al - 1) & !(al - 1)
}
