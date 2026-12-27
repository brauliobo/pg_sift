//! Planner, AggPlan, PgExpr, Star, and Pipe host wrappers for `agg::plan::unnest`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;

use crate::plan::abi::star::CSiftStarProbe;
use crate::plan::abi::unnest::{
    CSiftAggKey, CSiftAggPgIn, CSiftAggPgItem, SVD_PG_EXPR, pgexpr_item_zero,
};
use crate::plan::cost::model::SiftCardStatsView;
use crate::plan::host::unnest::plan_exec::{exec_op, plan_op};
use crate::plan::unnest::host::{
    SiftUnPgReq, UNNEST_TAG_LIST as TAG_LIST, list_len, list_nth, mcxt_pfree, node_inspect,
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
    pub root: *mut *mut c_void,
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
    let mut r = SiftUnPgReq::default();
    r.p[0] = p;
    r.p[1] = ptrs.as_mut_ptr().cast();
    let out = plan_op(1, r)?;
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

pub fn root_info(root: *mut sift_abi::HostPlannerInfo) -> Result<SiftUnPgReq, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = root.cast();
    plan_op(3, r)
}

pub fn rel_info(rel: *mut c_void) -> Result<SiftUnPgReq, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = rel;
    plan_op(5, r)
}

pub fn simple_rel(
    root: *mut sift_abi::HostPlannerInfo,
    rti: i32,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = root.cast();
    r.i32s[0] = 0;
    r.i32s[1] = rti;
    Ok(plan_op(4, r)?.p[0])
}

pub fn rte_fetch(root: *mut sift_abi::HostPlannerInfo, rti: u32) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = root.cast();
    r.i32s[0] = 1;
    r.u32s[0] = rti;
    Ok(plan_op(4, r)?.p[0])
}

pub fn extra_having(extra: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = extra;
    Ok(plan_op(9, r)?.p[0])
}

pub fn fact_ok(root: *mut sift_abi::HostPlannerInfo, fact: *mut c_void) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = root.cast();
    r.p[1] = fact;
    Ok(plan_op(20, r)?.u64s[0] != 0)
}

pub fn plan_add_path(
    p: *mut c_void,
    group_exprs: *mut c_void,
    having: *mut c_void,
    startup: f64,
    total: f64,
    rows: f64,
) -> Result<(), SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = p;
    r.p[1] = group_exprs;
    r.p[2] = having;
    r.f64s[0] = startup;
    r.f64s[1] = total;
    r.f64s[2] = rows;
    plan_op(19, r)?;
    Ok(())
}

/// Iterates candidate Sift sources for `(root, fact)`, opening each source and
/// allocating a fresh `AggPlan` (freed on exit), passing `(p, src_info, source_rel)`
/// to `f` whenever `plan_bind_source` succeeds. Stops early if `f` returns `Ok(false)`.
pub fn for_each_source_plan<F>(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut c_void,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out_rel: *mut c_void,
    mut precheck: impl FnMut(&SiftUnPgReq) -> Result<bool, SiftError>,
    mut f: F,
) -> Result<(), SiftError>
where
    F: FnMut(*mut c_void, &SiftUnPgReq, *mut c_void) -> Result<bool, SiftError>,
{
    let mut sr = SiftUnPgReq::default();
    sr.p[0] = root.cast();
    sr.p[1] = fact;
    let so = plan_op(13, sr)?;
    let srcs = so.p[0];
    let nsrc = so.i32s[0];
    for i in 0..nsrc {
        let mut s_r = SiftUnPgReq::default();
        s_r.p[0] = srcs;
        s_r.i32s[0] = i;
        let s_i = plan_op(14, s_r)?;
        if !precheck(&s_i)? {
            continue;
        }
        let mut ar = SiftUnPgReq::default();
        ar.p[0] = root.cast();
        ar.p[1] = fact;
        ar.p[2] = input_rel.cast();
        ar.p[3] = out_rel;
        let p = plan_op(2, ar)?.p[0];
        let mut or = SiftUnPgReq::default();
        or.u32s[0] = s_i.u32s[0];
        or.i32s[0] = s_i.i32s[0];
        let source = plan_op(15, or)?.p[0];
        let step = (|| -> Result<bool, SiftError> {
            let mut br = SiftUnPgReq::default();
            br.p[0] = p;
            br.p[1] = s_i.p[0];
            br.p[2] = source;
            if plan_op(17, br)?.u64s[0] != 0 {
                return f(p, &s_i, source);
            }
            Ok(true)
        })();
        let mut clr = SiftUnPgReq::default();
        clr.p[0] = source;
        clr.i32s[0] = s_i.i32s[0];
        let _ = plan_op(16, clr);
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
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = k;
    r.i32s[1] = i1;
    r.p[0] = p0.cast_mut();
    r.p[1] = p1.cast_mut();
    Ok(plan_op(56, r)?.u64s[0] != 0)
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
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 12;
    r.p[0] = ed;
    exec_op(6, r)?;
    Ok(())
}

pub fn pgexpr_item(
    spec: *const CSiftAggSpec,
    d: *const CSiftAggDerive,
    out: *mut CSiftAggPgItem,
) -> Result<(), SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 1;
    r.p[0] = spec.cast_mut().cast();
    r.p[1] = d.cast_mut().cast();
    r.p[2] = out.cast();
    exec_op(5, r)?;
    Ok(())
}

