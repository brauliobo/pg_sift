//! `SIFT_HOST_TRY`-guarded catalog, cost, card-view & XDim helpers for `scope_pg_ap`.
#![cfg(feature = "host-pg")]

use crate::hooks::sift_col_plan_cache_memo;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::plan::host::client::{
    arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, struct_size,
};
use crate::plan::host::fields::*;

use crate::hooks::sift_agg_par_shareable;
use crate::hooks::sift_agg_part_prune_pack;
use crate::hooks::sift_agg_part_prune_packed;
use crate::hooks::sift_agg_part_prune_plan;
use crate::hooks::sift_agg_part_prune_start_share;
use crate::ile::keys_src::sift_agg_source_enter;
use crate::ile::keys_src::sift_agg_table_spec_cost;
use crate::ile::util::sift_agg_rel_card_leaf;
use crate::ile::util::sift_agg_rel_card_view;
use crate::plan::cost::model::sift_card_scope_rows;
use crate::plan::pb::core_bridge::sift_agg_cold_share;
use crate::plan::pb::exports::part2::sift_agg_aggs_row_cost;
use crate::plan::pb::exports::part2::sift_agg_index_parts;
use crate::plan::pb::exports::part2::sift_agg_parts_open_cost;
use crate::plan::pb::exports::part2::sift_agg_scan_price;
use crate::plan::pb::exports::sift_agg_group_spill_cost;
use crate::plan::rewrites::path_build::sift_agg_spec_collect_params;
use crate::plan::s1::exports::sift_agg_spec_serial_why;
use crate::plan::star::run_exports::sift_agg_star_dim_try;

use crate::hooks::sift_col_rel;
use crate::plan::host::externs::CreateStandaloneExprContext;
use sift_pg_agg_abi::externs::FreeExprContext;
use sift_pg_agg_abi::externs::RelationGetNumberOfBlocksInFork;
use sift_pg_agg_abi::externs::compute_parallel_worker;
use sift_pg_agg_abi::externs::try_index_open;
use sift_pg_col::am::connection_api::sift_col_plan_memo;

unsafe extern "C" {
    fn RelationGetFKeyList(rel: *mut c_void) -> *mut c_void;
}

pub fn eval_const(p0: u64, p1: u64) -> Result<u64, SiftError> {
    let et = pg_leaf::expression_info(u2p(p1))?;
    let (ty, tm, col) = (et.ty, et.typmod, et.collation);
    pg_leaf::ast_set_op(u2p(p0))?;
    let ec = u2p(invoke::call!(CreateStandaloneExprContext, ptr)?);
    let ei = pg_leaf::init_expr(u2p(p0), core::ptr::null_mut())?;
    let ev = pg_leaf::eval_expr(ei, ec)?;
    let (mut res, nl) = (ev.value, ev.is_null != 0);
    let ti = pg_leaf::type_layout(ty as u32)?;
    let (tl, bv) = (ti.len, ti.byval != 0);
    if !nl && !bv {
        res = pg_leaf::copy_datum(res, 0, tl)?;
    }
    invoke::call!(FreeExprContext, void_ptr_bool, p2u(ec), 1)?;
    Ok(p2u(pg_leaf::make_const(
        ty,
        tm,
        col,
        tl,
        res,
        u64::from(nl),
        u64::from(bv),
    )?))
}

pub fn rel_misc(kind: u32, a: u64, g0: u64, g1: u64) -> Result<[u64; 4], SiftError> {
    match kind {
        2 => Ok([
            invoke::call!(RelationGetNumberOfBlocksInFork, u32_ptr_int, a, 0)?,
            0,
            0,
            0,
        ]),
        3 => Ok([invoke::call!(RelationGetFKeyList, ptr_ptr, a)?, 0, 0, 0]),
        4 => {
            let [cr, cfr, nk, oid] = fd_batch(
                u2p(a),
                [
                    FD_FOREIGNKEYCACHEINFO_CONRELID,
                    FD_FOREIGNKEYCACHEINFO_CONFRELID,
                    FD_FOREIGNKEYCACHEINFO_NKEYS,
                    FD_FOREIGNKEYCACHEINFO_CONOID,
                ],
            );
            let k0 = arr_rw(
                fd_addr(u2p(a), FD_FOREIGNKEYCACHEINFO_CONKEY),
                2,
                0,
                false,
                0,
            ) & 0xFFFF;
            let f0 = arr_rw(
                fd_addr(u2p(a), FD_FOREIGNKEYCACHEINFO_CONFKEY),
                2,
                0,
                false,
                0,
            ) & 0xFFFF;
            Ok([cr, cfr, (nk & 0xFFFF_FFFF) | (k0 << 16) | (f0 << 32), oid])
        }
        6 => Ok([invoke::call!(try_index_open, ptr_u32_u32, a, g0)?, 0, 0, 0]),
        _ => {
            invoke::call!(
                sift_agg_source_enter,
                void_ptr_bool_ptr,
                a,
                u64::from(g0 != 0),
                g1
            )?;
            Ok([0; 4])
        }
    }
}

