//! Planner, AggPlan, PgExpr, Star, and Pipe host wrappers for `agg::plan::unnest`.

use crate::plan::unnest::host::requests;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;

use crate::plan::abi::star::CSiftStarProbe;
use crate::plan::abi::unnest::{
    CSiftAggKey, CSiftAggPgIn, CSiftAggPgItem, SVD_PG_EXPR, pgexpr_item_zero,
};
use crate::plan::cost::model::SiftCardStatsView;
use crate::plan::unnest::host::{
    UNNEST_TAG_LIST as TAG_LIST, list_len, list_nth, mcxt_pfree, node_inspect,
};
use sift_pg_agg_abi::agg::{
    CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggSpec, CSiftAggXDim,
};
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive, CSiftVxOut};
use sift_pg_agg_abi::core_filter_eval::CSiftClause;
use sift_pg_agg_abi::exec_unnest_leaf::CSiftAggLeaves;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};

/// Unpacked pointers to `AggPlan` fields from `plan_op(1)`.
#[derive(Copy, Clone, Debug)]
pub struct AggPlanView {
    pub root: *mut *mut sift_abi::HostPlannerInfo,
    pub rel: *mut *mut c_void,
    pub out: *mut *mut c_void,
    pub index: *mut *mut c_void,
    pub why_at: *mut *mut c_void,
    pub xseed: *mut *mut CSiftAggExt,
    pub dim_rels: *mut *mut c_void,
    pub elem_rel: *mut *mut c_void,
    pub series_rel: *mut *mut c_void,
    pub sub_qual: *mut *const c_void,
    pub key_quals: *mut *mut c_void,
    pub tests: *mut *mut c_void,
    pub test_dims: *mut *const c_void,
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

pub fn agg_plan_view(p: *mut c_void) -> Result<AggPlanView, SiftError> {
    let mut ptrs = [ptr::null_mut::<c_void>(); 28];
    let mut r = requests::PlanFields::default();
    r.arg0 = p;
    r.arg1 = ptrs.as_mut_ptr().cast();
    let out = r.execute()?;
    Ok(AggPlanView {
        root: ptrs[0].cast(),
        rel: ptrs[1].cast(),
        out: ptrs[3].cast(),
        index: ptrs[4].cast(),
        why_at: ptrs[5].cast(),
        xseed: ptrs[6].cast(),
        dim_rels: ptrs[7].cast(),
        elem_rel: ptrs[8].cast(),
        series_rel: ptrs[9].cast(),
        sub_qual: ptrs[10].cast(),
        key_quals: ptrs[11].cast(),
        tests: ptrs[12].cast(),
        test_dims: ptrs[13].cast(),
        elem_map: ptrs[14].cast(),
        leaves: ptrs[15].cast(),
        spec: ptrs[16].cast(),
        relid: ptrs[17].cast(),
        why: ptrs[18].cast(),
        sch_natts: ptrs[19].cast(),
        elem_ord_attno: ptrs[20].cast(),
        elem_stream: ptrs[21].cast(),
        pair_doc: ptrs[22].cast(),
        is_table: ptrs[23].cast(),
        batch_ok: ptrs[24].cast(),
        check_path_avg: ptrs[25].cast(),
        heap_rows: ptrs[26].cast(),
        in_filter_case: ptrs[27].cast(),
        ops_flags: out.u32s[0],
    })
}

pub(crate) fn root_info(
    root: *mut sift_abi::HostPlannerInfo,
) -> Result<requests::PlannerInfo, SiftError> {
    let mut r = requests::PlannerInfo::default();
    r.arg0 = root.cast();
    r.execute()
}

pub(crate) fn rel_info(rel: *mut c_void) -> Result<requests::RelationPaths, SiftError> {
    let mut r = requests::RelationPaths::default();
    r.arg0 = rel;
    r.execute()
}

pub fn simple_rel(
    root: *mut sift_abi::HostPlannerInfo,
    rti: i32,
) -> Result<*mut c_void, SiftError> {
    let mut r = requests::PlannerRelation::default();
    r.arg0 = root.cast();
    r.i32s[0] = 0;
    r.i32s[1] = rti;
    Ok(r.execute()?.arg0)
}

pub fn rte_fetch(root: *mut sift_abi::HostPlannerInfo, rti: u32) -> Result<*mut c_void, SiftError> {
    let mut r = requests::PlannerRelation::default();
    r.arg0 = root.cast();
    r.i32s[0] = 1;
    r.u32s[0] = rti;
    Ok(r.execute()?.arg0)
}

pub fn extra_having(extra: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut r = requests::PathTarget::default();
    r.arg0 = extra;
    Ok(r.execute()?.arg0)
}

pub fn fact_ok(root: *mut sift_abi::HostPlannerInfo, fact: *mut c_void) -> Result<bool, SiftError> {
    let mut r = requests::PlanAction::default();
    r.arg0 = root.cast();
    r.arg1 = fact;
    Ok(r.execute(20)?.u64s[0] != 0)
}

pub fn plan_add_path(
    p: *mut c_void,
    group_exprs: *mut c_void,
    having: *mut c_void,
    startup: f64,
    total: f64,
    rows: f64,
) -> Result<(), SiftError> {
    let mut r = requests::JoinPath::default();
    r.arg0 = p;
    r.arg1 = group_exprs;
    r.arg2 = having;
    r.f64s[0] = startup;
    r.f64s[1] = total;
    r.f64s[2] = rows;
    r.execute()?;
    Ok(())
}

/// Iterates candidate Sift sources for `(root, fact)`, opening each source and
/// allocating a fresh `AggPlan` (freed on exit), passing `(p, src_info, source_rel)`
/// to `f` whenever `plan_bind_source` succeeds. Stops early if `f` returns `Ok(false)`.
pub(crate) fn for_each_source_plan<F>(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut c_void,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out_rel: *mut c_void,
    mut precheck: impl FnMut(&requests::SourceInfo) -> Result<bool, SiftError>,
    mut f: F,
) -> Result<(), SiftError>
where
    F: FnMut(*mut c_void, &requests::SourceInfo, *mut c_void) -> Result<bool, SiftError>,
{
    let mut sr = requests::Sources::default();
    sr.arg0 = root.cast();
    sr.arg1 = fact;
    let so = sr.execute()?;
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
        let mut ar = requests::AllocatePlan::default();
        ar.arg0 = root.cast();
        ar.arg1 = fact;
        ar.arg2 = input_rel.cast();
        ar.arg3 = out_rel;
        let p = ar.execute()?.arg0;
        let mut or = requests::PlanAction::default();
        or.u32s[0] = s_i.u32s[0];
        or.i32s[0] = s_i.i32s[0];
        let source = or.execute(15)?.arg0;
        let step = (|| -> Result<bool, SiftError> {
            let mut br = requests::PlanAction::default();
            br.arg0 = p;
            br.arg1 = s_i.arg0;
            br.arg2 = source;
            if br.execute(17)?.u64s[0] != 0 {
                return f(p, &s_i, source);
            }
            Ok(true)
        })();
        let mut clr = requests::CloseSource::default();
        clr.arg0 = source;
        clr.i32s[0] = s_i.i32s[0];
        let _ = clr.execute();
        let _ = mcxt_pfree(p);
        if !step? {
            return Ok(());
        }
    }
    Ok(())
}

