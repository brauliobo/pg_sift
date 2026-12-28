#![cfg(feature = "host-pg")]
use super::u2p;
use crate::hooks::sift_col_plan_cache_memo;
use crate::hooks::{
    sift_agg_par_shareable, sift_agg_part_prune_pack, sift_agg_part_prune_packed,
    sift_agg_part_prune_plan, sift_agg_part_prune_start_share, sift_col_rel,
};
use crate::ile::keys_src::{sift_agg_source_enter, sift_agg_table_spec_cost};
use crate::ile::util::{sift_agg_rel_card_leaf, sift_agg_rel_card_view};
use crate::plan::cost::model::sift_card_scope_rows;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, fd_set, struct_size};
use crate::plan::host::externs::CreateStandaloneExprContext;
use crate::plan::host::fields::*;
use crate::plan::host::inlines;
use crate::plan::host::snapshot;
use crate::plan::host::{invoke, pg};
use crate::plan::pb::core::sift_agg_cold_share;
use crate::plan::pb::exports::card::{
    sift_agg_aggs_row_cost, sift_agg_index_parts, sift_agg_parts_open_cost, sift_agg_scan_price,
};
use crate::plan::pb::exports::sift_agg_group_spill_cost;
use crate::plan::rewrites::path_build::sift_agg_spec_collect_params;
use crate::plan::s1::exports::sift_agg_spec_serial_why;
use crate::plan::star::run_exports::sift_agg_star_dim_try;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{
    FreeExprContext, RelationGetNumberOfBlocksInFork, compute_parallel_worker, try_index_open,
};
use sift_pg_col::am::connection_api::sift_col_plan_memo;
unsafe extern "C" {
    fn RelationGetFKeyList(rel: *mut c_void) -> *mut c_void;
}
pub fn eval_const(p0: *mut sift_abi::PgNode, p1: u64) -> Result<u64, SiftError> {
    let et = pg::expression_info(u2p(p1))?;
    let (ty, tm, col) = (et.ty, et.typmod, et.collation);
    pg::ast_set_op(p0)?;
    let ec = invoke::ptr(CreateStandaloneExprContext as *mut sift_abi::PgNode)?;
    let ei = pg::init_expr(p0, ptr::null_mut())?;
    let ev = pg::eval_expr(ei, ec)?;
    let (mut res, nl) = (ev.value, ev.is_null != 0);
    let ti = pg::type_layout(ty as u32)?;
    let (tl, bv) = (ti.len, ti.byval != 0);
    if !nl && !bv {
        res = pg::copy_datum(res, 0, tl)?;
    }
    invoke::void_ptr_bool(FreeExprContext as *mut sift_abi::PgNode, ec, 1)?;
    Ok((pg::make_const(ty, tm, col, tl, res, u64::from(nl), u64::from(bv))?) as usize as u64)
}
pub fn relation_blocks(a: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    Ok([
        invoke::u32_ptr_int(
            RelationGetNumberOfBlocksInFork as *mut sift_abi::PgNode,
            a,
            0,
        )?,
        0,
        0,
        0,
    ])
}
pub fn foreign_keys(a: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    Ok([
        (invoke::ptr_ptr(RelationGetFKeyList as *mut sift_abi::PgNode, a)?) as usize as u64,
        0,
        0,
        0,
    ])
}
pub fn foreign_key_info(a: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    let cr = fd_get(a, FD_FOREIGNKEYCACHEINFO_CONRELID);
    let cfr = fd_get(a, FD_FOREIGNKEYCACHEINFO_CONFRELID);
    let nk = fd_get(a, FD_FOREIGNKEYCACHEINFO_NKEYS);
    let oid = fd_get(a, FD_FOREIGNKEYCACHEINFO_CONOID);
    let k0 = arr_rw(fd_addr(a, FD_FOREIGNKEYCACHEINFO_CONKEY), 2, 0, false, 0) & 0xFFFF;
    let f0 = arr_rw(fd_addr(a, FD_FOREIGNKEYCACHEINFO_CONFKEY), 2, 0, false, 0) & 0xFFFF;
    Ok([cr, cfr, (nk & 0xFFFF_FFFF) | (k0 << 16) | (f0 << 32), oid])
}
pub fn rel_misc_try_index_open(a: u64, g0: u64) -> Result<[u64; 4], SiftError> {
    Ok([
        (invoke::ptr_u32_u32(try_index_open as *mut sift_abi::PgNode, a, g0)?) as usize as u64,
        0,
        0,
        0,
    ])
}
pub fn source_enter(a: u64, g0: u64, g1: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr_bool_ptr(
        sift_agg_source_enter as *mut sift_abi::PgNode,
        a as usize as *mut sift_abi::PgNode,
        u64::from(g0 != 0),
        g1,
    )?;
    Ok(())
}
pub fn schema_col(sp: *mut sift_abi::PgNode, v1: u64, idx: i64) -> Result<[u64; 4], SiftError> {
    let ix = fd_ptr(sp, FD_SCOPEPLAN_INDEX);
    let irel = fd_ptr(sp, FD_SCOPEPLAN_IREL);
    let ops = fd_ptr(sp, FD_SCOPEPLAN_OPS);
    let relid = fd_get(sp, FD_SCOPEPLAN_SPEC_RELID);
    let mut sch = [0u64; 32];
    let cs = if !ix.is_null() {
        let cr = invoke::ptr_ptr(sift_col_rel as *mut sift_abi::PgNode, irel)?;
        field_pointer(cr, FD_SIFTCOLREL_SCHEMA)
    } else if !ops.is_null()
        && invoke::bool_u32_bool_ptr(
            field_pointer(ops, FD_SIFTSTOREOPS_SCHEMA),
            relid,
            1,
            sch.as_mut_ptr().cast(),
        )? != 0
    {
        field_pointer(sch.as_ptr().cast(), FD_SIFTSTORESCHEMA_LEAVES)
    } else {
        ptr::null_mut()
    };
    if cs.is_null() {
        return Ok([0; 4]);
    }
    let nc = fd_get(cs, FD_SIFTCOLSCHEMA_NCOLS);
    let cols = fd_get(cs, FD_SIFTCOLSCHEMA_COLS);
    let cd = u2p(cols + (idx as u64) * struct_size(SZ_SIFTCOLDEF));
    if v1 == 1 {
        return Ok([fd_get(cd, FD_SIFTCOLDEF_NAME), 0, 0, 0]);
    }
    let mut out = [nc, 0, 0, 0];
    if idx >= 0 && idx < nc as i64 {
        let att = fd_get(cd, FD_SIFTCOLDEF_ATTNO);
        let kd = fd_get(cd, FD_SIFTCOLDEF_KIND);
        let ty = fd_get(cd, FD_SIFTCOLDEF_TYPE);
        let path = fd_get(cd, FD_SIFTCOLDEF_PATH);
        let par = fd_get(cd, FD_SIFTCOLDEF_PARENT);
        out[1] = (att as u32 as u64) | ((kd as u32 as u64) << 16) | ((ty as u32 as u64) << 32);
        out[2] = path;
        out[3] = par;
    }
    Ok(out)
}
pub fn plan_cost_op(
    a: *mut sift_abi::PgNode,
    b: u64,
    in_u64: &[u64; 9],
) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| in_u64[i];
    if b == 5 {
        return Ok([
            if !a.is_null() {
                invoke::f64_ptr(sift_agg_index_parts as *mut sift_abi::PgNode, a)?
            } else {
                0.0f64.to_bits()
            },
            0,
            0,
            0,
        ]);
    }
    if b == 4 {
        invoke::void_ptr_ptr(
            sift_agg_spec_collect_params as *mut sift_abi::PgNode,
            a,
            g(0) as usize as *mut sift_abi::PgNode,
        )?;
        return Ok([0; 4]);
    }
    if b == 3 {
        return match g(0) {
            0 => {
                invoke::void_ptr_ptr_ptr_ptr(
                    sift_agg_part_prune_plan as *mut sift_abi::PgNode,
                    g(1) as usize as *mut sift_abi::PgNode,
                    g(2) as usize as *mut sift_abi::PgNode,
                    g(3) as usize as *mut sift_abi::PgNode,
                    a,
                )?;
                Ok([0; 4])
            }
            1 => Ok([
                invoke::f64_ptr_ptr_int(
                    sift_agg_part_prune_start_share as *mut sift_abi::PgNode,
                    g(1) as usize as *mut sift_abi::PgNode,
                    a,
                    g(2),
                )?,
                0,
                0,
                0,
            ]),
            2 => Ok([
                (invoke::ptr_ptr(sift_agg_part_prune_pack as *mut sift_abi::PgNode, a)?) as usize
                    as u64,
                0,
                0,
                0,
            ]),
            _ => {
                let mut kept = ptr::null_mut::<sift_abi::PgNode>();
                let ok = invoke::bool_ptr_int_ptr_int_ptr(
                    sift_agg_part_prune_packed as *mut sift_abi::PgNode,
                    g(1) as usize as *mut sift_abi::PgNode,
                    g(2),
                    g(3) as usize as *mut sift_abi::PgNode,
                    g(4),
                    (&raw mut kept).cast(),
                )?;
                Ok([ok, if ok != 0 { (kept) as usize as u64 } else { 0 }, 0, 0])
            }
        };
    }
    let rt = fd_ptr(a, FD_SCOPEPLAN_ROOT);
    let fact = fd_ptr(a, FD_SCOPEPLAN_FACT);
    let lf = fd_ptr(a, FD_SCOPEPLAN_LEAF);
    let ix = fd_ptr(a, FD_SCOPEPLAN_LEAF_INDEX);
    let relid = fd_get(a, FD_SCOPEPLAN_SPEC_RELID);
    let is_tbl = fd_get(a, FD_SCOPEPLAN_SPEC_IS_TABLE);
    let rel = if lf.is_null() { fact } else { lf };
    let ss = fd_addr(a, FD_SCOPEPLAN_SCAN_SPEC);
    if b == 1 {
        let (mut bo, mut bs) = (0.0f64, 0.0f64);
        if !ix.is_null() {
            let vq = fd_ptr(ss, FD_SIFTAGGSPEC_VQUAL);
            invoke::void_ptr_ptr_ptr_i16_ptr_ptr_ptr(
                sift_agg_scan_price as *mut sift_abi::PgNode,
                rt,
                rel,
                ix,
                0,
                vq,
                (&raw mut bo).cast(),
                (&raw mut bs).cast(),
            )?;
        } else {
            invoke::void_ptr_ptr_u32_ptr_f64_ptr_ptr(
                sift_agg_table_spec_cost as *mut sift_abi::PgNode,
                rt,
                rel,
                relid,
                ss,
                g(0),
                (&raw mut bo).cast(),
                (&raw mut bs).cast(),
            )?;
        }
        let mut nd = 0.0f64;
        let agg_c = if g(2) != 0 {
            f64::from_bits(invoke::f64_ptr_ptr(
                sift_agg_aggs_row_cost as *mut sift_abi::PgNode,
                rt,
                ss,
            )?) * f64::from_bits(g(1))
                + f64::from_bits(invoke::f64_ptr_f64_f64_ptr(
                    sift_agg_group_spill_cost as *mut sift_abi::PgNode,
                    ss,
                    g(0),
                    g(1),
                    (&raw mut nd).cast(),
                )?)
        } else {
            0.0
        };
        let ip = if !ix.is_null() {
            invoke::f64_ptr(sift_agg_index_parts as *mut sift_abi::PgNode, ix)?
        } else {
            0.0f64.to_bits()
        };
        return Ok([bo.to_bits(), bs.to_bits(), agg_c.to_bits(), ip]);
    }
    let ser_ok = fd_ptr(ss, FD_SIFTAGGSPEC_EXT).is_null()
        && invoke::ptr_ptr_ptr(sift_agg_spec_serial_why as *mut sift_abi::PgNode, rt, ss)?
            .is_null();
    let pmok = fd_get(
        field_pointer(rt, FD_PLANNERINFO_GLOB),
        FD_PLANNERGLOBAL_PARALLELMODEOK,
    ) != 0;
    let cpar = fd_get(fact, FD_RELOPTINFO_CONSIDER_PARALLEL) != 0;
    let ps = pmok && cpar && ser_ok;
    let settings = snapshot::planner_settings();
    let maxw = settings.max_workers as i32;
    let spar = (settings.flags & (1 << 4)) != 0;
    let pw = if ps
        && is_tbl == 0
        && maxw > 0
        && spar
        && invoke::bool_ptr(sift_agg_par_shareable as *mut sift_abi::PgNode, ss)? != 0
    {
        let pgs = (fd_get(rel, FD_RELOPTINFO_PAGES) as u32).max(1) as f64;
        invoke::int_ptr_f64_f64_int(
            compute_parallel_worker as *mut sift_abi::PgNode,
            rel,
            pgs.to_bits(),
            (-1.0f64).to_bits(),
            maxw as u64,
        )? as u32 as u64
    } else {
        0
    };
    let oc = if !ix.is_null() {
        invoke::f64_f64_ptr_ptr_f64(
            sift_agg_parts_open_cost as *mut sift_abi::PgNode,
            0,
            rel,
            ix,
            g(0),
        )?
    } else {
        0.0f64.to_bits()
    };
    let cs = invoke::f64_f64(
        sift_agg_cold_share as *mut sift_abi::PgNode,
        (g(1) as f64).to_bits(),
    )?;
    Ok([oc, cs, u64::from(ps) | (pw << 1), u64::from(ser_ok)])
}
pub fn scope_pack_sjs(
    a: *mut sift_abi::PgNode,
    in_u64: &[*mut sift_abi::PgNode; 9],
) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| in_u64[i];
    {
        let mut n: c_int = 0;
        let p = inlines::sift_scope_pack_sjs(g(0).cast(), a, &mut n)?;
        Ok([(p) as usize as u64, n as i64 as u64, 0, 0])
    }
}
pub fn rel_card_view(
    relid: u64,
    is_table: bool,
    member: u64,
    distinct: bool,
) -> Result<[u64; 4], SiftError> {
    let v = invoke::ptr_u32_bool(
        sift_agg_rel_card_view as *mut sift_abi::PgNode,
        relid,
        u64::from(is_table),
    )?;
    if v.is_null() {
        return Ok([0; 4]);
    }
    let tg = fd_get(v, FD_SIFTCARDSTATSVIEW_TOTAL_GRANULES);
    let ns = fd_get(v, FD_SIFTCARDSTATSVIEW_N_SCOPE);
    let tlr = fd_get(v, FD_SIFTCARDSTATSVIEW_TOTAL_LIVE_ROWS);
    let mut out = [
        (v) as usize as u64,
        (tg & 0xFFFF_FFFF) | ((ns & 0xFFFF_FFFF) << 32),
        tlr,
        0,
    ];
    if member != 0 {
        let lf = invoke::int_u32_int(
            sift_agg_rel_card_leaf as *mut sift_abi::PgNode,
            relid,
            (member as i64 - 1) as u64,
        )? as i64;
        if lf >= 0 {
            let cs = inlines::sift_card_col(v, lf as u32 as u64)?;
            if !cs.is_null() {
                let fl = fd_get(cs, FD_SIFTCOLCARDSTATS_FLAGS);
                let ov = fd_get(cs, FD_SIFTCOLCARDSTATS_ZONE_OVERLAP_RATIO);
                let ndv = fd_get(cs, FD_SIFTCOLCARDSTATS_NDV_EST);
                out[3] = if !distinct {
                    ov
                } else if (fl & 2) != 0 && f64::from_bits(ndv) > 0.0 {
                    ndv
                } else {
                    0.0f64.to_bits()
                };
                if !distinct {
                    out[0] |= 1;
                }
            }
        }
    }
    Ok(out)
}
pub fn col_plan_memo() -> Result<[u64; 4], SiftError> {
    let (mut pl, mut ep) = (0u64, 0u64);
    let ok = !invoke::ptr_ptr(
        sift_col_plan_memo as *mut sift_abi::PgNode,
        (&raw mut pl).cast(),
    )?
    .is_null();
    if ok {
        invoke::ptr_ptr(
            sift_col_plan_cache_memo as *mut sift_abi::PgNode,
            (&raw mut ep).cast(),
        )?;
    }
    Ok([
        u64::from(ok),
        if ok { pl } else { 0 },
        if ok { ep } else { 0 },
        0,
    ])
}
pub fn card_scope_rows(
    a: *mut sift_abi::PgNode,
    in_u64: &[*mut sift_abi::PgNode; 9],
) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| in_u64[i];
    {
        let mut ex = false;
        Ok([
            invoke::f64_ptr_ptr_u32_ptr(
                sift_card_scope_rows as *mut sift_abi::PgNode,
                a,
                g(0),
                (g(1)) as usize as u64,
                (&raw mut ex).cast(),
            )?,
            0,
            0,
            0,
        ])
    }
}
pub fn set_aggplan_spec_fields(
    a: *mut sift_abi::PgNode,
    in_u64: &[*mut sift_abi::PgNode; 9],
) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| in_u64[i] as usize as u64;
    {
        let ext = field_pointer(fd_addr(a, FD_AGGPLAN_SPEC), FD_SIFTAGGSPEC_EXT);
        let xd = fd_addr(ext, FD_SIFTAGGEXT_DIM)
            .wrapping_byte_add((g(0) * struct_size(SZ_SIFTAGGXDIM)) as usize);
        fd_set(xd, FD_SIFTAGGXDIM_SCOPE_SUMMARY_OID, g(1));
        fd_set(xd, FD_SIFTAGGXDIM_SCOPE_ORD, g(2));
        fd_set(xd, FD_SIFTAGGXDIM_SCOPE_KEYS, g(3));
        Ok([0; 4])
    }
}
pub fn aggspec_route_fields(a: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    let rt = fd_get(a, FD_SIFTAGGSPEC_ROUTE);
    let mk = fd_ptr(a, FD_SIFTAGGSPEC_MARKER);
    let rid = fd_get(a, FD_SIFTAGGSPEC_RELID);
    let it = fd_get(a, FD_SIFTAGGSPEC_IS_TABLE);
    let mr = if !mk.is_null() {
        fd_get(mk, FD_SIFTAGGMARKER_ROUTER)
    } else {
        0
    };
    Ok([rt, mr, (rid & 0xFFFF_FFFF) | (u64::from(it != 0) << 32), 0])
}
pub fn set_aggscansrc_router_fields(
    a: *mut sift_abi::PgNode,
    in_u64: &[*mut sift_abi::PgNode; 9],
) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let g = |i: usize| in_u64[i] as usize as u64;
    {
        if g(0) != 0 {
            let sr = u2p((a as usize as u64) + g(1) * struct_size(SZ_SIFTAGGSCANSRC));
            fd_set(sr, FD_SIFTAGGSCANSRC_ROUTER, g(2));
            Ok([ptr::null_mut::<sift_abi::PgNode>().cast(); 4])
        } else {
            let rt = fd_ptr(a, FD_SIFTAGGSCANSRC_ROUTER);
            let ix = fd_ptr(a, FD_SIFTAGGSCANSRC_INDEX);
            let ops = fd_ptr(a, FD_SIFTAGGSCANSRC_OPS);
            Ok([rt, ix, ops, ptr::null_mut::<sift_abi::PgNode>().cast()])
        }
    }
}
pub fn star_dim_try(a: *mut sift_abi::PgNode, in_u64: &[u64; 9]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| in_u64[i];
    {
        let d = invoke::ptr_ptr_int(sift_agg_star_dim_try as *mut sift_abi::PgNode, a, g(0))?;
        if d.is_null() {
            return Ok([0; 4]);
        }
        let ns = fd_get(d, FD_SIFTSTARDIM_SHAPE_NULL_SAFE);
        let dts = fd_get(d, FD_SIFTSTARDIM_SHAPE_DATE_TO_TS_MASK);
        let ddts = fd_get(d, FD_SIFTSTARDIM_SHAPE_DIM_DATE_TO_TS_MASK);
        let ex = fd_get(d, FD_SIFTSTARDIM_EXACT);
        let nex = fd_get(d, FD_SIFTSTARDIM_NEXACT);
        let kc0 = arr_rw(fd_addr(d, FD_SIFTSTARDIM_SHAPE_KCLS), 4, 0, false, 0);
        Ok([
            u64::from(kc0 == 0 && ns == 0 && dts == 0 && ddts == 0 && ex != 0),
            ex,
            nex,
            0,
        ])
    }
}
pub fn aggplan_spec_fields(
    a: *mut sift_abi::PgNode,
    in_u64: &[u64; 9],
) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| in_u64[i];
    {
        let ext = field_pointer(fd_addr(a, FD_AGGPLAN_SPEC), FD_SIFTAGGSPEC_EXT);
        let di = if g(0) == 0 { g(1) } else { g(1) >> 16 };
        let xd = fd_addr(ext, FD_SIFTAGGEXT_DIM)
            .wrapping_byte_add((di * struct_size(SZ_SIFTAGGXDIM)) as usize);
        if g(0) == 0 {
            let nk = fd_get(xd, FD_SIFTAGGXDIM_NKEYS);
            let np = fd_get(xd, FD_SIFTAGGXDIM_NPAY);
            let md = fd_get(xd, FD_SIFTAGGXDIM_MODE);
            let fr = fd_get(xd, FD_SIFTAGGXDIM_FIRST_ROW);
            let pr = fd_get(xd, FD_SIFTAGGXDIM_PROBED);
            let so = fd_get(xd, FD_SIFTAGGXDIM_SCOPE_SUMMARY_OID);
            let nd = fd_get(ext, FD_SIFTAGGEXT_NDIMS);
            let qf = fd_get(ext, FD_SIFTAGGEXT_QUALS_FIRST);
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
            let fa = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_FATT), 4, kk, false, 0) & 0xFFFF;
            let kc = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_KCOL), 2, kk, false, 0) & 0xFFFF;
            let kx = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_KX), 4, kk, false, 0);
            let kr = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_KRES), 4, kk, false, 0);
            let ft = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_FTYPE), 4, kk, false, 0);
            Ok([fs | (fa << 16) | (kc << 32), kx | (kr << 32), ft, 0])
        }
    }
}
