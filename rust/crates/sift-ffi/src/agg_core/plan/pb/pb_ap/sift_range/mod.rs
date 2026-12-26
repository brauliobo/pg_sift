//! `PBO_SIFT_PLAN_CALL` (1012) and `PBO_RANGE_PG` (1025) over `ap_host`.

mod sift_b;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{op_d, op_e, p2u, tfn, u2p};
use crate::agg_core::plan::pb::SiftPbLeafArgs;
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op, ap_q, arr_rw, ast_op, bms_op, bms_q, fd_addr, fd_batch, fd_get, fd_set,
    list_op, list_q, make_node_op, node_tags,
};

use crate::agg_core::exec::cube_approx::sift_agg_path_avg_needs_check;
use crate::agg_core::exec::distinct_key::sift_dkey_datum_type;
use crate::agg_core::exec::misc::sift_agg_unforced;
use crate::agg_core::plan::pb::exports::sift_agg_card_leaf;
use crate::agg_core::plan::pb::exports::sift_agg_const_array_len;
use crate::agg_core::plan::pb::exports::sift_agg_cte_root;
use crate::agg_core::plan::pb::exports::sift_agg_lead_heap_att;
use crate::agg_core::plan::pb::exports::sift_agg_range_join_list_vals;
use crate::agg_core::plan::pb::exports::sift_agg_reads_other_score;
use crate::agg_core::plan::pb::exports::sift_agg_scope_spec_unpack;
use crate::agg_core::plan::plan_emit_cost::sift_agg_plan_read_share;
use crate::agg_core::plan::qual_exports::sift_agg_bq_pg_clauses;
use crate::agg_core::plan::qual_exports::sift_agg_json_member;
use crate::agg_core_b_ffi::col_scan::sift_agg_col_scan_rel_paths;
use crate::agg_core_b_ffi::shells::sift_text_bytes_equal;
use crate::agg_plan_ffi::cost::sift_card_mean;
use crate::agg_plan_pl_rest_ffi::plan_core::sift_agg_index_owned;
use crate::agg_plan_pl_rest_ffi::tail_b_c::sift_agg_nulled_placeholder;
use crate::agg_pwt_ffi::par_node::sift_agg_par_participants;
use crate::agg1_exec_ffi::group_ext::sift_agg_ext_kind;
use crate::f2_store::meta::mstats::sift_mstats_hash_bytes;
use crate::f2e_f2agg_ffi::card_mstats::sift_agg_preagg_granule_cells;
use crate::ile::host_spec::sift_agg_spec_unpack;
use crate::ile::keys_src::sift_agg_rel_has_source;
use crate::ile::keys_src::sift_agg_rel_scannable;
use crate::ile::keys_src::sift_agg_table_lead;
use crate::ile::safety::agg_query_has_rls;
use crate::ile::safety::agg_rel_security_ok;
use crate::ile::safety::agg_rte_has_rls;
use crate::ile::safety_pred::agg_index_col;
use crate::ile::safety_pred::agg_node_has_exec_param;
use crate::ile::safety_pred::agg_node_has_extern_param;
use crate::ile::safety_pred::agg_node_has_param;
use crate::ile::sip_plan::sift_agg_sip_rel_paths;
use crate::ile::unique_key::sift_agg_rel_unique_in_bound;
use crate::ile::util::sift_agg_index_addr_frac;
use crate::ile::util::sift_agg_rel_card_leaf;
use crate::ile::util::sift_agg_rel_card_view;
use crate::ile::util::sift_node_hash;
use crate::r3_tbl2_ffi::table_am_router::sift_tbl_is_f1_oid;
use crate::sys::crt::host::sql_misc::sift_argext_aggref_dir;
use crate::sys::crt::host::store_host::sift_store_ops_for_oid;
use crate::sys::csys::store_ops::sift_store_ops_may_own;

use crate::agg_plan_ffi::ap_pg_externs::sift_vis_nblocks;

unsafe extern "C" {
    pub(super) fn pull_paramids(expr: *mut c_void) -> *mut c_void;
    pub(super) fn sift_agg_proj_sort_derived_oid(cs: *const c_void) -> u32;
}

mod range;
use range::op_range;

