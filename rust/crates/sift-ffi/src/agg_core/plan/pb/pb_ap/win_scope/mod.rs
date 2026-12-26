//! `PBO_RANGE_WIN_PG` (1026) and `PBO_SCOPE_PG` (1027) over `ap_host`.

mod scope_b;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::{op_e, p2u, pb_cb, tfn, u2p};
use crate::agg_core::plan::pb::SiftPbLeafArgs;
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op, ap_q, arr_rw, ast_op, bms_op, bms_q, fd_addr, fd_batch, fd_get, fd_set,
    fd_set_batch, list_op, list_q, make_node_op, mem_op, node_tags,
};

use crate::agg_core::plan::pb::exports::sift_scope_legs;
use crate::agg_core::plan::pb::exports::sift_scope_read_indexes;
use crate::agg_core::plan::pb::exports::sift_scope_specs;
use crate::agg_core::plan::plan_fuse_show::sift_agg_scope_const_keys;
use crate::agg_plan_ffi::scope_dim_map::sift_agg_scope_dim_pack;
use crate::agg_plan_ffi::scope_dim_map::sift_agg_scope_dim_unpack;
use crate::agg_plan_ffi::scope_keys_cube::sift_agg_scope_bin_filter;
use crate::agg_plan_ffi::scope_lookup_map_rt::sift_agg_scope_const_lists_equal;
use crate::agg_plan_ffi::scope_map_ffi::sift_agg_scope_map_bin_filter;
use crate::agg_plan_ffi::scope_periods_cover::sift_agg_scope_period_col;
use crate::agg_plan_ffi::scope_plan_path_rt::sift_agg_scope_index_col;
use crate::agg_plan_pl_rest_ffi::part::sift_agg_index_as_parent;
use crate::f2::preagg::pdl_pg::derived_bind::sift_derived_plan_base_oid;
use crate::r3_apv_ffi::core_a::explain::sift_agg_deparse_planning;
use crate::sys::crt::host::store_host::sift_store_ops_for_oid;
use crate::sys::csys::store_ops::sift_store_ops_may_own;

unsafe extern "C" {
    pub(super) fn sift_scope_run(
        entry: u32,
        ctx: *mut c_void,
        ext_cb: *mut c_void,
        args: *const u64,
        n: c_int,
        out4: *mut u64,
    ) -> u64;
}

mod range_win;
use range_win::op_range_win;

pub(super) fn is_marker(n: *mut c_void) -> Result<bool, SiftError> {
    if n.is_null() || node_tags(n, false).1 != 10 {
        return Ok(false);
    }
    let [args, fid] = fd_batch(n, [FD_FUNCEXPR_ARGS, FD_FUNCEXPR_FUNCID]);
    if list_q(0, u2p(args), 0, ptr::null_mut(), 0) != 4 {
        return Ok(false);
    }
    let mut fa = SiftApArgs::default();
    fa.u[0] = 5;
    fa.u[1] = fid;
    ap_op(102, &mut fa)?;
    if fa.p[0].is_null() || unsafe { CStr::from_ptr(fa.p[0].cast()) }.to_bytes() != b"in_scope" {
        return Ok(false);
    }
    let mut ns = SiftApArgs::default();
    ns.u[0] = 6;
    ns.p[0] = c"sift".as_ptr().cast_mut().cast();
    ns.i[0] = 4;
    ap_op(104, &mut ns)?;
    Ok(fa.u[0] == ns.u[0])
}

