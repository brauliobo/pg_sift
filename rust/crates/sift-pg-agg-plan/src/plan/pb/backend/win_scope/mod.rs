use sift_pg_base::pg::pg_try_call;
#[cfg(feature = "host-pg")]
pub mod range_win;
#[cfg(feature = "host-pg")]
pub mod scope_summary;
use super::{bridge, u2p};
use crate::guard;
use crate::hooks::{sift_derived_plan_base_oid, sift_store_ops_may_own, store_ops_for_oid};
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, fd_set, list_length, list_ptr, node_tags, read};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer};
use crate::plan::host::fields::*;
use crate::plan::host::{invoke, pg};
use crate::plan::node::explain::sift_agg_deparse_planning;
use crate::plan::pb::exports::join::sift_scope_read_indexes;
use crate::plan::pb::exports::{sift_scope_legs, sift_scope_specs};
use crate::plan::rewrites::partition::sift_agg_index_as_parent;
use crate::plan::scope::dim_map::{sift_agg_scope_dim_pack, sift_agg_scope_dim_unpack};
use crate::plan::scope::keys_cube::keys::sift_agg_scope_bin_filter;
use crate::plan::scope::lookup_map::map_each::sift_agg_scope_const_lists_equal;
use crate::plan::scope::map_summary::sift_agg_scope_map_bin_filter;
use crate::plan::scope::periods::period_slot;
use crate::plan::scope::plan_path::sift_agg_scope_index_col;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;
type IndexOpt<'a> = Option<PgRef<'a, sys::IndexOptInfo>>;

fn ptr_of<T>(r: Option<PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}