pub(super) fn card_col_stats(
    vw: *mut c_void,
    col: u64,
) -> Result<Option<(u64, u64, u64, i64, i64, f64, f64)>, SiftError> {
    let cs = crate::agg_plan_ffi::ap_inlines::sift_card_col(vw, col)?;
    if cs.is_null() {
        return Ok(None);
    }
    let [fl, tot, nl, mn, mx, ov] = fd_batch(
        cs,
        [
            FD_SIFTCOLCARDSTATS_FLAGS,
            FD_SIFTCOLCARDSTATS_TOTAL_ROWS,
            FD_SIFTCOLCARDSTATS_NULL_ROWS,
            FD_SIFTCOLCARDSTATS_MIN_I64,
            FD_SIFTCOLCARDSTATS_MAX_I64,
            FD_SIFTCOLCARDSTATS_ZONE_OVERLAP_RATIO,
        ],
    );
    let mean = if tot > 0 {
        f64::from_bits(tfn(41, sift_card_mean as *mut c_void, &[p2u(cs)])?)
    } else {
        0.0
    };
    Ok(Some((
        fl,
        tot,
        nl,
        mn as i64,
        mx as i64,
        mean,
        f64::from_bits(ov),
    )))
}

pub(super) fn elem_op(ty: u32, strat: i64) -> Result<u64, SiftError> {
    let mut tc = SiftApArgs::default();
    tc.u[0] = 1;
    tc.u[1] = u64::from(ty);
    tc.i[0] = 0x200; // TYPECACHE_BTREE_OPFAMILY
    ap_op(103, &mut tc)?;
    if tc.u[3] == 0 {
        return Ok(0);
    }
    let mut om = SiftApArgs::default();
    om.u[0] = 10;
    om.u[1] = tc.u[3];
    om.u[2] = tc.u[7];
    om.u[3] = tc.u[7];
    om.i[0] = strat;
    ap_op(102, &mut om)?;
    Ok(om.u[0])
}