pub fn schema_col(sp: u64, v1: u64, idx: i64) -> Result<[u64; 4], SiftError> {
    let [ix, irel, ops, relid] = fd_batch(
        u2p(sp),
        [
            FD_SCOPEPLAN_INDEX,
            FD_SCOPEPLAN_IREL,
            FD_SCOPEPLAN_OPS,
            FD_SCOPEPLAN_SPEC_RELID,
        ],
    );
    let mut sch = [0u64; 32];
    let cs = if ix != 0 {
        let cr = u2p(invoke::call!(sift_col_rel, ptr_ptr, irel)?);
        u2p(fd_get(cr, FD_SIFTCOLREL_SCHEMA))
    } else if ops != 0
        && invoke::bool_u32_bool_ptr(
            u2p(fd_get(u2p(ops), FD_SIFTSTOREOPS_SCHEMA)),
            relid,
            1,
            p2u(sch.as_mut_ptr().cast()),
        )? != 0
    {
        u2p(fd_get(sch.as_ptr().cast(), FD_SIFTSTORESCHEMA_LEAVES))
    } else {
        ptr::null_mut()
    };
    if cs.is_null() {
        return Ok([0; 4]);
    }
    let [nc, cols] = fd_batch(cs, [FD_SIFTCOLSCHEMA_NCOLS, FD_SIFTCOLSCHEMA_COLS]);
    let cd = u2p(cols + (idx as u64) * struct_size(SZ_SIFTCOLDEF));
    if v1 == 1 {
        return Ok([fd_get(cd, FD_SIFTCOLDEF_NAME), 0, 0, 0]);
    }
    let mut out = [nc, 0, 0, 0];
    if idx >= 0 && idx < nc as i64 {
        let [att, kd, ty, path, par] = fd_batch(
            cd,
            [
                FD_SIFTCOLDEF_ATTNO,
                FD_SIFTCOLDEF_KIND,
                FD_SIFTCOLDEF_TYPE,
                FD_SIFTCOLDEF_PATH,
                FD_SIFTCOLDEF_PARENT,
            ],
        );
        out[1] = (att as u32 as u64) | ((kd as u32 as u64) << 16) | ((ty as u32 as u64) << 32);
        out[2] = path;
        out[3] = par;
    }
    Ok(out)
}

