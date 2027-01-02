use core::ffi::{c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::acc::Acc;
use sift_abi::agg::{SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_C_F64, SAGG_MIN, SAGG_SUM, SAGG_SUM_DISTINCT};
use sift_abi::ffi::CSiftI128;
use sift_abi::handles::{
    DsmSegment, SiftAggCall, SiftAggFoundStats, SiftAggGroup, SiftAggInput, SiftAggState, SiftAggVexpr,
};
use sift_abi::pg::{FLOAT4OID, FLOAT8OID, INT8OID, INVALID_OID, NUMERICOID};
use sift_abi::{HostMemCtx, HostPlannerInfo, PgExecutorState, PgExplainState, PgList};
use sift_pg_agg_exec::abi::handles::group_int_datum;
use sift_pg_agg_exec::abi::host_shims::sift_agg_scaled_numeric;
use sift_pg_agg_exec::abi::misc::sift_agg_exact_float;
use sift_pg_agg_exec::abi::par::{CSiftAggParDsmHdr, CSiftAggParNode, CSiftAggParShape};
use sift_pg_agg_exec::abi::spec::CSiftAggCall as ExecAggCall;
use sift_pg_agg_exec::abi::state::agg_state_tail;
use sift_pg_agg_exec::generic::exports::agg_gen_datum;
use sift_pg_agg_exec::gpu::query_api::sift_agg_gpu_explain;
use sift_pg_agg_exec::group::abi::CSiftAggGroup;
use sift_pg_agg_exec::group::out::sift_rs_wide_acc_decimal;
use sift_pg_agg_exec::host::PipePgHooks;
use sift_pg_agg_exec::par::dsm::sift_rs_agg_par_dsm_layout;
use sift_pg_agg_exec::par::exec::sift_agg_par_worker_budget;
use sift_pg_agg_exec::par::node::sift_agg_par_node_lookup_rows;
use sift_pg_agg_exec::par::radix::{sift_par_coord_init_custom, sift_par_coord_reset};
use sift_pg_agg_exec::sweep::exec::sift_agg_explain_dist_sweep;
use sift_pg_agg_exec::vexpr::eval::VexprExtReq;
use sift_pg_agg_exec::vexpr::types::CSiftVecOp;
use sift_pg_base::abi::consts_shared::FIRST_LOW_INVALID_HEAP_ATT;
use sift_pg_base::pg::ast::bms_iter;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::mcxt::PgMcxtGuard;
use sift_pg_base::sys::pg::*;

const SAGG_P_ROWS: u32 = 4;
const SAGG_P_RADIX_UNGROUPED_DIST: u16 = 3;
const SIFT_AGG_PAR_DSM_MAGIC: u32 = 0x5336_5041;
const SIFT_PAR_SHM_ALIGN: usize = 256;
const SIFT_PAR_MIN_SHARE_BYTES: u64 = 64 << 10;
const SIFT_RADIX_STAGE_MIN: usize = 512;
const SIFT_RADIX_STAGE: usize = 8192;
const VOP_FLAG_CONST_B: u16 = 1;
const VOP_STR_MATCH: u8 = 40;
const SIFT_AGG_BQ_RELID: c_int = 1;
const PARAM_EXTERN: u32 = 0;
const RTE_RELATION: u32 = 0;
const RELOPT_BASEREL: u32 = 0;
const ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE: c_int = ((b'2' - b'0') as c_int & 0x3F)
    | (((b'2' - b'0') as c_int & 0x3F) << 6)
    | (((b'0' - b'0') as c_int & 0x3F) << 12)
    | (((b'0' - b'0') as c_int & 0x3F) << 18)
    | (((b'3' - b'0') as c_int & 0x3F) << 24);

#[repr(C)]
struct SipEmitReqRaw {
    attnos: *mut AttrNumber,
    fvals: *mut Datum,
    fnull: *mut bool,
    slots: *mut c_int,
    cols: *mut RawVoid,
    fetches: *mut u64,
    nattrs: c_int,
}

unsafe extern "C-unwind" {
    static sift_enable_col_scan: bool;
    static sift_planning_without_sift_agg: bool;
    static sift_agg_col_scan_plan_methods: CustomScanMethods;
    #[cfg(feature = "testing")]
    static sift_test_phase_gate: c_int;
    fn sift_agg_vexpr_quals(
        cx: *mut HostMemCtx,
        quals: *mut PgList,
        relid: u32,
        params: *mut ParamListInfoData,
        inp: *mut SiftAggInput,
        out: *mut SiftAggVexpr,
    ) -> bool;
}

sift_pg_base::sys::c_pg_callbacks! {
    #[cfg(feature = "testing")]
    [unwind] dsm_admission_detach(seg: *mut dsm_segment, gate: Datum) -> () => {
        if errstart(LOG as c_int, ptr::null()) {
            errmsg_internal(c"ADMIT %d %d detach seg=%u".as_ptr(), gate as i32, MyProcPid, dsm_segment_handle(seg));
            errfinish(c"pipe_pg.rs".as_ptr(), line!() as c_int, c"dsm_admission_detach".as_ptr());
        }
    };
    [unwind] has_exec_param_w(n: *mut Node, ctx: *mut RawVoid) -> bool => {
        if n.is_null() {
            return false;
        }
        if (*n).type_ == NodeTag::T_Param && (*n.cast::<Param>()).paramkind.0 != PARAM_EXTERN {
            return true;
        }
        expression_tree_walker_impl(n, Some(has_exec_param_w), ctx)
    };
}

#[inline]
fn fsum_count(acc: &Acc) -> i64 {
    acc.n
}
#[inline]
fn fsum_value(acc: &Acc) -> f64 {
    f64::from_bits(acc.v0) + f64::from_bits(acc.v1 as u64)
}
#[inline]
fn acc_i128(acc: &Acc) -> CSiftI128 {
    CSiftI128 { lo: acc.v0, hi: acc.v1 }
}

sift_pg_base::pg_plain_fns! {
    dsm_init_shared_words(h: *mut CSiftAggParDsmHdr) -> () => {
        BarrierInit((&raw mut (*h).phase_barrier).cast(), 0);
        (*h).next_pid.store(0, Ordering::Relaxed);
        (*h).keeper.store(0, Ordering::Relaxed);
        (*h).final_emitter.store(0, Ordering::Relaxed);
        (*h).escalated.store(0, Ordering::Relaxed);
        (*h).overflow_risk.store(0, Ordering::Relaxed);
        (*h).overflow_next_part.store(0, Ordering::Relaxed);
        (*h).aborted.store(0, Ordering::Relaxed);
        (*h).ring.total_recs.store(0, Ordering::Relaxed);
        (*h).ring.total_bytes.store(0, Ordering::Relaxed);
        if (*h).strategy == SAGG_P_RADIX_UNGROUPED_DIST {
            let base = h.cast::<u8>().add((*h).dist_off);
            for i in 0..((*h).n_dist as usize) {
                (*base.add(i * 64).cast::<core::sync::atomic::AtomicU64>()).store(0, Ordering::Relaxed);
            }
        }
    };
    zero_bytes(dst: *mut u8, len: usize) -> () => {
        for i in 0..len {
            *dst.add(i) = 0;
        }
    };
    sift_agg_par_dsm_init(raw: *mut u8, seg: *mut DsmSegment, sh: *const CSiftAggParShape, granules: *const u32) -> *mut CSiftAggParDsmHdr => {
        let addr = raw as usize;
        let aligned = (addr + SIFT_PAR_SHM_ALIGN - 1) & !(SIFT_PAR_SHM_ALIGN - 1);
        let h = aligned as *mut CSiftAggParDsmHdr;
        let sh_ref = &*sh;
        let mc = if sh_ref.strategy != SAGG_P_ROWS { sh_ref.max_chunks.clamp(1, 1024) } else { 0 };
        zero_bytes(h.cast::<u8>(), size_of::<CSiftAggParDsmHdr>());
        sift_rs_agg_par_dsm_layout(sh.cast(), h.cast());
        let zero_len = (*h).lookup_off.saturating_sub((*h).plain_off);
        zero_bytes(h.cast::<u8>().add((*h).plain_off), zero_len);
        (*h).magic = SIFT_AGG_PAR_DSM_MAGIC;
        (*h).strategy = sh_ref.strategy as u16;
        (*h).nworkers_planned = sh_ref.nworkers as u16;
        (*h).n_parts.store(sh_ref.n_parts, Ordering::Relaxed);
        (*h).n_staged_dead.store(sh_ref.n_staged_dead, Ordering::Relaxed);
        (*h).n_children = sh_ref.n_children;
        (*h).n_aggs = sh_ref.n_aggs;
        (*h).n_dist = sh_ref.n_dist;
        (*h).radix_nparts = sh_ref.radix_nparts;
        (*h).radix_max_chunks = mc;
        (*h).plain_slot_bytes = sh_ref.plain_slot_bytes;
        (*h).seg_handle = dsm_segment_handle(seg.cast());
        (*h).ring.max_chunks = mc;
        let shared = ((*h).total_bytes + SIFT_PAR_SHM_ALIGN + sh_ref.prefix_bytes + sh_ref.shared_bytes) as u64;
        let res = shared + sh_ref.leader_bytes as u64;
        let b = &mut (*h).mem_budget;
        let tot = if sh_ref.nworkers == 0 { sh_ref.mem_budget.max(res) } else { sh_ref.mem_budget };
        zero_bytes(ptr::from_mut(b).cast::<u8>(), size_of_val(b));
        b.total_budget = tot;
        b.active_workers.store(0, Ordering::Relaxed);
        b.reserved_bytes.store(res, Ordering::Relaxed);
        b.peak_reserved.store(res, Ordering::Relaxed);
        b.leader_bytes = sh_ref.leader_bytes as u64;
        let slots = if sh_ref.nworkers == 0 { 0 } else { sh_ref.consumers };
        b.slots.store(slots, Ordering::Relaxed);
        b.slot_bytes = if sh_ref.nworkers == 0 {
            0
        } else if sh_ref.strategy == SAGG_P_ROWS {
            let slice = if slots > 0 { (b.total_budget.saturating_sub(res)) / u64::from(slots) } else { 0 };
            if slice >= SIFT_PAR_MIN_SHARE_BYTES { slice } else { 0 }
        } else {
            sift_agg_par_worker_budget(h)
        };
        dsm_init_shared_words(h);
        sift_pg_runtime::crt::host::par::sift_morsel_init(
            h.cast::<u8>().add((*h).morsel_off).cast(),
            sh_ref.n_parts,
            granules,
            (sh_ref.nworkers as u32) + 1,
        );
        if sh_ref.strategy != SAGG_P_ROWS {
            let coord = sift_par_coord_init_custom(
                h.cast::<u8>().add((*h).coord_off).cast(),
                seg.cast(),
                sh_ref.radix_nparts,
                mc,
                sh_ref.nworkers,
                65536,
            );
            let raw_cap = (b.slot_bytes / 16 / u64::from(sh_ref.radix_nparts)) as usize;
            let clamped = raw_cap.min(SIFT_RADIX_STAGE).max(SIFT_RADIX_STAGE_MIN);
            (*coord).stage_cap.store((clamped & !7) as u32, Ordering::Relaxed);
        }
        #[cfg(feature = "testing")]
        if sift_test_phase_gate != 0 {
            on_dsm_detach(seg.cast(), Some(dsm_admission_detach), sift_test_phase_gate as Datum);
        }
        h
    };
    sift_agg_par_dsm_reinit(h: *mut CSiftAggParDsmHdr, granules: *const u32) -> () => {
        let b = &mut (*h).mem_budget;
        let next_gen = b.generation.fetch_add(1, Ordering::Relaxed) + 1;
        b.claimed.store(0, Ordering::Relaxed);
        b.peak_reserved.store(b.reserved_bytes.load(Ordering::Relaxed), Ordering::Relaxed);
        b.slots.store(u32::from((*h).nworkers_planned) + u32::from(parallel_leader_participation), Ordering::Relaxed);
        (*h).rescan_gen.store(next_gen, Ordering::Relaxed);
        let zero_len = (*h).lookup_off.saturating_sub((*h).plain_off);
        zero_bytes(h.cast::<u8>().add((*h).plain_off), zero_len);
        dsm_init_shared_words(h);
        sift_pg_runtime::crt::host::par::sift_morsel_init(
            h.cast::<u8>().add((*h).morsel_off).cast(),
            (*h).n_parts.load(Ordering::Relaxed),
            granules,
            u32::from((*h).nworkers_planned) + 1,
        );
        if u32::from((*h).strategy) != SAGG_P_ROWS {
            sift_par_coord_reset(h.cast::<u8>().add((*h).coord_off).cast());
        }
    };
    vx_bcxt(cxt: MemoryContext, bcxt: *mut MemoryContext) -> MemoryContext => {
        if (*bcxt).is_null() {
            *bcxt = AllocSetContextCreateInternal(
                cxt,
                c"sift vexpr batch".as_ptr(),
                ALLOCSET_SMALL_MINSIZE as usize,
                ALLOCSET_SMALL_INITSIZE as usize,
                ALLOCSET_SMALL_MAXSIZE as usize,
            );
        }
        *bcxt
    };
    sift_vector_arithmetic(r: *mut VexprExtReq) -> () => {
        let r = &*r;
        let vo = &*r.op.cast::<CSiftVecOp>();
        crate::agg::plan::expr::vector_runtime::vx_ext_num_arith(
            PgRef::from_raw(vx_bcxt(r.cxt.cast(), r.batch_cxt.cast()).cast()),
            r.d.cast::<sift_pg_agg_exec::shared::exec_abi_vec::CSiftVec>().as_mut(),
            r.valid.cast::<[u64; 32]>().as_mut(),
            r.src_a.cast::<sift_pg_agg_exec::shared::exec_abi_vec::CSiftVec>().as_ref(),
            r.src_b.cast::<sift_pg_agg_exec::shared::exec_abi_vec::CSiftVec>().as_ref(),
            u32::from(vo.op),
            r.chk.cast::<[u64; 32]>().as_ref(),
            r.n,
            r.fail.cast::<sift_pg_agg_exec::vexpr::kern::CVexprFail>().as_mut(),
        );
    };
    sift_vector_cast(r: *mut VexprExtReq) -> () => {
        let r = &*r;
        let vo = &*r.op.cast::<CSiftVecOp>();
        crate::agg::plan::expr::vector_runtime::vx_ext_cast_to_datum(
            PgRef::from_raw(vx_bcxt(r.cxt.cast(), r.batch_cxt.cast()).cast()),
            r.d.cast::<sift_pg_agg_exec::shared::exec_abi_vec::CSiftVec>().as_mut(),
            r.src_a.cast::<sift_pg_agg_exec::shared::exec_abi_vec::CSiftVec>().as_ref(),
            u32::from(vo.r#type),
            vo.aux,
            r.chk.cast::<[u64; 32]>().as_ref(),
            r.n,
        );
    };
    sift_vector_numeric(r: *mut VexprExtReq) -> () => {
        let r = &*r;
        let vo = &*r.op.cast::<CSiftVecOp>();
        crate::agg::plan::expr::vector_runtime::vx_ext_cmp_numeric(
            r.reg_a.cast::<sift_pg_agg_exec::shared::exec_abi_vec::CSiftVec>().as_ref(),
            r.reg_b.cast::<sift_pg_agg_exec::shared::exec_abi_vec::CSiftVec>().as_ref(),
            vo.aux as u32,
            r.act_v.cast::<[u64; 32]>().as_ref(),
            r.n,
            r.dst_v.cast::<[u64; 32]>().as_mut(),
        );
    };
    sift_vector_string(r: *mut VexprExtReq) -> () => {
        let r = &*r;
        let vo = &*r.op.cast::<CSiftVecOp>();
        crate::agg::plan::expr::vector_runtime::vx_ext_cmp_str(
            r.reg_a.cast::<sift_pg_agg_exec::shared::exec_abi_vec::CSiftVec>().as_ref(),
            r.reg_b.cast::<sift_pg_agg_exec::shared::exec_abi_vec::CSiftVec>().as_ref(),
            vo.imm.ext.cast::<sift_pg_agg_exec::abi::vec::CSiftStrView>().as_ref(),
            (vo.flags & VOP_FLAG_CONST_B) != 0,
            vo.aux as u32,
            vo.collid,
            r.act_v.cast::<[u64; 32]>().as_ref(),
            r.n,
            r.dst_v.cast::<[u64; 32]>().as_mut(),
        );
    };
    sift_vector_run(r: *mut VexprExtReq) -> () => {
        let r = &*r;
        let vo = &*r.op.cast::<CSiftVecOp>();
        let is_match = vo.op == VOP_STR_MATCH;
        crate::agg::plan::expr::vector_runtime::vx_ext_op_run(
            PgRef::from_raw(vx_bcxt(r.cxt.cast(), r.batch_cxt.cast()).cast()),
            PgRef::from_raw(r.regs.cast()),
            PgRef::from_raw(r.own),
            PgRef::from_raw(r.valid_all.cast()),
            PgRef::from_raw(r.bufs),
            PgRef::from_raw(r.scratch),
            r.reg_bytes,
            Some(vo),
            r.act_v.cast::<[u64; 32]>().as_ref(),
            r.n,
            if is_match { r.dst_v.cast::<[u64; 32]>().as_mut() } else { None },
            if is_match { r.dst_k.cast::<[u64; 32]>().as_mut() } else { None },
            r.fail.cast::<sift_pg_agg_exec::vexpr::kern::CVexprFail>().as_mut(),
        );
    };
    sift_explain_sources(node: *mut SiftAggState, es: *mut PgExplainState) -> () => {
        let tail = agg_state_tail(node.cast());
        if tail.nsources > 0 {
            let s0 = &*tail.sources;
            crate::agg::plan::node::explain::sift_agg_explain_reads(
                s0.spec.as_ref(),
                s0.heap.as_ref(),
                s0.index.as_ref(),
                es.as_ref(),
            );
        }
        if (*tail.spec).rows {
            crate::agg::plan::tail::topn_rows::sift_agg_rows_explain(es.as_mut(), tail.spec.as_ref());
        }
    };
    sift_explain_aggregates(node: *mut SiftAggState, ancestors: *mut PgList, es: *mut PgExplainState) -> () => {
        let tail = agg_state_tail(node.cast());
        let sp0 = if tail.nsources > 0 { (*tail.sources).spec } else { tail.spec };
        crate::agg::plan::node::explain::sift_agg_explain_group_keys(
            node.cast::<sift_abi::PgCustomScanState>().as_ref(),
            PgListRef::from_raw(ancestors.cast()),
            sp0.as_ref(),
            es.as_ref(),
        );
        crate::agg::plan::node::explain::sift_agg_explain_sets(
            tail.spec.as_ref(),
            es.as_ref(),
        );
        if (*tail.spec).topk > 0 {
            sift_pg_agg_plan_cold::plan::node::explain_stats::sift_agg_explain_topn_groups(tail.spec.as_ref(), es.as_ref());
        }
        crate::agg::plan::node::explain::sift_agg_explain_pushed_aggs(
            node.cast::<sift_abi::PgCustomScanState>().as_ref(),
            PgListRef::from_raw(ancestors.cast()),
            es.as_ref(),
        );
        if (*es.cast::<ExplainState>()).verbose && !tail.star_multipass {
            crate::agg::plan::node::explain::sift_agg_explain_rows_counted(tail.spec.as_ref(), es.as_ref());
        }
    };
    sift_explain_group_stats(node: *mut SiftAggState, es: *mut PgExplainState, spills: u64) -> () => {
        let tail = agg_state_tail(node.cast());
        crate::agg::plan::fuse::scope::sift_agg_fuse_explain(&tail.arm, &*es);
        crate::agg::plan::group::order::sift_agg_explain_groups(tail.spec.cast(), tail.order.cast(), spills, es);
        sift_agg_explain_dist_sweep(&raw const tail.stats, es);
        let ext = (*tail.spec).ext;
        if !ext.is_null() && (*ext).ndims > 0 {
            if (*es.cast::<ExplainState>()).verbose {
                ExplainPropertyInteger(c"Lookup Relation Count".as_ptr(), ptr::null(), i64::from((*ext).ndims), es.cast());
            }
            let lrows = if !tail.par.is_null() { sift_agg_par_node_lookup_rows(tail.par.cast::<CSiftAggParNode>()) } else { 0 };
            crate::agg::plan::node::explain::sift_agg_explain_lookup_joins(
                node.cast::<sift_abi::PgCustomScanState>().as_ref(),
                ext.as_ref(),
                lrows,
                es.as_ref(),
            );
        }
    };
    sift_explain_devices(node: *mut SiftAggState, es: *mut PgExplainState, found: *const SiftAggFoundStats) -> () => {
        let tail = agg_state_tail(node.cast());
        if !found.is_null() {
            crate::agg::plan::join::lookup_found::sift_agg_found_explain(
                found.cast::<crate::agg::plan::join::pg::CSiftAggFoundStats>().as_ref(),
                PgRef::from_raw(es),
            );
        }
        sift_agg_gpu_explain(&raw const tail.gpu, es);
    };
    sift_scan_pg_fallback(state: *mut SiftAggState) -> () => {
        let css = &mut *state.cast::<CustomScanState>();
        let plan = &*css.ss.ps.plan.cast::<CustomScan>();
        let tail = agg_state_tail(state.cast());
        let last_plan = (*(*plan.custom_plans).elements.add(((*plan.custom_plans).length - 1) as usize)).ptr_value.cast::<Plan>();
        if !tail.par.is_null() || !(*tail.spec).ext.is_null() {
            if tail.pg_fallback.is_null() {
                tail.pg_fallback = ExecInitNode(last_plan, css.ss.ps.state, tail.eflags).cast();
            }
            tail.fallback = tail.pg_fallback;
        } else {
            if css.custom_ps.is_null() {
                css.custom_ps = lappend(ptr::null_mut(), ExecInitNode(last_plan, css.ss.ps.state, tail.eflags).cast());
            }
            tail.fallback = (*(*css.custom_ps).elements).ptr_value;
        }
    };
    sift_scan_pg_detach(ps: *mut PlanState) -> () => {
        let mut ps = ps;
        while !ps.is_null() && (*ps).type_ == NodeTag::T_SubqueryScanState {
            ps = (*ps.cast::<SubqueryScanState>()).subplan;
        }
        if !ps.is_null() && (*ps).type_ == NodeTag::T_NestLoopState {
            let outer = (*ps).lefttree;
            if !outer.is_null()
                && (*outer).type_ == NodeTag::T_CustomScanState
                && crate::agg::plan::pb::misc_plan::sift_has_agg_spec(PgRef::from_raw((*outer).plan.cast()))
            {
                agg_state_tail(outer.cast()).arm.detached = true;
            }
        }
    };
    sift_scan_pg_relation(root: *mut RawVoid, rel: *mut RelOptInfo, rte: *mut RangeTblEntry, id: *mut u32, quals: *mut *mut PgList) -> u64 => {
        let r = &*rel;
        let rt = &*root.cast::<PlannerInfo>();
        let mut attrs: *mut Bitmapset = ptr::null_mut();
        if !r.baserestrictinfo.is_null() {
            for i in 0..((*r.baserestrictinfo).length.max(0) as usize) {
                let ri = (*(*r.baserestrictinfo).elements.add(i)).ptr_value.cast::<RestrictInfo>();
                pull_varattnos((*ri).clause.cast(), r.relid, &raw mut attrs);
            }
        }
        pull_varattnos((*r.reltarget).exprs.cast(), r.relid, &raw mut attrs);
        let first = bms_iter(attrs).next().unwrap_or(-1);
        *id = r.relid;
        *quals = r.baserestrictinfo.cast();
        let parse = &*rt.parse;
        u64::from(sift_pg_agg_exec::abi::misc::sift_enable_agg.load(Ordering::Relaxed))
            | (u64::from(sift_enable_col_scan) << 1)
            | (u64::from(enable_indexscan) << 2)
            | (u64::from(sift_planning_without_sift_agg) << 3)
            | (u64::from((*rte).rtekind.0 == RTE_RELATION) << 4)
            | (u64::from(r.reloptkind.0 == RELOPT_BASEREL) << 5)
            | (u64::from(!r.baserestrictinfo.is_null()) << 6)
            | (u64::from(!rt.rowMarks.is_null() || !parse.rowMarks.is_null()) << 7)
            | (u64::from(parse.resultRelation == r.relid as i32) << 8)
            | (u64::from(parse.hasAggs || !parse.groupClause.is_null() || !parse.groupingSets.is_null() || !parse.distinctClause.is_null()) << 9)
            | (u64::from(sift_pg_agg_plan::ile::keys_src::sift_agg_base_rel_ok(root.cast(), rel.cast())) << 10)
            | (u64::from(first >= 0 && first < -FIRST_LOW_INVALID_HEAP_ATT) << 11)
    };
    sift_scan_pg_clause(root: *mut RawVoid, ri: *mut RawVoid, input: *mut sift_pg_agg_exec::shared::plan::expr_lower::CSiftAggInput, source: *const sift_pg_agg_exec::shared::plan::expr_lower::CSiftAggInput, id: u32, clause: *mut *mut RawVoid, batch: *mut *mut RawVoid) -> bool => {
        let r = &*ri.cast::<RestrictInfo>();
        if r.pseudoconstant
            || r.security_level != 0
            || contain_volatile_functions(r.clause.cast())
            || contain_subplans(r.clause.cast())
            || has_exec_param_w(r.clause.cast(), ptr::null_mut())
            || sift_pg_agg_plan::ile::safety::agg_node_may_raise(PgRef::from_raw(r.clause.cast()))
        {
            return false;
        }
        *clause = r.clause.cast();
        let mut probe = *input.cast::<sift_pg_agg_exec::abi::agg::CSiftAggInput>();
        let mut vx = MaybeUninit::<sift_pg_agg_exec::abi::agg::CSiftAggVexpr>::zeroed();
        let list = lappend(ptr::null_mut(), r.clause.cast());
        if sift_agg_vexpr_quals(CurrentMemoryContext.cast(), list.cast(), id, ptr::null_mut(), (&raw mut probe).cast(), vx.as_mut_ptr().cast()) {
            *input.cast::<sift_pg_agg_exec::abi::agg::CSiftAggInput>() = probe;
            return true;
        }
        let copy = copyObjectImpl(r.clause.cast()).cast::<Node>();
        ChangeVarNodes(copy, id as c_int, SIFT_AGG_BQ_RELID, 0);
        *batch = copy.cast();
        crate::agg::plan::qual::exports::sift_agg_bq_plan_ok(
            PgRef::from_raw(root.cast()),
            source.as_ref(),
            PgRef::from_raw(copy.cast()),
        )
    };
    sift_scan_pg_attrs(rel: *mut RelOptInfo, heapoid: u32, count: *mut c_int) -> *mut i16 => {
        let heap = table_open(heapoid, NoLock as c_int);
        let natts = (*RelationGetDescr(heap)).natts.max(1) as usize;
        let atts = palloc(natts * size_of::<AttrNumber>()).cast::<AttrNumber>();
        let clauses = extract_actual_clauses((*rel).baserestrictinfo, false);
        let both = lappend(lappend(ptr::null_mut(), (*(*rel).reltarget).exprs.cast()), clauses.cast());
        *count = sift_pg_agg_plan::ile::sip_plan::sift_agg_sip_read_attrs(
            PgRef::from_raw(heap.cast()),
            PgListRef::from_raw(both.cast()),
            (*rel).relid,
            atts,
        );
        table_close(heap, NoLock as c_int);
        atts
    };
    sift_scan_pg_price(root: *mut HostPlannerInfo, rel: *mut RelOptInfo, src: *const sift_pg_agg_exec::shared::ile_keys_src::CSiftAggRelSource, quals: *mut PgList, pushed: *mut RawVoid, cover: bool, c: *mut f64) -> () => {
        let r = &*rel;
        let ix = (*src).ix;
        if cover {
            crate::agg::plan::pb::exports::card::sift_agg_scan_price(
                PgRef::from_raw(root),
                PgRef::from_raw(rel.cast()),
                PgRef::from_raw(ix),
                0,
                PgListRef::from_raw(quals.cast()),
                c.add(0).as_mut(),
                c.add(1).as_mut(),
            );
        } else {
            let mut empty = MaybeUninit::<PathTarget>::zeroed();
            (*empty.as_mut_ptr()).type_ = NodeTag::T_PathTarget;
            let mut filt = *r;
            filt.reltarget = empty.as_mut_ptr();
            let plen = if pushed.is_null() { 0 } else { (*pushed.cast::<List>()).length };
            let blen = if r.baserestrictinfo.is_null() { 0 } else { (*r.baserestrictinfo).length };
            *c.add(10) = if plen == blen {
                r.rows
            } else {
                clamp_row_est(r.tuples * clauselist_selectivity(root.cast(), pushed.cast(), r.relid as c_int, JoinType::JOIN_INNER, ptr::null_mut()))
            };
            crate::agg::plan::pb::exports::card::sift_agg_scan_price(
                PgRef::from_raw(root),
                PgRef::from_raw((&raw mut filt).cast()),
                PgRef::from_raw(ix),
                0,
                PgListRef::from_raw(quals.cast()),
                c.add(0).as_mut(),
                c.add(1).as_mut(),
            );
            get_tablespace_page_costs(r.reltablespace, c.add(13), ptr::null_mut());
            *c.add(11) = crate::agg::plan::pb::read::sift_agg_fetch_cost(false);
            *c.add(12) = crate::agg::plan::pb::core::sift_agg_cold_share(f64::from(r.pages));
        }
        *c.add(2) = (*r.reltarget).cost.startup;
        *c.add(3) = (*r.reltarget).cost.per_tuple;
        *c.add(4) = r.baserestrictcost.startup;
        *c.add(5) = r.baserestrictcost.per_tuple;
        *c.add(6) = cpu_tuple_cost;
        *c.add(7) = cpu_operator_cost;
        *c.add(8) = r.rows;
        *c.add(9) = f64::from(r.pages);
    };
    sift_scan_pg_plan(root: *mut HostPlannerInfo, rel: *mut RawVoid, best: *mut RawVoid, tlist: *mut RawVoid, clauses: *mut RawVoid) -> *mut RawVoid => {
        let scan = sift_pg_agg_plan::ile::sip_plan::sift_agg_sip_plan_init(
            PgRef::from_raw(rel.cast()),
            PgRef::from_raw(best.cast()),
            PgListRef::from_raw(tlist.cast()),
            PgListRef::from_raw(clauses.cast()),
            PgRef::from_raw((&raw const sift_agg_col_scan_plan_methods).cast()),
            1,
            2,
        );
        let priv_list = (*best.cast::<CustomPath>()).custom_private;
        if !priv_list.is_null() {
            let first = (*(*priv_list).elements).ptr_value.cast::<List>();
            if !first.is_null() {
                let oid = (*(*first).elements).int_value as Oid;
                let glob = (*root.cast::<PlannerInfo>()).glob;
                (*glob).relationOids = lappend_oid((*glob).relationOids, oid);
            }
        }
        scan.cast()
    };
    sift_scan_pg_begin(cs: *mut RawVoid, estate: *mut PgExecutorState, priv_out: *mut *mut RawVoid, atts: *mut *mut i16, count: *mut c_int, values: *mut *mut u64, nulls: *mut *mut bool) -> *mut RawVoid => {
        let css = &*cs.cast::<CustomScanState>();
        let plan = css.ss.ps.plan.cast::<CustomScan>();
        sift_pg_agg_plan::ile::sip_plan::sift_agg_sip_begin_attrs(
            PgRef::from_raw(css.ss.ss_currentRelation.cast()),
            PgRef::from_raw(plan.cast()),
            atts.as_mut(),
            count.as_mut(),
            values.cast::<*mut usize>().as_mut(),
            nulls.as_mut(),
        );
        *priv_out = (*plan).custom_private.cast();
        (*estate.cast::<EState>()).es_query_cxt.cast()
    };
    sift_scan_pg_open(cs: *mut RawVoid, input: *mut sift_pg_agg_exec::shared::plan::expr_lower::CSiftAggInput, vector: *mut RawVoid, raw: *mut RawVoid, indexoid: u32, relid: u32, batch: *mut *mut RawVoid, expr: *mut *mut RawVoid, heapoid: *mut u32) -> *mut RawVoid => {
        let css = &*cs.cast::<CustomScanState>();
        let estate = css.ss.ps.state;
        let source = sift_pg_agg_plan::ile::keys_src::sift_agg_source_open(indexoid, false, AccessShareLock as c_int, input.cast());
        let cx = sift_pg_runtime::crt::host::memory_transactions::sift_mem_allocset_create((*estate).es_query_cxt.cast(), c"sift col scan".as_ptr());
        sift_pg_agg_plan::ile::keys_src::sift_agg_source_enter(source, false, (*estate).es_snapshot.cast());
        sift_pg_agg_plan::ile::keys_src::sift_agg_source_close(source, false, NoLock as c_int);
        if !raw.is_null() {
            let _g = PgMcxtGuard::switch(cx);
            *batch = crate::agg::plan::qual::granule_bounds::sift_agg_bind_param_node(
                PgRef::from_raw(raw.cast()),
                PgRef::from_raw((*estate).es_param_list_info.cast()),
            )
            .cast();
        }
        if !vector.is_null() {
            let vx = MemoryContextAllocZero(cx.cast(), size_of::<sift_pg_agg_exec::abi::agg::CSiftAggVexpr>()).cast::<SiftAggVexpr>();
            *expr = vx.cast();
            let _ = sift_agg_vexpr_quals(cx, vector.cast(), relid, (*estate).es_param_list_info, input.cast(), vx);
        }
        *heapoid = RelationGetRelid(css.ss.ss_currentRelation);
        crate::agg::plan::expr::lower::sift_agg_input_bind(input.cast(), estate.cast());
        cx.cast()
    };
    sift_scan_pg_emit(cs: *mut RawVoid, req: *mut RawVoid, src: *mut RawVoid, batch: *mut sift_pg_agg_exec::win::partsort::CSiftAggBatch, pos: *mut u16) -> *mut RawVoid => {
        let css = &*cs.cast::<CustomScanState>();
        let r = &*req.cast::<SipEmitReqRaw>();
        sift_pg_agg_plan::ile::sip::sift_agg_sip_emit_row(
            css.ss.ss_ScanTupleSlot.cast(),
            src.cast(),
            batch.cast(),
            pos,
            r.attnos,
            r.nattrs,
            r.fvals.cast(),
            r.fnull,
            r.slots,
            r.cols.cast(),
            (*css.ss.ps.ps_ExprContext).ecxt_per_tuple_memory.cast(),
            r.fetches,
        ).cast()
    };
    sift_scan_pg_release(src: *mut *mut RawVoid, ctx: *mut *mut RawVoid, node: *mut RawVoid, rescan: bool) -> () => {
        if !(*src).is_null() {
            let s = (*src).cast::<sift_pg_agg_exec::win::partsort::CSiftAggSource>();
            if let Some(close) = (*s).close {
                close(s);
            }
            *src = ptr::null_mut();
        }
        if !(*ctx).is_null() {
            MemoryContextDelete((*ctx).cast());
            *ctx = ptr::null_mut();
        }
        if rescan {
            let css = &mut *node.cast::<CustomScanState>();
            if !css.ss.ps.ps_ResultTupleSlot.is_null() {
                ExecClearTuple(css.ss.ps.ps_ResultTupleSlot);
            }
            if !css.ss.ss_ScanTupleSlot.is_null() {
                ExecClearTuple(css.ss.ss_ScanTupleSlot);
            }
        }
    };
}

sift_pg_base::pg_try_status_fns! {
    sift_pg_group_datum(ptr0: *const SiftAggGroup, ptr1: *const SiftAggCall, ptr2: *const Acc, value2: *mut u64, value3: *mut u64) => {
        let g = &*ptr0.cast::<CSiftAggGroup>();
        let a = &*ptr1.cast::<ExecAggCall>();
        let acc = &*ptr2;
        let mut isnull = false;
        let out_wide = |acc: &Acc, scale: c_int| -> Datum {
            if acc.aux == (acc.v1 >> 63) {
                sift_agg_scaled_numeric(acc_i128(acc), scale) as Datum
            } else {
                let mut buf = [0 as c_char; 96];
                sift_rs_wide_acc_decimal(acc, scale, buf.as_mut_ptr());
                DirectFunctionCall3Coll(Some(numeric_in), INVALID_OID, buf.as_ptr() as Datum, ObjectIdGetDatum(INVALID_OID), (-1i32) as Datum)
            }
        };
        let d: Datum = if sift_pg_agg_exec::par::fold::group_is_gen(a) {
            let idx = (ptr1.cast::<ExecAggCall>().offset_from((*g.spec).calls.as_ptr())) as c_int;
            agg_gen_datum(g.r#gen.cast(), idx, ptr2.cast_mut().cast(), &raw mut isnull) as Datum
        } else if matches!(a.kind, SAGG_SUM | SAGG_AVG | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT) {
            let base = match a.kind { SAGG_SUM_DISTINCT => SAGG_SUM, SAGG_AVG_DISTINCT => SAGG_AVG, k => k };
            let exact = sift_agg_exact_float.load(Ordering::Relaxed);
            if crate::agg::plan::bridge::support::sift_agg_class(a.arg.typid) as u32 == SAGG_C_F64 {
                let n = if exact { acc.n } else { fsum_count(acc) };
                let fm: i64 = 1i64 << 37;
                let sum = if exact { f64::from_bits(acc.v0) } else { fsum_value(acc) };
                isnull = n == 0;
                if isnull { 0 } else {
                    if (n as u64) >= (fm as u64) && !exact && errstart(ERROR as c_int, ptr::null()) {
                        errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE);
                        errmsg_internal(c"float8 sum over more than %lld rows".as_ptr(), fm);
                        errfinish(c"pipe_pg.rs".as_ptr(), line!() as c_int, c"sift_pg_group_datum".as_ptr());
                    }
                    if base == SAGG_SUM && a.arg.typid == FLOAT4OID {
                        DirectFunctionCall1Coll(Some(dtof), INVALID_OID, sum.to_bits() as Datum)
                    } else if base == SAGG_SUM {
                        sum.to_bits() as Datum
                    } else {
                        ((sum + 0.0) / (n as f64)).to_bits() as Datum
                    }
                }
            } else if a.arg.typid == NUMERICOID {
                if acc.aux == i64::MAX {
                    crate::agg::plan::node::datum::sift_agg_numeric_nan() as Datum
                } else if acc.n == 0 {
                    isnull = true;
                    0
                } else if base == SAGG_AVG {
                    DirectFunctionCall2Coll(
                        Some(numeric_div),
                        INVALID_OID,
                        out_wide(acc, a.arg.scale),
                        sift_pg_agg_exec::abi::pg_sys::int64_to_numeric(acc.n) as Datum,
                    )
                } else {
                    out_wide(acc, a.arg.scale)
                }
            } else if acc.aux != 0 && (a.kind != SAGG_MIN || acc.n == 0) {
                crate::agg::plan::node::datum::sift_agg_numeric_nan() as Datum
            } else if acc.n == 0 {
                isnull = true;
                0
            } else if base == SAGG_AVG {
                DirectFunctionCall2Coll(
                    Some(numeric_div),
                    INVALID_OID,
                    sift_agg_scaled_numeric(acc_i128(acc), a.arg.scale) as Datum,
                    sift_pg_agg_exec::abi::pg_sys::int64_to_numeric(acc.n) as Datum,
                )
            } else if a.restype == INT8OID {
                let s = acc_i128(acc);
                if (s.hi == 0 && (s.lo as i64) >= 0) || (s.hi == -1 && (s.lo as i64) < 0) {
                    s.lo as Datum
                } else {
                    if errstart(ERROR as c_int, ptr::null()) {
                        errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE);
                        errmsg_internal(c"bigint out of range".as_ptr());
                        errfinish(c"pipe_pg.rs".as_ptr(), line!() as c_int, c"sift_pg_group_datum".as_ptr());
                    }
                    0
                }
            } else {
                sift_agg_scaled_numeric(acc_i128(acc), a.arg.scale) as Datum
            }
        } else if acc.aux != 0 && (a.kind != SAGG_MIN || acc.n == 0) {
            crate::agg::plan::node::datum::sift_agg_numeric_nan() as Datum
        } else if acc.n == 0 {
            isnull = true;
            0
        } else if a.arg.typid == FLOAT4OID {
            u64::from((f64::from_bits(acc.v0) as f32).to_bits()) as Datum
        } else if a.arg.typid == FLOAT8OID {
            acc.v0 as Datum
        } else if a.arg.typid == NUMERICOID {
            let hi = if (acc.v0 as i64) < 0 { -1 } else { 0 };
            sift_agg_scaled_numeric(CSiftI128 { lo: acc.v0, hi }, a.arg.scale) as Datum
        } else {
            group_int_datum(a.arg.typid, acc.v0 as i64) as Datum
        };
        *value2 = d as u64;
        *value3 = u64::from(isnull);
    };
}

pub(super) const PIPE_PG: PipePgHooks = PipePgHooks {
    sift_agg_par_dsm_init,
    sift_agg_par_dsm_reinit,
    sift_pg_group_datum,
    sift_vector_arithmetic,
    sift_vector_cast,
    sift_vector_numeric,
    sift_vector_string,
    sift_vector_run,
    sift_explain_sources,
    sift_explain_aggregates,
    sift_explain_group_stats,
    sift_explain_devices,
    sift_scan_pg_fallback,
    sift_scan_pg_detach,
    sift_scan_pg_relation,
    sift_scan_pg_clause,
    sift_scan_pg_attrs,
    sift_scan_pg_price,
    sift_scan_pg_plan,
    sift_scan_pg_begin,
    sift_scan_pg_open,
    sift_scan_pg_emit,
    sift_scan_pg_release,
};