pub(super) fn op_sift_call(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        0 => {
            a.u[0] = tfn(
                1,
                sift_agg_nulled_placeholder as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1])],
            )?
        }
        1 => {
            let hit = tfn(0, agg_query_has_rls as *mut c_void, &[p2u(a.p[0])])? != 0
                || tfn(
                    1,
                    agg_rel_security_ok as *mut c_void,
                    &[p2u(a.p[0]), p2u(a.p[1])],
                )? == 0
                || tfn(
                    9,
                    sift_agg_reads_other_score as *mut c_void,
                    &[p2u(a.p[0]), a.u[1]],
                )? != 0;
            a.u[0] = u64::from(hit);
        }
        2 => {
            a.u[0] = u64::from(
                crate::agg_plan_ffi::ap_inlines::sift_agg_rte_stored(a.p[2])
                    && tfn(
                        1,
                        sift_agg_rel_has_source as *mut c_void,
                        &[p2u(a.p[0]), p2u(a.p[1])],
                    )? != 0,
            )
        }
        3 => {
            a.u[0] = tfn(
                1,
                agg_rel_security_ok as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1])],
            )? | (u64::from(crate::agg_plan_ffi::ap_inlines::sift_agg_rte_stored(a.p[2]))
                << 1)
        }
        4 => {
            a.p[0] = crate::agg_plan_ffi::ap_inlines::sift_pg_catalog_opname(a.u[1], a.u[2])?;
            a.u[0] = tfn(5, sift_text_bytes_equal as *mut c_void, &[a.u[3]])?;
        }
        5 => {
            let p0 = ast_op(41, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
            let p1 = if !a.p[1].is_null() {
                ast_op(41, a.p[1], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
            } else {
                ptr::null_mut()
            };
            a.p[0] = p0;
            a.p[1] = p1;
        }
        6 => a.u[0] = crate::agg_plan_ffi::ap_inlines::sift_base_type(a.u[1])?,
        7 => {
            let cs = a.p[0];
            let po = tfn(
                199,
                sift_agg_proj_sort_derived_oid as *mut c_void,
                &[p2u(cs)],
            )?;
            let (mut dp, mut dl, mut ss) = (0u64, 0u64, 0u64);
            let mut so = ptr::null_mut();
            let mut id_a = SiftApArgs::default();
            id_a.u[0] = 7;
            id_a.p[0] = cs;
            let flags = ap_q(11, &mut id_a);
            let cp = u2p(fd_get(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE));
            if (flags & 8) != 0 && !cp.is_null() {
                let scopes = u2p(list_q(1, cp, 0, ptr::null_mut(), 0));
                for i in 0..list_q(0, scopes, 0, ptr::null_mut(), 0) as i64 {
                    let sc = u2p(tfn(
                        21,
                        sift_agg_scope_spec_unpack as *mut c_void,
                        &[list_q(1, scopes, i, ptr::null_mut(), 0)],
                    )?);
                    if !sc.is_null() {
                        let soid = fd_get(sc, FD_SCOPESPEC_SUMMARY_OID);
                        if soid != 0 {
                            so = list_op(2, so, ptr::null_mut(), 0, soid)?.p[0];
                        }
                    }
                }
            }
            if (flags & 4) != 0 && !cp.is_null() {
                let sp = u2p(tfn(22, sift_agg_spec_unpack as *mut c_void, &[p2u(cp), 0])?);
                if !sp.is_null() {
                    let [p_, l_, rt] = fd_batch(
                        sp,
                        [
                            FD_SIFTAGGSPEC_DERIVED_PREAGG,
                            FD_SIFTAGGSPEC_DERIVED_LIST_PREAGG,
                            FD_SIFTAGGSPEC_ROUTE,
                        ],
                    );
                    dp = p_;
                    dl = l_;
                    ss = if rt != 0 {
                        fd_get(u2p(rt), FD_SIFTAGGSCOPEROUTE_SUMMARY_OID)
                    } else {
                        0
                    };
                    crate::agg_plan_ffi::ap_inlines::sift_agg_spec_free(sp)?;
                }
            }
            *a = SiftPbLeafArgs {
                p: [
                    so,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [po, dp, dl, ss, 0, 0, 0, 0],
                ..Default::default()
            };
        }
        8 => a.u[0] = u64::from(crate::agg_plan_ffi::ap_inlines::sift_collate_is_c(a.u[1])?),
        9 => {
            ap.u[0] = 8;
            ap.u[1] = a.u[1];
            ap_op(103, &mut ap)?;
            a.u[0] = tfn(5, sift_tbl_is_f1_oid as *mut c_void, &[ap.u[0]])?;
        }
        10 => a.u[0] = tfn(199, sift_agg_const_array_len as *mut c_void, &[p2u(a.p[0])])?,
        11 => a.u[0] = tfn(5, sift_agg_rel_scannable as *mut c_void, &[a.u[1]])?,
        12 => a.u[0] = tfn(0, sift_agg_index_owned as *mut c_void, &[p2u(a.p[0])])?,
        13 => {
            a.d[0] = f64::from_bits(tfn(
                50,
                sift_agg_unforced as *mut c_void,
                &[a.d[0].to_bits()],
            )?)
        }
        14 => {
            a.d[0] = f64::from_bits(tfn(
                194,
                sift_agg_par_participants as *mut c_void,
                &[a.i[0] as u64],
            )?)
        }
        15 => {
            let cp = fd_get(a.p[0], FD_CUSTOMSCAN_CUSTOM_PRIVATE);
            let sp = if cp != 0 {
                u2p(tfn(22, sift_agg_spec_unpack as *mut c_void, &[cp, 0])?)
            } else {
                ptr::null_mut()
            };
            let mut f = -1.0f64;
            if !sp.is_null() {
                let [rid, it, ext] = fd_batch(
                    sp,
                    [
                        FD_SIFTAGGSPEC_RELID,
                        FD_SIFTAGGSPEC_IS_TABLE,
                        FD_SIFTAGGSPEC_EXT,
                    ],
                );
                if ext != 0 {
                    let [un, gl, img] = fd_batch(
                        u2p(ext),
                        [
                            FD_SIFTAGGEXT_UNNEST,
                            FD_SIFTAGGEXT_ELEM_GROUP_LEAF,
                            FD_SIFTAGGEXT_ELEM_IMAGE,
                        ],
                    );
                    if un != 0 && (gl as i64) >= 0 && img == 0 {
                        let vw = u2p(tfn(
                            27,
                            sift_agg_rel_card_view as *mut c_void,
                            &[rid, u64::from(it != 0)],
                        )?);
                        if !vw.is_null() {
                            if let Some((_, tot, nl, _, _, mean, _)) =
                                card_col_stats(vw, gl as u32 as u64)?
                            {
                                if tot > 0 {
                                    f = mean * (1.0 - (nl as f64) / (tot as f64));
                                }
                            }
                        }
                    }
                }
                crate::agg_plan_ffi::ap_inlines::sift_agg_spec_free(sp)?;
            }
            a.d[0] = f;
        }
        16 => {
            let (mut ca, mut cb) = (0.0f64, 0.0f64);
            let (da, ca) = crate::agg_plan_ffi::ap_inlines::sift_plan_disabled(a.p[0]);
            let (db, cb) = crate::agg_plan_ffi::ap_inlines::sift_plan_disabled(a.p[1]);
            *a = SiftPbLeafArgs {
                i: [da, db, 0, 0],
                d: [ca, cb, 0.0, 0.0, 0.0, 0.0],
                ..Default::default()
            };
        }
        17 => {
            let p = a.p[0];
            let [rt, rw, sc, ix, rid, kr, ks] = fd_batch(
                p,
                [
                    FD_AGGPLAN_SPEC_ROUTE,
                    FD_AGGPLAN_ROUTE_WHY,
                    FD_AGGPLAN_SCAN,
                    FD_AGGPLAN_INDEX,
                    FD_AGGPLAN_RELID,
                    FD_AGGPLAN_SPEC_KEY_RUNS,
                    FD_AGGPLAN_SPEC_KEY_SHARE,
                ],
            );
            let sv = if rt != 0 {
                fd_get(u2p(rt), FD_SIFTAGGSCOPEROUTE_SHARE)
            } else {
                (-1.0f64).to_bits()
            };
            let kp = f64::from_bits(tfn(
                43,
                sift_agg_plan_read_share as *mut c_void,
                &[p2u(p), a.d[0].to_bits()],
            )?);
            if rt != 0 {
                fd_set(u2p(rt), FD_SIFTAGGSCOPEROUTE_SHARE, sv);
            }
            let why = if rt != 0 {
                fd_get(u2p(rt), FD_SIFTAGGSCOPEROUTE_WHY)
            } else {
                rw
            };
            let oid = if ix != 0 {
                fd_get(u2p(ix), FD_INDEXOPTINFO_INDEXOID)
            } else {
                rid
            };
            let (riu, gr) = if sc != 0 {
                let [r_, g_] = fd_batch(
                    u2p(sc),
                    [
                        FD_SIFTAGGAGGPRICE_ROWS_IN_UNITS,
                        FD_SIFTAGGAGGPRICE_GRANULE_ROWS,
                    ],
                );
                (f64::from_bits(r_), f64::from_bits(g_))
            } else {
                (0.0, 1.0)
            };
            *a = SiftPbLeafArgs {
                p: [
                    u2p(why),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [u64::from(sc != 0), oid, 0, 0, 0, 0, 0, 0],
                i: [kr as i64, 0, 0, 0],
                d: [kp, riu, gr, f64::from_bits(ks), 0.0, 0.0],
            };
        }
        18 => a.i[0] = tfn(56, sift_argext_aggref_dir as *mut c_void, &[p2u(a.p[0])])? as i64,
        19 => {
            let mut k = 0u32;
            a.u[0] = tfn(
                15,
                sift_agg_ext_kind as *mut c_void,
                &[p2u(a.p[0]), a.u[1], p2u((&mut k as *mut u32).cast())],
            )?;
            a.u[1] = u64::from(k);
        }
        20 => {
            fd_set(a.p[0], FD_SIFTAGGCALL_KIND, a.u[1]);
            let sep = if fd_get(a.p[1], FD_CONST_CONSTISNULL) != 0 {
                0
            } else {
                ap.u[0] = 6;
                ap.u[1] = fd_get(a.p[1], FD_CONST_CONSTVALUE);
                ap_op(106, &mut ap)?;
                p2u(ap.p[1])
            };
            fd_set(a.p[0], FD_SIFTAGGCALL_SEP, sep);
        }
        21 | 22 => {
            let is22 = a.u[0] == 22;
            let ty = a.u[1];
            let cls = crate::agg_plan_ffi::ap_inlines::sift_agg_class(ty);
            let dk = tfn(5, sift_dkey_datum_type as *mut c_void, &[ty])?;
            let av = u64::from(crate::agg_plan_ffi::ap_inlines::sift_agg_arg_val_type(ty));
            let pa = if is22 {
                tfn(
                    0,
                    sift_agg_path_avg_needs_check as *mut c_void,
                    &[p2u(a.p[0])],
                )?
            } else {
                0
            };
            *a = SiftPbLeafArgs {
                u: [cls, dk | (av << 1) | (pa << 2), 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
        }
        23 => {
            a.u[0] = u64::from(crate::agg_plan_ffi::ap_inlines::agg_refused_at(
                a.p[0], a.u[1], a.p[1],
            ))
        }
        24 => {
            ap.u[0] = 15;
            ap.u[1] = a.u[1];
            ap.i[0] = 1;
            ap_op(103, &mut ap)?;
            a.p[0] = ap.p[0];
        }
        25 => {
            let xs = [p2u(a.p[0]), p2u(a.p[1])];
            a.p[0] = u2p(crate::agg_plan_ffi::ap_inlines::sift_pt_run(
                16,
                ptr::null_mut(),
                None,
                &xs,
            )?);
        }
        26 => {
            a.u[0] = if a.u[1] != 0 {
                crate::agg_plan_ffi::ap_inlines::sift_agg_class(a.u[1])
            } else {
                0
            };
            a.i[0] = tfn(
                215,
                agg_index_col as *mut c_void,
                &[p2u(a.p[0]), a.i[0] as u64],
            )? as i64;
        }
        27 => {
            let ix = a.p[0];
            let ic = tfn(215, agg_index_col as *mut c_void, &[p2u(ix), a.i[0] as u64])? as i64;
            let lf = if ic >= 0 {
                tfn(57, sift_agg_card_leaf as *mut c_void, &[p2u(ix), ic as u64])? as i64
            } else {
                -1
            };
            let [hyp, ioid] =
                fd_batch(ix, [FD_INDEXOPTINFO_HYPOTHETICAL, FD_INDEXOPTINFO_INDEXOID]);
            let vw = if hyp == 0 && lf >= 0 {
                u2p(tfn(27, sift_agg_rel_card_view as *mut c_void, &[ioid, 0])?)
            } else {
                ptr::null_mut()
            };
            let mut hit = false;
            if !vw.is_null() {
                if let Some((fl, _, _, _, _, _, _)) = card_col_stats(vw, lf as u32 as u64)? {
                    let [cnl, cty, cv] = fd_batch(
                        a.p[1],
                        [
                            FD_CONST_CONSTISNULL,
                            FD_CONST_CONSTTYPE,
                            FD_CONST_CONSTVALUE,
                        ],
                    );
                    if (fl & 512) != 0 && cnl == 0 && (cty == 25 || cty == 1043) {
                        let mut dt = SiftApArgs::default();
                        dt.u[0] = 6;
                        dt.u[1] = cv;
                        ap_op(106, &mut dt)?;
                        let h = tfn(
                            216,
                            sift_mstats_hash_bytes as *mut c_void,
                            &[p2u(dt.p[0]), dt.u[0]],
                        )?;
                        *a = SiftPbLeafArgs {
                            u: [1, h, 0, 0, 0, 0, 0, 0],
                            i: [lf, 0, 0, 0],
                            ..Default::default()
                        };
                        hit = true;
                    }
                }
            }
            if !hit {
                *a = SiftPbLeafArgs::default();
            }
        }
        28 => a.u[0] = tfn(0, agg_node_has_extern_param as *mut c_void, &[p2u(a.p[0])])?,
        29 => {
            let e = a.p[0];
            let ix = a.p[1];
            let is_not = ast_op(3, e, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0] != 0;
            let not_arg = if is_not {
                ast_op(39, e, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
            } else {
                ptr::null_mut()
            };
            let ab = is_not && node_tags(not_arg, false).1 == 9;
            let inn = if ab { not_arg } else { e };
            let itag = node_tags(inn, false).1;
            let (mut dc, mut ky) = (ptr::null_mut(), ptr::null_mut());
            if itag == 9 {
                let [args, opno] = fd_batch(inn, [FD_OPEXPR_ARGS, FD_OPEXPR_OPNO]);
                if list_q(0, u2p(args), 0, ptr::null_mut(), 0) == 2 {
                    let mut oa = SiftApArgs::default();
                    oa.u[0] = 4;
                    oa.u[1] = opno;
                    ap_op(102, &mut oa)?;
                    let a2 = u2p(list_q(1, u2p(args), 1, ptr::null_mut(), 0));
                    // F_JSONB_EXISTS == 4047
                    if oa.u[0] == 4047
                        && node_tags(a2, false).1 == 7
                        && fd_get(a2, FD_CONST_CONSTISNULL) == 0
                    {
                        dc = ast_op(
                            41,
                            u2p(list_q(1, u2p(args), 0, ptr::null_mut(), 0)),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            0,
                            0,
                            0,
                            0,
                        )?
                        .p[0];
                        let mut ta = SiftApArgs::default();
                        ta.u[0] = 11;
                        ta.u[1] = fd_get(a2, FD_CONST_CONSTVALUE);
                        ap_op(106, &mut ta)?;
                        ky = ta.p[0];
                    }
                }
            } else if itag == 11 {
                let [air, ntt, arg] = fd_batch(
                    inn,
                    [
                        FD_NULLTEST_ARGISROW,
                        FD_NULLTEST_NULLTESTTYPE,
                        FD_NULLTEST_ARG,
                    ],
                );
                if air == 0 && ntt == 1 {
                    let (mut v, mut k) = (ptr::null::<c_void>(), ptr::null::<core::ffi::c_char>());
                    if tfn(
                        4,
                        sift_agg_json_member as *mut c_void,
                        &[
                            arg,
                            1,
                            p2u((&mut v as *mut *const c_void).cast()),
                            p2u((&mut k as *mut *const core::ffi::c_char).cast()),
                        ],
                    )? != 0
                    {
                        dc = ast_op(
                            41,
                            v.cast_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            0,
                            0,
                            0,
                            0,
                        )?
                        .p[0];
                        ky = k.cast_mut().cast();
                    }
                }
            }
            let mut lf = -1i64;
            if !ky.is_null() && !ix.is_null() && !dc.is_null() && node_tags(dc, false).1 == 6 {
                let [vn, vl, vt, va] = fd_batch(
                    dc,
                    [
                        FD_VAR_VARNO,
                        FD_VAR_VARLEVELSUP,
                        FD_VAR_VARTYPE,
                        FD_VAR_VARATTNO,
                    ],
                );
                if vn == a.u[1] && vl == 0 && vt == 3802 {
                    let cl = tfn(215, agg_index_col as *mut c_void, &[p2u(ix), va])? as i64;
                    if cl >= 0 {
                        let ioid = fd_get(ix, FD_INDEXOPTINFO_INDEXOID);
                        let ops = u2p(tfn(27, sift_store_ops_for_oid as *mut c_void, &[ioid, 0])?);
                        let mut oa = SiftApArgs::default();
                        oa.u[0] = 11;
                        oa.p[0] = ops;
                        ap_q(11, &mut oa);
                        if (oa.u[2] & (1 << 14)) != 0 {
                            let mut ms = SiftApArgs::default();
                            ms.u[0] = 12;
                            ms.p[0] = ky;
                            ms.u[1] = 1;
                            let ks = make_node_op(&mut ms)?;
                            let kl = list_op(5, ks, ptr::null_mut(), 0, 0)?.p[0];
                            let ins = [ioid, 0, (cl + 1) as u64, p2u(kl)];
                            let mut ka = SiftApArgs::default();
                            ka.u[0] = 7;
                            ka.u[1] = 13;
                            ka.p[0] = ops;
                            ka.p[2] = ins.as_ptr().cast_mut().cast();
                            ap_op(405, &mut ka)?;
                            lf = ka.u[0] as i64;
                        }
                    }
                }
            }
            *a = SiftPbLeafArgs {
                u: [u64::from(lf >= 0), u64::from(ab), 0, 0, 0, 0, 0, 0],
                i: [lf, 0, 0, 0],
                ..Default::default()
            };
        }
        30 => {
            ap.p = a.p;
            ap.u[2] = a.u[1];
            ap.u[3] = a.u[2];
            let _ = op_d(4, 2, ap)?;
        }
        31 => {
            a.u[0] = tfn(
                1,
                agg_rte_has_rls as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1])],
            )?
        }
        32 => {
            let mut mr = 0u32;
            a.u[0] = tfn(
                1,
                sift_agg_rel_unique_in_bound as *mut c_void,
                &[p2u(a.p[0]), p2u((&mut mr as *mut u32).cast())],
            )?;
            a.u[1] = u64::from(mr);
        }
        33 => {
            let mut mr = 0u32;
            a.u[0] = u64::from(
                crate::agg_plan_ffi::ap_inlines::sift_rel_unique_bound(a.p[0], a.p[1])?
                    || (a.d[0] > 0.0
                        && tfn(
                            1,
                            sift_agg_rel_unique_in_bound as *mut c_void,
                            &[p2u(a.p[1]), p2u((&mut mr as *mut u32).cast())],
                        )? != 0),
            );
        }
        34 => {
            a.p[0] = u2p(tfn(
                27,
                sift_agg_rel_card_view as *mut c_void,
                &[a.u[1], u64::from(a.u[2] != 0)],
            )?)
        }
        _ => return sift_b::op_sift_call_part(a),
    }
    Ok(())
}

pub(super) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    if op == 1012 {
        op_sift_call(a)
    } else {
        op_range(a)
    }
}