pub fn pgexpr_vars(
    e: *const c_void,
    relid: u32,
    level: i32,
) -> Result<(bool, *mut c_void), SiftError> {
    let mut vars: *mut c_void = ptr::null_mut();
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 8;
    r.i32s[1] = level;
    r.u32s[0] = relid;
    r.p[0] = e.cast_mut();
    r.p[1] = (&raw mut vars).cast();
    let ok = exec_op(5, r)?.u64s[0] != 0;
    Ok((ok, vars))
}

pub fn pgexpr_renumber(
    e: *const c_void,
    relid: u32,
    level: i32,
    vars: *const c_void,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 9;
    r.i32s[1] = level;
    r.u32s[0] = relid;
    r.p[0] = e.cast_mut();
    r.p[1] = vars.cast_mut();
    Ok(exec_op(5, r)?.p[0])
}

pub fn pgexpr_open(
    cx: *mut c_void,
    ps: *mut c_void,
    e: *mut c_void,
    nin: i32,
    pin: *const CSiftAggPgIn,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 3;
    r.i32s[1] = nin;
    r.p[0] = cx;
    r.p[1] = ps;
    r.p[2] = e;
    r.p[3] = pin.cast_mut().cast();
    Ok(exec_op(5, r)?.p[0])
}

pub fn pgexpr_eval(
    pg: *mut c_void,
    in_vecs: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
) -> Result<(), SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 4;
    r.p[0] = pg;
    r.p[1] = in_vecs.cast_mut().cast();
    r.p[2] = bs.cast_mut().cast();
    exec_op(5, r)?;
    Ok(())
}

pub fn pgexpr_derive(
    pg: *mut c_void,
    in_vecs: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
    out: *mut CSiftVxOut,
) -> Result<(), SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 5;
    r.p[0] = pg;
    r.p[1] = in_vecs.cast_mut().cast();
    r.p[2] = bs.cast_mut().cast();
    r.p[3] = out.cast();
    exec_op(5, r)?;
    Ok(())
}

pub fn pgexpr_info(
    pg: *mut c_void,
    set_params: *mut c_void,
    set_restype: u32,
) -> Result<(i32, *const bool, *const u64), SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 10;
    r.p[0] = pg;
    r.p[2] = set_params;
    r.u32s[0] = set_restype;
    let out = exec_op(5, r)?;
    Ok((out.i32s[0], out.p[0].cast(), out.p[1].cast()))
}

pub fn clause_bind(
    cx: *mut c_void,
    quals: *const c_void,
    spec: *const CSiftAggSpec,
    out: *mut CSiftClause,
) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 0;
    r.p[0] = cx;
    r.p[1] = quals.cast_mut();
    r.p[2] = spec.cast_mut().cast();
    r.p[3] = out.cast();
    Ok(exec_op(7, r)?.u64s[0] != 0)
}

pub fn xdim_key_col(d: *const CSiftAggXDim, k: i32) -> Result<CSiftAggCol, SiftError> {
    let mut col = CSiftAggCol::zeroed();
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 12;
    r.i32s[1] = k;
    r.p[0] = d.cast_mut().cast();
    r.p[1] = (&raw mut col).cast();
    plan_op(57, r)?;
    Ok(col)
}

pub fn rel_card_view(relid: u32, is_table: bool) -> Result<*const SiftCardStatsView, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 9;
    r.u32s[0] = relid;
    r.i32s[1] = i32::from(is_table);
    Ok(plan_op(57, r)?.p[0].cast())
}

pub fn star_dim(star: *const c_void, dim_idx: i32) -> Result<*const CSiftStarDim, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 9;
    r.i32s[1] = dim_idx;
    r.p[0] = star.cast_mut();
    Ok(exec_op(6, r)?.p[0].cast())
}

pub fn star_probe(
    dim: *const CSiftStarDim,
    pr: *const CSiftStarProbe,
    out: *mut u32,
) -> Result<(), SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 10;
    r.p[0] = dim.cast_mut().cast();
    r.p[1] = pr.cast_mut().cast();
    r.p[2] = out.cast();
    exec_op(6, r)?;
    Ok(())
}

pub fn pipe_run(
    pipe: *mut CSiftAggPipe,
    out: *const *mut CSiftVec,
    bs: *mut CSiftBatchSel,
) -> Result<(), SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 3;
    r.p[0] = pipe.cast();
    r.p[1] = out.cast_mut().cast();
    r.p[2] = bs.cast();
    exec_op(6, r)?;
    Ok(())
}

pub fn pipe_gated(
    pipe: *mut CSiftAggPipe,
    g: *const CSiftAggPipeGate,
    cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 5;
    r.p[0] = pipe.cast();
    r.p[1] = g.cast_mut().cast();
    r.p[2] = cb as *mut c_void;
    r.p[3] = arg;
    exec_op(6, r)?;
    Ok(())
}

pub fn agg_key_unique_on(rel: *mut c_void, keys: &[CSiftAggKey]) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = rel;
    r.i32s[0] = keys.len() as i32;
    r.p[1] = keys.as_ptr().cast_mut().cast();
    Ok(plan_op(30, r)?.u64s[0] != 0)
}