pub(super) unsafe extern "C" fn holds_marker_walk(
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
            wa.u[0] = 4;
            wa.u[1] = 0;
            wa.p[0] = n;
            wa.p[1] = holds_marker_walk as *mut c_void;
            ap_op(5, &mut wa)?;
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

pub(super) fn scope_tbl_oid(sp: *mut c_void) -> Result<u64, SiftError> {
    let [rt, lf, fc] = fd_batch(
        sp,
        [FD_SCOPEPLAN_ROOT, FD_SCOPEPLAN_LEAF, FD_SCOPEPLAN_FACT],
    );
    let relid = fd_get(u2p(if lf != 0 { lf } else { fc }), FD_RELOPTINFO_RELID);
    let mut ra = SiftApArgs::default();
    ra.u[0] = 3;
    ra.p[0] = u2p(rt);
    ra.u[1] = relid;
    ap_op(201, &mut ra)?;
    Ok(fd_get(ra.p[0], FD_RANGETBLENTRY_RELID))
}

pub(super) fn collect_legs_buf(
    ix: *mut c_void,
    out: *mut u64,
    cnt: &mut i64,
) -> Result<bool, SiftError> {
    let ss = u2p(tfn(21, sift_scope_specs as *mut c_void, &[p2u(ix)])?);
    if ss.is_null() {
        return Ok(false);
    }
    let nsp = fd_get(ss, FD_SIFTSCOPESPECS_N) as i64;
    let mut leg_buf = [0u64; 32]; // 2 * SiftScopeLeg (each <= 128 bytes)
    for o in 0..nsp {
        let n = tfn(
            144,
            sift_scope_legs as *mut c_void,
            &[p2u(ix), o as u64, p2u(leg_buf.as_mut_ptr().cast())],
        )? as i64;
        for l in 0..n {
            if *cnt >= 64 {
                break;
            }
            let lg = (p2u(leg_buf.as_ptr().cast()) + (l as u64) * 48) as usize as *mut c_void;
            let [rel, vrel, key] = fd_batch(
                lg,
                [
                    FD_SIFTSCOPELEG_REL,
                    FD_SIFTSCOPELEG_VIA_REL,
                    FD_SIFTSCOPELEG_KEY,
                ],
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

pub(super) fn op_scope(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let sp = a.p[0];
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        0 => {
            let [me, bqm, mask] = fd_batch(
                sp,
                [
                    FD_SCOPEPLAN_SPEC_MAP_EACH,
                    FD_SCOPEPLAN_BIN_QUAL_MEAS,
                    FD_SCOPEPLAN_BIN_QUAL_MASK,
                ],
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
            let br = ast_op(41, a.p[1], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
            let [nbb, me] = fd_batch(
                sp,
                [FD_SCOPEPLAN_SPEC_NBIN_BANDS, FD_SCOPEPLAN_SPEC_MAP_EACH],
            );
            if nbb == 0 && !br.is_null() && node_tags(br, false).1 == 30 {
                let [arg, args, def, ct, cc] = fd_batch(
                    br,
                    [
                        FD_CASEEXPR_ARG,
                        FD_CASEEXPR_ARGS,
                        FD_CASEEXPR_DEFRESULT,
                        FD_CASEEXPR_CASETYPE,
                        FD_CASEEXPR_CASECOLLID,
                    ],
                );
                if arg == 0 && args != 0 {
                    *a = SiftPbLeafArgs {
                        p: [
                            u2p(args),
                            u2p(def),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        ],
                        u: [1 | (me << 1), ct, cc, 0, 0, 0, 0, 0],
                        ..Default::default()
                    };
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
                SiftPbLeafArgs {
                    p: [
                        u2p(res),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [1, 0, 0, 0, 0, 0, 0, 0],
                    i: [i64::from(m), i64::from(pm), 0, 0],
                    ..Default::default()
                }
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
            let [na, nc, nbb, me, hdu, hda, mam, bqm] = fd_batch(
                sp,
                [
                    FD_SCOPEPLAN_SPEC_NAGGS,
                    FD_SCOPEPLAN_SPEC_NCOLS,
                    FD_SCOPEPLAN_SPEC_NBIN_BANDS,
                    FD_SCOPEPLAN_SPEC_MAP_EACH,
                    FD_SCOPEPLAN_SPEC_HAS_DIM_USAGE,
                    FD_SCOPEPLAN_HAS_DISTINCT_AGG,
                    FD_SCOPEPLAN_SPEC_MAP_AGG_MASK,
                    FD_SCOPEPLAN_BIN_QUAL_MASK,
                ],
            );
            let [qm, bbm, nl, cols, aggs] = fd_batch(
                sp,
                [
                    FD_SCOPEPLAN_BIN_QUAL_MEAS,
                    FD_SCOPEPLAN_SPEC_BIN_BAND_MEAS,
                    FD_SCOPEPLAN_SPEC_NLOOKUPS,
                    FD_SCOPEPLAN_SPEC_COL,
                    FD_SCOPEPLAN_SPEC_AGG,
                ],
            );
            let mut hk = false;
            for i in 0..nc as usize {
                // SCOPE_COL_KEYS == -3
                if arr_rw(u2p(cols), 4, i as u64, false, 1) as i64 == -3 {
                    hk = true;
                }
            }
            let nau = na as usize;
            let ks = mem_op(
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                (nau.max(1) * 4) as u64,
                0,
                0,
            )?;
            let fs = mem_op(
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                (nau.max(1) * 4) as u64,
                0,
                0,
            )?;
            let as_ = mem_op(
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                (nau.max(1) * 4) as u64,
                0,
                0,
            )?;
            for j in 0..nau {
                let ag = (aggs + (j as u64) * 424) as usize as *mut c_void;
                let [k, f, att] = fd_batch(
                    ag,
                    [
                        FD_SIFTAGGCALL_KIND,
                        FD_SIFTAGGCALL_FCLAUSE,
                        FD_SIFTAGGCALL_ARG_ATTNO,
                    ],
                );
                arr_rw(ks, 4, j as u64, true, k);
                arr_rw(fs, 4, j as u64, true, f);
                arr_rw(as_, 4, j as u64, true, att);
            }
            *a = SiftPbLeafArgs {
                p: [
                    ks,
                    fs,
                    as_,
                    fd_addr(sp, FD_SCOPEPLAN_SPEC_BIN_BAND_MASKS),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [
                    nbb,
                    na,
                    me | (hdu << 1) | (hda << 2) | (u64::from(hk) << 3),
                    mam,
                    bqm & 0xFF,
                    0,
                    0,
                    0,
                ],
                i: [qm as i64, bbm as i64, nl as i64, 0],
                ..Default::default()
            };
        }
        6 => {
            let [bm, bk, bmo, ngd, nkr, me, nl, gc] = fd_batch(
                sp,
                [
                    FD_SCOPEPLAN_SPEC_BY_MEMBER,
                    FD_SCOPEPLAN_SPEC_BY_KEY,
                    FD_SCOPEPLAN_SPEC_BY_MONTH,
                    FD_SCOPEPLAN_SPEC_NGROUP_DIMS,
                    FD_SCOPEPLAN_SPEC_NKEY_REL_GROUPS,
                    FD_SCOPEPLAN_SPEC_MAP_EACH,
                    FD_SCOPEPLAN_SPEC_NLOOKUPS,
                    FD_SCOPEPLAN_SPEC_GROUPED_CONST,
                ],
            );
            let [lf, rt, mc] = fd_batch(
                sp,
                [
                    FD_SCOPEPLAN_LEAF,
                    FD_SCOPEPLAN_ROOT,
                    FD_SCOPEPLAN_LAYOUT_MEMBER_COL,
                ],
            );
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
                SiftPbLeafArgs {
                    p: [
                        u2p(rt),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [1, 0, 0, 0, 0, 0, 0, 0],
                    i: [mc as i64, 0, 0, 0],
                    ..Default::default()
                }
            } else {
                SiftPbLeafArgs::default()
            };
        }
        8 => {
            let [ix, to, six, ops] = fd_batch(
                sp,
                [
                    FD_SCOPEPLAN_INDEX,
                    FD_SCOPEPLAN_TABLE_OPFAMILY,
                    FD_SCOPEPLAN_SUMMARY_INDEX,
                    FD_SCOPEPLAN_OPS,
                ],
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
            ro.u[0] = 19;
            ro.u[1] = rid;
            ro.i[0] = 1;
            ap_op(103, &mut ro)?;
            let sum = if six != 0 {
                let mut io_a = SiftApArgs::default();
                io_a.u[0] = 20;
                io_a.u[1] = fd_get(u2p(six), FD_INDEXOPTINFO_INDEXOID);
                io_a.i[0] = 1;
                ap_op(103, &mut io_a)?;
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
            let ops = tfn(27, sift_store_ops_for_oid as *mut c_void, &[rid, 1])?;
            fd_set(sp, FD_SCOPEPLAN_OPS, ops);
            if ops == 0 || fd_get(u2p(ops), FD_SIFTSTOREOPS_SCOPE) != fd_get(sp, FD_SCOPEPLAN_SCOPE)
            {
                a.u[0] = 0;
                return Ok(());
            }
            let mut to = SiftApArgs::default();
            to.u[0] = 18;
            to.u[1] = rid;
            to.i[0] = 1;
            ap_op(103, &mut to)?;
            ap.p[0] = sp;
            ap.p[1] = to.p[0];
            ap.u[2] = 0;
            a.u[0] = op_e(1, 12, ap)?.u[0];
            let mut tc = SiftApArgs::default();
            tc.u[0] = 10;
            tc.p[0] = to.p[0];
            tc.i[0] = 0;
            ap_op(103, &mut tc)?;
        }
        10 => {
            let ix = a.p[1];
            let [pred, pok, hyp, am, ioid] = fd_batch(
                ix,
                [
                    FD_INDEXOPTINFO_INDPRED,
                    FD_INDEXOPTINFO_PREDOK,
                    FD_INDEXOPTINFO_HYPOTHETICAL,
                    FD_INDEXOPTINFO_RELAM,
                    FD_INDEXOPTINFO_INDEXOID,
                ],
            );
            if (pred != 0 && pok == 0)
                || hyp != 0
                || tfn(7, sift_store_ops_may_own as *mut c_void, &[am, 0])? == 0
            {
                a.u[0] = 0;
                return Ok(());
            }
            let ops = tfn(27, sift_store_ops_for_oid as *mut c_void, &[ioid, 0])?;
            fd_set(sp, FD_SCOPEPLAN_OPS, ops);
            if ops == 0 || fd_get(u2p(ops), FD_SIFTSTOREOPS_SCOPE) != fd_get(sp, FD_SCOPEPLAN_SCOPE)
            {
                a.u[0] = 0;
                return Ok(());
            }
            for i in 0..list_q(0, u2p(pred), 0, ptr::null_mut(), 0) as i64 {
                let pr = u2p(list_q(1, u2p(pred), i, ptr::null_mut(), 0));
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
            io_a.u[0] = 20;
            io_a.u[1] = ioid;
            io_a.i[0] = 1;
            ap_op(103, &mut io_a)?;
            ap.p[0] = sp;
            ap.p[1] = io_a.p[0];
            ap.u[2] = 0;
            a.u[0] = op_e(1, 12, ap)?.u[0];
            let mut ic = SiftApArgs::default();
            ic.u[0] = 12;
            ic.p[0] = io_a.p[0];
            ic.i[0] = 0;
            ap_op(103, &mut ic)?;
        }
        11 => {
            let [rl, ix] = [a.p[1], a.p[2]];
            let to = scope_tbl_oid(sp)?;
            fd_set(sp, FD_SCOPEPLAN_SUMMARY_INDEX, 0);
            ap.p[0] = sp;
            ap.u[2] = 3;
            let sc_fl = op_e(1, 12, ap)?.u[0];
            let [pred, pok, hyp, ioid] = fd_batch(
                ix,
                [
                    FD_INDEXOPTINFO_INDPRED,
                    FD_INDEXOPTINFO_PREDOK,
                    FD_INDEXOPTINFO_HYPOTHETICAL,
                    FD_INDEXOPTINFO_INDEXOID,
                ],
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
            ho.u[0] = 18;
            ho.u[1] = to;
            ho.i[0] = 1;
            ap_op(103, &mut ho)?;
            let oid = tfn(
                61,
                sift_derived_plan_base_oid as *mut c_void,
                &[p2u(ho.p[0]), ioid],
            )?;
            let mut hc = SiftApArgs::default();
            hc.u[0] = 10;
            hc.p[0] = ho.p[0];
            hc.i[0] = 0;
            ap_op(103, &mut hc)?;
            if oid == 0 {
                a.u[0] = 2;
                return Ok(());
            }
            let mut bs = ptr::null_mut();
            if oid != to {
                let il = u2p(fd_get(rl, FD_RELOPTINFO_INDEXLIST));
                for i in 0..list_q(0, il, 0, ptr::null_mut(), 0) as i64 {
                    let cd = u2p(list_q(1, il, i, ptr::null_mut(), 0));
                    let [coid, cpr, cpk] = fd_batch(
                        cd,
                        [
                            FD_INDEXOPTINFO_INDEXOID,
                            FD_INDEXOPTINFO_INDPRED,
                            FD_INDEXOPTINFO_PREDOK,
                        ],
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
            let ops = tfn(
                27,
                sift_store_ops_for_oid as *mut c_void,
                &[oid, u64::from(bs.is_null())],
            )?;
            fd_set(sp, FD_SCOPEPLAN_OPS, ops);
            if ops == 0 || fd_get(u2p(ops), FD_SIFTSTOREOPS_SCOPE) != fd_get(sp, FD_SCOPEPLAN_SCOPE)
            {
                a.u[0] = 0;
                return Ok(());
            }
            let mut bo = SiftApArgs::default();
            bo.u[0] = 19;
            bo.u[1] = oid;
            bo.i[0] = 1;
            ap_op(103, &mut bo)?;
            let sr = if (sc_fl & 2) != 0 {
                let mut so = SiftApArgs::default();
                so.u[0] = 20;
                so.u[1] = ioid;
                so.i[0] = 1;
                ap_op(103, &mut so)?;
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
                sc.u[0] = 12;
                sc.p[0] = sr;
                sc.i[0] = 0;
                ap_op(103, &mut sc)?;
            }
            let mut bc = SiftApArgs::default();
            bc.u[0] = 11;
            bc.p[0] = bo.p[0];
            bc.i[0] = 0;
            ap_op(103, &mut bc)?;
            *a = SiftPbLeafArgs {
                p: [
                    bs,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [3, st, 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
        }
        12 => {
            let [rt, lf, fc] = fd_batch(
                sp,
                [FD_SCOPEPLAN_ROOT, FD_SCOPEPLAN_LEAF, FD_SCOPEPLAN_FACT],
            );
            let fid = fd_get(u2p(fc), FD_RELOPTINFO_RELID);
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
                u2p(list_q(1, u2p(rtb), rti as i64 - 1, ptr::null_mut(), 0)),
                FD_RANGETBLENTRY_SUBQUERY,
            ));
            let [tl, art] = fd_batch(aq, [FD_QUERY_TARGETLIST, FD_QUERY_RTABLE]);
            let [lrel, lkey] = fd_batch(a.p[1], [FD_SIFTSCOPELEG_REL, FD_SIFTSCOPELEG_KEY]);
            a.i[0] = 0;
            for i in 0..list_q(0, u2p(tl), 0, ptr::null_mut(), 0) as i64 {
                let te = u2p(list_q(1, u2p(tl), i, ptr::null_mut(), 0));
                let ex = u2p(fd_get(te, FD_TARGETENTRY_EXPR));
                if node_tags(ex, false).1 == 6 && fd_get(ex, FD_VAR_VARATTNO) == lkey {
                    let vr = u2p(list_q(
                        1,
                        u2p(art),
                        fd_get(ex, FD_VAR_VARNO) as i64 - 1,
                        ptr::null_mut(),
                        0,
                    ));
                    if fd_get(vr, FD_RANGETBLENTRY_RELID) == lrel {
                        a.i[0] = fd_get(te, FD_TARGETENTRY_RESNO) as i64;
                        return Ok(());
                    }
                }
            }
        }
        _ => return scope_b::op_scope_part(a),
    }
    Ok(())
}

pub(super) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    if op == 1026 {
        op_range_win(a)
    } else {
        op_scope(a)
    }
}