pub fn plan_cost_op(a: u64, b: u64, in_u64: &[u64; 9]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| in_u64[i];
    if b == 5 {
        return Ok([
            if a != 0 {
                invoke::call!(sift_agg_index_parts, f64_ptr, a)?
            } else {
                0.0f64.to_bits()
            },
            0,
            0,
            0,
        ]);
    }
    if b == 4 {
        invoke::call!(sift_agg_spec_collect_params, void_ptr_ptr, a, g(0))?;
        return Ok([0; 4]);
    }
    if b == 3 {
        return match g(0) {
            0 => {
                invoke::call!(
                    sift_agg_part_prune_plan,
                    void_ptr_ptr_ptr_ptr,
                    g(1),
                    g(2),
                    g(3),
                    a
                )?;
                Ok([0; 4])
            }
            1 => Ok([
                invoke::call!(
                    sift_agg_part_prune_start_share,
                    f64_ptr_ptr_int,
                    g(1),
                    a,
                    g(2)
                )?,
                0,
                0,
                0,
            ]),
            2 => Ok([
                invoke::call!(sift_agg_part_prune_pack, ptr_ptr, a)?,
                0,
                0,
                0,
            ]),
            _ => {
                let mut kept = ptr::null_mut::<c_void>();
                let ok = invoke::call!(
                    sift_agg_part_prune_packed,
                    bool_ptr_int_ptr_int_ptr,
                    g(1),
                    g(2),
                    g(3),
                    g(4),
                    p2u((&mut kept as *mut *mut c_void).cast())
                )?;
                Ok([ok, if ok != 0 { p2u(kept) } else { 0 }, 0, 0])
            }
        };
    }
    let [rt, fact, lf, ix, relid, is_tbl] = fd_batch(
        u2p(a),
        [
            FD_SCOPEPLAN_ROOT,
            FD_SCOPEPLAN_FACT,
            FD_SCOPEPLAN_LEAF,
            FD_SCOPEPLAN_LEAF_INDEX,
            FD_SCOPEPLAN_SPEC_RELID,
            FD_SCOPEPLAN_SPEC_IS_TABLE,
        ],
    );
    let rel = if lf == 0 { fact } else { lf };
    let ss = fd_addr(u2p(a), FD_SCOPEPLAN_SCAN_SPEC);
    if b == 1 {
        let (mut bo, mut bs) = (0.0f64, 0.0f64);
        if ix != 0 {
            let vq = fd_get(ss, FD_SIFTAGGSPEC_VQUAL);
            invoke::call!(
                sift_agg_scan_price,
                void_ptr_ptr_ptr_i16_ptr_ptr_ptr,
                rt,
                rel,
                ix,
                0,
                vq,
                p2u((&mut bo as *mut f64).cast()),
                p2u((&mut bs as *mut f64).cast())
            )?;
        } else {
            invoke::call!(
                sift_agg_table_spec_cost,
                void_ptr_ptr_u32_ptr_f64_ptr_ptr,
                rt,
                rel,
                relid,
                p2u(ss),
                g(0),
                p2u((&mut bo as *mut f64).cast()),
                p2u((&mut bs as *mut f64).cast())
            )?;
        }
        let mut nd = 0.0f64;
        let agg_c = if g(2) != 0 {
            f64::from_bits(invoke::call!(
                sift_agg_aggs_row_cost,
                f64_ptr_ptr,
                rt,
                p2u(ss)
            )?) * f64::from_bits(g(1))
                + f64::from_bits(invoke::call!(
                    sift_agg_group_spill_cost,
                    f64_ptr_f64_f64_ptr,
                    p2u(ss),
                    g(0),
                    g(1),
                    p2u((&mut nd as *mut f64).cast())
                )?)
        } else {
            0.0
        };
        let ip = if ix != 0 {
            invoke::call!(sift_agg_index_parts, f64_ptr, ix)?
        } else {
            0.0f64.to_bits()
        };
        return Ok([bo.to_bits(), bs.to_bits(), agg_c.to_bits(), ip]);
    }
    let ser_ok = fd_get(ss, FD_SIFTAGGSPEC_EXT) == 0
        && invoke::call!(sift_agg_spec_serial_why, ptr_ptr_ptr, rt, p2u(ss))? == 0;
    let pmok = fd_get(
        u2p(fd_get(u2p(rt), FD_PLANNERINFO_GLOB)),
        FD_PLANNERGLOBAL_PARALLELMODEOK,
    ) != 0;
    let cpar = fd_get(u2p(fact), FD_RELOPTINFO_CONSIDER_PARALLEL) != 0;
    let ps = pmok && cpar && ser_ok;
    let settings = crate::plan::host::snapshot::planner_settings();
    let maxw = settings.max_workers as i32;
    let spar = (settings.flags & (1 << 4)) != 0;
    let pw = if ps
        && is_tbl == 0
        && maxw > 0
        && spar
        && invoke::call!(sift_agg_par_shareable, bool_ptr, p2u(ss))? != 0
    {
        let pgs = (fd_get(u2p(rel), FD_RELOPTINFO_PAGES) as u32).max(1) as f64;
        invoke::call!(
            compute_parallel_worker,
            int_ptr_f64_f64_int,
            rel,
            pgs.to_bits(),
            (-1.0f64).to_bits(),
            maxw as u64
        )? as u32 as u64
    } else {
        0
    };
    let oc = if ix != 0 {
        invoke::call!(
            sift_agg_parts_open_cost,
            f64_f64_ptr_ptr_f64,
            0,
            rel,
            ix,
            g(0)
        )?
    } else {
        0.0f64.to_bits()
    };
    let cs = invoke::call!(sift_agg_cold_share, f64_f64, (g(1) as f64).to_bits())?;
    Ok([oc, cs, u64::from(ps) | (pw << 1), u64::from(ser_ok)])
}

