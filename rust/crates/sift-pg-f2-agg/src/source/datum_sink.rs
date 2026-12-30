use crate::common::{call_eb, host_alloc_in, result_to_status};
use crate::consts::{AGG_DCAP_DIST, SIFT_COL_ARRLEN_LANES};
use crate::leaf::pg::{
    CF2Batch, sift_f2as_pg_agg_arms_batch_ctrl, sift_f2as_pg_agg_fold_slice,
    sift_f2as_pg_agg_vet_slice, sift_f2as_pg_datum_one, sift_f2as_pg_hybrid_scan,
    sift_f2as_pg_hybrid_survey,
};
use crate::scan::fill::{CAggCol, CAggScan, col_dict_ok};
use crate::source::pred::CColView;
use crate::source::table_arms::sift_agg_fold_cols;
use crate::stats::colstat::{AggColStat, sift_agg_colstat_note};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::col::{
    SIFT_COLD_NET, SIFT_COLD_SHAPE, SIFT_COLT_NUMERIC, SIFT_COLT_UUID, SIFT_COLT_VARLENA,
};
use sift_abi::handles::SiftAggScan;
use sift_abi::pg::JSONBOID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub use sift_pg_agg_exec::abi::spec::CSiftHybridOps;
use sift_pg_agg_exec::compat::execution_kernels::group_dist::group_dist_dict_only;
use sift_pg_agg_exec::{SVEC_DATUM, SVEC_NUM64, SVEC_UUID};
use sift_pg_f2_storage::consts::SC_DICT_COLS;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;
use sift_vec::VEC_LEN;
#[inline]
fn col_def_value_lanes(d: &SiftColDef) -> c_int {
    let arrlen_head = d.col_type == SIFT_COLT_VARLENA
        && d.lanes == SIFT_COL_ARRLEN_LANES
        && (d.flags & SIFT_COLD_SHAPE) == 0;
    let shape = d.lane == 0
        && d.col_type == SIFT_COLT_VARLENA
        && (d.flags & SIFT_COLD_SHAPE) != 0
        && ((d.flags & SIFT_COLD_NET) != 0 || d.lanes == 3);
    if arrlen_head || shape || d.lanes < 2 {
        1
    } else {
        c_int::from(d.lanes)
    }
}
const _: () = {
    assert!(size_of::<CSiftHybridOps>() == 88);
};
unsafe extern "C" fn hybrid_table_has_preds(q: *const sift_abi::handles::SiftStoreQuals) -> bool {
    unsafe { (*q.cast::<sift_pg_f2_scope::shared::CSiftStoreQuals>()).npreds > 0 }
}
use crate::leaf::trampolines::{
    sift_agg_fold_batch_scored, sift_agg_fold_begin, sift_agg_fold_end,
};
#[unsafe(no_mangle)]
pub static sift_f2_hybrid_ops: CSiftHybridOps = CSiftHybridOps {
    numeric_keys: true,
    facet_docvalues: true,
    scan: Some(sift_f2as_pg_hybrid_scan),
    survey: Some(sift_f2as_pg_hybrid_survey),
    table_has_preds: Some(hybrid_table_has_preds),
    fold_begin: Some(sift_agg_fold_begin),
    fold_cols: Some(sift_agg_fold_cols),
    fold_batch_scored: Some(sift_agg_fold_batch_scored),
    fold_end: Some(sift_agg_fold_end),
    can_hybrid: None,
    open_hybrid: None,
    batch_scores: None,
};
#[inline]
fn nan_cell(cv: &CColView, r: usize) -> bool {
    !cv.tag.is_null() && unsafe { *cv.tag.add(r) } != 0
}
unsafe fn fill_native_key(
    c: &mut CAggCol,
    head: &CColView,
    off: c_int,
    n: c_int,
    mask: &[u64],
) -> bool {
    unsafe {
        if !c.key_only || c.json || c.def.is_null() {
            return false;
        }
        let def = &*c.def;
        let num = def.col_type == SIFT_COLT_NUMERIC
            && head.kind == SIFT_CELL_INT
            && (c.is_table || col_def_value_lanes(def) == 1);
        let uuid = def.col_type == SIFT_COLT_UUID && !c.is_table;
        if !(num || uuid) {
            return false;
        }
        let v = &mut c.vec;
        c.valid.fill(0);
        c.nan.fill(0);
        let nu = n.max(0) as usize;
        if !for_each_mask_row(mask, nu, |w, b, i| {
            let r = (off as usize) + i;
            let isnull = *head.isnull.add(r);
            let is_nan = isnull && nan_cell(head, r);
            if is_nan && !head.xpay.is_null() && *head.xplen.add(r) > 0 {
                return false;
            }
            if isnull {
                if is_nan {
                    c.nan[w] |= 1u64 << b;
                }
            } else if num {
                ptr::write_unaligned(v.data.cast::<i64>().add(i), *head.i.add(r));
            } else {
                let sp = (*head.s.add(r)).cast::<u8>();
                let mut hi_b = [0u8; 8];
                let mut lo_b = [0u8; 8];
                sift_pg_base::guard::copy_opt(sp, hi_b.as_mut_ptr(), 8);
                sift_pg_base::guard::copy_opt(sp.add(8), lo_b.as_mut_ptr(), 8);
                *v.data.cast::<[u64; 2]>().add(i) =
                    [u64::from_be_bytes(hi_b), u64::from_be_bytes(lo_b)];
            }
            if !isnull {
                c.valid[w] |= 1u64 << b;
            }
            true
        }) {
            return false;
        }
        v.r#type = if num { SVEC_NUM64 } else { SVEC_UUID };
        v.scale = i16::from(def.scale);
        v.nan = if num { c.nan.as_ptr() } else { ptr::null() };
        v.valid = c.valid.as_mut_ptr();
        v.all_valid = false;
        v.len = n as u16;
        v.dense = true;
        v.sel = ptr::null_mut();
        true
    }
}
fn for_each_mask_row(
    mask: &[u64],
    nu: usize,
    mut body: impl FnMut(usize, usize, usize) -> bool,
) -> bool {
    let words = nu.div_ceil(64);
    for w in 0..words {
        let mut bits = if mask.is_empty() { u64::MAX } else { mask[w] };
        while bits != 0 {
            let b = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let i = w * 64 + b;
            if i >= nu {
                break;
            }
            if !body(w, b, i) {
                return false;
            }
        }
    }
    true
}
pub(crate) unsafe fn sift_r3_rs_f2_agg_fill_datum(
    c: &mut CAggCol,
    head: &CColView,
    off: c_int,
    n: c_int,
    cx: *mut HostMemCtx,
    mask: &[u64],
    err: *mut SiftErrBuf,
) {
    unsafe {
        if fill_native_key(c, head, off, n, mask) {
            return;
        }
        let v = &mut c.vec;
        let out = v.data.cast::<usize>();
        let kind: c_int = if c.is_table {
            1
        } else if c.json && c.typid == JSONBOID {
            2
        } else {
            0
        };
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        c.valid.fill(0);
        let nu = n.max(0) as usize;
        let mut fill_err: Option<SiftError> = None;
        let ok_all = for_each_mask_row(mask, nu, |w, b, i| {
            let r = off + (i as i32);
            match call_eb(|eb| {
                sift_f2as_pg_datum_one(
                    kind,
                    c.def,
                    c.typid,
                    c.typlen,
                    if c.is_table { c.bare } else { c.typbyval },
                    head,
                    r,
                    cx,
                    out.add(i),
                    &mut *eb,
                )
            }) {
                Ok(ok) => {
                    if ok {
                        c.valid[w] |= 1u64 << b;
                    }
                    true
                }
                Err(e) => {
                    fill_err = Some(e);
                    false
                }
            }
        });
        drop(_old_mcxt);
        if let Some(e) = fill_err {
            let _ = result_to_status(err, Err(e));
            return;
        }
        if !ok_all {
            return;
        }
        v.r#type = SVEC_DATUM;
        v.valid = c.valid.as_mut_ptr();
        v.nan = ptr::null();
        v.all_valid = false;
        v.len = n as u16;
        v.dense = true;
        v.sel = ptr::null_mut();
    }
}
pub(crate) unsafe fn sift_f2_agg_scan_leaves(s: *const c_void, nleaves: *mut c_int) -> *mut c_int {
    unsafe {
        let cols = (*s.cast::<CAggScan>()).columns();
        let leaves = host_alloc_in(
            ptr::null_mut(),
            cols.len().max(1) * size_of::<c_int>(),
            4,
            false,
        )
        .cast::<c_int>();
        let mut n = 0usize;
        if !leaves.is_null() {
            for col in cols.iter().filter(|col| col.leaf >= 0) {
                leaves.add(n).write(col.leaf);
                n += 1;
            }
        }
        sift_pg_base::guard::write_opt(nleaves, n as i32);
        leaves
    }
}
pub unsafe extern "C" fn sift_f2_agg_flush_grans(s: *mut SiftAggScan) {
    if s.is_null() {
        return;
    }
    unsafe {
        let state = s.cast::<CAggScan>();
        let counts = core::mem::take(&mut (*state).grans);
        let stats = &mut *(*state).stats;
        stats.grans = stats.grans.wrapping_add(counts.scanned);
        stats.grans_pruned_zone = stats.grans_pruned_zone.wrapping_add(counts.pruned_zone);
        stats.grans_pruned_bloom = stats.grans_pruned_bloom.wrapping_add(counts.pruned_bloom);
        stats.grans_pruned_skip = stats.grans_pruned_skip.wrapping_add(counts.pruned_skip);
        stats.grans_pruned_dict = stats.grans_pruned_dict.wrapping_add(counts.pruned_dict);
        stats.grans_pruned_search = stats.grans_pruned_search.wrapping_add(counts.pruned_search);
        stats.grans_pruned_tid = stats.grans_pruned_tid.wrapping_add(counts.pruned_tid);
        stats.grans_pruned_router = stats.grans_pruned_router.wrapping_add(counts.pruned_router);
        stats.l0_slabs_read = stats.l0_slabs_read.wrapping_add(counts.l0_slabs_read);
        stats.bytes_compressed = stats.bytes_compressed.wrapping_add(counts.bytes_compressed);
        stats.bytes_decoded = stats.bytes_decoded.wrapping_add(counts.bytes_decoded);
        stats.bridge_rows = stats.bridge_rows.wrapping_add(counts.bridge_rows);
        stats.point_rows = stats.point_rows.wrapping_add(counts.point_rows);
        stats.aio_batches = stats.aio_batches.wrapping_add(counts.aio_batches);
        stats.aio_blocks = stats.aio_blocks.wrapping_add(counts.aio_blocks);
        stats.dirty_rows = stats.dirty_rows.wrapping_add(counts.dirty_rows);
        stats.sparse_decodes = stats.sparse_decodes.wrapping_add(counts.sparse_decodes);
        for (a, b) in stats
            .cache
            .hits
            .iter_mut()
            .zip(counts.cache_hits)
            .chain(stats.cache.misses.iter_mut().zip(counts.cache_misses))
        {
            *a = a.wrapping_add(b);
        }
    }
}
pub(crate) unsafe fn sift_f2_agg_can_part_dict(s: *const c_void) -> bool {
    unsafe {
        let Some(scan) = s.cast::<CAggScan>().as_ref() else {
            return false;
        };

        scan.emit.is_none()
            && scan.pipe.is_null()
            && scan.rows.is_null()
            && scan.gate.is_null()
            && !scan.group.is_null()
            && scan.bq.is_null()
            && scan.bq_uncast.is_null()
            && (*scan.spec).ext.is_null()
            && scan.scope_member.is_null()
            && scan.router.is_null()
            && (*scan.spec).cpu_rows.is_null()
            && !(*scan.spec).tid_range
            && scan.nbins == 0
            && scan.nderived == 0
            && (1..=SC_DICT_COLS as i32).contains(&scan.ncols)
            && group_dist_dict_only(scan.group.cast())
            && scan
                .columns()
                .iter()
                .all(|col| col.leaf >= 0 && col_dict_ok(col) && col.dict_caps & AGG_DCAP_DIST != 0)
    }
}
pub(crate) unsafe fn sift_r3_rs_f2_agg_sink(
    arg: *mut c_void,
    b_ptr: *const CF2Batch,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let (s, b) = (arg, &*b_ptr);
            let scan = &*s.cast::<CAggScan>();
            let stats = &mut *scan.stats;
            let mut visible = false;
            call_eb(|eb| sift_f2as_pg_agg_arms_batch_ctrl(s, b_ptr, true, &mut visible, eb))?;
            let stat: *mut AggColStat = scan.stat.cast();
            let noted = if !stat.is_null() && visible {
                sift_agg_colstat_note(stat, b_ptr.cast())
            } else {
                u64::MAX
            };
            if noted != u64::MAX {
                stats.batches += (b.n as u64).div_ceil(VEC_LEN as u64);
                stats.rows += noted;
                return call_eb(|eb| {
                    sift_f2as_pg_agg_arms_batch_ctrl(s, ptr::null(), false, ptr::null_mut(), eb);
                });
            }
            let bv = crate::views::ScanBatchView::from_cf2_with_cols(b, 0);
            let has_part = bv.part().is_some();
            let why = if !visible && has_part && bv.has_col_delta() {
                5
            } else {
                sift_pg_agg_exec::scan::vet::vet_why(visible, has_part) as i32
            };
            let pgen: u64 = bv.part_gen();
            let mut loop_res = Ok(());
            for off in (0..b.n).step_by(VEC_LEN) {
                let n = (VEC_LEN as i32).min(b.n - off);
                stats.batches += 1;
                let kept = match call_eb(|eb| {
                    sift_f2as_pg_agg_vet_slice(s, b.part, b.live, b.tid, why, off, n, eb)
                }) {
                    Ok(k) => k,
                    Err(e) => {
                        loop_res = Err(e);
                        break;
                    }
                };
                if kept > 0 {
                    if let Err(e) = call_eb(|eb| {
                        sift_f2as_pg_agg_fold_slice(
                            s,
                            b.views.cast(),
                            b.scores,
                            b.tid,
                            pgen,
                            off,
                            n,
                            eb,
                        );
                    }) {
                        loop_res = Err(e);
                        break;
                    }
                }
            }
            let end_res = call_eb(|eb| {
                sift_f2as_pg_agg_arms_batch_ctrl(s, ptr::null(), false, ptr::null_mut(), eb);
            });
            loop_res.and(end_res)
        })();
        result_to_status(err, res)
    }
}
pub unsafe fn sift_r3_rs_f2_index_datum(
    def: *const SiftColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    head: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d_out: &mut usize,
    out: &mut bool,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let res = sift_f2as_pg_datum_one(0, def, typid, typlen, typbyval, head, r, cx, d_out, err);
        crate::common::write_out(out, err, res)
    }
}
pub unsafe fn sift_r3_rs_f2_table_datum(
    def: *const SiftColDef,
    typid: u32,
    typlen: i16,
    bare: bool,
    cv: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d_out: &mut usize,
    out: &mut bool,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let res = sift_f2as_pg_datum_one(1, def, typid, typlen, bare, cv, r, cx, d_out, err);
        crate::common::write_out(out, err, res)
    }
}
