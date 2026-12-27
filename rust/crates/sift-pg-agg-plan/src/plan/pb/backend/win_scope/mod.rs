//! `PBO_RANGE_WIN_PG` (1026) and `PBO_SCOPE_PG` (1027) over `ap_host`.

#[cfg(feature = "host-pg")]
pub mod range_win;
#[cfg(feature = "host-pg")]
pub mod scope_summary;

use crate::plan::host::inlines::read_fields;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use sift_abi::{HostIndexOptInfo, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::{bridge, p2u, pb_cb, u2p};
use crate::plan::host::client::{
    SiftApArgs, arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, list_length, list_ptr,
    node_tags, read,
};
use crate::plan::host::fields::*;

use crate::hooks::sift_derived_plan_base_oid;
use crate::hooks::sift_store_ops_for_oid;
use crate::hooks::sift_store_ops_may_own;
use crate::plan::fuse::show::sift_agg_scope_const_keys;
use crate::plan::node::explain::sift_agg_deparse_planning;
use crate::plan::pb::exports::part3::sift_scope_read_indexes;
use crate::plan::pb::exports::sift_scope_legs;
use crate::plan::pb::exports::sift_scope_specs;
use crate::plan::rewrites::partition::sift_agg_index_as_parent;
use crate::plan::scope::dim_map::sift_agg_scope_dim_pack;
use crate::plan::scope::dim_map::sift_agg_scope_dim_unpack;
use crate::plan::scope::keys_cube::keys::sift_agg_scope_bin_filter;
use crate::plan::scope::lookup_map::map_each::sift_agg_scope_const_lists_equal;
use crate::plan::scope::map_summary::sift_agg_scope_map_bin_filter;
use crate::plan::scope::periods::sift_agg_scope_period_col;
use crate::plan::scope::plan_path::sift_agg_scope_index_col;

unsafe extern "C" {
    pub fn sift_scope_run(
        entry: u32,
        ctx: *mut c_void,
        ext_cb: *mut c_void,
        args: *const u64,
        n: c_int,
        out4: *mut u64,
    ) -> u64;
}

pub fn is_marker(n: *mut c_void) -> Result<bool, SiftError> {
    if n.is_null() || node_tags(n, false).1 != 10 {
        return Ok(false);
    }
    let [args, fid] = fd_batch(n, [FD_FUNCEXPR_ARGS, FD_FUNCEXPR_FUNCID]);
    if list_length(u2p(args).cast()) != 4 {
        return Ok(false);
    }
    let fa = pg_leaf::function_info(fid)?;
    if fa.name.is_null() || unsafe { CStr::from_ptr(fa.name.cast()) }.to_bytes() != b"in_scope" {
        return Ok(false);
    }
    let ns = pg_leaf::namespace(c"sift".as_ptr().cast_mut().cast())?;
    Ok(fa.namespace == ns)
}

pub unsafe extern "C" fn holds_marker_walk(
    n: *mut c_void,
    _ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    if n.is_null() {
        return false;
    }
    let mut hit = false;
    // SAFETY: `err` and `st` are valid writable pointers from `ap_walk_mut_op`.
    let rc = unsafe {
        crate::guard::run_ffi(err, || {
            if is_marker(n)? {
                hit = true;
                return Ok(());
            }
            hit = pg_leaf::walk_expr(n, holds_marker_walk as *mut c_void, ptr::null_mut())? != 0;
            Ok(())
        })
    };
    if rc != SiftStatus::Ok {
        unsafe { *st = rc };
        return true;
    }
    hit
}

pub fn scope_tbl_oid(sp: *mut c_void) -> Result<u64, SiftError> {
    read_fields!(
        sp,
        rt = FD_SCOPEPLAN_ROOT,
        lf = FD_SCOPEPLAN_LEAF,
        fc = FD_SCOPEPLAN_FACT
    );
    let relid = fd_get(u2p(if lf != 0 { lf } else { fc }), FD_RELOPTINFO_RELID);
    let ra = pg_leaf::planner_rte(u2p(rt), relid)?;
    Ok(fd_get(ra, FD_RANGETBLENTRY_RELID))
}

pub fn collect_legs_buf(ix: *mut c_void, out: *mut u64, cnt: &mut i64) -> Result<bool, SiftError> {
    let ss = u2p(invoke::call!(sift_scope_specs, ptr_ptr, p2u(ix))?);
    if ss.is_null() {
        return Ok(false);
    }
    let nsp = fd_get(ss, FD_SIFTSCOPESPECS_N) as i64;
    let mut leg_buf = [0u64; 32]; // 2 * SiftScopeLeg (each <= 128 bytes)
    for o in 0..nsp {
        let n = invoke::call!(
            sift_scope_legs,
            int_ptr_u32_ptr,
            p2u(ix),
            o as u64,
            p2u(leg_buf.as_mut_ptr().cast())
        )? as i64;
        for l in 0..n {
            if *cnt >= 64 {
                break;
            }
            let lg = (p2u(leg_buf.as_ptr().cast()) + (l as u64) * 48) as usize as *mut c_void;
            read_fields!(
                lg,
                rel = FD_SIFTSCOPELEG_REL,
                vrel = FD_SIFTSCOPELEG_VIA_REL,
                key = FD_SIFTSCOPELEG_KEY
            );
            let c = *cnt as usize;
            // SAFETY: `out` is palloc'd `u64[192]`.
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
    pub(crate) plan: *mut c_void,
    pub(crate) clause: *mut c_void,
    pub(crate) flags: u64,
}
impl ScopeClause {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let sp = a.plan;

        read_fields!(
            sp,
            me = FD_SCOPEPLAN_SPEC_MAP_EACH,
            bqm = FD_SCOPEPLAN_BIN_QUAL_MEAS,
            mask = FD_SCOPEPLAN_BIN_QUAL_MASK
        );
        let (mut m, mut bm): (c_int, c_int) = (0, 0);
        if me != 0
            || invoke::call!(
                sift_agg_scope_bin_filter,
                bool_ptr_ptr_ptr_ptr,
                p2u(sp),
                p2u(a.clause),
                p2u((&raw mut m).cast()),
                p2u((&raw mut bm).cast())
            )? == 0
            || ((bqm as i64) >= 0 && bqm as i64 != i64::from(m))
        {
            a.flags = 0;
            return Ok(());
        }
        fd_set_batch(
            sp,
            [
                (FD_SCOPEPLAN_BIN_QUAL_MEAS, i64::from(m) as u64),
                (
                    FD_SCOPEPLAN_BIN_QUAL_MASK,
                    (mask as i64 & i64::from(bm)) as u64,
                ),
            ],
        );
        a.flags = 1;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct BandExpr {
    pub(crate) plan: *mut c_void,
    pub(crate) group: *mut c_void,
    pub(crate) found: u64,
    pub(crate) flags: u64,
    pub(crate) value: u64,
}
impl BandExpr {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let sp = a.plan;

        let br = pg_leaf::ast_strip_relabel(a.group);
        let [nbb, me] = fd_batch(
            sp,
            [FD_SCOPEPLAN_SPEC_NBIN_BANDS, FD_SCOPEPLAN_SPEC_MAP_EACH],
        );
        if nbb == 0 && !br.is_null() && node_tags(br, false).1 == 30 {
            read_fields!(
                br,
                arg = FD_CASEEXPR_ARG,
                args = FD_CASEEXPR_ARGS,
                def = FD_CASEEXPR_DEFRESULT,
                ct = FD_CASEEXPR_CASETYPE,
                cc = FD_CASEEXPR_CASECOLLID
            );
            if arg == 0 && args != 0 {
                *a = Self {
                    plan: u2p(args),
                    group: u2p(def),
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
    pub(crate) left: *mut c_void,
    pub(crate) right: *mut c_void,
    pub(crate) equal: u64,
}
impl BandEqual {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let l1 = pg_leaf::list1(a.left)?;
        a.equal = invoke::call!(
            sift_agg_scope_const_lists_equal,
            bool_ptr_ptr,
            p2u(l1),
            p2u(a.right)
        )?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct BandFilter {
    pub(crate) measure: i64,
    pub(crate) position: i64,
    pub(crate) plan: *mut c_void,
    pub(crate) clause: *mut c_void,
    pub(crate) accepted: u64,
    pub(crate) mode: u64,
}
impl BandFilter {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let sp = a.plan;

        let [ex, res] = fd_batch(a.clause, [FD_CASEWHEN_EXPR, FD_CASEWHEN_RESULT]);
        let (mut pm, mut m): (c_int, c_int) = (0, -1);
        let ok = res != 0
            && node_tags(u2p(res), false).1 == 7
            && if a.mode != 0 {
                invoke::call!(
                    sift_agg_scope_map_bin_filter,
                    bool_ptr_ptr_ptr,
                    p2u(sp),
                    ex,
                    p2u((&raw mut pm).cast())
                )? != 0
            } else {
                invoke::call!(
                    sift_agg_scope_bin_filter,
                    bool_ptr_ptr_ptr_ptr,
                    p2u(sp),
                    ex,
                    p2u((&raw mut m).cast()),
                    p2u((&raw mut pm).cast())
                )? != 0
            };
        *a = if ok {
            Self {
                plan: u2p(res),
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
    pub(crate) plan: *mut c_void,
    pub(crate) values: *mut PgList,
    pub(crate) group: *mut c_void,
    pub(crate) masks: *mut c_void,
}
impl SetBands {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let sp = a.plan;

        fd_set_batch(
            sp,
            [
                (FD_SCOPEPLAN_SPEC_NBIN_BANDS, a.count as u64),
                (FD_SCOPEPLAN_SPEC_BIN_BAND_MEAS, a.measure as u64),
                (FD_SCOPEPLAN_SPEC_BIN_BAND_VALS, p2u(a.values.cast())),
                (FD_SCOPEPLAN_BIN_BAND_EXPR, p2u(a.group)),
            ],
        );
        let dst = fd_addr(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MASKS);
        // SAFETY: `a.masks` holds `a.count` mask bytes.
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
    pub(crate) plan: *mut c_void,
    pub(crate) values: *mut PgList,
    pub(crate) group: *mut c_void,
    pub(crate) filters: *mut c_void,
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

        let [na, nc, nbb, me, hdu, hda, mam, bqm] = fd_batch(sp, SCOPE_AGGS_FIELDS);
        let [qm, bbm, nl, cols, aggs] = fd_batch(sp, SCOPE_MEASURES_FIELDS);
        let mut hk = false;
        for i in 0..nc as usize {
            // SCOPE_COL_KEYS == -3
            if arr_rw(u2p(cols), 4, i as u64, false, 1) as i64 == -3 {
                hk = true;
            }
        }
        let nau = na as usize;
        let ks = pg_leaf::alloc((nau.max(1) * 4) as u64)?;
        let fs = pg_leaf::alloc((nau.max(1) * 4) as u64)?;
        let as_ = pg_leaf::alloc((nau.max(1) * 4) as u64)?;
        for j in 0..nau {
            let ag = (aggs + (j as u64) * 424) as usize as *mut c_void;
            read_fields!(
                ag,
                k = FD_SIFTAGGCALL_KIND,
                f = FD_SIFTAGGCALL_FCLAUSE,
                att = FD_SIFTAGGCALL_ARG_ATTNO
            );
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
    pub(crate) plan: *mut c_void,
    pub(crate) valid: u64,
}
impl SimpleScope {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let sp = a.plan;

        let [bm, bk, bmo, ngd, nkr, me, nl, gc] = fd_batch(sp, SCOPE_KEYS_FIELDS);
        let [lf, rt, mc] = fd_batch(sp, SCOPE_INPUT_FIELDS);
        *a = if bm != 0
            && bk == 0
            && bmo == 0
            && ngd == 0
            && nkr == 0
            && me == 0
            && nl == 0
            && gc == 0
            && lf == 0
        {
            Self {
                plan: u2p(rt),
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
    pub(crate) plan: *mut c_void,
}
impl ScopeRelation {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let sp = a.plan;

        read_fields!(
            sp,
            ix = FD_SCOPEPLAN_INDEX,
            to = FD_SCOPEPLAN_TABLE_OPFAMILY,
            six = FD_SCOPEPLAN_SUMMARY_INDEX,
            ops = FD_SCOPEPLAN_OPS
        );
        let rid = if ix != 0 {
            fd_get(u2p(ix), FD_INDEXOPTINFO_INDEXOID)
        } else {
            scope_tbl_oid(sp)?
        };
        if ix == 0 && to == 0 && ops != 0 {
            let sfn = u2p(fd_get(u2p(ops), FD_SIFTSTOREOPS_SCHEMA));
            let mut sch = [0u64; 32];
            if !sfn.is_null()
                && invoke::bool_u32_bool_ptr(sfn, rid, 1, p2u(sch.as_mut_ptr().cast()))? != 0
            {
                fd_set(
                    sp,
                    FD_SCOPEPLAN_TABLE_OPFAMILY,
                    fd_get(sch.as_ptr().cast(), FD_SIFTSTORESCHEMA_ATT_OPFAMILY),
                );
            }
        }
        let ro = pg_leaf::relation_open(rid, 1, 0)?;
        let sum = if six != 0 {
            let io_a = pg_leaf::index_open(fd_get(u2p(six), FD_INDEXOPTINFO_INDEXOID), 1)?;
            io_a
        } else {
            ptr::null_mut()
        };
        fd_set_batch(
            sp,
            [
                (FD_SCOPEPLAN_IREL, p2u(ro)),
                (FD_SCOPEPLAN_SUMMARY, p2u(sum)),
            ],
        );

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct TableOps {
    pub(crate) plan: *mut c_void,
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
        let to = pg_leaf::table_open(rid, 1)?;
        a.bound = bridge::tail::scope_readable(sp, to)?;
        pg_leaf::table_close(to, 0)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct ScopeIndex {
    pub(crate) plan: *mut c_void,
    pub(crate) index: *mut HostIndexOptInfo,
    pub(crate) valid: u64,
}
impl ScopeIndex {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let sp = a.plan;

        let ix = a.index;
        read_fields!(
            ix.cast(),
            pred = FD_INDEXOPTINFO_INDPRED,
            pok = FD_INDEXOPTINFO_PREDOK,
            hyp = FD_INDEXOPTINFO_HYPOTHETICAL,
            am = FD_INDEXOPTINFO_RELAM,
            ioid = FD_INDEXOPTINFO_INDEXOID
        );
        if (pred != 0 && pok == 0)
            || hyp != 0
            || invoke::call!(sift_store_ops_may_own, bool_u32_bool, am, 0)? == 0
        {
            a.valid = 0;
            return Ok(());
        }
        if !bind_ops(sp, ioid, 0)? {
            a.valid = 0;
            return Ok(());
        }
        for i in 0..list_length(u2p(pred).cast()) as i64 {
            let pr = u2p(list_ptr(u2p(pred).cast(), i));
            if node_tags(pr, false).1 != 11
                || fd_get(pr, FD_NULLTEST_NULLTESTTYPE) != 0
                || fd_get(pr, FD_NULLTEST_ARGISROW) != 0
                || node_tags(u2p(fd_get(pr, FD_NULLTEST_ARG)), false).1 != 6
            {
                a.valid = 0;
                return Ok(());
            }
        }
        let io_a = pg_leaf::index_open(ioid, 1)?;
        a.valid = bridge::tail::scope_readable(sp, io_a)?;
        pg_leaf::index_close(io_a, 0)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct BindIndex {
    pub(crate) plan: *mut c_void,
    pub(crate) relation: *mut c_void,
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
        fd_set(sp, FD_SCOPEPLAN_SUMMARY_INDEX, 0);
        let sc_fl = bridge::tail::scope_flags(sp)?;
        read_fields!(
            ix,
            pred = FD_INDEXOPTINFO_INDPRED,
            pok = FD_INDEXOPTINFO_PREDOK,
            hyp = FD_INDEXOPTINFO_HYPOTHETICAL,
            ioid = FD_INDEXOPTINFO_INDEXOID
        );
        if (sc_fl & 1) == 0 || hyp != 0 {
            a.status = 0;
            return Ok(());
        }
        if pred != 0 && pok == 0 {
            a.status = 1;
            return Ok(());
        }
        let ho = pg_leaf::table_open(to, 1)?;
        let oid = invoke::call!(sift_derived_plan_base_oid, u32_ptr_int, p2u(ho), ioid)?;
        pg_leaf::table_close(ho, 0)?;
        if oid == 0 {
            a.status = 2;
            return Ok(());
        }
        let mut bs = ptr::null_mut();
        if oid != to {
            let il = u2p(fd_get(rl, FD_RELOPTINFO_INDEXLIST));
            for i in 0..list_length(il.cast()) as i64 {
                let cd = u2p(list_ptr(il.cast(), i));
                read_fields!(
                    cd,
                    coid = FD_INDEXOPTINFO_INDEXOID,
                    cpr = FD_INDEXOPTINFO_INDPRED,
                    cpk = FD_INDEXOPTINFO_PREDOK
                );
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
        let bo = pg_leaf::relation_open(oid, 1, 0)?;
        let sr = if (sc_fl & 2) != 0 {
            let so = pg_leaf::index_open(ioid, 1)?;
            so
        } else {
            ptr::null_mut()
        };
        let st = bridge::tail::scope_readiness(sp, bo, sr)?;
        if !sr.is_null() {
            pg_leaf::index_close(sr, 0)?;
        }
        pg_leaf::relation_close(bo, 0)?;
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
    pub(crate) plan: *mut c_void,
    pub(crate) index: *mut HostIndexOptInfo,
    pub(crate) context: *mut c_void,
    pub(crate) valid: u64,
}
impl FinishScope {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let sp = a.plan;

        read_fields!(
            sp,
            rt = FD_SCOPEPLAN_ROOT,
            lf = FD_SCOPEPLAN_LEAF,
            fc = FD_SCOPEPLAN_FACT
        );
        let fid = read::relopt_relid(fc);
        let sum_ix = if !a.context.is_null() {
            if lf != 0 {
                invoke::call!(
                    sift_agg_index_as_parent,
                    ptr_ptr_ptr_u32_ptr,
                    rt,
                    lf,
                    fid,
                    p2u(a.context)
                )?
            } else {
                p2u(a.context)
            }
        } else {
            0
        };
        fd_set(sp, FD_SCOPEPLAN_SUMMARY_INDEX, sum_ix);
        if !a.context.is_null() && sum_ix == 0 {
            a.valid = 0;
            return Ok(());
        }
        let ix = if !a.index.is_null() && lf != 0 {
            invoke::call!(
                sift_agg_index_as_parent,
                ptr_ptr_ptr_u32_ptr,
                rt,
                lf,
                fid,
                p2u(a.index.cast())
            )?
        } else {
            p2u(a.index.cast())
        };
        fd_set_batch(
            sp,
            [
                (FD_SCOPEPLAN_LEAF_INDEX, p2u(a.index.cast())),
                (FD_SCOPEPLAN_INDEX, ix),
            ],
        );
        a.valid = u64::from(a.index.is_null() || ix != 0);

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct UnionColumn {
    pub(crate) column: i64,
    pub(crate) query: *mut c_void,
    pub(crate) group: *mut c_void,
}
impl UnionColumn {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [so, rtb] = fd_batch(a.query, [FD_QUERY_SETOPERATIONS, FD_QUERY_RTABLE]);
        let rti = fd_get(
            u2p(fd_get(u2p(so), FD_SETOPERATIONSTMT_LARG)),
            FD_RANGETBLREF_RTINDEX,
        );
        let aq = u2p(fd_get(
            u2p(list_ptr(u2p(rtb).cast(), rti as i64 - 1)),
            FD_RANGETBLENTRY_SUBQUERY,
        ));
        let [tl, art] = fd_batch(aq, [FD_QUERY_TARGETLIST, FD_QUERY_RTABLE]);
        let [lrel, lkey] = fd_batch(a.group, [FD_SIFTSCOPELEG_REL, FD_SIFTSCOPELEG_KEY]);
        a.column = 0;
        for i in 0..list_length(u2p(tl).cast()) as i64 {
            let te = u2p(list_ptr(u2p(tl).cast(), i));
            let ex = u2p(read::tle_expr(te as u64));
            if node_tags(ex, false).1 == 6 && read::var_attno(ex as u64) == lkey {
                let vr = u2p(crate::plan::host::client::list_ptr(
                    u2p(art).cast(),
                    read::var_no(ex as u64) as i64 - 1,
                ));
                if read::rte_relid(vr as u64) == lrel {
                    a.column = read::tle_resno(te as u64) as i64;
                    return Ok(());
                }
            }
        }

        Ok(())
    }
}

const SCOPE_AGGS_FIELDS: [u16; 8] = [
    FD_SCOPEPLAN_SPEC_NAGGS,
    FD_SCOPEPLAN_SPEC_NCOLS,
    FD_SCOPEPLAN_SPEC_NBIN_BANDS,
    FD_SCOPEPLAN_SPEC_MAP_EACH,
    FD_SCOPEPLAN_SPEC_HAS_DIM_USAGE,
    FD_SCOPEPLAN_HAS_DISTINCT_AGG,
    FD_SCOPEPLAN_SPEC_MAP_AGG_MASK,
    FD_SCOPEPLAN_BIN_QUAL_MASK,
];
const SCOPE_MEASURES_FIELDS: [u16; 5] = [
    FD_SCOPEPLAN_BIN_QUAL_MEAS,
    FD_SCOPEPLAN_SPEC_BIN_BAND_MEAS,
    FD_SCOPEPLAN_SPEC_NLOOKUPS,
    FD_SCOPEPLAN_SPEC_COL,
    FD_SCOPEPLAN_SPEC_AGG,
];
const SCOPE_KEYS_FIELDS: [u16; 8] = [
    FD_SCOPEPLAN_SPEC_BY_MEMBER,
    FD_SCOPEPLAN_SPEC_BY_KEY,
    FD_SCOPEPLAN_SPEC_BY_MONTH,
    FD_SCOPEPLAN_SPEC_NGROUP_DIMS,
    FD_SCOPEPLAN_SPEC_NKEY_REL_GROUPS,
    FD_SCOPEPLAN_SPEC_MAP_EACH,
    FD_SCOPEPLAN_SPEC_NLOOKUPS,
    FD_SCOPEPLAN_SPEC_GROUPED_CONST,
];
const SCOPE_INPUT_FIELDS: [u16; 3] = [
    FD_SCOPEPLAN_LEAF,
    FD_SCOPEPLAN_ROOT,
    FD_SCOPEPLAN_LAYOUT_MEMBER_COL,
];

fn bind_ops(sp: *mut c_void, oid: u64, table: u64) -> Result<bool, SiftError> {
    let ops = invoke::call!(sift_store_ops_for_oid, ptr_u32_bool, oid, table)?;
    fd_set(sp, FD_SCOPEPLAN_OPS, ops);
    Ok(ops != 0 && fd_get(u2p(ops), FD_SIFTSTOREOPS_SCOPE) == fd_get(sp, FD_SCOPEPLAN_SCOPE))
}