pub fn card_view_op(a: u64, b: u64, in_u64: &[u64; 9]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| in_u64[i];
    match b {
        2 => {
            let mut ex = false;
            Ok([
                invoke::call!(
                    sift_card_scope_rows,
                    f64_ptr_ptr_u32_ptr,
                    a,
                    g(0),
                    g(1),
                    p2u((&mut ex as *mut bool).cast())
                )?,
                0,
                0,
                0,
            ])
        }
        3 => {
            let (mut pl, mut ep) = (0u64, 0u64);
            let ok = invoke::call!(
                sift_col_plan_memo,
                ptr_ptr,
                p2u((&mut pl as *mut u64).cast())
            )? != 0;
            if ok {
                invoke::call!(
                    sift_col_plan_cache_memo,
                    ptr_ptr,
                    p2u((&mut ep as *mut u64).cast())
                )?;
            }
            Ok([
                u64::from(ok),
                if ok { pl } else { 0 },
                if ok { ep } else { 0 },
                0,
            ])
        }
        4 => {
            let mut n: c_int = 0;
            let p = p2u(crate::plan::host::inlines::sift_scope_pack_sjs(
                u2p(g(0)),
                u2p(a),
                &mut n,
            )?);
            Ok([p, n as i64 as u64, 0, 0])
        }
        _ => {
            let v = u2p(invoke::call!(
                sift_agg_rel_card_view,
                ptr_u32_bool,
                a,
                u64::from(b != 0)
            )?);
            if v.is_null() {
                return Ok([0; 4]);
            }
            let [tg, ns, tlr] = fd_batch(
                v,
                [
                    FD_SIFTCARDSTATSVIEW_TOTAL_GRANULES,
                    FD_SIFTCARDSTATSVIEW_N_SCOPE,
                    FD_SIFTCARDSTATSVIEW_TOTAL_LIVE_ROWS,
                ],
            );
            let mut out = [
                p2u(v),
                (tg & 0xFFFF_FFFF) | ((ns & 0xFFFF_FFFF) << 32),
                tlr,
                0,
            ];
            if g(0) != 0 {
                let lf = invoke::call!(
                    sift_agg_rel_card_leaf,
                    int_u32_int,
                    a,
                    (g(0) as i64 - 1) as u64
                )? as i64;
                if lf >= 0 {
                    let cs = crate::plan::host::inlines::sift_card_col(v, lf as u32 as u64)?;
                    if !cs.is_null() {
                        let [fl, ov, ndv] = fd_batch(
                            cs,
                            [
                                FD_SIFTCOLCARDSTATS_FLAGS,
                                FD_SIFTCOLCARDSTATS_ZONE_OVERLAP_RATIO,
                                FD_SIFTCOLCARDSTATS_NDV_EST,
                            ],
                        );
                        // SIFT_CSTAT_HAS_NDV == 2
                        out[3] = if g(1) == 0 {
                            ov
                        } else if (fl & 2) != 0 && f64::from_bits(ndv) > 0.0 {
                            ndv
                        } else {
                            0.0f64.to_bits()
                        };
                        if g(1) == 0 {
                            out[0] |= 1;
                        }
                    }
                }
            }
            Ok(out)
        }
    }
}

