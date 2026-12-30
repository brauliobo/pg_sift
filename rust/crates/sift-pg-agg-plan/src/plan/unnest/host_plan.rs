use crate::plan::abi::star::CSiftStarProbe;
use crate::plan::abi::unnest::{
    CSiftAggKey, CSiftAggPgIn, CSiftAggPgItem, SVD_PG_EXPR, pgexpr_item_zero,
};
use crate::plan::cost::model::SiftCardStatsView;
use crate::plan::unnest::host::{UNNEST_TAG_LIST as TAG_LIST, requests};
use crate::plan::unnest::host::{list_first, list_len, mcxt_pfree, node_inspect};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{
    CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggSpec, CSiftAggXDim,
};
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive, CSiftVxOut};
use sift_pg_agg_abi::core_filter_eval::CSiftClause;
use sift_pg_agg_abi::exec_unnest_leaf::CSiftAggLeaves;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
#[derive(Copy, Clone, Debug)]
pub struct AggPlanView {
    pub root: *mut *mut sift_abi::HostPlannerInfo,
    pub rel: *mut *mut sift_abi::PgNode,
    pub out: *mut *mut sift_abi::HostRelOptInfo,
    pub index: *mut *mut sift_abi::PgNode,
    pub why_at: *mut *mut sift_abi::PgNode,
    pub xseed: *mut *mut CSiftAggExt,
    pub dim_rels: *mut *mut sift_abi::PgList,
    pub elem_rel: *mut *mut sift_abi::HostRelOptInfo,
    pub series_rel: *mut *mut sift_abi::HostRelOptInfo,
    pub sub_qual: *mut *const sift_abi::handles::RestrictInfo,
    pub key_quals: *mut *mut sift_abi::PgList,
    pub tests: *mut *mut sift_abi::PgList,
    pub test_dims: *mut *const sift_abi::PgList,
    pub elem_map: *mut *const c_int,
    pub leaves: *mut CSiftAggLeaves,
    pub spec: *mut CSiftAggSpec,
    pub relid: *mut u32,
    pub why: *mut u32,
    pub sch_natts: *mut c_int,
    pub elem_ord_attno: *mut c_int,
    pub elem_stream: *mut c_int,
    pub pair_doc: *mut i16,
    pub is_table: *mut bool,
    pub batch_ok: *mut bool,
    pub check_path_avg: *mut bool,
    pub heap_rows: *mut bool,
    pub in_filter_case: *mut bool,
    pub ops_flags: u32,
}
impl AggPlanView {
    pub fn has_jsonb(&self) -> bool {
        (self.ops_flags & 2) != 0
    }
    pub fn jb_row_quals(&self) -> bool {
        (self.ops_flags & 4) != 0
    }
    pub fn jb_unnest_keys(&self) -> bool {
        (self.ops_flags & 8) != 0
    }
    pub fn jb_exact_values(&self) -> bool {
        (self.ops_flags & 16) != 0
    }
    pub fn jb_unnest_raise_rows(&self) -> bool {
        (self.ops_flags & 32) != 0
    }
    pub fn jb_streams(&self) -> bool {
        (self.ops_flags & 64) != 0
    }
    pub fn jb_where_flags(&self) -> bool {
        (self.ops_flags & 128) != 0
    }
    pub fn has_float8_paths_bounded(&self) -> bool {
        (self.ops_flags & 256) != 0
    }
}
pub fn agg_plan_view(p: *mut crate::plan::abi::rewrite::CAggPlan) -> AggPlanView {
    unsafe {
        let ops = (*p)
            .ops
            .cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>();
        let jf = crate::plan::host::inspect::features(ops.cast()).json as u32;
        let (jb, zn) = if ops.is_null() {
            (ptr::null(), ptr::null())
        } else {
            ((*ops).jsonb, (*ops).zone)
        };
        let ops_flags = u32::from(!ops.is_null())
            | (u32::from(!jb.is_null()) << 1)
            | (((jf >> 10) & 1) << 2)
            | (((jf >> 5) & 1) << 3)
            | ((jf & 1) << 4)
            | (((jf >> 3) & 1) << 5)
            | (((jf >> 11) & 1) << 6)
            | (((jf >> 12) & 1) << 7)
            | (u32::from(!zn.is_null() && ((jf >> 13) & 1) != 0) << 8);
        AggPlanView {
            root: &raw mut (*p).root,
            rel: (&raw mut (*p).rel).cast(),
            out: &raw mut (*p).out,
            index: (&raw mut (*p).index).cast(),
            why_at: &raw mut (*p).why_at,
            xseed: &raw mut (*p).xseed,
            dim_rels: &raw mut (*p).dim_rels,
            elem_rel: &raw mut (*p).elem_rel,
            series_rel: &raw mut (*p).series_rel,
            sub_qual: &raw mut (*p).sub_qual,
            key_quals: &raw mut (*p).key_quals,
            tests: &raw mut (*p).tests,
            test_dims: &raw mut (*p).test_dims,
            elem_map: &raw mut (*p).elem_map,
            leaves: &raw mut (*p).leaves,
            spec: &raw mut (*p).spec,
            relid: &raw mut (*p).relid,
            why: &raw mut (*p).why,
            sch_natts: &raw mut (*p).sch.natts,
            elem_ord_attno: &raw mut (*p).elem_ord_attno,
            elem_stream: &raw mut (*p).elem_stream,
            pair_doc: &raw mut (*p).pair_doc,
            is_table: &raw mut (*p).is_table,
            batch_ok: &raw mut (*p).batch_ok,
            check_path_avg: &raw mut (*p).check_path_avg,
            heap_rows: &raw mut (*p).heap_rows,
            in_filter_case: &raw mut (*p).in_filter_case,
            ops_flags,
        }
    }
}
pub(crate) fn root_info(
    root: *mut sift_abi::HostPlannerInfo,
) -> Result<requests::PlannerInfo, SiftError> {
    let mut r = requests::PlannerInfo::default();
    r.arg0 = root.cast();
    r.execute()
}
pub(crate) fn rel_info(rel: *mut sift_abi::HostRel) -> Result<requests::RelationPaths, SiftError> {
    let mut r = requests::RelationPaths::default();
    r.arg0 = rel.cast();
    r.execute()
}
pub fn simple_rel(
    root: *mut sift_abi::HostPlannerInfo,
    rti: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut r = requests::PlannerRelation::default();
    r.arg0 = root.cast();
    r.i32s[0] = 0;
    r.i32s[1] = rti;
    Ok(r.execute()?.arg0)
}
pub fn rte_fetch(
    root: *mut sift_abi::HostPlannerInfo,
    rti: u32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut r = requests::PlannerRelation::default();
    r.arg0 = root.cast();
    r.i32s[0] = 1;
    r.u32s[0] = rti;
    Ok(r.execute()?.arg0)
}
pub fn extra_having(extra: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut r = requests::PathTarget::default();
    r.arg0 = extra;
    Ok(r.execute()?.arg0)
}
pub fn fact_ok(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let r = requests::PlanAction {
        arg0: root.cast(),
        arg1: fact,
        ..Default::default()
    };
    Ok(r.execute(20)?.u64s[0] != 0)
}
pub fn plan_add_path(
    p: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgNode,
    having: *mut sift_abi::PgNode,
    startup: f64,
    total: f64,
    rows: f64,
) -> Result<(), SiftError> {
    let mut r = requests::JoinPath {
        arg0: p,
        arg1: group_exprs,
        arg2: having,
        ..Default::default()
    };
    r.f64s[0] = startup;
    r.f64s[1] = total;
    r.f64s[2] = rows;
    r.execute()?;
    Ok(())
}
pub(crate) fn for_each_source_plan<F>(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out_rel: *mut sift_abi::PgNode,
    mut precheck: impl FnMut(&requests::SourceInfo) -> Result<bool, SiftError>,
    mut f: F,
) -> Result<(), SiftError>
where
    F: FnMut(
        *mut sift_abi::PgNode,
        &requests::SourceInfo,
        *mut sift_abi::PgNode,
    ) -> Result<bool, SiftError>,
{
    let so = requests::Sources {
        arg0: root.cast(),
        arg1: fact,
        ..Default::default()
    }
    .execute()?;
    let srcs = so.arg0;
    let nsrc = so.i32s[0];
    for i in 0..nsrc {
        let mut s_r = requests::SourceInfo::default();
        s_r.arg0 = srcs;
        s_r.i32s[0] = i;
        let s_i = s_r.execute()?;
        if !precheck(&s_i)? {
            continue;
        }
        let p = requests::AllocatePlan {
            arg0: root.cast(),
            arg1: fact,
            arg2: input_rel.cast(),
            arg3: out_rel,
            ..Default::default()
        }
        .execute()?
        .arg0;
        let mut or = requests::PlanAction::default();
        or.u32s[0] = s_i.u32s[0];
        or.i32s[0] = s_i.i32s[0];
        let source = or.execute(15)?.arg0;
        let step = (|| -> Result<bool, SiftError> {
            let br = requests::PlanAction {
                arg0: p,
                arg1: s_i.arg0,
                arg2: source,
                ..Default::default()
            };
            if br.execute(17)?.u64s[0] != 0 {
                return f(p, &s_i, source);
            }
            Ok(true)
        })();
        let mut clr = requests::CloseSource::default();
        clr.arg0 = source;
        clr.i32s[0] = s_i.i32s[0];
        let _ = clr.execute();
        let _ = mcxt_pfree(p.cast());
        if !step? {
            return Ok(());
        }
    }
    Ok(())
}
pub fn safety_flag(
    k: i32,
    p0: *const sift_abi::PgNode,
    p1: *const sift_abi::PgNode,
    i1: i32,
) -> Result<bool, SiftError> {
    let mut r = requests::PlanInput::default();
    r.i32s[0] = k;
    r.i32s[1] = i1;
    r.arg0 = p0.cast_mut();
    r.arg1 = p1.cast_mut();
    Ok(r.execute()?.u64s[0] != 0)
}
pub fn agg_node_may_raise(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    safety_flag(0, n.cast(), ptr::null(), 0)
}
pub fn elem_where_may_raise(ew: *const sift_abi::PgList) -> Result<bool, SiftError> {
    for q in crate::plan::unnest::host::list_ptrs(ew.cast()) {
        let target = if node_inspect(q)?.tag == TAG_LIST {
            list_first(q.cast())?
        } else {
            q
        };
        if agg_node_may_raise(target.cast())? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe fn load_derive_pgexpr(
    spec_ptr: *const CSiftAggSpec,
    derive_idx: c_int,
    check_list_bounds: bool,
) -> Result<Option<CSiftAggPgItem>, SiftError> {
    if spec_ptr.is_null() {
        return Ok(None);
    }
    unsafe {
        let spec = &*spec_ptr;
        if derive_idx < 0 || derive_idx >= spec.nderive {
            return Ok(None);
        }
        let d = &spec.derive[derive_idx as usize];
        if d.kind != SVD_PG_EXPR {
            return Ok(None);
        }
        if check_list_bounds && (d.aux < 0 || d.aux >= i64::from(list_len(spec.pgexpr.cast())?)) {
            return Ok(None);
        }
        let mut it = pgexpr_item_zero();
        pgexpr_item(spec_ptr, d, &mut it)?;
        Ok(Some(it))
    }
}
pub fn throw_errdata(ed: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 12;
    r.arg0 = ed;
    r.execute()?;
    Ok(())
}
pub fn pgexpr_item(
    spec: *const CSiftAggSpec,
    d: *const CSiftAggDerive,
    out: *mut CSiftAggPgItem,
) -> Result<(), SiftError> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 1;
    r.arg0 = spec as *mut sift_abi::PgNode;
    r.arg1 = d as *mut sift_abi::PgNode;
    r.arg2 = out.cast();
    r.execute()?;
    Ok(())
}
pub fn pgexpr_vars(
    e: *const sift_abi::PgNode,
    relid: u32,
    level: i32,
) -> Result<(bool, *mut sift_abi::PgNode), SiftError> {
    let mut vars: *mut u8 = core::ptr::null_mut();
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 8;
    r.i32s[1] = level;
    r.u32s[0] = relid;
    r.arg0 = e.cast_mut();
    r.arg1 = (&raw mut vars).cast();
    let ok = r.execute()?.u64s[0] != 0;
    Ok((ok, vars.cast()))
}
pub fn pgexpr_renumber(
    e: *const sift_abi::PgNode,
    relid: u32,
    level: i32,
    vars: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 9;
    r.i32s[1] = level;
    r.u32s[0] = relid;
    r.arg0 = e.cast_mut();
    r.arg1 = vars.cast_mut();
    Ok(r.execute()?.arg0)
}
pub fn pgexpr_open(
    cx: *mut sift_abi::HostMemCtx,
    ps: *mut sift_abi::handles::PlanState,
    e: *mut sift_abi::PgNode,
    nin: i32,
    pin: *const CSiftAggPgIn,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 3;
    r.i32s[1] = nin;
    r.arg0 = cx.cast();
    r.arg1 = ps.cast();
    r.arg2 = e;
    r.arg3 = pin as *mut sift_abi::PgNode;
    Ok(r.execute()?.arg0)
}
pub fn pgexpr_eval(
    pg: *mut sift_abi::PgNode,
    in_vecs: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
) -> Result<(), SiftError> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 4;
    r.arg0 = pg;
    r.arg1 = in_vecs as *mut sift_abi::PgNode;
    r.arg2 = bs as *mut sift_abi::PgNode;
    r.execute()?;
    Ok(())
}
pub fn pgexpr_derive(
    pg: *mut sift_abi::PgNode,
    in_vecs: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
    out: *mut CSiftVxOut,
) -> Result<(), SiftError> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 5;
    r.arg0 = pg;
    r.arg1 = in_vecs as *mut sift_abi::PgNode;
    r.arg2 = bs as *mut sift_abi::PgNode;
    r.arg3 = out.cast();
    r.execute()?;
    Ok(())
}
pub fn pgexpr_info(
    pg: *mut sift_abi::PgNode,
    set_params: *mut sift_abi::PgNode,
    set_restype: u32,
) -> Result<(i32, *const bool, *const u64), SiftError> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 10;
    r.arg0 = pg;
    r.arg2 = set_params;
    r.u32s[0] = set_restype;
    let out = r.execute()?;
    Ok((out.i32s[0], out.arg0.cast(), out.arg1.cast()))
}
pub fn clause_bind(
    cx: *mut sift_abi::HostMemCtx,
    quals: *const sift_abi::PgList,
    spec: *const CSiftAggSpec,
    out: *mut CSiftClause,
) -> Result<bool, SiftError> {
    let mut r = requests::TupleExec::default();
    r.i32s[0] = 0;
    r.arg0 = cx.cast();
    r.arg1 = quals as *mut sift_abi::PgNode;
    r.arg2 = spec as *mut sift_abi::PgNode;
    r.arg3 = out.cast();
    Ok(r.execute()?.u64s[0] != 0)
}
pub fn xdim_key_col(d: *const CSiftAggXDim, k: i32) -> Result<CSiftAggCol, SiftError> {
    let mut col = CSiftAggCol::default();
    let mut r = requests::PlanOutput::default();
    r.i32s[0] = 12;
    r.i32s[1] = k;
    r.arg0 = d as *mut sift_abi::PgNode;
    r.arg1 = (&raw mut col).cast();
    r.execute()?;
    Ok(col)
}
pub fn rel_card_view(relid: u32, is_table: bool) -> Result<*const SiftCardStatsView, SiftError> {
    let mut r = requests::PlanOutput::default();
    r.i32s[0] = 9;
    r.u32s[0] = relid;
    r.i32s[1] = i32::from(is_table);
    Ok(r.execute()?.arg0.cast())
}
pub fn star_dim(
    star: *const sift_abi::PgNode,
    dim_idx: i32,
) -> Result<*const CSiftStarDim, SiftError> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 9;
    r.i32s[1] = dim_idx;
    r.arg0 = star.cast_mut();
    Ok(r.execute()?.arg0.cast())
}
pub fn star_probe(
    dim: *const CSiftStarDim,
    pr: *const CSiftStarProbe,
    out: *mut u32,
) -> Result<(), SiftError> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 10;
    r.arg0 = dim as *mut sift_abi::PgNode;
    r.arg1 = pr as *mut sift_abi::PgNode;
    r.arg2 = out.cast();
    r.execute()?;
    Ok(())
}
pub fn pipe_run(
    pipe: *mut CSiftAggPipe,
    out: *const *mut CSiftVec,
    bs: *mut CSiftBatchSel,
) -> Result<(), SiftError> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 3;
    r.arg0 = pipe.cast();
    r.arg1 = out as *mut sift_abi::PgNode;
    r.arg2 = bs.cast();
    r.execute()?;
    Ok(())
}
pub fn pipe_gated(
    pipe: *mut CSiftAggPipe,
    g: *const CSiftAggPipeGate,
    cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 5;
    r.arg0 = pipe.cast();
    r.arg1 = g as *mut sift_abi::PgNode;
    r.arg2 = (cb as *mut u8).cast();
    r.arg3 = arg;
    r.execute()?;
    Ok(())
}
pub fn agg_key_unique_on(
    rel: *mut sift_abi::HostRel,
    keys: &[CSiftAggKey],
) -> Result<bool, SiftError> {
    let mut r = requests::PlanAction::default();
    r.arg0 = rel.cast();
    r.i32s[0] = keys.len() as i32;
    r.arg1 = keys.as_ptr() as *mut sift_abi::PgNode;
    Ok(r.execute(30)?.u64s[0] != 0)
}
