#[cfg(feature = "host-pg")]
pub mod range_win;
#[cfg(feature = "host-pg")]
pub mod scope_summary;
use super::{bridge, p2u, u2p};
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
    let ss = invoke::ptr_ptr(sift_scope_specs as *mut sift_abi::PgNode, ix)?;
    if ss.is_null() {
        return Ok(false);
    }
    let nsp = fd_get(ss, FD_SIFTSCOPESPECS_N) as i64;
    let mut leg_buf = [0u64; 32]; // 2 * SiftScopeLeg (each <= 128 bytes)
    for o in 0..nsp {
        let n = invoke::int_ptr_u32_ptr(
            sift_scope_legs as *mut sift_abi::PgNode,
            ix,
            o as u64,
            leg_buf.as_mut_ptr().cast(),
        )? as i64;
        for l in 0..n {
            if *cnt >= 64 {
                break;
            }
            let lg = (p2u(leg_buf.as_ptr()) + (l as u64) * 48) as usize as *mut sift_abi::PgNode;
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
#[derive(Default)]
pub(crate) struct ScopeClause {
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) clause: *mut sift_abi::PgNode,
    pub(crate) flags: u64,
}
impl ScopeClause {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        let me = fd_get(sp, FD_SCOPEPLAN_SPEC_MAP_EACH);
        let bqm = fd_get(sp, FD_SCOPEPLAN_BIN_QUAL_MEAS);
        let mask = fd_get(sp, FD_SCOPEPLAN_BIN_QUAL_MASK);
        let (mut m, mut bm): (c_int, c_int) = (0, 0);
        if me != 0
            || invoke::bool_ptr_ptr_ptr_ptr(
                sift_agg_scope_bin_filter as *mut sift_abi::PgNode,
                sp,
                a.clause,
                (&raw mut m).cast(),
                (&raw mut bm).cast(),
            )? == 0
            || ((bqm as i64) >= 0 && bqm as i64 != i64::from(m))
        {
            a.flags = 0;
            return Ok(());
        }
        fd_set(sp, FD_SCOPEPLAN_BIN_QUAL_MEAS, i64::from(m) as u64);
        fd_set(
            sp,
            FD_SCOPEPLAN_BIN_QUAL_MASK,
            (mask as i64 & i64::from(bm)) as u64,
        );
        a.flags = 1;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct BandExpr {
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) group: *mut sift_abi::PgNode,
    pub(crate) found: u64,
    pub(crate) flags: u64,
    pub(crate) value: u64,
}
impl BandExpr {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        let br = pg::ast_strip_relabel(a.group);
        let nbb = fd_get(sp, FD_SCOPEPLAN_SPEC_NBIN_BANDS);
        let me = fd_get(sp, FD_SCOPEPLAN_SPEC_MAP_EACH);
        if nbb == 0 && !br.is_null() && node_tags(br, false).1 == 30 {
            let arg = fd_get(br, FD_CASEEXPR_ARG);
            let args = fd_ptr(br, FD_CASEEXPR_ARGS);
            let def = fd_ptr(br, FD_CASEEXPR_DEFRESULT);
            let ct = fd_get(br, FD_CASEEXPR_CASETYPE);
            let cc = fd_get(br, FD_CASEEXPR_CASECOLLID);
            if arg == 0 && !args.is_null() {
                *a = Self {
                    plan: args,
                    group: def,
                    found: 1 | (me << 1),
                    flags: ct,
                    value: cc,
                };
                return Ok(());
            }
        }
        *a = Default::default();
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct BandEqual {
    pub(crate) left: *mut sift_abi::PgNode,
    pub(crate) right: *mut sift_abi::PgNode,
    pub(crate) equal: u64,
}
impl BandEqual {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let l1 = pg::list1(a.left)?;
        a.equal = invoke::bool_ptr_ptr(
            sift_agg_scope_const_lists_equal as *mut sift_abi::PgNode,
            l1,
            a.right,
        )?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct BandFilter {
    pub(crate) measure: i64,
    pub(crate) position: i64,
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) clause: *mut sift_abi::PgNode,
    pub(crate) accepted: u64,
    pub(crate) mode: u64,
}
impl BandFilter {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        let ex = fd_ptr(a.clause, FD_CASEWHEN_EXPR);
        let res = fd_ptr(a.clause, FD_CASEWHEN_RESULT);
        let (mut pm, mut m): (c_int, c_int) = (0, -1);
        let ok = !res.is_null()
            && node_tags(res, false).1 == 7
            && if a.mode != 0 {
                invoke::bool_ptr_ptr_ptr(
                    sift_agg_scope_map_bin_filter as *mut sift_abi::PgNode,
                    sp,
                    ex,
                    (&raw mut pm).cast(),
                )? != 0
            } else {
                invoke::bool_ptr_ptr_ptr_ptr(
                    sift_agg_scope_bin_filter as *mut sift_abi::PgNode,
                    sp,
                    ex,
                    (&raw mut m).cast(),
                    (&raw mut pm).cast(),
                )? != 0
            };
        *a = if ok {
            Self {
                plan: res,
                accepted: 1,
                measure: i64::from(m),
                position: i64::from(pm),
                ..Default::default()
            }
        } else {
            Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct SetBands {
    pub(crate) count: i64,
    pub(crate) measure: i64,
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) values: *mut PgList,
    pub(crate) group: *mut sift_abi::PgNode,
    pub(crate) masks: *mut sift_abi::PgNode,
}
impl SetBands {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        fd_set(sp, FD_SCOPEPLAN_SPEC_NBIN_BANDS, a.count as u64);
        fd_set(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MEAS, a.measure as u64);
        fd_set_ptr(
            sp,
            FD_SCOPEPLAN_SPEC_BIN_BAND_VALS,
            a.values.cast::<c_void>(),
        );
        fd_set_ptr(sp, FD_SCOPEPLAN_BIN_BAND_EXPR, a.group);
        let dst = fd_addr(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MASKS);
        unsafe {
            ptr::copy_nonoverlapping(a.masks.cast::<u8>(), dst.cast::<u8>(), a.count as usize)
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct BandDetails {
    pub(crate) measure: i64,
    pub(crate) band: i64,
    pub(crate) limit: i64,
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) values: *mut PgList,
    pub(crate) group: *mut sift_abi::PgNode,
    pub(crate) filters: *mut sift_abi::PgNode,
    pub(crate) flags: u64,
    pub(crate) columns: u64,
    pub(crate) bands: u64,
    pub(crate) masks: u64,
    pub(crate) keys: u64,
}
impl BandDetails {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        let na = fd_get(sp, FD_SCOPEPLAN_SPEC_NAGGS);
        let nc = fd_get(sp, FD_SCOPEPLAN_SPEC_NCOLS);
        let nbb = fd_get(sp, FD_SCOPEPLAN_SPEC_NBIN_BANDS);
        let me = fd_get(sp, FD_SCOPEPLAN_SPEC_MAP_EACH);
        let hdu = fd_get(sp, FD_SCOPEPLAN_SPEC_HAS_DIM_USAGE);
        let hda = fd_get(sp, FD_SCOPEPLAN_HAS_DISTINCT_AGG);
        let mam = fd_get(sp, FD_SCOPEPLAN_SPEC_MAP_AGG_MASK);
        let bqm = fd_get(sp, FD_SCOPEPLAN_BIN_QUAL_MASK);
        let qm = fd_get(sp, FD_SCOPEPLAN_BIN_QUAL_MEAS);
        let bbm = fd_get(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MEAS);
        let nl = fd_get(sp, FD_SCOPEPLAN_SPEC_NLOOKUPS);
        let cols = fd_ptr(sp, FD_SCOPEPLAN_SPEC_COL);
        let aggs = fd_get(sp, FD_SCOPEPLAN_SPEC_AGG);
        let mut hk = false;
        for i in 0..nc as usize {
            if arr_rw(cols, 4, i as u64, false, 1) as i64 == -3 {
                hk = true;
            }
        }
        let nau = na as usize;
        let ks = pg::alloc((nau.max(1) * 4) as u64)?;
        let fs = pg::alloc((nau.max(1) * 4) as u64)?;
        let as_ = pg::alloc((nau.max(1) * 4) as u64)?;
        for j in 0..nau {
            let ag = (aggs + (j as u64) * 424) as usize as *mut sift_abi::PgNode;
            let k = fd_get(ag, FD_SIFTAGGCALL_KIND);
            let f = fd_get(ag, FD_SIFTAGGCALL_FCLAUSE);
            let att = fd_get(ag, FD_SIFTAGGCALL_ARG_ATTNO);
            arr_rw(ks, 4, j as u64, true, k);
            arr_rw(fs, 4, j as u64, true, f);
            arr_rw(as_, 4, j as u64, true, att);
        }
        *a = Self {
            plan: ks,
            values: fs.cast(),
            group: as_,
            filters: fd_addr(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MASKS),
            flags: nbb,
            columns: na,
            bands: me | (hdu << 1) | (hda << 2) | (u64::from(hk) << 3),
            masks: mam,
            keys: bqm & 0xFF,
            measure: qm as i64,
            band: bbm as i64,
            limit: nl as i64,
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct SimpleScope {
    pub(crate) count: i64,
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) valid: u64,
}
impl SimpleScope {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        let bm = fd_get(sp, FD_SCOPEPLAN_SPEC_BY_MEMBER);
        let bk = fd_get(sp, FD_SCOPEPLAN_SPEC_BY_KEY);
        let bmo = fd_get(sp, FD_SCOPEPLAN_SPEC_BY_MONTH);
        let ngd = fd_get(sp, FD_SCOPEPLAN_SPEC_NGROUP_DIMS);
        let nkr = fd_get(sp, FD_SCOPEPLAN_SPEC_NKEY_REL_GROUPS);
        let me = fd_get(sp, FD_SCOPEPLAN_SPEC_MAP_EACH);
        let nl = fd_get(sp, FD_SCOPEPLAN_SPEC_NLOOKUPS);
        let gc = fd_get(sp, FD_SCOPEPLAN_SPEC_GROUPED_CONST);
        let lf = fd_ptr(sp, FD_SCOPEPLAN_LEAF);
        let rt = fd_ptr(sp, FD_SCOPEPLAN_ROOT);
        let mc = fd_get(sp, FD_SCOPEPLAN_LAYOUT_MEMBER_COL);
        *a = if bm != 0
            && bk == 0
            && bmo == 0
            && ngd == 0
            && nkr == 0
            && me == 0
            && nl == 0
            && gc == 0
            && lf.is_null()
        {
            Self {
                plan: rt,
                valid: 1,
                count: mc as i64,
            }
        } else {
            Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ScopeRelation {
    pub(crate) plan: *mut sift_abi::PgNode,
}
impl ScopeRelation {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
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
            if !sfn.is_null()
                && invoke::bool_u32_bool_ptr(sfn, rid, 1, sch.as_mut_ptr().cast())? != 0
            {
                fd_set_ptr(
                    sp,
                    FD_SCOPEPLAN_TABLE_OPFAMILY,
                    fd_ptr(sch.as_ptr().cast(), FD_SIFTSTORESCHEMA_ATT_OPFAMILY),
                );
            }
        }
        let ro = pg::relation_open(rid, sift_pg_base::pg::LockMode::ACCESS_SHARE, 0)?;
        let sum = if !six.is_null() {
            let io_a = pg::index_open(
                fd_get(six, FD_INDEXOPTINFO_INDEXOID),
                sift_pg_base::pg::LockMode::ACCESS_SHARE,
            )?;
            io_a
        } else {
            ptr::null_mut()
        };
        fd_set_ptr(sp, FD_SCOPEPLAN_IREL, ro);
        fd_set_ptr(sp, FD_SCOPEPLAN_SUMMARY, sum);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct TableOps {
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) bound: u64,
}
impl TableOps {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        let rid = scope_tbl_oid(sp)?;
        if !bind_ops(sp, rid, 1)? {
            a.bound = 0;
            return Ok(());
        }
        let to = pg::table_open(rid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        a.bound = bridge::tail::scope_readable(sp, to)?;
        pg::table_close(to, sift_pg_base::pg::LockMode::NO_LOCK)?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ScopeIndex {
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) index: *mut HostIndexOptInfo,
    pub(crate) valid: u64,
}
impl ScopeIndex {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        let ix = a.index;
        let pred = fd_ptr(ix.cast(), FD_INDEXOPTINFO_INDPRED);
        let pok = fd_get(ix.cast(), FD_INDEXOPTINFO_PREDOK);
        let hyp = fd_get(ix.cast(), FD_INDEXOPTINFO_HYPOTHETICAL);
        let am = fd_get(ix.cast(), FD_INDEXOPTINFO_RELAM);
        let ioid = fd_get(ix.cast(), FD_INDEXOPTINFO_INDEXOID);
        if (!pred.is_null() && pok == 0) || hyp != 0 || !sift_store_ops_may_own(am as u32, false) {
            a.valid = 0;
            return Ok(());
        }
        if !bind_ops(sp, ioid, 0)? {
            a.valid = 0;
            return Ok(());
        }
        for i in 0..list_length(pred.cast()) as i64 {
            let pr = list_node(pred.cast(), i).cast();
            if node_tags(pr, false).1 != 11
                || fd_get(pr, FD_NULLTEST_NULLTESTTYPE) != 0
                || fd_get(pr, FD_NULLTEST_ARGISROW) != 0
                || node_tags(field_pointer(pr, FD_NULLTEST_ARG), false).1 != 6
            {
                a.valid = 0;
                return Ok(());
            }
        }
        let io_a = pg::index_open(ioid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        a.valid = bridge::tail::scope_readable(sp, io_a)?;
        pg::index_close(io_a, sift_pg_base::pg::LockMode::NO_LOCK)?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct BindIndex {
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) relation: *mut sift_abi::PgNode,
    pub(crate) index: *mut HostIndexOptInfo,
    pub(crate) status: u64,
    pub(crate) flags: u64,
}
impl BindIndex {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        let [rl, ix] = [a.relation, a.index.cast()];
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
            a.status = 0;
            return Ok(());
        }
        if pred != 0 && pok == 0 {
            a.status = 1;
            return Ok(());
        }
        let ho = pg::table_open(to, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        let oid = invoke::u32_ptr_int(
            sift_derived_plan_base_oid as *mut sift_abi::PgNode,
            ho,
            ioid,
        )?;
        pg::table_close(ho, sift_pg_base::pg::LockMode::NO_LOCK)?;
        if oid == 0 {
            a.status = 2;
            return Ok(());
        }
        let mut bs = ptr::null_mut();
        if oid != to {
            let il = field_pointer(rl, FD_RELOPTINFO_INDEXLIST);
            for i in 0..list_length(il.cast()) as i64 {
                let cd = list_node(il.cast(), i).cast();
                let coid = fd_get(cd, FD_INDEXOPTINFO_INDEXOID);
                let cpr = fd_get(cd, FD_INDEXOPTINFO_INDPRED);
                let cpk = fd_get(cd, FD_INDEXOPTINFO_PREDOK);
                if coid == oid && (cpr == 0 || cpk != 0) {
                    bs = cd;
                    break;
                }
            }
            if bs.is_null() {
                a.status = 1;
                return Ok(());
            }
        }
        if !bind_ops(sp, oid, u64::from(bs.is_null()))? {
            a.status = 0;
            return Ok(());
        }
        let bo = pg::relation_open(oid, sift_pg_base::pg::LockMode::ACCESS_SHARE, 0)?;
        let sr = if (sc_fl & 2) != 0 {
            let so = pg::index_open(ioid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
            so
        } else {
            ptr::null_mut()
        };
        let st = bridge::tail::scope_readiness(sp, bo, sr)?;
        if !sr.is_null() {
            pg::index_close(sr, sift_pg_base::pg::LockMode::NO_LOCK)?;
        }
        pg::relation_close(bo, sift_pg_base::pg::LockMode::NO_LOCK)?;
        *a = Self {
            plan: bs,
            status: 3,
            flags: st,
            ..Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct FinishScope {
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) index: *mut HostIndexOptInfo,
    pub(crate) context: *mut sift_abi::PgNode,
    pub(crate) valid: u64,
}
impl FinishScope {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        let rt = fd_ptr(sp, FD_SCOPEPLAN_ROOT);
        let lf = fd_ptr(sp, FD_SCOPEPLAN_LEAF);
        let fc = fd_ptr(sp, FD_SCOPEPLAN_FACT);
        let fid = read::relopt_relid(fc);
        let sum_ix = if !a.context.is_null() {
            if !lf.is_null() {
                invoke::ptr_ptr_ptr_u32_ptr(
                    sift_agg_index_as_parent as *mut sift_abi::PgNode,
                    rt,
                    lf,
                    fid,
                    a.context,
                )?
            } else {
                a.context
            }
        } else {
            ptr::null_mut::<sift_abi::PgNode>().cast()
        };
        fd_set_ptr(sp, FD_SCOPEPLAN_SUMMARY_INDEX, sum_ix);
        if !a.context.is_null() && sum_ix.is_null() {
            a.valid = 0;
            return Ok(());
        }
        let ix = if !a.index.is_null() && !lf.is_null() {
            invoke::ptr_ptr_ptr_u32_ptr(
                sift_agg_index_as_parent as *mut sift_abi::PgNode,
                rt,
                lf,
                fid,
                a.index.cast(),
            )?
        } else {
            a.index.cast()
        };
        fd_set_ptr(sp, FD_SCOPEPLAN_LEAF_INDEX, a.index.cast::<c_void>());
        fd_set_ptr(sp, FD_SCOPEPLAN_INDEX, ix);
        a.valid = u64::from(a.index.is_null() || !ix.is_null());
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct UnionColumn {
    pub(crate) column: i64,
    pub(crate) query: *mut sift_abi::PgNode,
    pub(crate) group: *mut sift_abi::PgNode,
}
impl UnionColumn {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let so = fd_ptr(a.query, FD_QUERY_SETOPERATIONS);
        let rtb = fd_ptr(a.query, FD_QUERY_RTABLE);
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
        let lrel = fd_get(a.group, FD_SIFTSCOPELEG_REL);
        let lkey = fd_get(a.group, FD_SIFTSCOPELEG_KEY);
        a.column = 0;
        for i in 0..list_length(tl.cast()) as i64 {
            let te = list_node(tl.cast(), i);
            let ex = read::tle_expr(te).cast::<c_void>();
            if node_tags(ex.cast_const().cast(), false).1 == 6 && read::var_attno(ex) == lkey {
                let vr = list_node(art.cast(), read::var_no(ex) as i64 - 1);
                if read::rte_relid(vr) == lrel {
                    a.column = read::tle_resno(te) as i64;
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}
fn bind_ops(sp: *mut sift_abi::PgNode, oid: u64, table: u64) -> Result<bool, SiftError> {
    let ops = invoke::ptr_u32_bool(sift_store_ops_for_oid as *mut sift_abi::PgNode, oid, table)?;
    fd_set_ptr(sp, FD_SCOPEPLAN_OPS, ops);
    Ok(!ops.is_null() && fd_ptr(ops, FD_SIFTSTOREOPS_SCOPE) == fd_ptr(sp, FD_SCOPEPLAN_SCOPE))
}