pub fn xdim_op(a: u64, b: u64, in_u64: &[u64; 9]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| in_u64[i];
    match b {
        3 => {
            let ext = u2p(fd_get(fd_addr(u2p(a), FD_AGGPLAN_SPEC), FD_SIFTAGGSPEC_EXT));
            let xd = u2p(p2u(fd_addr(ext, FD_SIFTAGGEXT_DIM)) + g(0) * struct_size(SZ_SIFTAGGXDIM));
            fd_set_batch(
                xd,
                [
                    (FD_SIFTAGGXDIM_SCOPE_SUMMARY_OID, g(1)),
                    (FD_SIFTAGGXDIM_SCOPE_ORD, g(2)),
                    (FD_SIFTAGGXDIM_SCOPE_KEYS, g(3)),
                    (FD_SIFTAGGXDIM_SCOPE_KEYS, g(3)),
                ],
            );
            Ok([0; 4])
        }
        4 => {
            let [rt, mk, rid, it] = fd_batch(
                u2p(a),
                [
                    FD_SIFTAGGSPEC_ROUTE,
                    FD_SIFTAGGSPEC_MARKER,
                    FD_SIFTAGGSPEC_RELID,
                    FD_SIFTAGGSPEC_IS_TABLE,
                ],
            );
            let mr = if mk != 0 {
                fd_get(u2p(mk), FD_SIFTAGGMARKER_ROUTER)
            } else {
                0
            };
            Ok([rt, mr, (rid & 0xFFFF_FFFF) | (u64::from(it != 0) << 32), 0])
        }
        5 => {
            if g(0) != 0 {
                let sr = u2p(a + g(1) * struct_size(SZ_SIFTAGGSCANSRC));
                fd_set(sr, FD_SIFTAGGSCANSRC_ROUTER, g(2));
                Ok([0; 4])
            } else {
                let [rt, ix, ops] = fd_batch(
                    u2p(a),
                    [
                        FD_SIFTAGGSCANSRC_ROUTER,
                        FD_SIFTAGGSCANSRC_INDEX,
                        FD_SIFTAGGSCANSRC_OPS,
                    ],
                );
                Ok([rt, ix, ops, 0])
            }
        }
        6 => {
            let d = u2p(invoke::call!(sift_agg_star_dim_try, ptr_ptr_int, a, g(0))?);
            if d.is_null() {
                return Ok([0; 4]);
            }
            let [ns, dts, ddts, ex, nex] = fd_batch(
                d,
                [
                    FD_SIFTSTARDIM_SHAPE_NULL_SAFE,
                    FD_SIFTSTARDIM_SHAPE_DATE_TO_TS_MASK,
                    FD_SIFTSTARDIM_SHAPE_DIM_DATE_TO_TS_MASK,
                    FD_SIFTSTARDIM_EXACT,
                    FD_SIFTSTARDIM_NEXACT,
                ],
            );
            let kc0 = arr_rw(fd_addr(d, FD_SIFTSTARDIM_SHAPE_KCLS), 4, 0, false, 0);
            Ok([
                u64::from(kc0 == 0 && ns == 0 && dts == 0 && ddts == 0 && ex != 0),
                ex,
                nex,
                0,
            ])
        }
        _ => {
            let ext = u2p(fd_get(fd_addr(u2p(a), FD_AGGPLAN_SPEC), FD_SIFTAGGSPEC_EXT));
            let di = if g(0) == 0 { g(1) } else { g(1) >> 16 };
            let xd = u2p(p2u(fd_addr(ext, FD_SIFTAGGEXT_DIM)) + di * struct_size(SZ_SIFTAGGXDIM));
            if g(0) == 0 {
                let [nk, np, md, fr, pr, so] = fd_batch(
                    xd,
                    [
                        FD_SIFTAGGXDIM_NKEYS,
                        FD_SIFTAGGXDIM_NPAY,
                        FD_SIFTAGGXDIM_MODE,
                        FD_SIFTAGGXDIM_FIRST_ROW,
                        FD_SIFTAGGXDIM_PROBED,
                        FD_SIFTAGGXDIM_SCOPE_SUMMARY_OID,
                    ],
                );
                let [nd, qf] = fd_batch(ext, [FD_SIFTAGGEXT_NDIMS, FD_SIFTAGGEXT_QUALS_FIRST]);
                let on_i = arr_rw(fd_addr(ext, FD_SIFTAGGEXT_ON), 8, di, false, 0);
                Ok([
                    (nk & 0xFFFF)
                        | ((np & 0xFFFF) << 16)
                        | ((md & 0xFF) << 32)
                        | (u64::from(fr != 0) << 40)
                        | (u64::from(pr != 0) << 41),
                    on_i,
                    so,
                    (nd & 0xFFFF_FFFF) | (u64::from(qf != 0) << 32),
                ])
            } else {
                let kk = g(1) & 0xFFFF;
                let fs = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_FSRC), 4, kk, false, 0);
                let fa = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_FATT), 2, kk, false, 0) & 0xFFFF;
                let kc = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_KCOL), 2, kk, false, 0) & 0xFFFF;
                let kx = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_KX), 4, kk, false, 0);
                let kr = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_KRES), 4, kk, false, 0);
                let ft = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_FTYPE), 4, kk, false, 0);
                Ok([fs | (fa << 16) | (kc << 32), kx | (kr << 32), ft, 0])
            }
        }
    }
}
