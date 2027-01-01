#![cfg(feature = "host-pg")]
use super::u2p;
use crate::hooks::sift_col_plan_cache_memo;
use crate::pg::NodeOpt;
use crate::plan::host::client::{arr_rw, fd_addr, fd_get};
use crate::plan::host::externs::CreateStandaloneExprContext;
use crate::plan::host::fields::*;
use crate::plan::host::{invoke, pg};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::FreeExprContext;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::pg_try_call;
use sift_pg_col::am::connection_api::sift_col_plan_memo;
unsafe extern "C" {
    fn RelationGetFKeyList(rel: *mut PgNode) -> *mut PgNode;
}
pub fn eval_const(p0: NodeOpt<'_>, p1: u64) -> Result<u64, SiftError> {
    let et = pg::expression_info(u2p(p1))?;
    let (ty, tm, col) = (et.ty, et.typmod, et.collation);
    pg::ast_set_op(p0.as_ptr())?;
    let ec = unsafe { pg_try_call(|| CreateStandaloneExprContext()) }?.cast::<PgNode>();
    let ei = pg::init_expr(p0.as_ptr(), ptr::null_mut())?;
    let ev = pg::eval_expr(ei, ec)?;
    let (mut res, nl) = (ev.value, ev.is_null != 0);
    let ti = pg::type_layout(ty as u32)?;
    let (tl, bv) = (ti.len, ti.byval != 0);
    if !nl && !bv {
        res = pg::copy_datum(res, 0, tl)?;
    }
    unsafe { pg_try_call(|| FreeExprContext(ec.cast(), true)) }?;
    Ok((pg::make_const(ty, tm, col, tl, res, u64::from(nl), u64::from(bv))?) as usize as u64)
}
pub fn foreign_key_info(a: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    let cr = fd_get(a.as_ptr(), FD_FOREIGNKEYCACHEINFO_CONRELID);
    let cfr = fd_get(a.as_ptr(), FD_FOREIGNKEYCACHEINFO_CONFRELID);
    let nk = fd_get(a.as_ptr(), FD_FOREIGNKEYCACHEINFO_NKEYS);
    let oid = fd_get(a.as_ptr(), FD_FOREIGNKEYCACHEINFO_CONOID);
    let k0 = arr_rw(fd_addr(a.as_ptr(), FD_FOREIGNKEYCACHEINFO_CONKEY), 2, 0, false, 0) & 0xFFFF;
    let f0 = arr_rw(fd_addr(a.as_ptr(), FD_FOREIGNKEYCACHEINFO_CONFKEY), 2, 0, false, 0) & 0xFFFF;
    Ok([cr, cfr, (nk & 0xFFFF_FFFF) | (k0 << 16) | (f0 << 32), oid])
}
pub fn rel_card_view(relid: u64, is_table: bool, member: u64, distinct: bool) -> Result<[u64; 4], SiftError> {
    use crate::plan::pb::core::CardStatsExt;
    crate::ile::util::with_card_view(relid as u32, is_table, |view| {
        let Some(view) = view else { return Ok([0; 4]) };
        let stats = view.get();
        let counts = (stats.total_granules & 0xffff_ffff) | (u64::from(stats.n_scope) << 32);
        let mut out = [crate::pg::p2u(view.as_ptr()), counts, stats.total_live_rows, 0];
        if member != 0 {
            let leaf = crate::ile::util::rel_card_leaf_impl(relid as u32, (member as i64 - 1) as i32)?;
            if leaf >= 0
                && let Some(col) = view.leaf_stats(leaf)?
            {
                if !distinct {
                    out[0] |= 1;
                    out[3] = col.zone_overlap_ratio.to_bits();
                } else if col.flags & 2 != 0 && col.ndv_est > 0.0 {
                    out[3] = col.ndv_est.to_bits();
                }
            }
        }
        Ok(out)
    })
}
pub fn col_plan_memo() -> Result<[u64; 4], SiftError> {
    let (mut pl, mut ep) = (0u64, 0u64);
    let ok = !unsafe { pg_try_call(|| sift_col_plan_memo((&raw mut pl).cast())) }?.is_null();
    if ok {
        ep = unsafe { pg_try_call(|| sift_col_plan_cache_memo()) }?;
    }
    Ok([u64::from(ok), if ok { pl } else { 0 }, if ok { ep } else { 0 }, 0])
}
pub fn aggspec_route_fields(a: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    let Some(spec) = (unsafe { a.as_ptr().cast::<sift_pg_base::abi::agg_types::CSiftAggSpec>().as_ref() }) else {
        return Ok([0; 4]);
    };
    let marker = fd_get(spec.marker.cast(), FD_SIFTAGGMARKER_ROUTER);
    Ok([spec.route as u64, marker, u64::from(spec.relid) | (u64::from(spec.is_table) << 32), 0])
}
pub fn foreign_keys(a: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    Ok([(invoke::caught!(RelationGetFKeyList, a.as_ptr())?) as usize as u64, 0, 0, 0])
}
