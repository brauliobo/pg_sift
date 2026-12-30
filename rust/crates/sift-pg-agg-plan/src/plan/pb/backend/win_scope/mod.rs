use sift_pg_base::pg::pg_try_call;
#[cfg(feature = "host-pg")]
pub mod range_win;
#[cfg(feature = "host-pg")]
pub mod scope_summary;
use super::{bridge, u2p};
use crate::guard;
use crate::hooks::{sift_derived_plan_base_oid, sift_store_ops_for_oid, sift_store_ops_may_own};
use crate::plan::fuse::show::sift_agg_scope_const_keys;
use crate::plan::host::client::{
    arr_rw, fd_addr, fd_get, fd_set, list_length, list_ptr, node_tags, read,
};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer, list_node};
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
use crate::plan::scope::periods::sift_agg_scope_period_col;
use crate::plan::scope::plan_path::sift_agg_scope_index_col;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::{HostIndexOptInfo, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub fn is_marker(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() || node_tags(n, false).1 != 10 {
        return Ok(false);
    }
    let args = fd_ptr(n, FD_FUNCEXPR_ARGS);
    let fid = fd_get(n, FD_FUNCEXPR_FUNCID);
    if list_length(args.cast()) != 4 {
        return Ok(false);
    }
    let fa = pg::function_info(fid)?;
    if fa.name.is_null() || unsafe { CStr::from_ptr(fa.name.cast()) }.to_bytes() != b"in_scope" {
        return Ok(false);
    }
    let ns = pg::namespace(c"sift".as_ptr().cast_mut().cast())?;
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
            if is_marker(n.cast())? {
                hit = true;
                return Ok(());
            }
            hit = pg::walk_expr(
                n.cast(),
                holds_marker_walk as *mut sift_abi::PgNode,
                ptr::null_mut(),
            )? != 0;
            Ok(())
        });
        if rc != SiftStatus::Ok {
            *st = rc;
            return true;
        }
        hit
    }
}
pub fn scope_tbl_oid(sp: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let rt = fd_ptr(sp, FD_SCOPEPLAN_ROOT);
    let lf = fd_ptr(sp, FD_SCOPEPLAN_LEAF);
    let fc = fd_ptr(sp, FD_SCOPEPLAN_FACT);
    let relid = fd_get(if !lf.is_null() { lf } else { fc }, FD_RELOPTINFO_RELID);
    let ra = pg::planner_rte(rt.cast(), relid)?;
    Ok(fd_get(ra.cast_const().cast(), FD_RANGETBLENTRY_RELID))
}
pub fn collect_legs_buf(
    ix: *mut sift_abi::PgNode,
    out: *mut u64,
    cnt: &mut i64,
) -> Result<bool, SiftError> {
    let ss = unsafe { pg_try_call(|| (sift_scope_specs(ix.cast())).cast::<sift_abi::PgNode>()) }?;
    if ss.is_null() {
        return Ok(false);
    }
    let nsp = fd_get(ss, FD_SIFTSCOPESPECS_N) as i64;
    let mut leg_buf = [0u64; 32]; // 2 * SiftScopeLeg (each <= 128 bytes)
    for o in 0..nsp {
        let n = unsafe {
            pg_try_call(|| sift_scope_legs(ix.cast(), o as i32, leg_buf.as_mut_ptr().cast()) as i64)
        }?;
        for l in 0..n {
            if *cnt >= 64 {
                break;
            }
            let lg = unsafe { leg_buf.as_mut_ptr().cast::<u8>().add((l as usize) * 48) }
                .cast::<sift_abi::PgNode>();
            let rel = fd_get(lg, FD_SIFTSCOPELEG_REL);
            let vrel = fd_get(lg, FD_SIFTSCOPELEG_VIA_REL);
            let key = fd_get(lg, FD_SIFTSCOPELEG_KEY);
            let c = *cnt as usize;
            unsafe {
                *out.add(c * 3) = rel;
                *out.add(c * 3 + 1) = vrel;
                *out.add(c * 3 + 2) = key;
            }
            *cnt += 1;
        }
    }
    Ok(true)
}
pub(crate) fn scope_clause(
    sp: *mut sift_abi::PgNode,
    clause: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    let me = fd_get(sp, FD_SCOPEPLAN_SPEC_MAP_EACH);
    let bqm = fd_get(sp, FD_SCOPEPLAN_BIN_QUAL_MEAS);
    let mask = fd_get(sp, FD_SCOPEPLAN_BIN_QUAL_MASK);
    let (mut m, mut bm): (c_int, c_int) = (0, 0);
    if me != 0
        || crate::plan::host::invoke::bool_ptr_ptr_ptr_ptr(
            sift_agg_scope_bin_filter as *mut sift_abi::PgNode,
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
    fd_set(
        sp,
        FD_SCOPEPLAN_BIN_QUAL_MASK,
        (mask as i64 & i64::from(bm)) as u64,
    );
    Ok(true)
}
pub(crate) struct BandExprInfo {
    pub(crate) args: *mut sift_abi::PgNode,
    pub(crate) defresult: *mut sift_abi::PgNode,
    pub(crate) map_mode: bool,
    pub(crate) casetype: u32,
    pub(crate) casecollid: u32,
}
pub(crate) fn band_expr(
    sp: *mut sift_abi::PgNode,
    group: *mut sift_abi::PgNode,
) -> Option<BandExprInfo> {
    let br = pg::ast_strip_relabel(group);
    let nbb = fd_get(sp, FD_SCOPEPLAN_SPEC_NBIN_BANDS);
    let me = fd_get(sp, FD_SCOPEPLAN_SPEC_MAP_EACH);
    if nbb == 0 && !br.is_null() && node_tags(br, false).1 == 30 {
        let arg = fd_get(br, FD_CASEEXPR_ARG);
        let args = fd_ptr(br, FD_CASEEXPR_ARGS);
        if arg == 0 && !args.is_null() {
            return Some(BandExprInfo {
                args,
                defresult: fd_ptr(br, FD_CASEEXPR_DEFRESULT),
                map_mode: me != 0,
                casetype: fd_get(br, FD_CASEEXPR_CASETYPE) as u32,
                casecollid: fd_get(br, FD_CASEEXPR_CASECOLLID) as u32,
            });
        }
    }
    None
}
pub(crate) fn band_equal(
    left: *mut sift_abi::PgNode,
    right: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    let l1 = pg::list1(left)?;
    Ok(unsafe {
        pg_try_call(|| u64::from(sift_agg_scope_const_lists_equal(l1.cast(), right.cast())))
    }? != 0)
}
pub(crate) fn band_filter(
    sp: *mut sift_abi::PgNode,
    clause: *mut sift_abi::PgNode,
    map_mode: bool,
) -> Result<Option<(*mut sift_abi::PgNode, i32, u8)>, sift_host::SiftError> {
    let ex = fd_ptr(clause, FD_CASEWHEN_EXPR);
    let res = fd_ptr(clause, FD_CASEWHEN_RESULT);
    let (mut pm, mut m): (c_int, c_int) = (0, -1);
    let ok = !res.is_null()
        && node_tags(res, false).1 == 7
        && if map_mode {
            crate::plan::host::invoke::bool_ptr_ptr_ptr(
                sift_agg_scope_map_bin_filter as *mut sift_abi::PgNode,
                sp,
                ex,
                (&raw mut pm).cast(),
            )? != 0
        } else {
            crate::plan::host::invoke::bool_ptr_ptr_ptr_ptr(
                sift_agg_scope_bin_filter as *mut sift_abi::PgNode,
                sp,
                ex,
                (&raw mut m).cast(),
                (&raw mut pm).cast(),
            )? != 0
        };
    Ok(ok.then_some((res, m, pm as u8)))
}
pub(crate) fn set_bands(
    sp: *mut sift_abi::PgNode,
    values: *mut PgList,
    group: *mut sift_abi::PgNode,
    masks: &[u8],
    measure: i64,
) {
    fd_set(sp, FD_SCOPEPLAN_SPEC_NBIN_BANDS, masks.len() as u64);
    fd_set(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MEAS, measure as u64);
    fd_set_ptr(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_VALS, values.cast::<c_void>());
    fd_set_ptr(sp, FD_SCOPEPLAN_BIN_BAND_EXPR, group);
    let dst = fd_addr(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MASKS);
    unsafe { sift_pg_base::guard::copy_opt(masks.as_ptr(), dst.cast::<u8>(), masks.len()) };
}
pub(crate) struct BandDetailsInfo {
    pub(crate) kinds: *mut sift_abi::PgNode,
    pub(crate) fclauses: *mut PgList,
    pub(crate) attnos: *mut sift_abi::PgNode,
    pub(crate) band_masks: *mut sift_abi::PgNode,
    pub(crate) nbin_bands: usize,
    pub(crate) na: usize,
    pub(crate) flags: u64,
    pub(crate) map_agg_mask: u32,
    pub(crate) bin_qual_mask: u8,
    pub(crate) bin_qual_meas: i32,
    pub(crate) bin_band_meas: i32,
    pub(crate) nlookups: i32,
}
pub(crate) fn band_details(
    sp: *mut sift_abi::PgNode,
) -> Result<BandDetailsInfo, sift_host::SiftError> {
    let na = fd_get(sp, FD_SCOPEPLAN_SPEC_NAGGS) as usize;
    let nc = fd_get(sp, FD_SCOPEPLAN_SPEC_NCOLS) as usize;
    let cols = fd_ptr(sp, FD_SCOPEPLAN_SPEC_COL);
    let aggs = fd_ptr(sp, FD_SCOPEPLAN_SPEC_AGG).cast::<u8>();
    let hk = (0..nc).any(|i| arr_rw(cols, 4, i as u64, false, 1) as i64 == -3);
    let ks = pg::alloc((na.max(1) * 4) as u64)?;
    let fs = pg::alloc((na.max(1) * 4) as u64)?;
    let as_ = pg::alloc((na.max(1) * 4) as u64)?;
    for j in 0..na {
        let ag = unsafe { aggs.add(j * 424) }.cast::<sift_abi::PgNode>();
        arr_rw(ks, 4, j as u64, true, fd_get(ag, FD_SIFTAGGCALL_KIND));
        arr_rw(fs, 4, j as u64, true, fd_get(ag, FD_SIFTAGGCALL_FCLAUSE));
        arr_rw(as_, 4, j as u64, true, fd_get(ag, FD_SIFTAGGCALL_ARG_ATTNO));
    }
    Ok(BandDetailsInfo {
        kinds: ks,
        fclauses: fs.cast(),
        attnos: as_,
        band_masks: fd_addr(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MASKS),
        nbin_bands: fd_get(sp, FD_SCOPEPLAN_SPEC_NBIN_BANDS) as usize,
        na,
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
pub(crate) fn simple_scope(sp: *mut sift_abi::PgNode) -> Option<(*mut sift_abi::PgNode, i32)> {
    let ok = fd_get(sp, FD_SCOPEPLAN_SPEC_BY_MEMBER) != 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_BY_KEY) == 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_BY_MONTH) == 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_NGROUP_DIMS) == 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_NKEY_REL_GROUPS) == 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_MAP_EACH) == 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_NLOOKUPS) == 0
        && fd_get(sp, FD_SCOPEPLAN_SPEC_GROUPED_CONST) == 0
        && fd_ptr(sp, FD_SCOPEPLAN_LEAF).is_null();
    ok.then(|| {
        (
            fd_ptr(sp, FD_SCOPEPLAN_ROOT),
            fd_get(sp, FD_SCOPEPLAN_LAYOUT_MEMBER_COL) as i32,
        )
    })
}
pub(crate) fn scope_relation(sp: *mut sift_abi::PgNode) -> Result<(), sift_host::SiftError> {
    let ix = fd_ptr(sp, FD_SCOPEPLAN_INDEX);
    let to = fd_ptr(sp, FD_SCOPEPLAN_TABLE_OPFAMILY);
    let six = fd_ptr(sp, FD_SCOPEPLAN_SUMMARY_INDEX);
    let ops = fd_ptr(sp, FD_SCOPEPLAN_OPS);
    let rid = if !ix.is_null() {
        fd_get(ix, FD_INDEXOPTINFO_INDEXOID)
    } else {
        scope_tbl_oid(sp)?
    };
    if ix.is_null() && to.is_null() && !ops.is_null() {
        let sfn = field_pointer(ops, FD_SIFTSTOREOPS_SCHEMA);
        let mut sch = [0u64; 32];
        if !sfn.is_null() && invoke::bool_u32_bool_ptr(sfn, rid, 1, sch.as_mut_ptr().cast())? != 0 {
            fd_set_ptr(
                sp,
                FD_SCOPEPLAN_TABLE_OPFAMILY,
                fd_ptr(sch.as_ptr().cast(), FD_SIFTSTORESCHEMA_ATT_OPFAMILY),
            );
        }
    }
    let ro = pg::relation_open(rid, sift_pg_base::pg::LockMode::ACCESS_SHARE, 0)?;
    let sum = if !six.is_null() {
        pg::index_open(
            fd_get(six, FD_INDEXOPTINFO_INDEXOID),
            sift_pg_base::pg::LockMode::ACCESS_SHARE,
        )?
    } else {
        ptr::null_mut()
    };
    fd_set_ptr(sp, FD_SCOPEPLAN_IREL, ro);
    fd_set_ptr(sp, FD_SCOPEPLAN_SUMMARY, sum);
    Ok(())
}
pub(crate) fn table_ops(sp: *mut sift_abi::PgNode) -> Result<bool, sift_host::SiftError> {
    let rid = scope_tbl_oid(sp)?;
    if !bind_ops(sp, rid, 1)? {
        return Ok(false);
    }
    let to = pg::table_open(rid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    let bound = bridge::tail::scope_readable(sp, to)? != 0;
    pg::table_close(to, sift_pg_base::pg::LockMode::NO_LOCK)?;
    Ok(bound)
}
pub(crate) fn scope_index(
    sp: *mut sift_abi::PgNode,
    ix: *mut HostIndexOptInfo,
) -> Result<bool, sift_host::SiftError> {
    let pred = fd_ptr(ix.cast(), FD_INDEXOPTINFO_INDPRED);
    let pok = fd_get(ix.cast(), FD_INDEXOPTINFO_PREDOK);
    let hyp = fd_get(ix.cast(), FD_INDEXOPTINFO_HYPOTHETICAL);
    let am = fd_get(ix.cast(), FD_INDEXOPTINFO_RELAM);
    let ioid = fd_get(ix.cast(), FD_INDEXOPTINFO_INDEXOID);
    if (!pred.is_null() && pok == 0) || hyp != 0 || !sift_store_ops_may_own(am as u32, false) {
        return Ok(false);
    }
    if !bind_ops(sp, ioid, 0)? {
        return Ok(false);
    }
    for pr in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(pred.cast()) } {
        if node_tags(pr, false).1 != 11
            || fd_get(pr, FD_NULLTEST_NULLTESTTYPE) != 0
            || fd_get(pr, FD_NULLTEST_ARGISROW) != 0
            || node_tags(field_pointer(pr, FD_NULLTEST_ARG), false).1 != 6
        {
            return Ok(false);
        }
    }
    let io_a = pg::index_open(ioid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    let valid = bridge::tail::scope_readable(sp, io_a)? != 0;
    pg::index_close(io_a, sift_pg_base::pg::LockMode::NO_LOCK)?;
    Ok(valid)
}
pub(crate) enum BindIndexResult {
    Skip,
    PredicateRefused,
    DetachedRefused,
    Ready {
        base: *mut sift_abi::PgNode,
        readiness: u8,
    },
}
pub(crate) fn bind_index(
    sp: *mut sift_abi::PgNode,
    rl: *mut sift_abi::PgNode,
    ix: *mut HostIndexOptInfo,
) -> Result<BindIndexResult, sift_host::SiftError> {
    let ix = ix.cast::<sift_abi::PgNode>();
    let to = scope_tbl_oid(sp)?;
    fd_set_ptr(
        sp,
        FD_SCOPEPLAN_SUMMARY_INDEX,
        ptr::null_mut::<sift_abi::PgNode>(),
    );
    let sc_fl = bridge::tail::scope_flags(sp)?;
    let pred = fd_get(ix, FD_INDEXOPTINFO_INDPRED);
    let pok = fd_get(ix, FD_INDEXOPTINFO_PREDOK);
    let hyp = fd_get(ix, FD_INDEXOPTINFO_HYPOTHETICAL);
    let ioid = fd_get(ix, FD_INDEXOPTINFO_INDEXOID);
    if (sc_fl & 1) == 0 || hyp != 0 {
        return Ok(BindIndexResult::Skip);
    }
    if pred != 0 && pok == 0 {
        return Ok(BindIndexResult::PredicateRefused);
    }
    let ho = pg::table_open(to, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    let oid =
        unsafe { pg_try_call(|| u64::from(sift_derived_plan_base_oid(ho.cast(), ioid as u32))) }?;
    pg::table_close(ho, sift_pg_base::pg::LockMode::NO_LOCK)?;
    if oid == 0 {
        return Ok(BindIndexResult::DetachedRefused);
    }
    let mut bs = ptr::null_mut();
    if oid != to {
        let il = field_pointer(rl, FD_RELOPTINFO_INDEXLIST);
        for cd in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(il.cast()) } {
            let coid = fd_get(cd, FD_INDEXOPTINFO_INDEXOID);
            let cpr = fd_get(cd, FD_INDEXOPTINFO_INDPRED);
            let cpk = fd_get(cd, FD_INDEXOPTINFO_PREDOK);
            if coid == oid && (cpr == 0 || cpk != 0) {
                bs = cd;
                break;
            }
        }
        if bs.is_null() {
            return Ok(BindIndexResult::PredicateRefused);
        }
    }
    if !bind_ops(sp, oid, u64::from(bs.is_null()))? {
        return Ok(BindIndexResult::Skip);
    }
    let bo = pg::relation_open(oid, sift_pg_base::pg::LockMode::ACCESS_SHARE, 0)?;
    let sr = if (sc_fl & 2) != 0 {
        pg::index_open(ioid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?
    } else {
        ptr::null_mut()
    };
    let st = bridge::tail::scope_readiness(sp, bo, sr)?;
    if !sr.is_null() {
        pg::index_close(sr, sift_pg_base::pg::LockMode::NO_LOCK)?;
    }
    pg::relation_close(bo, sift_pg_base::pg::LockMode::NO_LOCK)?;
    Ok(BindIndexResult::Ready {
        base: bs,
        readiness: st as u8,
    })
}
pub(crate) fn finish_scope(
    sp: *mut sift_abi::PgNode,
    index: *mut HostIndexOptInfo,
    context: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    let rt = fd_ptr(sp, FD_SCOPEPLAN_ROOT);
    let lf = fd_ptr(sp, FD_SCOPEPLAN_LEAF);
    let fc = fd_ptr(sp, FD_SCOPEPLAN_FACT);
    let fid = read::relopt_relid(fc);
    let sum_ix = if !context.is_null() {
        if !lf.is_null() {
            crate::plan::host::invoke::ptr_ptr_ptr_u32_ptr(
                sift_agg_index_as_parent as *mut sift_abi::PgNode,
                rt,
                lf,
                fid,
                context,
            )?
        } else {
            context
        }
    } else {
        ptr::null_mut()
    };
    fd_set_ptr(sp, FD_SCOPEPLAN_SUMMARY_INDEX, sum_ix);
    if !context.is_null() && sum_ix.is_null() {
        return Ok(false);
    }
    let ix = if !index.is_null() && !lf.is_null() {
        crate::plan::host::invoke::ptr_ptr_ptr_u32_ptr(
            sift_agg_index_as_parent as *mut sift_abi::PgNode,
            rt,
            lf,
            fid,
            index.cast(),
        )?
    } else {
        index.cast()
    };
    fd_set_ptr(sp, FD_SCOPEPLAN_LEAF_INDEX, index.cast::<c_void>());
    fd_set_ptr(sp, FD_SCOPEPLAN_INDEX, ix);
    Ok(index.is_null() || !ix.is_null())
}
pub(crate) fn union_column(query: *mut sift_abi::PgNode, group: *mut sift_abi::PgNode) -> i64 {
    let so = fd_ptr(query, FD_QUERY_SETOPERATIONS);
    let rtb = fd_ptr(query, FD_QUERY_RTABLE);
    let rti = fd_get(
        field_pointer(so, FD_SETOPERATIONSTMT_LARG),
        FD_RANGETBLREF_RTINDEX,
    );
    let aq = field_pointer(
        list_node(rtb.cast(), rti as i64 - 1).cast(),
        FD_RANGETBLENTRY_SUBQUERY,
    );
    let tl = fd_ptr(aq, FD_QUERY_TARGETLIST);
    let art = fd_ptr(aq, FD_QUERY_RTABLE);
    let lrel = fd_get(group, FD_SIFTSCOPELEG_REL);
    let lkey = fd_get(group, FD_SIFTSCOPELEG_KEY);
    for te in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(tl.cast()) } {
        let ex = read::tle_expr(te).cast::<c_void>();
        if node_tags(ex.cast_const().cast(), false).1 == 6 && read::var_attno(ex) == lkey {
            let vr = list_node(art.cast(), read::var_no(ex) as i64 - 1);
            if read::rte_relid(vr) == lrel {
                return read::tle_resno(te) as i64;
            }
        }
    }
    0
}
fn bind_ops(sp: *mut sift_abi::PgNode, oid: u64, table: u64) -> Result<bool, SiftError> {
    let ops = unsafe {
        pg_try_call(|| {
            (sift_store_ops_for_oid((oid) as u32, (table) != 0))
                .cast_mut()
                .cast::<sift_abi::PgNode>()
        })
    }?;
    fd_set_ptr(sp, FD_SCOPEPLAN_OPS, ops);
    Ok(!ops.is_null() && fd_ptr(ops, FD_SIFTSTOREOPS_SCOPE) == fd_ptr(sp, FD_SCOPEPLAN_SCOPE))
}