pub fn safety_flag(
    k: i32,
    p0: *const c_void,
    p1: *const c_void,
    i1: i32,
) -> Result<bool, SiftError> {
    let mut r = requests::PlanInput::default();
    r.i32s[0] = k;
    r.i32s[1] = i1;
    r.arg0 = p0.cast_mut();
    r.arg1 = p1.cast_mut();
    Ok(r.execute()?.u64s[0] != 0)
}

pub fn agg_node_may_raise(n: *const c_void) -> Result<bool, SiftError> {
    safety_flag(0, n, ptr::null(), 0)
}

pub fn elem_where_may_raise(ew: *const c_void) -> Result<bool, SiftError> {
    for i in 0..list_len(ew)? {
        let q = list_nth(ew, i)?;
        let target = if node_inspect(q)?.tag == TAG_LIST {
            list_nth(q, 0)?
        } else {
            q
        };
        if agg_node_may_raise(target)? {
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
    // SAFETY: `spec_ptr` is valid per caller contract.
    unsafe {
        let spec = &*spec_ptr;
        if derive_idx < 0 || derive_idx >= spec.nderive {
            return Ok(None);
        }
        let d = &spec.derive[derive_idx as usize];
        if d.kind != SVD_PG_EXPR {
            return Ok(None);
        }
        if check_list_bounds && (d.aux < 0 || d.aux >= i64::from(list_len(spec.pgexpr)?)) {
            return Ok(None);
        }
        let mut it = pgexpr_item_zero();
        pgexpr_item(spec_ptr, d, &mut it)?;
        Ok(Some(it))
    }
}

pub fn throw_errdata(ed: *mut c_void) -> Result<(), SiftError> {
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
    r.arg0 = spec.cast_mut().cast();
    r.arg1 = d.cast_mut().cast();
    r.arg2 = out.cast();
    r.execute()?;
    Ok(())
}

pub fn pgexpr_vars(
    e: *const c_void,
    relid: u32,
    level: i32,
) -> Result<(bool, *mut c_void), SiftError> {
    let mut vars: *mut c_void = ptr::null_mut();
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 8;
    r.i32s[1] = level;
    r.u32s[0] = relid;
    r.arg0 = e.cast_mut();
    r.arg1 = (&raw mut vars).cast();
    let ok = r.execute()?.u64s[0] != 0;
    Ok((ok, vars))
}

pub fn pgexpr_renumber(
    e: *const c_void,
    relid: u32,
    level: i32,
    vars: *const c_void,
) -> Result<*mut c_void, SiftError> {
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
    ps: *mut c_void,
    e: *mut c_void,
    nin: i32,
    pin: *const CSiftAggPgIn,
) -> Result<*mut c_void, SiftError> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 3;
    r.i32s[1] = nin;
    r.arg0 = cx.cast();
    r.arg1 = ps;
    r.arg2 = e;
    r.arg3 = pin.cast_mut().cast();
    Ok(r.execute()?.arg0)
}

pub fn pgexpr_eval(
    pg: *mut c_void,
    in_vecs: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
) -> Result<(), SiftError> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 4;
    r.arg0 = pg;
    r.arg1 = in_vecs.cast_mut().cast();
    r.arg2 = bs.cast_mut().cast();
    r.execute()?;
    Ok(())
}