pub fn is_marker(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    let Some(n) = n else {
        return Ok(false);
    };
    let np = n.as_ptr();
    if node_tags(np, false).1 != 10 {
        return Ok(false);
    }
    let args = fd_ptr(np, FD_FUNCEXPR_ARGS);
    let fid = fd_get(np, FD_FUNCEXPR_FUNCID);
    if list_length(args.cast()) != 4 {
        return Ok(false);
    }
    let fa = pg::function_info(fid)?;
    if fa.name.is_null() || unsafe { CStr::from_ptr(fa.name.cast()) }.to_bytes() != b"in_scope" {
        return Ok(false);
    }
    let ns = pg::namespace(c"sift".as_ptr() as *mut PgNode)?;
    Ok(fa.namespace == ns)
}
pub unsafe extern "C" fn holds_marker_walk(
    n: *mut c_void,
    _ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        if n.is_null() {
            return false;
        }
        let mut hit = false;
        let rc = guard::run_ffi(err, || {
            if is_marker(PgRef::from_raw(n.cast()))? {
                hit = true;
                return Ok(());
            }
            hit = pg::walk_expr(n.cast(), holds_marker_walk as *mut PgNode, ptr::null_mut())? != 0;
            Ok(())
        });
        if rc != SiftStatus::Ok {
            *st = rc;
            return true;
        }
        hit
    }
}
pub fn scope_tbl_oid(sp: NodeOpt<'_>) -> Result<u64, SiftError> {
    let sp = ptr_of(sp);
    let rt = fd_ptr(sp, FD_SCOPEPLAN_ROOT);
    let lf = fd_ptr(sp, FD_SCOPEPLAN_LEAF);
    let fc = fd_ptr(sp, FD_SCOPEPLAN_FACT);
    let relid = fd_get(if !lf.is_null() { lf } else { fc }, FD_RELOPTINFO_RELID);
    let ra = pg::planner_rte(rt.cast(), relid)?;
    Ok(fd_get(ra.cast_const().cast(), FD_RANGETBLENTRY_RELID))
}
pub fn collect_legs_buf(ix: NodeOpt<'_>, out: &mut [[u64; 3]], cnt: &mut usize) -> Result<bool, SiftError> {
    let ix = ptr_of(ix);
    let ss = unsafe { pg_try_call(|| (sift_scope_specs(ix.cast())).cast::<PgNode>()) }?;
    if ss.is_null() {
        return Ok(false);
    }
    let nsp = fd_get(ss, FD_SIFTSCOPESPECS_N) as i64;
    let mut leg_buf = [0u64; 32]; // 2 * SiftScopeLeg (each <= 128 bytes)
    for o in 0..nsp {
        unsafe {
            let n = pg_try_call(|| sift_scope_legs(ix.cast(), o as i32, leg_buf.as_mut_ptr().cast()) as i64)?;
            for l in 0..n {
                if *cnt >= out.len() {
                    break;
                }
                let lg = leg_buf.as_mut_ptr().cast::<u8>().add((l as usize) * 48).cast::<PgNode>();
                out[*cnt] = [
                    fd_get(lg, FD_SIFTSCOPELEG_REL),
                    fd_get(lg, FD_SIFTSCOPELEG_VIA_REL),
                    fd_get(lg, FD_SIFTSCOPELEG_KEY),
                ];
                *cnt += 1;
            }
        }
    }
    Ok(true)
}
pub(crate) fn scope_clause(sp: NodeOpt<'_>, clause: NodeOpt<'_>) -> Result<bool, SiftError> {
    let (sp, clause) = (ptr_of(sp), ptr_of(clause));
    let me = fd_get(sp, FD_SCOPEPLAN_SPEC_MAP_EACH);
    let bqm = fd_get(sp, FD_SCOPEPLAN_BIN_QUAL_MEAS);
    let mask = fd_get(sp, FD_SCOPEPLAN_BIN_QUAL_MASK);
    let (mut m, mut bm): (c_int, c_int) = (0, 0);
    if me != 0
        || crate::plan::host::invoke::bool_ptr_ptr_ptr_ptr(
            sift_agg_scope_bin_filter as *mut PgNode,
            sp,
            clause,
            (&raw mut m).cast(),
            (&raw mut bm).cast(),
        )? == 0
        || ((bqm as i64) >= 0 && bqm as i64 != i64::from(m))
    {
        return Ok(false);
    }
    fd_set(sp, FD_SCOPEPLAN_BIN_QUAL_MEAS, i64::from(m) as u64);
    fd_set(sp, FD_SCOPEPLAN_BIN_QUAL_MASK, (mask as i64 & i64::from(bm)) as u64);
    Ok(true)
}
pub(crate) struct BandExprInfo<'a> {
    pub(crate) args: PgListRef<'a, sys::Node>,
    pub(crate) defresult: NodeOpt<'a>,
    pub(crate) map_mode: bool,
    pub(crate) casetype: u32,
    pub(crate) casecollid: u32,
}
pub(crate) fn band_expr<'a>(sp: NodeOpt<'a>, group: NodeOpt<'a>) -> Option<BandExprInfo<'a>> {
    let sp = ptr_of(sp);
    let br = pg::ast_strip_relabel(ptr_of(group));
    let nbb = fd_get(sp, FD_SCOPEPLAN_SPEC_NBIN_BANDS);
    let me = fd_get(sp, FD_SCOPEPLAN_SPEC_MAP_EACH);
    if nbb == 0 && !br.is_null() && node_tags(br, false).1 == 30 {
        let arg = fd_get(br, FD_CASEEXPR_ARG);
        let args = fd_ptr(br, FD_CASEEXPR_ARGS);
        if arg == 0 && !args.is_null() {
            // SAFETY: `args` and `defresult` are live fields of `CaseExpr`.
            return Some(unsafe {
                BandExprInfo {
                    args: PgListRef::from_raw(args.cast()),
                    defresult: PgRef::from_raw(fd_ptr(br, FD_CASEEXPR_DEFRESULT)),
                    map_mode: me != 0,
                    casetype: fd_get(br, FD_CASEEXPR_CASETYPE) as u32,
                    casecollid: fd_get(br, FD_CASEEXPR_CASECOLLID) as u32,
                }
            });
        }
    }
    None
}
pub(crate) fn band_equal(left: NodeOpt<'_>, right: NodeOpt<'_>) -> Result<bool, SiftError> {
    let l1 = pg::list1(ptr_of(left))?;
    Ok(unsafe { pg_try_call(|| u64::from(sift_agg_scope_const_lists_equal(l1.cast(), ptr_of(right).cast()))) }? != 0)
}
pub(crate) fn band_filter<'a>(
    sp: NodeOpt<'a>,
    clause: NodeOpt<'a>,
    map_mode: bool,
) -> Result<Option<(NodeOpt<'a>, i32, u8)>, SiftError> {
    let (sp, clause) = (ptr_of(sp), ptr_of(clause));
    let ex = fd_ptr(clause, FD_CASEWHEN_EXPR);
    let res = fd_ptr(clause, FD_CASEWHEN_RESULT);
    let (mut pm, mut m): (c_int, c_int) = (0, -1);
    let ok = !res.is_null()
        && node_tags(res, false).1 == 7
        && if map_mode {
            crate::plan::host::invoke::bool_ptr_ptr_ptr(
                sift_agg_scope_map_bin_filter as *mut PgNode,
                sp,
                ex,
                (&raw mut pm).cast(),
            )? != 0
        } else {
            crate::plan::host::invoke::bool_ptr_ptr_ptr_ptr(
                sift_agg_scope_bin_filter as *mut PgNode,
                sp,
                ex,
                (&raw mut m).cast(),
                (&raw mut pm).cast(),
            )? != 0
        };
    // SAFETY: `res` is a live `Const` node when `ok` is true.
    Ok(ok.then(|| (unsafe { PgRef::from_raw(res) }, m, pm as u8)))
}
pub(crate) fn set_bands(
    sp: NodeOpt<'_>,
    values: PgListRef<'_, sys::Node>,
    group: NodeOpt<'_>,
    masks: &[u8],
    measure: i64,
) {
    let sp = ptr_of(sp);
    fd_set(sp, FD_SCOPEPLAN_SPEC_NBIN_BANDS, masks.len() as u64);
    fd_set(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MEAS, measure as u64);
    fd_set_ptr(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_VALS, values.as_ptr().cast::<c_void>());
    fd_set_ptr(sp, FD_SCOPEPLAN_BIN_BAND_EXPR, ptr_of(group));
    let dst = fd_addr(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MASKS);
    unsafe { sift_pg_base::guard::copy_opt(masks.as_ptr(), dst.cast::<u8>(), masks.len()) };
}
pub(crate) struct BandDetailsInfo<'a> {
    pub(crate) kinds: Vec<u32>,
    pub(crate) fclauses: Vec<i32>,
    pub(crate) attnos: Vec<i32>,
    pub(crate) band_masks: &'a mut [u8],
    pub(crate) nbin_bands: usize,
    pub(crate) flags: u64,
    pub(crate) map_agg_mask: u32,
    pub(crate) bin_qual_mask: u8,
    pub(crate) bin_qual_meas: i32,
    pub(crate) bin_band_meas: i32,
    pub(crate) nlookups: i32,
}
pub(crate) fn band_details<'a>(sp: NodeOpt<'a>) -> Result<BandDetailsInfo<'a>, SiftError> {
    let sp = ptr_of(sp);
    let na = fd_get(sp, FD_SCOPEPLAN_SPEC_NAGGS) as usize;
    let nc = fd_get(sp, FD_SCOPEPLAN_SPEC_NCOLS) as usize;
    let cols = fd_ptr(sp, FD_SCOPEPLAN_SPEC_COL);
    let aggs = fd_ptr(sp, FD_SCOPEPLAN_SPEC_AGG).cast::<u8>();
    let hk = (0..nc).any(|i| arr_rw(cols, 4, i as u64, false, 1) as i64 == -3);
    let mut kinds = Vec::with_capacity(na);
    let mut fclauses = Vec::with_capacity(na);
    let mut attnos = Vec::with_capacity(na);
    for j in 0..na {
        let ag = unsafe { aggs.add(j * 424) }.cast::<PgNode>();
        kinds.push(fd_get(ag, FD_SIFTAGGCALL_KIND) as u32);
        fclauses.push(fd_get(ag, FD_SIFTAGGCALL_FCLAUSE) as i32);
        attnos.push(fd_get(ag, FD_SIFTAGGCALL_ARG_ATTNO) as i32);
    }
    let nbin_bands = fd_get(sp, FD_SCOPEPLAN_SPEC_NBIN_BANDS) as usize;
    let mask_ptr = fd_addr(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MASKS).cast::<u8>();
    // SAFETY: `sp` owns the inline `bin_band_masks` array of length at least `nbin_bands`.
    let band_masks = unsafe { sift_pg_base::guard::opt_slice_mut(mask_ptr, nbin_bands) };
    Ok(BandDetailsInfo {
        kinds,
        fclauses,
        attnos,
        band_masks,
        nbin_bands,
        flags: fd_get(sp, FD_SCOPEPLAN_SPEC_MAP_EACH)
            | (fd_get(sp, FD_SCOPEPLAN_SPEC_HAS_DIM_USAGE) << 1)
            | (fd_get(sp, FD_SCOPEPLAN_HAS_DISTINCT_AGG) << 2)
            | (u64::from(hk) << 3),
        map_agg_mask: fd_get(sp, FD_SCOPEPLAN_SPEC_MAP_AGG_MASK) as u32,
        bin_qual_mask: (fd_get(sp, FD_SCOPEPLAN_BIN_QUAL_MASK) & 0xFF) as u8,
        bin_qual_meas: fd_get(sp, FD_SCOPEPLAN_BIN_QUAL_MEAS) as i32,
        bin_band_meas: fd_get(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MEAS) as i32,
        nlookups: fd_get(sp, FD_SCOPEPLAN_SPEC_NLOOKUPS) as i32,
    })
}
pub(crate) fn simple_scope<'a>(sp: NodeOpt<'a>) -> Option<(PgRef<'a, sys::PlannerInfo>, i32)> {
    let sp = ptr_of(sp);
    let ok = fd_get(sp, FD_SCOPEPLAN_SPEC_BY_MEMBER) != 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_BY_KEY) == 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_BY_MONTH) == 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_NGROUP_DIMS) == 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_NKEY_REL_GROUPS) == 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_MAP_EACH) == 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_NLOOKUPS) == 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_GROUPED_CONST) == 0
        && fd_ptr(sp, FD_SCOPEPLAN_LEAF).is_null();
    if !ok {
        return None;
    }
    // SAFETY: `FD_SCOPEPLAN_ROOT` is a live `PlannerInfo`.
    let root = unsafe { PgRef::from_raw(fd_ptr(sp, FD_SCOPEPLAN_ROOT).cast()) }?;
    Some((root, fd_get(sp, FD_SCOPEPLAN_LAYOUT_MEMBER_COL) as i32))
}
pub(crate) fn scope_relation(sp: NodeOpt<'_>) -> Result<(), SiftError> {
    let sp_p = ptr_of(sp);
    let ix = fd_ptr(sp_p, FD_SCOPEPLAN_INDEX);
    let to = fd_ptr(sp_p, FD_SCOPEPLAN_TABLE_OPFAMILY);
    let six = fd_ptr(sp_p, FD_SCOPEPLAN_SUMMARY_INDEX);
    let ops = fd_ptr(sp_p, FD_SCOPEPLAN_OPS);
    let rid = if !ix.is_null() { fd_get(ix, FD_INDEXOPTINFO_INDEXOID) } else { scope_tbl_oid(sp)? };
    if ix.is_null() && to.is_null() && !ops.is_null() {
        let sfn = field_pointer(ops, FD_SIFTSTOREOPS_SCHEMA);
        let mut sch = [0u64; 32];
        if !sfn.is_null() && invoke::bool_u32_bool_ptr(sfn, rid, 1, sch.as_mut_ptr().cast())? != 0 {
            fd_set_ptr(sp_p, FD_SCOPEPLAN_TABLE_OPFAMILY, fd_ptr(sch.as_ptr().cast(), FD_SIFTSTORESCHEMA_ATT_OPFAMILY));
        }
    }
    let ro = pg::relation_open(rid, sift_pg_base::pg::LockMode::ACCESS_SHARE, 0)?;
    let sum = if !six.is_null() {
        pg::index_open(fd_get(six, FD_INDEXOPTINFO_INDEXOID), sift_pg_base::pg::LockMode::ACCESS_SHARE)?
    } else {
        ptr::null_mut()
    };
    fd_set_ptr(sp_p, FD_SCOPEPLAN_IREL, ro);
    fd_set_ptr(sp_p, FD_SCOPEPLAN_SUMMARY, sum);
    Ok(())
}
pub(crate) fn table_ops(sp: NodeOpt<'_>) -> Result<bool, SiftError> {
    let rid = scope_tbl_oid(sp)?;
    if !bind_ops(sp, rid, 1)? {
        return Ok(false);
    }
    let to = pg::table_open(rid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    let bound = bridge::tail::scope_readable(ptr_of(sp), to)? != 0;
    pg::table_close(to, sift_pg_base::pg::LockMode::NO_LOCK)?;
    Ok(bound)
}
pub(crate) fn scope_index(sp: NodeOpt<'_>, ix: IndexOpt<'_>) -> Result<bool, SiftError> {
    let Some(ix) = ix else {
        return Ok(false);
    };
    let pred = ix.indpred();
    if (!pred.is_empty() && !ix.pred_ok()) || ix.hypothetical() || !sift_store_ops_may_own(ix.relam(), false) {
        return Ok(false);
    }
    let ioid = u64::from(ix.indexoid());
    if !bind_ops(sp, ioid, 0)? {
        return Ok(false);
    }
    for pr in pred.iter().flatten() {
        let Some(nt) = pr.cast::<sys::NullTest>() else {
            return Ok(false);
        };
        if nt.nulltesttype() != sys::NullTestType::IS_NULL
            || nt.argisrow()
            || nt.arg().and_then(PgRef::cast::<sys::Var>).is_none()
        {
            return Ok(false);
        }
    }
    let io_a = pg::index_open(ioid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    let valid = bridge::tail::scope_readable(ptr_of(sp), io_a)? != 0;
    pg::index_close(io_a, sift_pg_base::pg::LockMode::NO_LOCK)?;
    Ok(valid)
}
pub(crate) enum BindIndexResult<'a> {
    Skip,
    PredicateRefused,
    DetachedRefused,
    Ready { base: IndexOpt<'a>, readiness: u8 },
}
pub(crate) fn bind_index<'a>(
    sp: NodeOpt<'a>,
    rl: Option<PgRef<'a, sys::RelOptInfo>>,
    ix: IndexOpt<'a>,
) -> Result<BindIndexResult<'a>, SiftError> {
    let Some(ix) = ix else {
        return Ok(BindIndexResult::Skip);
    };
    let sp_p = ptr_of(sp);
    let to = scope_tbl_oid(sp)?;
    fd_set_ptr(sp_p, FD_SCOPEPLAN_SUMMARY_INDEX, ptr::null_mut::<PgNode>());
    let sc_fl = bridge::tail::scope_flags(sp_p)?;
    if (sc_fl & 1) == 0 || ix.hypothetical() {
        return Ok(BindIndexResult::Skip);
    }
    if !ix.indpred().is_empty() && !ix.pred_ok() {
        return Ok(BindIndexResult::PredicateRefused);
    }
    let ioid = u64::from(ix.indexoid());
    let ho = pg::table_open(to, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    let oid = unsafe { pg_try_call(|| u64::from(sift_derived_plan_base_oid(ho.cast(), ix.indexoid()))) }?;
    pg::table_close(ho, sift_pg_base::pg::LockMode::NO_LOCK)?;
    if oid == 0 {
        return Ok(BindIndexResult::DetachedRefused);
    }
    let mut bs: IndexOpt<'a> = None;
    if oid != to {
        if let Some(rl) = rl {
            for cd in rl.indexlist().of::<sys::IndexOptInfo>() {
                if u64::from(cd.indexoid()) == oid && (cd.indpred().is_empty() || cd.pred_ok()) {
                    bs = Some(cd);
                    break;
                }
            }
        }
        if bs.is_none() {
            return Ok(BindIndexResult::PredicateRefused);
        }
    }
    if !bind_ops(sp, oid, u64::from(bs.is_none()))? {
        return Ok(BindIndexResult::Skip);
    }
    let bo = pg::relation_open(oid, sift_pg_base::pg::LockMode::ACCESS_SHARE, 0)?;
    let sr = if (sc_fl & 2) != 0 {
        pg::index_open(ioid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?
    } else {
        ptr::null_mut()
    };
    let st = bridge::tail::scope_readiness(sp_p, bo, sr)?;
    if !sr.is_null() {
        pg::index_close(sr, sift_pg_base::pg::LockMode::NO_LOCK)?;
    }
    pg::relation_close(bo, sift_pg_base::pg::LockMode::NO_LOCK)?;
    Ok(BindIndexResult::Ready { base: bs, readiness: st as u8 })
}
pub(crate) fn finish_scope(sp: NodeOpt<'_>, index: IndexOpt<'_>, context: IndexOpt<'_>) -> Result<bool, SiftError> {
    let sp = ptr_of(sp);
    let (index_p, context_p) = (ptr_of(index).cast::<PgNode>(), ptr_of(context).cast::<PgNode>());
    let rt = fd_ptr(sp, FD_SCOPEPLAN_ROOT);
    let lf = fd_ptr(sp, FD_SCOPEPLAN_LEAF);
    let fc = fd_ptr(sp, FD_SCOPEPLAN_FACT);
    let fid = read::relopt_relid(fc);
    let sum_ix = if !context_p.is_null() {
        if !lf.is_null() {
            crate::plan::host::invoke::ptr_ptr_ptr_u32_ptr(
                sift_agg_index_as_parent as *mut PgNode,
                rt,
                lf,
                fid,
                context_p,
            )?
        } else {
            context_p
        }
    } else {
        ptr::null_mut()
    };
    fd_set_ptr(sp, FD_SCOPEPLAN_SUMMARY_INDEX, sum_ix);
    if !context_p.is_null() && sum_ix.is_null() {
        return Ok(false);
    }
    let ix = if !index_p.is_null() && !lf.is_null() {
        crate::plan::host::invoke::ptr_ptr_ptr_u32_ptr(sift_agg_index_as_parent as *mut PgNode, rt, lf, fid, index_p)?
    } else {
        index_p
    };
    fd_set_ptr(sp, FD_SCOPEPLAN_LEAF_INDEX, index_p.cast::<c_void>());
    fd_set_ptr(sp, FD_SCOPEPLAN_INDEX, ix);
    Ok(index_p.is_null() || !ix.is_null())
}
pub(crate) fn union_column(query: Option<PgRef<'_, sys::Query>>, group: NodeOpt<'_>) -> i64 {
    let Some(query) = query else {
        return 0;
    };
    let Some(so) = query.set_operations().and_then(PgRef::cast::<sys::SetOperationStmt>) else {
        return 0;
    };
    let Some(rtr) = so.larg().and_then(PgRef::cast::<sys::RangeTblRef>) else {
        return 0;
    };
    let Some(aq) = query
        .rtable()
        .get((rtr.rtindex() as usize).wrapping_sub(1))
        .and_then(PgRef::cast::<sys::RangeTblEntry>)
        .and_then(|rte| rte.subquery())
    else {
        return 0;
    };
    let group_p = ptr_of(group);
    let lrel = fd_get(group_p, FD_SIFTSCOPELEG_REL) as u32;
    let lkey = fd_get(group_p, FD_SIFTSCOPELEG_KEY) as i16;
    let art = aq.rtable();
    for te in aq.target_list().of::<sys::TargetEntry>() {
        if let Some(v) = te.expr().and_then(PgRef::cast::<sys::Var>)
            && v.varattno() == lkey
            && let Some(vr) = art.get((v.varno() as usize).wrapping_sub(1)).and_then(PgRef::cast::<sys::RangeTblEntry>)
            && vr.relid() == lrel
        {
            return i64::from(te.resno());
        }
    }
    0
}
fn bind_ops(sp: NodeOpt<'_>, oid: u64, table: u64) -> Result<bool, SiftError> {
    let sp = ptr_of(sp);
    let ops = store_ops_for_oid(oid as u32, table != 0)?.cast_mut().cast::<PgNode>();
    fd_set_ptr(sp, FD_SCOPEPLAN_OPS, ops);
    Ok(!ops.is_null() && fd_ptr(ops, FD_SIFTSTOREOPS_SCOPE) == fd_ptr(sp, FD_SCOPEPLAN_SCOPE))
}
