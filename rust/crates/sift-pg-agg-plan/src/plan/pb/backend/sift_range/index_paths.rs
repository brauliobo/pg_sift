#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::{pack, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

pub fn op_sift_call_part(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        35 => {
            invoke::call!(
                sift_agg_sip_rel_paths,
                void_ptr_ptr_u32_ptr,
                p2u(a.p[0]),
                p2u(a.p[1]),
                a.u[1],
                p2u(a.p[2])
            )?;
            invoke::call!(
                sift_agg_col_scan_rel_paths,
                void_ptr_ptr_u32_ptr,
                p2u(a.p[0]),
                p2u(a.p[1]),
                a.u[1],
                p2u(a.p[2])
            )?;
        }
        36 | 39 => {
            a.i[0] =
                invoke::call!(sift_agg_rel_card_leaf, int_u32_u32, a.u[1], a.i[0] as u64)? as i64
        }
        37 => {
            let g7 = crate::plan::host::snapshot::store_settings();
            let hm = pg_leaf::hash_limit()?;
            read_fields!(
                a.p[0],
                rid = FD_SIFTAGGSPEC_RELID,
                it = FD_SIFTAGGSPEC_IS_TABLE,
                nk = FD_SIFTAGGSPEC_NKEYS,
                na = FD_SIFTAGGSPEC_NAGGS
            );
            *a = SiftPbLeafArgs::default()
                .with_u(&[
                    g7.slot_sizes & 0xFFFF,
                    (g7.slot_sizes >> 16) & 0xFFFF,
                    rid,
                    it,
                ])
                .with_i(&[nk as i64, na as i64])
                .with_d(&[hm as f64]);
        }
        40 => {
            let [rt, rl, ix, sp] = [a.p[0], a.p[1], a.p[2], a.p[3]];
            let ops = if !ix.is_null() && fd_get(ix, FD_INDEXOPTINFO_HYPOTHETICAL) == 0 {
                u2p(invoke::call!(
                    sift_store_ops_for_oid,
                    ptr_u32_bool,
                    fd_get(ix, FD_INDEXOPTINFO_INDEXOID),
                    0
                )?)
            } else {
                ptr::null_mut()
            };
            pack!(ap, p = [ops], u[2] = [1]);
            let r = op_e(1, 13, ap)?;
            let ext = fd_get(sp, FD_SIFTAGGSPEC_EXT);
            a.u[0] = u64::from(
                (r.u[0] & 1) != 0
                    && if ext != 0 {
                        fd_get(u2p(ext), FD_SIFTAGGEXT_UNNEST) != 0 && (r.u[0] & 2) != 0
                    } else {
                        read_fields!(
                            rl,
                            rok = FD_RELOPTINFO_RELOPTKIND,
                            tpr = FD_RELOPTINFO_TOP_PARENT_RELIDS,
                            rids = FD_RELOPTINFO_RELIDS
                        );
                        // RELOPT_OTHER_MEMBER_REL == 2
                        crate::plan::host::client::bitmap(u2p(fd_get(
                            rt,
                            FD_PLANNERINFO_ALL_BASERELS,
                        )))
                        .equals(crate::plan::host::client::bitmap(u2p(
                            if rok == 2 { tpr } else { rids },
                        )))
                    },
            );
        }
        41 => {
            let ioid = fd_get(a.p[0], FD_INDEXOPTINFO_INDEXOID);
            let ops = u2p(invoke::call!(
                sift_store_ops_for_oid,
                ptr_u32_bool,
                ioid,
                0
            )?);
            ap.p[0] = ops;
            ap.p[1] = a.p[1];
            ap.p[2] = a.p[2];
            ap.u[2] = 2;
            ap.u[3] = ioid;
            a.d[0] = op_e(1, 13, ap)?.d[0];
        }
        42 => a.i[0] = invoke::call!(sift_agg_table_lead, i16_u32, a.u[1])? as i64,
        43 => {
            let ops = u2p(invoke::call!(
                sift_store_ops_for_oid,
                ptr_u32_bool,
                a.u[1],
                0
            )?);
            ap.p[0] = ops;
            ap.p[1] = a.p[0];
            ap.u[2] = 0;
            ap.u[3] = a.u[1];
            a.d[0] = op_e(1, 13, ap)?.d[0];
        }
        45 => crate::plan::host::inlines::sift_stat_add(25, a.u[1] as i64)?, // SIFT_STAT_QUAL_ESTIMATED == 25
        47 => a.u[0] = invoke::call!(sift_store_ops_may_own, bool_u32_bool, a.u[1], 0)?,
        48 => {
            let [rt, sp] = [a.p[0], a.p[1]];
            read_fields!(
                sp,
                np = FD_SIFTAGGSPEC_NPARTS,
                mk = FD_SIFTAGGSPEC_MARKER,
                ti = FD_SIFTAGGSPEC_TEXT_INDEXOID,
                iq = FD_SIFTAGGSPEC_INDEXQUAL,
                vq = FD_SIFTAGGSPEC_VQUAL,
                r_ = FD_SIFTAGGSPEC_ROUTE,
                ext = FD_SIFTAGGSPEC_EXT
            );
            let ok = np == 0
                && mk == 0
                && ti == 0
                && !crate::ile::safety_pred::node_has_exec_param_impl(iq as *mut _)?
                && !crate::ile::safety_pred::node_has_exec_param_impl(vq as *mut _)?;
            let sb = fd_get(
                u2p(fd_get(rt, FD_PLANNERINFO_GLOB)),
                FD_PLANNERGLOBAL_BOUNDPARAMS,
            ) == 0
                && fd_get(rt, FD_PLANNERINFO_INIT_PLANS) == 0;
            let (un, each) = if ext != 0 {
                read_fields!(
                    u2p(ext),
                    u = FD_SIFTAGGEXT_UNNEST,
                    ef = FD_SIFTAGGEXT_ELEM_FN,
                    gl = FD_SIFTAGGEXT_ELEM_GROUP_LEAF
                );
                // SAGG_E_EACH == 7
                (u != 0, u != 0 && ef == 7 && (gl as i64) >= 0)
            } else {
                (false, false)
            };
            let hr = r_ != 0 && fd_get(u2p(r_), FD_SIFTAGGSCOPEROUTE_SUMMARY_OID) != 0;
            *a = SiftPbLeafArgs::default()
                .with_p(&[u2p(vq)])
                .with_u(&[u64::from(hr)
                    | (u64::from(un) << 1)
                    | (u64::from(ok) << 2)
                    | (u64::from(each) << 3)
                    | (u64::from(ext != 0) << 4)
                    | (u64::from(sb) << 5)]);
        }
        49 => {
            let ops = u2p(invoke::call!(
                sift_store_ops_for_oid,
                ptr_u32_bool,
                a.u[1],
                u64::from(a.u[2] != 0)
            )?);
            let features = inspect::features(ops);
            a.u[0] = if (features.scope & 4) != 0 {
                let ins = [a.u[1]];
                let mut ca = SiftApArgs::default();
                ca.u[0] = 7;
                ca.u[1] = 11;
                ca.p[0] = ops;
                ca.p[2] = ins.as_ptr().cast_mut().cast();
                operations::scope_exec(&mut ca)?;
                ca.u[0]
            } else {
                0
            };
        }
        50 => {
            let cp = a.p[0];
            let is_g = inspect::group_path(cp) != 0;
            let [cps, cpr] = fd_batch(
                cp,
                [FD_CUSTOMPATH_CUSTOM_PATHS, FD_CUSTOMPATH_CUSTOM_PRIVATE],
            );
            let sp = if is_g && cps != 0 && cpr != 0 {
                crate::ile::host_spec::spec_unpack_impl(
                    list_ptr(u2p(cpr), 0) as *mut _,
                    core::ptr::null_mut(),
                )?
                .cast::<c_void>()
            } else {
                ptr::null_mut()
            };
            if sp.is_null()
                || fd_get(sp, FD_SIFTAGGSPEC_EXT) == 0
                || fd_get(sp, FD_SIFTAGGSPEC_DERIVED_LIST_PREAGG) != 0
            {
                if !sp.is_null() {
                    crate::plan::host::inlines::sift_agg_spec_free(sp)?;
                }
                *a = SiftPbLeafArgs::default();
            } else {
                let nd = fd_get(u2p(fd_get(sp, FD_SIFTAGGSPEC_EXT)), FD_SIFTAGGEXT_NDIMS) as i64;
                let n = nd.min(list_length(u2p(cps)) as i64);
                *a = SiftPbLeafArgs::default()
                    .with_p(&[sp, u2p(cps)])
                    .with_i(&[n]);
            }
        }
        51 => {
            let ext = u2p(fd_get(a.p[0], FD_SIFTAGGSPEC_EXT));
            let g3 = crate::plan::host::snapshot::planner_constants();
            let xdim_sz = (g3.store_sizes >> 16) & 0xFFFF;
            let xd = (p2u(fd_addr(ext, FD_SIFTAGGEXT_DIM)) + (a.i[0] as u64) * xdim_sz) as usize
                as *mut c_void;
            // Read probed + nkeys via op 304 sub 6? Wait: FD_SIFTAGGXDIM_PROBED exists, add FD_SIFTAGGXDIM_NKEYS!
            let [pr, nk] = fd_batch(xd, [FD_SIFTAGGXDIM_PROBED, FD_SIFTAGGXDIM_NKEYS]);
            if pr == 0 && (nk as i64) > 0 {
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(list_ptr(a.p[1], a.i[0])), xd])
                    .with_u(&[1]);
            } else {
                *a = SiftPbLeafArgs::default();
            }
        }
        52 => {
            a.u[0] = inspect::rel_flags(a.p[0]) & 1;
        }
        53 => {
            crate::plan::host::inlines::sift_agg_spec_free(a.p[0])?;
            *a = SiftPbLeafArgs::default();
        }
        54 => {
            let [ix, lr] = fd_batch(a.p[0], [FD_AGGPLAN_INDEX, FD_AGGPLAN_LIFT_ROWS]);
            let lk = fd_get(fd_addr(a.p[0], FD_AGGPLAN_SPEC), FD_SIFTAGGSPEC_LOCK_K);
            *a = SiftPbLeafArgs::default()
                .with_p(&[u2p(ix)])
                .with_i(&[lk as i64])
                .with_d(&[f64::from_bits(lr)]);
        }
        55 => {
            let ap = pg_leaf::table_open(a.u[1], 0)?;
            let rel = ap;
            a.d[0] = invoke::call!(sift_vis_nblocks, u32_ptr, p2u(rel))? as f64;
            pg_leaf::table_close(rel, 0)?;
        }
        56 => {
            read_fields!(
                a.p[0],
                ioid = FD_INDEXOPTINFO_INDEXOID,
                nc = FD_INDEXOPTINFO_NCOLUMNS,
                ik = FD_INDEXOPTINFO_INDEXKEYS
            );
            let ops = u2p(invoke::call!(
                sift_store_ops_for_oid,
                ptr_u32_bool,
                ioid,
                0
            )?);
            let features = inspect::features(ops);
            let mut res = 0i64;
            if (features.order & (1 << 10)) != 0 {
                let ins = [ioid, 0];
                let mut la = SiftApArgs::default();
                la.u[0] = 7;
                la.u[1] = 12;
                la.p[0] = ops;
                la.p[2] = ins.as_ptr().cast_mut().cast();
                operations::scope_exec(&mut la)?;
                let l = la.u[0] as i64;
                if l > 0 && l <= nc as i64 {
                    res = arr_rw(u2p(ik), 4, (l - 1) as u64, false, 1) as i64;
                }
            }
            a.i[0] = res;
        }
        57 => a.u[0] = u64::from(crate::ile::safety_pred::has_any_param_impl(a.p[0])?),
        59 => {
            let ix = a.p[2];
            let col = a.i[0];
            let at = if a.u[2] != 0 {
                let [nc, ik] = fd_batch(ix, [FD_INDEXOPTINFO_NCOLUMNS, FD_INDEXOPTINFO_INDEXKEYS]);
                if col > 0 && col <= nc as i64 {
                    arr_rw(u2p(ik), 4, (col - 1) as u64, false, 1) as i64
                } else {
                    0
                }
            } else if col > 0
                && (ix.is_null()
                    || invoke::call!(agg_index_col, int_ptr_i16, p2u(ix), col as u64)? as i64 >= 0)
            {
                col
            } else {
                0
            };
            let ty = if at > 0 {
                let ap = pg_leaf::attribute_type(a.u[1], at)?;
                ap
            } else {
                0
            };
            if ty == 0 {
                *a = SiftPbLeafArgs::default();
                return Ok(());
            }
            let ti = pg_leaf::type_is_array(ty as u32)?;
            // Check type_is_range via TYPECACHE_RANGE_INFO (0x800)
            let rg = pg_leaf::type_cache(ty, 0x800)?;
            if rg.element_type != 0 {
                *a = SiftPbLeafArgs::default().with_u(&[1]);
            } else if ti != 0 {
                let v = pg_leaf::make_var(fd_get(a.p[1], FD_RELOPTINFO_RELID), at, ty, -1, 0, 0)?;
                let sa = pg_leaf::variable_stats(a.p[0], v, 0, 0.0)?;
                let aw = pg_leaf::average_width(a.u[1], at as u64)?;
                *a = SiftPbLeafArgs::default()
                    .with_u(&[2, sa.default_estimate])
                    .with_d(&[sa.distinct_count, aw as f64]);
            } else {
                *a = SiftPbLeafArgs::default();
            }
        }
        60 => {
            let at = a.i[0] as i16;
            let js = crate::plan::host::inlines::sift_agg_vatt_is_json(at as i64);
            // SIFT_AGG_JTEXT_VATT etc. — call op_d(10, 14) for jleaf!
            let mut jl = 0i64;
            if js && !a.p[0].is_null() {
                let mut col = [0u64; 16];
                ap.p[0] = a.p[0];
                ap.p[1] = col.as_mut_ptr().cast();
                ap.u[1] = 701;
                ap.i[0] = 14;
                ap.i[1] = i64::from(at);
                let _ = operations::star_plan(&mut {
                    ap.u[0] = 10;
                    ap
                });
                jl = fd_get(col.as_ptr().cast(), FD_SIFTAGGCOL_JLEAF) as i64;
            }
            // SIFT_AGG_JTEXT_VATT=0x6400, JF8=0x6800, JPRES=0x7000, JINT=0x7800, JMEMBER=0x7c00
            let two = at < 0x6400 || (at >= 0x6800 && at < 0x7000) || (at >= 0x7800 && at < 0x7c00);
            *a = SiftPbLeafArgs::default()
                .with_u(&[u64::from(js)])
                .with_i(&[jl])
                .with_d(&[if js { if two { 2.0 } else { 1.0 } } else { 0.0 }]);
        }
        61 => a.d[0] = f64::from_bits(invoke::call!(sift_agg_index_addr_frac, f64_u32, a.u[1])?),
        62 => {
            ap.p = a.p;
            ap.i = a.i;
            let r = op_d(4, 3, ap)?;
            *a = SiftPbLeafArgs::default()
                .with_p(&[r.p[0]])
                .with_d(&[r.d[0]]);
        }
        63 => {
            a.d[0] = f64::from_bits(invoke::call!(
                sift_agg_preagg_granule_cells,
                f64_ptr_ptr_ptr_f64,
                p2u(a.p[0]),
                p2u(a.p[1]),
                p2u(a.p[2]),
                a.d[0].to_bits()
            )?)
        }
        64 => {
            let rl = a.p[0];
            let low = i64::from(crate::plan::consts::FIRST_LOW_INVALID_HEAP_ATT);
            read_fields!(
                rl,
                rid = FD_RELOPTINFO_RELID,
                bri = FD_RELOPTINFO_BASERESTRICTINFO,
                rtg = FD_RELOPTINFO_RELTARGET
            );
            let mut f = if a.i[0] > 0 {
                pg_leaf::bms_singleton(a.i[0] - low)?
            } else {
                ptr::null_mut()
            };
            for i in 0..list_length(u2p(bri)) as i64 {
                let ri = u2p(list_ptr(u2p(bri), i));
                let vs = pg_leaf::ast_varattnos(u2p(fd_get(ri, FD_RESTRICTINFO_CLAUSE)), rid)?;
                f = pg_leaf::bms_add_members(f, vs)?;
            }
            let m = pg_leaf::ast_varattnos(u2p(fd_get(u2p(rtg), FD_PATHTARGET_EXPRS)), rid)?;
            let m2 = if a.i[0] > 0 {
                let mc = pg_leaf::bms_copy(m)?;
                pg_leaf::bms_add_member(mc, a.i[0] - low)?
            } else {
                m
            };
            let bq = u2p(invoke::call!(
                sift_agg_bq_pg_clauses,
                ptr_ptr_ptr,
                p2u(a.p[1]),
                p2u(a.p[2])
            )?);
            *a = SiftPbLeafArgs::default().with_p(&[f, m, m2, bq]);
        }
        65 => {
            let t0 = pg_leaf::expression_info(a.p[0])?;
            let t1 = pg_leaf::expression_info(a.p[1])?;
            a.u[0] = u64::from(
                t0.ty == t1.ty || crate::plan::host::inlines::sift_int_pair(t0.ty, t1.ty),
            );
        }
        66 => a.u[0] = crate::ile::util::node_hash_impl(a.p[0])?,
        67 => {
            a.p[0] = u2p(invoke::call!(
                sift_agg_bq_pg_clauses,
                ptr_ptr_ptr,
                p2u(a.p[0]),
                p2u(a.p[1])
            )?)
        }
        _ => {}
    }
    Ok(())
}
