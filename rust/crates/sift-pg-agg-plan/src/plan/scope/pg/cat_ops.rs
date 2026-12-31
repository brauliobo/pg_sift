#![cfg(feature = "host-pg")]
use super::u2p;
use crate::hooks::sift_col_plan_cache_memo;
use crate::hooks::{
    sift_agg_part_prune_pack, sift_agg_part_prune_packed, sift_agg_part_prune_plan, sift_agg_part_prune_start_share,
};
use crate::ile::keys_src::sift_agg_source_enter;
use crate::ile::util::sift_agg_rel_card_view;
use crate::plan::cost::model::sift_card_scope_rows;
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, fd_set, struct_size};
use crate::plan::host::client::fd_ptr;
use crate::plan::host::externs::CreateStandaloneExprContext;
use crate::plan::host::fields::*;
use crate::plan::host::inlines;
use crate::plan::host::{invoke, pg};
use crate::plan::pb::exports::card::sift_agg_index_parts;
use crate::plan::star::run_exports::sift_agg_star_dim_try;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{FreeExprContext, RelationGetNumberOfBlocksInFork, try_index_open};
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
pub fn foreign_key_info(a: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    let cr = fd_get(a, FD_FOREIGNKEYCACHEINFO_CONRELID);
    let cfr = fd_get(a, FD_FOREIGNKEYCACHEINFO_CONFRELID);
    let nk = fd_get(a, FD_FOREIGNKEYCACHEINFO_NKEYS);
    let oid = fd_get(a, FD_FOREIGNKEYCACHEINFO_CONOID);
    let k0 = arr_rw(fd_addr(a, FD_FOREIGNKEYCACHEINFO_CONKEY), 2, 0, false, 0) & 0xFFFF;
    let f0 = arr_rw(fd_addr(a, FD_FOREIGNKEYCACHEINFO_CONFKEY), 2, 0, false, 0) & 0xFFFF;
    Ok([cr, cfr, (nk & 0xFFFF_FFFF) | (k0 << 16) | (f0 << 32), oid])
}
pub fn plan_cost_op(a: *mut sift_abi::PgNode, b: u64, in_u64: &[u64; 9]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| in_u64[i];
    if b == 5 {
        return Ok([
            if !a.is_null() { unsafe { sift_agg_index_parts((a).cast()) }?.to_bits() } else { 0.0f64.to_bits() },
            0,
            0,
            0,
        ]);
    }
    if b == 4 {
        if let Some(sp) = unsafe { a.cast::<sift_pg_agg_abi::agg::CSiftAggSpec>().as_ref() } {
            let output = unsafe { &mut *crate::pg::node_ptr(g(0)).cast::<*mut sift_abi::PgNode>() };
            crate::plan::rewrites::path_build::spec_collect_params_impl(sp, &mut |v| {
                *output = crate::plan::bridge::pg::lappend(*output, v.as_ptr() as u64)?;
                Ok(())
            })?;
        }
        return Ok([0; 4]);
    }
    match g(0) {
        0 => {
            invoke::void_ptr_ptr_ptr_ptr(
                sift_agg_part_prune_plan as *mut sift_abi::PgNode,
                crate::pg::node_ptr(g(1)),
                crate::pg::node_ptr(g(2)),
                crate::pg::node_ptr(g(3)),
                a,
            )?;
            Ok([0; 4])
        }
        1 => Ok([
            invoke::f64_ptr_ptr_int(
                sift_agg_part_prune_start_share as *mut sift_abi::PgNode,
                crate::pg::node_ptr(g(1)),
                a,
                g(2),
            )?,
            0,
            0,
            0,
        ]),
        2 => Ok([(invoke::ptr_ptr(sift_agg_part_prune_pack as *mut sift_abi::PgNode, a)?) as usize as u64, 0, 0, 0]),
        _ => {
            let mut kept = ptr::null_mut::<sift_abi::PgNode>();
            let ok = invoke::bool_ptr_int_ptr_int_ptr(
                sift_agg_part_prune_packed as *mut sift_abi::PgNode,
                crate::pg::node_ptr(g(1)),
                g(2),
                crate::pg::node_ptr(g(3)),
                g(4),
                (&raw mut kept).cast(),
            )?;
            Ok([ok, if ok != 0 { (kept) as usize as u64 } else { 0 }, 0, 0])
        }
    }
}
pub fn scope_pack_sjs(a: *mut sift_abi::PgNode, in_u64: &[*mut sift_abi::PgNode; 9]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| in_u64[i];
    {
        let mut n: c_int = 0;
        let p = inlines::sift_scope_pack_sjs(g(0).cast(), a, &mut n)?;
        Ok([(p) as usize as u64, n as i64 as u64, 0, 0])
    }
}
pub fn rel_card_view(relid: u64, is_table: bool, member: u64, distinct: bool) -> Result<[u64; 4], SiftError> {
    let v = invoke::ptr_u32_bool(sift_agg_rel_card_view as *mut sift_abi::PgNode, relid, u64::from(is_table))?;
    if v.is_null() {
        return Ok([0; 4]);
    }
    let tg = fd_get(v, FD_SIFTCARDSTATSVIEW_TOTAL_GRANULES);
    let ns = fd_get(v, FD_SIFTCARDSTATSVIEW_N_SCOPE);
    let tlr = fd_get(v, FD_SIFTCARDSTATSVIEW_TOTAL_LIVE_ROWS);
    let mut out = [(v) as usize as u64, (tg & 0xFFFF_FFFF) | ((ns & 0xFFFF_FFFF) << 32), tlr, 0];
    if member != 0 {
        let lf = crate::ile::util::rel_card_leaf_impl(relid as u32, (member as i64 - 1) as i32)? as i64;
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
    let ok = !invoke::ptr_ptr(sift_col_plan_memo as *mut sift_abi::PgNode, (&raw mut pl).cast())?.is_null();
    if ok {
        invoke::ptr_ptr(sift_col_plan_cache_memo as *mut sift_abi::PgNode, (&raw mut ep).cast())?;
    }
    Ok([u64::from(ok), if ok { pl } else { 0 }, if ok { ep } else { 0 }, 0])
}
pub fn card_scope_rows(a: *mut sift_abi::PgNode, in_u64: &[*mut sift_abi::PgNode; 9]) -> Result<[u64; 4], SiftError> {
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
pub fn aggspec_route_fields(a: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    let rt = fd_get(a, FD_SIFTAGGSPEC_ROUTE);
    let mk = fd_ptr(a, FD_SIFTAGGSPEC_MARKER);
    let rid = fd_get(a, FD_SIFTAGGSPEC_RELID);
    let it = fd_get(a, FD_SIFTAGGSPEC_IS_TABLE);
    let mr = if !mk.is_null() { fd_get(mk, FD_SIFTAGGMARKER_ROUTER) } else { 0 };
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
            Ok([ptr::null_mut(); 4])
        } else {
            let rt = fd_ptr(a, FD_SIFTAGGSCANSRC_ROUTER);
            let ix = fd_ptr(a, FD_SIFTAGGSCANSRC_INDEX);
            let ops = fd_ptr(a, FD_SIFTAGGSCANSRC_OPS);
            Ok([rt, ix, ops, ptr::null_mut()])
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
        Ok([u64::from(kc0 == 0 && ns == 0 && dts == 0 && ddts == 0 && ex != 0), ex, nex, 0])
    }
}
pub fn relation_blocks(a: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    Ok([invoke::u32_ptr_int(RelationGetNumberOfBlocksInFork as *mut sift_abi::PgNode, a, 0)?, 0, 0, 0])
}
pub fn foreign_keys(a: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    Ok([(invoke::ptr_ptr(RelationGetFKeyList as *mut sift_abi::PgNode, a)?) as usize as u64, 0, 0, 0])
}
pub fn rel_misc_try_index_open(a: u64, g0: u64) -> Result<[u64; 4], SiftError> {
    Ok([(invoke::ptr_u32_u32(try_index_open as *mut sift_abi::PgNode, a, g0)?) as usize as u64, 0, 0, 0])
}
pub fn source_enter(a: *mut sift_abi::PgNode, g0: u64, g1: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr_bool_ptr(sift_agg_source_enter as *mut sift_abi::PgNode, a, u64::from(g0 != 0), g1)?;
    Ok(())
}