pub fn pgexpr_derive(
    pg: *mut c_void,
    in_vecs: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
    out: *mut CSiftVxOut,
) -> Result<(), SiftError> {
    let mut r = requests::VectorExpr::default();
    r.i32s[0] = 5;
    r.arg0 = pg;
    r.arg1 = in_vecs.cast_mut().cast();
    r.arg2 = bs.cast_mut().cast();
    r.arg3 = out.cast();
    r.execute()?;
    Ok(())
}

pub fn pgexpr_info(
    pg: *mut c_void,
    set_params: *mut c_void,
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
    quals: *const c_void,
    spec: *const CSiftAggSpec,
    out: *mut CSiftClause,
) -> Result<bool, SiftError> {
    let mut r = requests::TupleExec::default();
    r.i32s[0] = 0;
    r.arg0 = cx.cast();
    r.arg1 = quals.cast_mut();
    r.arg2 = spec.cast_mut().cast();
    r.arg3 = out.cast();
    Ok(r.execute()?.u64s[0] != 0)
}

pub fn xdim_key_col(d: *const CSiftAggXDim, k: i32) -> Result<CSiftAggCol, SiftError> {
    let mut col = CSiftAggCol::zeroed();
    let mut r = requests::PlanOutput::default();
    r.i32s[0] = 12;
    r.i32s[1] = k;
    r.arg0 = d.cast_mut().cast();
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

pub fn star_dim(star: *const c_void, dim_idx: i32) -> Result<*const CSiftStarDim, SiftError> {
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
    r.arg0 = dim.cast_mut().cast();
    r.arg1 = pr.cast_mut().cast();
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
    r.arg1 = out.cast_mut().cast();
    r.arg2 = bs.cast();
    r.execute()?;
    Ok(())
}

pub fn pipe_gated(
    pipe: *mut CSiftAggPipe,
    g: *const CSiftAggPipeGate,
    cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 5;
    r.arg0 = pipe.cast();
    r.arg1 = g.cast_mut().cast();
    r.arg2 = cb as *mut c_void;
    r.arg3 = arg;
    r.execute()?;
    Ok(())
}

pub fn agg_key_unique_on(rel: *mut c_void, keys: &[CSiftAggKey]) -> Result<bool, SiftError> {
    let mut r = requests::PlanAction::default();
    r.arg0 = rel;
    r.i32s[0] = keys.len() as i32;
    r.arg1 = keys.as_ptr().cast_mut().cast();
    Ok(r.execute(30)?.u64s[0] != 0)
}
