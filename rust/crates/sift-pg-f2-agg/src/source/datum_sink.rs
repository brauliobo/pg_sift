use crate::consts::{AGG_DCAP_DIST, SIFT_COL_ARRLEN_LANES};
use crate::leaf::pg::{CF2Batch, sift_f2as_pg_hybrid_scan, sift_f2as_pg_hybrid_survey};
use crate::preagg::core::views::{ColViewRef, ValidMut};
use crate::preagg::ord::{f2_index_datum_err, f2_table_datum_err, jsonb_datum, sift_col_def_value_lanes_rs};
use crate::scan::fill::array::ScanArray;
use crate::scan::fill::{CAggCol, CAggScan, col_dict_ok};
use crate::source::pred::CColView;
use crate::source::table_arms::sift_agg_fold_cols;
use crate::stats::colstat::sift_agg_colstat_note;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::col::{SIFT_COLD_NET, SIFT_COLD_SHAPE, SIFT_COLT_NUMERIC, SIFT_COLT_UUID, SIFT_COLT_VARLENA};
use sift_abi::pg::JSONBOID;
use sift_host::SiftError;
pub use sift_pg_agg_exec::abi::spec::CSiftHybridOps;
use sift_pg_agg_exec::compat::execution_kernels::group_dist::group_dist_dict_only;
use sift_pg_agg_exec::{SVEC_DATUM, SVEC_NUM64, SVEC_UUID};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::McxtRef;
use sift_pg_f2_storage::consts::SC_DICT_COLS;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;
use sift_vec::VEC_LEN;
#[inline]
fn col_def_value_lanes(d: &SiftColDef) -> c_int {
    let arrlen_head =
        d.col_type == SIFT_COLT_VARLENA && d.lanes == SIFT_COL_ARRLEN_LANES && (d.flags & SIFT_COLD_SHAPE) == 0;
    let shape = d.lane == 0
        && d.col_type == SIFT_COLT_VARLENA
        && (d.flags & SIFT_COLD_SHAPE) != 0
        && ((d.flags & SIFT_COLD_NET) != 0 || d.lanes == 3);
    if arrlen_head || shape || d.lanes < 2 { 1 } else { c_int::from(d.lanes) }
}
const _: () = {
    assert!(size_of::<CSiftHybridOps>() == 88);
};
unsafe extern "C" fn hybrid_table_has_preds(q: *const sift_abi::handles::SiftStoreQuals) -> bool {
    unsafe { (*q.cast::<sift_pg_f2_scope::shared::CSiftStoreQuals>()).npreds > 0 }
}
use crate::leaf::trampolines::{sift_agg_fold_batch_scored, sift_agg_fold_begin, sift_agg_fold_end};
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
    !cv.tag.is_null() && unsafe { opt_slice(cv.tag, r + 1)[r] } != 0
}
type AggColMut<'a> = ValidMut<'a, CAggCol>;
fn fill_native_key(
    c: AggColMut<'_>,
    head: ColViewRef<'_>,
    off: c_int,
    n: c_int,
    mask: &[u64],
) -> Result<bool, SiftError> {
    let c = c.0;
    unsafe {
        if !c.key_only || c.json || c.def.is_null() {
            return Ok(false);
        }
        let def = &*c.def;
        let num = def.col_type == SIFT_COLT_NUMERIC
            && head.kind == SIFT_CELL_INT
            && (c.is_table || col_def_value_lanes(def) == 1);
        let uuid = def.col_type == SIFT_COLT_UUID && !c.is_table;
        if !(num || uuid) {
            return Ok(false);
        }
        let v = &mut c.vec;
        c.valid.fill(0);
        c.nan.fill(0);
        let nu = n.max(0) as usize;
        let end = (off as usize) + nu;
        let (isnulls, xplens, ints, strs) =
            (opt_slice(head.isnull, end), opt_slice(head.xplen, end), opt_slice(head.i, end), opt_slice(head.s, end));
        let out_bytes = opt_slice_mut(v.data_mut_ptr(), nu * if num { 8 } else { 16 });
        for (w, b, i) in mask_rows(mask, nu) {
            let r = (off as usize) + i;
            let isnull = isnulls[r];
            let is_nan = isnull && nan_cell(&head, r);
            if is_nan && !head.xpay.is_null() && xplens[r] > 0 {
                return Ok(false);
            }
            if isnull {
                if is_nan {
                    c.nan[w] |= 1u64 << b;
                }
            } else if num {
                out_bytes[i * 8..i * 8 + 8].copy_from_slice(&ints[r].to_ne_bytes());
            } else {
                let bytes = opt_slice(strs[r].cast::<u8>(), 16);
                let hi = u64::from_be_bytes(bytes[0..8].try_into().unwrap());
                let lo = u64::from_be_bytes(bytes[8..16].try_into().unwrap());
                out_bytes[i * 16..i * 16 + 8].copy_from_slice(&hi.to_ne_bytes());
                out_bytes[i * 16 + 8..i * 16 + 16].copy_from_slice(&lo.to_ne_bytes());
            }
            if !isnull {
                c.valid[w] |= 1u64 << b;
            }
        }
        *v = sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
            r#type: if num { SVEC_NUM64 } else { SVEC_UUID },
            scale: i16::from(def.scale),
            nan: if num { c.nan.as_ptr() } else { ptr::null() },
            valid: c.valid.as_mut_ptr(),
            all_valid: false,
            len: n as u16,
            dense: true,
            sel: ptr::null_mut(),
            ..v.parts()
        })?;
        Ok(true)
    }
}
fn mask_rows(mask: &[u64], n: usize) -> impl Iterator<Item = (usize, usize, usize)> {
    (0..n.div_ceil(64)).flat_map(move |w| {
        let mut bits = if mask.is_empty() { u64::MAX } else { mask[w] };
        core::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let b = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let i = w * 64 + b;
            (i < n).then_some((w, b, i))
        })
    })
}
pub(crate) fn fill_datum(
    c: &mut CAggCol,
    views: crate::views::ColumnViews<'_>,
    off: c_int,
    n: c_int,
    cx: Option<&HostMemCtx>,
    mask: &[u64],
) -> Result<(), SiftError> {
    unsafe {
        if fill_native_key(AggColMut::new(c), ColViewRef::new(&*views[0].as_ptr()), off, n, mask)? {
            return Ok(());
        }
        let v = &mut c.vec;
        let out = v.data_mut_ptr().cast::<usize>();
        let json = !c.is_table && c.json && c.typid == JSONBOID;
        let def = if json {
            None
        } else {
            Some(
                c.def
                    .cast::<sift_pg_table::types::CColDef>()
                    .as_ref()
                    .ok_or_else(|| SiftError::invariant("missing datum definition"))?,
            )
        };
        let lanes = if c.is_table { 1 } else { def.map_or(1, sift_col_def_value_lanes_rs).min(8) };
        let views = views.get(..lanes).ok_or_else(|| SiftError::invariant("missing aggregate datum lanes"))?;
        let cols = sift_pg_base::guard::opt_slice(views.as_ptr().cast(), lanes);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sift_pg_base::pg::mem::context_ptr(cx));
        c.valid.fill(0);
        let nu = n.max(0) as usize;
        let out_sl = opt_slice_mut(out, nu);
        for (w, b, i) in mask_rows(mask, nu) {
            let r = off + (i as i32);
            let datum = match def {
                None => jsonb_datum(&cols[0], r),
                Some(d) if c.is_table => f2_table_datum_err(d, c.typid, c.typlen, c.bare, &cols[0], r, cx),
                Some(d) => f2_index_datum_err(d, c.typid, c.typlen, c.typbyval, cols, r, cx),
            }?;
            if let Some(value) = datum {
                out_sl[i] = value;
                c.valid[w] |= 1u64 << b;
            }
        }
        drop(_old_mcxt);
        *v = sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
            r#type: SVEC_DATUM,
            valid: c.valid.as_mut_ptr(),
            nan: ptr::null(),
            all_valid: false,
            len: n as u16,
            dense: true,
            sel: ptr::null_mut(),
            ..v.parts()
        })?;
    }
    Ok(())
}
/// The leaves that the columns of `scan` read, in `context`.
///
/// # Safety
/// `context` lives for as long as the list is read.
pub(crate) fn sift_f2_agg_scan_leaves(
    scan: &CAggScan<'_>,
    context: McxtRef<'_>,
) -> Result<ScanArray<c_int>, SiftError> {
    // SAFETY: as the caller promises.
    let mut leaves = ScanArray::with_capacity_in(context, scan.cols.len().max(1))?;
    for col in scan.cols.iter().filter(|col| col.leaf >= 0) {
        leaves.push(col.leaf)?;
    }
    Ok(leaves)
}
impl CAggScan<'_> {
    pub(crate) fn flush_grans(&mut self) {
        let counts = core::mem::take(&mut self.grans);
        let stats = unsafe { &mut *self.stats.as_ptr() };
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
pub(crate) fn sift_f2_agg_can_part_dict(scan: &CAggScan<'_>) -> bool {
    unsafe {
        scan.emit.is_none()
            && scan.pipe.is_none()
            && scan.rows.is_none()
            && scan.gate.is_none()
            && scan.bq.is_none()
            && scan.bq_uncast.is_none()
            && (*scan.spec).ext.is_null()
            && scan.scope_member_col.is_none()
            && scan.router.is_none()
            && (*scan.spec).cpu_rows.is_null()
            && !(*scan.spec).tid_range
            && scan.bins.is_empty()
            && scan.derived.is_empty()
            && (1..=SC_DICT_COLS).contains(&scan.cols.len())
            && scan.group.is_some_and(|group| group_dist_dict_only(group.as_ref()))
            && scan.cols.iter().all(|col| col.leaf >= 0 && col_dict_ok(col) && col.dict_caps & AGG_DCAP_DIST != 0)
    }
}
impl CAggScan<'_> {
    pub(crate) fn consume_batch(&mut self, b: &CF2Batch) -> Result<(), SiftError> {
        let batch = crate::views::ScanBatchView::from_cf2(b, self.schema.ncols());
        self.start_batch(&batch)?;
        let result = self.fold_batch(&batch);
        self.end_batch();
        result
    }

    fn fold_batch(&mut self, batch: &crate::views::ScanBatchView<'_>) -> Result<(), SiftError> {
        unsafe {
            let visible = self.batch_visible(batch);
            if visible && let Some(stat) = &mut self.stat {
                let noted = sift_agg_colstat_note(stat, &*ptr::from_ref(batch.raw).cast());
                if noted != u64::MAX {
                    let stats = &mut *self.stats.as_ptr();
                    stats.batches += batch.n().div_ceil(VEC_LEN) as u64;
                    stats.rows += noted;
                    return Ok(());
                }
            }
            let why = batch.vet_reason(visible);
            for off in (0..batch.raw.n).step_by(VEC_LEN) {
                let n = (VEC_LEN as i32).min(batch.raw.n - off);
                (*self.stats.as_ptr()).batches += 1;
                if self.vet_slice(batch, why, off, n)? > 0 {
                    self.fold_slice(batch, off, n)?;
                }
            }
            Ok(())
        }
    }
}
