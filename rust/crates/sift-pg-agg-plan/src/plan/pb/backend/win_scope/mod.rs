//! `PBO_RANGE_WIN_PG` (1026) and `PBO_SCOPE_PG` (1027) over `ap_host`.

#[cfg(feature = "host-pg")]
pub mod range_win;
#[cfg(feature = "host-pg")]
pub mod scope_summary;

use crate::plan::host::inlines::{alloc_bytes, host_op, read_fields, scalar_op, unary_ast};
use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::{op_e, p2u, pb_cb, tfn, u2p};
use crate::plan::host::client::SiftApArgs as SiftPbLeafArgs;
use crate::plan::host::client::{
    SiftApArgs, ap_op, ap_q, arr_rw, ast_op, bms_op, bms_q, fd_addr, fd_batch, fd_get, fd_set,
    fd_set_batch, list_length, list_op, list_ptr, list_q, make_node_op, mem_op, node_tags, read,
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

use crate::plan::pb::backend::win_scope::range_win::op_range_win;

pub fn is_marker(n: *mut c_void) -> Result<bool, SiftError> {
    if n.is_null() || node_tags(n, false).1 != 10 {
        return Ok(false);
    }
    let [args, fid] = fd_batch(n, [FD_FUNCEXPR_ARGS, FD_FUNCEXPR_FUNCID]);
    if list_length(u2p(args)) != 4 {
        return Ok(false);
    }
    let fa = scalar_op(102, &[5, fid])?;
    if fa.p[0].is_null() || unsafe { CStr::from_ptr(fa.p[0].cast()) }.to_bytes() != b"in_scope" {
        return Ok(false);
    }
    let mut ns = SiftApArgs::default();
    host_op!(
        ns,
        104,
        u = [6],
        p = [c"sift".as_ptr().cast_mut().cast()],
        i = [4]
    )?;
    Ok(fa.u[0] == ns.u[0])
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
            let mut wa = SiftApArgs::default();
            host_op!(wa, 5, u = [4, 0], p = [n, holds_marker_walk as *mut c_void])?;
            hit = wa.u[0] != 0;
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
    let mut ra = SiftApArgs::default();
    host_op!(ra, 201, u = [3, relid], p = [u2p(rt)])?;
    Ok(fd_get(ra.p[0], FD_RANGETBLENTRY_RELID))
}

pub fn collect_legs_buf(ix: *mut c_void, out: *mut u64, cnt: &mut i64) -> Result<bool, SiftError> {
    let ss = u2p(tfn(21, sift_scope_specs as *mut c_void, &[p2u(ix)])?);
    if ss.is_null() {
        return Ok(false);
    }
    let nsp = fd_get(ss, FD_SIFTSCOPESPECS_N) as i64;
    let mut leg_buf = [0u64; 32]; // 2 * SiftScopeLeg (each <= 128 bytes)
    for o in 0..nsp {
        let n = tfn(
            206,
            sift_scope_legs as *mut c_void,
            &[p2u(ix), o as u64, p2u(leg_buf.as_mut_ptr().cast())],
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

pub fn op_scope(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let sp = a.p[0];
    let bind_ops = |oid, table| -> Result<bool, SiftError> {
        let ops = tfn(27, sift_store_ops_for_oid as *mut c_void, &[oid, table])?;
        fd_set(sp, FD_SCOPEPLAN_OPS, ops);
        Ok(ops != 0 && fd_get(u2p(ops), FD_SIFTSTOREOPS_SCOPE) == fd_get(sp, FD_SCOPEPLAN_SCOPE))
    };
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        0 => {
            read_fields!(
                sp,
                me = FD_SCOPEPLAN_SPEC_MAP_EACH,
                bqm = FD_SCOPEPLAN_BIN_QUAL_MEAS,
                mask = FD_SCOPEPLAN_BIN_QUAL_MASK
            );
            let (mut m, mut bm): (c_int, c_int) = (0, 0);
            if me != 0
                || tfn(
                    149,
                    sift_agg_scope_bin_filter as *mut c_void,
                    &[
                        p2u(sp),
                        p2u(a.p[1]),
                        p2u((&mut m as *mut c_int).cast()),
                        p2u((&mut bm as *mut c_int).cast()),
                    ],
                )? == 0
                || ((bqm as i64) >= 0 && bqm as i64 != i64::from(m))
            {
                a.u[0] = 0;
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
            a.u[0] = 1;
        }
        1 => {
            let br = unary_ast(41, a.p[1], 0)?.p[0];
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
                    *a = SiftPbLeafArgs::default()
                        .with_p(&[u2p(args), u2p(def)])
                        .with_u(&[1 | (me << 1), ct, cc]);
                    return Ok(());
                }
            }
            *a = SiftPbLeafArgs::default();
        }
        2 => {
            let l1 = list_op(5, a.p[0], ptr::null_mut(), 0, 0)?.p[0];
            a.u[0] = tfn(
                1,
                sift_agg_scope_const_lists_equal as *mut c_void,
                &[p2u(l1), p2u(a.p[1])],
            )?;
        }
        3 => {
            let [ex, res] = fd_batch(a.p[1], [FD_CASEWHEN_EXPR, FD_CASEWHEN_RESULT]);
            let (mut pm, mut m): (c_int, c_int) = (0, -1);
            let ok = res != 0
                && node_tags(u2p(res), false).1 == 7
                && if a.u[1] != 0 {
                    tfn(
                        3,
                        sift_agg_scope_map_bin_filter as *mut c_void,
                        &[p2u(sp), ex, p2u((&mut pm as *mut c_int).cast())],
                    )? != 0
                } else {
                    tfn(
                        149,
                        sift_agg_scope_bin_filter as *mut c_void,
                        &[
                            p2u(sp),
                            ex,
                            p2u((&mut m as *mut c_int).cast()),
                            p2u((&mut pm as *mut c_int).cast()),
                        ],
                    )? != 0
                };
            *a = if ok {
                SiftPbLeafArgs::default()
                    .with_p(&[u2p(res)])
                    .with_u(&[1])
                    .with_i(&[i64::from(m), i64::from(pm)])
            } else {
                SiftPbLeafArgs::default()
            };
        }
        4 => {
            fd_set_batch(
                sp,
                [
                    (FD_SCOPEPLAN_SPEC_NBIN_BANDS, a.i[0] as u64),
                    (FD_SCOPEPLAN_SPEC_BIN_BAND_MEAS, a.i[1] as u64),
                    (FD_SCOPEPLAN_SPEC_BIN_BAND_VALS, p2u(a.p[1])),
                    (FD_SCOPEPLAN_BIN_BAND_EXPR, p2u(a.p[2])),
                ],
            );
            let dst = fd_addr(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MASKS);
            // SAFETY: `a.p[3]` holds `a.i[0]` mask bytes.
            unsafe {
                ptr::copy_nonoverlapping(a.p[3].cast::<u8>(), dst.cast::<u8>(), a.i[0] as usize)
            };
        }
        5 => {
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
            let ks = alloc_bytes(0, (nau.max(1) * 4) as u64)?;
            let fs = alloc_bytes(0, (nau.max(1) * 4) as u64)?;
            let as_ = alloc_bytes(0, (nau.max(1) * 4) as u64)?;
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
            *a = SiftPbLeafArgs::default()
                .with_p(&[ks, fs, as_, fd_addr(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MASKS)])
                .with_u(&[
                    nbb,
                    na,
                    me | (hdu << 1) | (hda << 2) | (u64::from(hk) << 3),
                    mam,
                    bqm & 0xFF,
                ])
                .with_i(&[qm as i64, bbm as i64, nl as i64]);
        }
        6 => {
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
                SiftPbLeafArgs::default()
                    .with_p(&[u2p(rt)])
                    .with_u(&[1])
                    .with_i(&[mc as i64])
            } else {
                SiftPbLeafArgs::default()
            };
        }
        8 => {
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
                if !sfn.is_null() && tfn(232, sfn, &[rid, 1, p2u(sch.as_mut_ptr().cast())])? != 0 {
                    fd_set(
                        sp,
                        FD_SCOPEPLAN_TABLE_OPFAMILY,
                        fd_get(sch.as_ptr().cast(), FD_SIFTSTORESCHEMA_ATT_OPFAMILY),
                    );
                }
            }
            let mut ro = SiftApArgs::default();
            host_op!(ro, 103, u = [19, rid], i = [1])?;
            let sum = if six != 0 {
                let mut io_a = SiftApArgs::default();
                host_op!(
                    io_a,
                    103,
                    u = [20, fd_get(u2p(six), FD_INDEXOPTINFO_INDEXOID)],
                    i = [1]
                )?;
                io_a.p[0]
            } else {
                ptr::null_mut()
            };
            fd_set_batch(
                sp,
                [
                    (FD_SCOPEPLAN_IREL, p2u(ro.p[0])),
                    (FD_SCOPEPLAN_SUMMARY, p2u(sum)),
                ],
            );
        }
        9 => {
            let rid = scope_tbl_oid(sp)?;
            if !bind_ops(rid, 1)? {
                a.u[0] = 0;
                return Ok(());
            }
            let mut to = SiftApArgs::default();
            host_op!(to, 103, u = [18, rid], i = [1])?;
            ap.p[0] = sp;
            ap.p[1] = to.p[0];
            ap.u[2] = 0;
            a.u[0] = op_e(1, 12, ap)?.u[0];
            let mut tc = SiftApArgs::default();
            host_op!(tc, 103, u = [10], p = [to.p[0]], i = [0])?;
        }
        10 => {
            let ix = a.p[1];
            read_fields!(
                ix,
                pred = FD_INDEXOPTINFO_INDPRED,
                pok = FD_INDEXOPTINFO_PREDOK,
                hyp = FD_INDEXOPTINFO_HYPOTHETICAL,
                am = FD_INDEXOPTINFO_RELAM,
                ioid = FD_INDEXOPTINFO_INDEXOID
            );
            if (pred != 0 && pok == 0)
                || hyp != 0
                || tfn(7, sift_store_ops_may_own as *mut c_void, &[am, 0])? == 0
            {
                a.u[0] = 0;
                return Ok(());
            }
            if !bind_ops(ioid, 0)? {
                a.u[0] = 0;
                return Ok(());
            }
            for i in 0..list_length(u2p(pred)) as i64 {
                let pr = u2p(list_ptr(u2p(pred), i));
                if node_tags(pr, false).1 != 11
                    || fd_get(pr, FD_NULLTEST_NULLTESTTYPE) != 0
                    || fd_get(pr, FD_NULLTEST_ARGISROW) != 0
                    || node_tags(u2p(fd_get(pr, FD_NULLTEST_ARG)), false).1 != 6
                {
                    a.u[0] = 0;
                    return Ok(());
                }
            }
            let mut io_a = SiftApArgs::default();
            host_op!(io_a, 103, u = [20, ioid], i = [1])?;
            ap.p[0] = sp;
            ap.p[1] = io_a.p[0];
            ap.u[2] = 0;
            a.u[0] = op_e(1, 12, ap)?.u[0];
            let mut ic = SiftApArgs::default();
            host_op!(ic, 103, u = [12], p = [io_a.p[0]], i = [0])?;
        }
        11 => {
            let [rl, ix] = [a.p[1], a.p[2]];
            let to = scope_tbl_oid(sp)?;
            fd_set(sp, FD_SCOPEPLAN_SUMMARY_INDEX, 0);
            ap.p[0] = sp;
            ap.u[2] = 3;
            let sc_fl = op_e(1, 12, ap)?.u[0];
            read_fields!(
                ix,
                pred = FD_INDEXOPTINFO_INDPRED,
                pok = FD_INDEXOPTINFO_PREDOK,
                hyp = FD_INDEXOPTINFO_HYPOTHETICAL,
                ioid = FD_INDEXOPTINFO_INDEXOID
            );
            if (sc_fl & 1) == 0 || hyp != 0 {
                a.u[0] = 0;
                return Ok(());
            }
            if pred != 0 && pok == 0 {
                a.u[0] = 1;
                return Ok(());
            }
            let mut ho = SiftApArgs::default();
            host_op!(ho, 103, u = [18, to], i = [1])?;
            let oid = tfn(
                61,
                sift_derived_plan_base_oid as *mut c_void,
                &[p2u(ho.p[0]), ioid],
            )?;
            let mut hc = SiftApArgs::default();
            host_op!(hc, 103, u = [10], p = [ho.p[0]], i = [0])?;
            if oid == 0 {
                a.u[0] = 2;
                return Ok(());
            }
            let mut bs = ptr::null_mut();
            if oid != to {
                let il = u2p(fd_get(rl, FD_RELOPTINFO_INDEXLIST));
                for i in 0..list_length(il) as i64 {
                    let cd = u2p(list_ptr(il, i));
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
                    a.u[0] = 1;
                    return Ok(());
                }
            }
            if !bind_ops(oid, u64::from(bs.is_null()))? {
                a.u[0] = 0;
                return Ok(());
            }
            let mut bo = SiftApArgs::default();
            host_op!(bo, 103, u = [19, oid], i = [1])?;
            let sr = if (sc_fl & 2) != 0 {
                let mut so = SiftApArgs::default();
                host_op!(so, 103, u = [20, ioid], i = [1])?;
                so.p[0]
            } else {
                ptr::null_mut()
            };
            let mut rd = SiftApArgs::default();
            rd.p[0] = sp;
            rd.p[1] = bo.p[0];
            rd.p[2] = sr;
            rd.u[2] = 1;
            let st = op_e(1, 12, rd)?.u[0];
            if !sr.is_null() {
                let mut sc = SiftApArgs::default();
                host_op!(sc, 103, u = [12], p = [sr], i = [0])?;
            }
            let mut bc = SiftApArgs::default();
            host_op!(bc, 103, u = [11], p = [bo.p[0]], i = [0])?;
            *a = SiftPbLeafArgs::default().with_p(&[bs]).with_u(&[3, st]);
        }
        12 => {
            read_fields!(
                sp,
                rt = FD_SCOPEPLAN_ROOT,
                lf = FD_SCOPEPLAN_LEAF,
                fc = FD_SCOPEPLAN_FACT
            );
            let fid = read::relopt_relid(fc);
            let sum_ix = if !a.p[2].is_null() {
                if lf != 0 {
                    tfn(
                        231,
                        sift_agg_index_as_parent as *mut c_void,
                        &[rt, lf, fid, p2u(a.p[2])],
                    )?
                } else {
                    p2u(a.p[2])
                }
            } else {
                0
            };
            fd_set(sp, FD_SCOPEPLAN_SUMMARY_INDEX, sum_ix);
            if !a.p[2].is_null() && sum_ix == 0 {
                a.u[0] = 0;
                return Ok(());
            }
            let ix = if !a.p[1].is_null() && lf != 0 {
                tfn(
                    231,
                    sift_agg_index_as_parent as *mut c_void,
                    &[rt, lf, fid, p2u(a.p[1])],
                )?
            } else {
                p2u(a.p[1])
            };
            fd_set_batch(
                sp,
                [
                    (FD_SCOPEPLAN_LEAF_INDEX, p2u(a.p[1])),
                    (FD_SCOPEPLAN_INDEX, ix),
                ],
            );
            a.u[0] = u64::from(a.p[1].is_null() || ix != 0);
        }
        13 => {
            let [so, rtb] = fd_batch(a.p[0], [FD_QUERY_SETOPERATIONS, FD_QUERY_RTABLE]);
            let rti = fd_get(
                u2p(fd_get(u2p(so), FD_SETOPERATIONSTMT_LARG)),
                FD_RANGETBLREF_RTINDEX,
            );
            let aq = u2p(fd_get(
                u2p(list_ptr(u2p(rtb), rti as i64 - 1)),
                FD_RANGETBLENTRY_SUBQUERY,
            ));
            let [tl, art] = fd_batch(aq, [FD_QUERY_TARGETLIST, FD_QUERY_RTABLE]);
            let [lrel, lkey] = fd_batch(a.p[1], [FD_SIFTSCOPELEG_REL, FD_SIFTSCOPELEG_KEY]);
            a.i[0] = 0;
            for i in 0..list_length(u2p(tl)) as i64 {
                let te = u2p(list_ptr(u2p(tl), i));
                let ex = u2p(read::tle_expr(te as u64));
                if node_tags(ex, false).1 == 6 && read::var_attno(ex as u64) == lkey {
                    let vr = u2p(list_q(
                        1,
                        u2p(art),
                        read::var_no(ex as u64) as i64 - 1,
                        ptr::null_mut(),
                        0,
                    ));
                    if read::rte_relid(vr as u64) == lrel {
                        a.i[0] = read::tle_resno(te as u64) as i64;
                        return Ok(());
                    }
                }
            }
        }
        _ => return scope_summary::op_scope_part(a),
    }
    Ok(())
}

pub fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    if op == 1026 {
        op_range_win(a)
    } else {
        op_scope(a)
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
