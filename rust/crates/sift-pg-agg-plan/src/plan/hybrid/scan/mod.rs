#[cfg(feature = "host-pg")]
pub mod rows;
use crate::guard::opt_slice;
use crate::hooks::pg_fields;
use crate::plan::consts::{SIFT_TIDB_POINT_MAX, TEXTARRAYOID};
use crate::plan::consts::{TAG_VAR, UUID_LEN};
use crate::plan::hybrid::bitmask::{
    CSiftMatchKeys, hybrid_usable_output_core, match_keys_next_impl, match_pages_next_impl,
    sift_hybrid_tid_of_core,
};
use crate::plan::hybrid::exec::check_interrupts;
use crate::plan::hybrid::quals::hybrid_open;
use crate::plan::hybrid::state::{
    CSiftHybridBatch, HC_CTID, HC_SCORE, HC_VAR, HybridCol, RustHybState, SIFT_HYB_ADAPTIVE,
    SIFT_HYB_BM25_TO_COL, SIFT_HYB_COL_TO_BM25, SIFT_HYB_OR, hyb_explain_bool, hyb_explain_int,
    hyb_matches_ptr, hyb_or_taken_max, hyb_plan_recheck_needed, hyb_run_stats, hyb_shell_ptrs,
    hyb_start_or_tail, hyb_state_ptr,
};
use crate::plan::hybrid::store::{
    hybrid_bind, hybrid_bind_candidates, hybrid_close, hybrid_explain_strategy, hybrid_finish,
    hybrid_heap_check, hybrid_next_candidate, hybrid_next_hit, hybrid_open_visibility,
    hybrid_rest_row, hybrid_runtime_route, hybrid_unscored_plan,
};
use crate::plan::s1::exec::executor;
use crate::plan::s1::host::S1Io;
use crate::plan::s1::hybrid::custom_scan;
use core::ffi::c_int;
use core::ffi::c_void;
use core::{ptr, slice};
use sift_abi::pg::{NUMERICOID, TEXTOID, UUIDOID, VARCHAROID, VARHDRSZ};
use sift_host::SiftError;
use sift_pg_agg_abi::acc_par_derive::CColView;
use sift_planner::hybrid_scan::SIFT_OFFMASK_WORDS;
const SIFT_COLD_BAD_FLAGS: u32 = (1 << 0) | (1 << 1);
const GSEL_EMPTY: u32 = 0;
const GSEL_SPARSE_SEL: u32 = 2;
use crate::abi::consts::INT4ARRAYOID;
use crate::abi::consts::INT8ARRAYOID;
use crate::plan::consts::SELF_ITEM_POINTER_ATTNO_INT as SELF_ITEM_POINTER_ATTNO;
fn setup_columns(sh: *mut sift_abi::PgNode, ptr: *mut RustHybState) -> Result<(), SiftError> {
    unsafe {
        let (tlist, is_table, store_index, tsch_att_first, scanrelid) = {
            let st = &*ptr;
            (
                st.scan_tlist as usize as *mut sift_abi::PgList,
                st.is_table,
                st.store_index as usize as *mut sift_abi::PgNode,
                st.tsch_att_first,
                st.scanrelid,
            )
        };
        let ncols = pg_fields::length(tlist.cast_const()) as usize;
        let mut cols = Vec::with_capacity(ncols);
        let mut leaves = Vec::with_capacity(ncols);
        let (mut covered, mut scored) = (true, false);
        let (indnatts, indkey_p, first_p) = if !is_table {
            (
                crate::plan::s1::hybrid::exec::scan_catalog(store_index)? as usize,
                crate::plan::s1::hybrid::exec::index_key_columns(store_index)?.cast::<i16>(),
                crate::plan::s1::hybrid::exec::col_rel(store_index)?.cast::<c_int>(),
            )
        } else {
            (0, ptr::null_mut(), ptr::null_mut())
        };
        let indkey = opt_slice(indkey_p, indnatts);
        for idx in 0..ncols {
            let te = pg_fields::nth(tlist.cast_const(), idx as i64).cast::<sift_abi::PgNode>();
            let ex = pg_fields::target_expr(te.cast_const());
            if pg_fields::tag(ex.cast_const()) == TAG_VAR {
                let vp = pg_fields::var_info(ex.cast_const());
                let attno = ((vp >> 16) & 0xffff) as i16 as i32;
                let typid = pg_fields::var_type(ex.cast_const()) as u32;
                if attno == SELF_ITEM_POINTER_ATTNO {
                    cols.push(HybridCol {
                        kind: HC_CTID,
                        attno,
                        typid,
                        scale: 0,
                        leaf: -1,
                    });
                    continue;
                }
                let leaf = if is_table {
                    *tsch_att_first.add(attno as usize)
                } else {
                    let mut found = -1;
                    for (i, &k) in indkey.iter().enumerate() {
                        if i32::from(k) == attno {
                            found = *first_p.add(i + 1);
                        }
                    }
                    found
                };
                let (cflags, num_ok, scale) = if !is_table && leaf >= 0 {
                    let ci = crate::plan::s1::hybrid::exec::column_definition(
                        sh,
                        store_index,
                        leaf as u32 as u64,
                        u64::from(typid),
                    )?;
                    ((ci.0 & 0xffff) as u32, ((ci.0 >> 17) & 1) != 0, ci.1 as i32)
                } else {
                    (0u32, false, 0i32)
                };
                if num_ok {
                    leaves.push(leaf);
                    cols.push(HybridCol {
                        kind: HC_VAR,
                        attno,
                        typid,
                        scale,
                        leaf,
                    });
                } else if leaf >= 0
                    && hybrid_usable_output_core(is_table, typid, cflags, SIFT_COLD_BAD_FLAGS)
                {
                    leaves.push(leaf);
                    cols.push(HybridCol {
                        kind: HC_VAR,
                        attno,
                        typid,
                        scale: 0,
                        leaf,
                    });
                } else {
                    covered = false;
                    cols.push(HybridCol {
                        kind: HC_VAR,
                        attno,
                        typid,
                        scale: 0,
                        leaf,
                    });
                }
            } else {
                let sr = custom_scan::is_score_expr((ex).cast(), u64::from(scanrelid))?;
                if sr != 1 {
                    return Err(SiftError::invalid(
                        "sift: the hybrid scan outputs scores only",
                    ));
                }
                scored = true;
                cols.push(HybridCol {
                    kind: HC_SCORE,
                    attno: 0,
                    typid: 0,
                    scale: 0,
                    leaf: -1,
                });
            }
        }
        (*ptr).cols = cols;
        (*ptr).leaves = leaves;
        (*ptr).covered = covered;
        (*ptr).scored = scored;
        Ok(())
    }
}
fn view_row_bytes(cols: &[HybridCol], views: *const CColView, r: usize) -> usize {
    unsafe {
        let mut vbytes = 0usize;
        for col in cols {
            if col.kind != HC_VAR || col.leaf < 0 {
                continue;
            }
            let cv = &*views.add(col.leaf as usize);
            let isnull = !cv.isnull.is_null() && *cv.isnull.add(r) != 0;
            if isnull {
                continue;
            }
            let slen = if cv.slen.is_null() {
                0usize
            } else {
                *cv.slen.add(r) as usize
            };
            match col.typid {
                TEXTOID | VARCHAROID => vbytes += VARHDRSZ as usize + slen,
                UUIDOID => vbytes += UUID_LEN,
                TEXTARRAYOID | INT4ARRAYOID | INT8ARRAYOID => vbytes += slen,
                NUMERICOID => vbytes += 32,
                _ => {}
            }
        }
        vbytes
    }
}
fn decode_view_cell(
    sh: *mut sift_abi::PgNode,
    col: &HybridCol,
    views: *const CColView,
    r: usize,
) -> Result<Option<(usize, bool)>, SiftError> {
    let cv_ptr = (unsafe { views.add(col.leaf as usize) })
        .cast_mut()
        .cast::<c_void>();
    let io_out = crate::plan::s1::hybrid::exec::view_value_datum(
        sh,
        cv_ptr.cast(),
        r as u64,
        u64::from(col.typid),
        i64::from(col.scale),
    )?;
    if io_out.0 == 0 {
        return Ok(None);
    }
    if io_out.1 != 0 {
        return Ok(Some((0, true)));
    }
    Ok(Some((io_out.2 as usize, false)))
}
struct KeepRowArgs {
    sh: *mut sift_abi::PgNode,
    ptr: *mut RustHybState,
    views: *const CColView,
    tids: *const u64,
    scores: *const f32,
    maybe: *const u64,
    fetch_heap: bool,
    budget: usize,
    r: usize,
}
fn keep_row(
    KeepRowArgs {
        sh,
        ptr,
        views,
        tids,
        scores,
        maybe,
        fetch_heap,
        budget,
        r,
    }: KeepRowArgs,
) -> Result<(), SiftError> {
    unsafe {
        let key = *tids.add(r);
        let sc = if scores.is_null() {
            0.0
        } else {
            *scores.add(r)
        };
        let nh = fetch_heap || (!maybe.is_null() && (((*maybe.add(r >> 6)) >> (r & 63)) & 1) != 0);
        let (ncols, chunk_cxt, vbytes) = {
            let vb = if !nh {
                view_row_bytes(&(*ptr).cols, views, r)
            } else {
                0
            };
            (
                (*ptr).cols.len(),
                (*ptr).chunk_cxt as usize as *mut sift_abi::PgNode,
                vb,
            )
        };
        let Some(va) = (*ptr).chunk_buf.push(key, sc, nh, ncols, vbytes, budget) else {
            return Ok(());
        };
        let old = crate::plan::host::pg::switch(chunk_cxt);
        let mut all_ok = true;
        for c in 0..ncols {
            let col = (&(*ptr).cols)[c];
            if col.kind != HC_VAR {
                continue;
            }
            match decode_view_cell(sh, &col, views, r)? {
                Some((d, isnull)) => {
                    let cb = &mut (*ptr).chunk_buf;
                    cb.vals[va + c] = d;
                    cb.nulls[va + c] = isnull;
                }
                None => {
                    all_ok = false;
                }
            }
        }
        let _ = crate::plan::host::pg::switch(old);
        if !all_ok {
            (*ptr).chunk_buf.mark_heap();
        }
        Ok(())
    }
}
fn row_sink(sh: *mut sift_abi::PgNode, b_ptr: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe {
        let (ptr, p) = hyb_shell_ptrs(sh)?;
        let budget = ((p[19] as i64).max(1) as usize) * 512;
        let b = &*b_ptr.cast::<CSiftHybridBatch>();
        let sel_kind = if b.sel.is_null() {
            None
        } else {
            Some((*b.sel).kind)
        };
        if sel_kind == Some(GSEL_EMPTY) {
            return Ok(());
        }
        let (fetch_heap, chunk_cxt) = (
            (*ptr).fetch_heap,
            (*ptr).chunk_cxt as usize as *mut sift_abi::PgNode,
        );
        let views = b.cols.cast::<CColView>();
        if sel_kind == Some(GSEL_SPARSE_SEL) {
            let used = crate::plan::host::pg::allocated(chunk_cxt, 0)? as usize;
            (*ptr).chunk_buf.sync_mem(used, budget);
            let (nsel, offs_p) = ((*b.sel).nselected as usize, (*b.sel).offsets.as_ptr());
            let offs = slice::from_raw_parts(offs_p, nsel);
            for &off in offs {
                keep_row(KeepRowArgs {
                    sh,
                    ptr,
                    views,
                    tids: b.tid,
                    scores: b.score,
                    maybe: b.maybe,
                    fetch_heap,
                    budget,
                    r: usize::from(off),
                })?;
            }
            return Ok(());
        }
        let n = b.n.max(0) as usize;
        for r in 0..n {
            if (r & 63) == 0 {
                let used = crate::plan::host::pg::allocated(chunk_cxt, 0)? as usize;
                (*ptr).chunk_buf.sync_mem(used, budget);
            }
            if (((*b.live.add(r >> 6)) >> (r & 63)) & 1) != 0 {
                keep_row(KeepRowArgs {
                    sh,
                    ptr,
                    views,
                    tids: b.tid,
                    scores: b.score,
                    maybe: b.maybe,
                    fetch_heap,
                    budget,
                    r,
                })?;
            }
        }
        Ok(())
    }
}
fn or_sink_scan(sh: *mut sift_abi::PgNode, b_ptr: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let b = &*b_ptr.cast::<CSiftHybridBatch>();
        let (slot, chunk_cxt, covered, exact_quals, heap, heapslot, or_rows, out_tid_ptr, ncols) = (
            (*ptr).scan_slot as usize as *mut sift_abi::PgNode,
            (*ptr).chunk_cxt as usize as *mut sift_abi::PgNode,
            (*ptr).covered,
            (*ptr).exact_quals,
            (*ptr).heap as usize as *mut sift_abi::PgNode,
            (*ptr).heapslot as usize as *mut sift_abi::PgNode,
            (*ptr).or_rows as usize as *mut sift_abi::PgNode,
            (*ptr).out_tid_ptr,
            (*ptr).cols.len(),
        );
        let old = crate::plan::host::pg::switch(chunk_cxt);
        let columnar = !b.cols.is_null() && covered && exact_quals;
        let n = b.n.max(0) as usize;
        let words = n.div_ceil(64).max(1);
        let mut vis_bits: Option<Vec<u64>> = None;
        if columnar && !b.exact_vis {
            let mut vb = vec![0u64; words];
            for r in 0..n {
                let live_ok = b.live.is_null() || (((*b.live.add(r >> 6)) >> (r & 63)) & 1) != 0;
                if !live_ok {
                    continue;
                }
                let blk = ((*b.tid.add(r)) >> 16) as u32;
                if crate::plan::s1::hybrid::exec::block_all_visible(sh, heap, u64::from(blk))? != 0
                {
                    vb[r >> 6] |= 1u64 << (r & 63);
                }
            }
            if let Some(trusted) = b.vm_trusted
                && crate::plan::s1::hybrid::exec::accepts_key(
                    trusted as usize as u64,
                    b.vm_arg.cast(),
                )? == 0
            {
                vb.fill(0);
            }
            vis_bits = Some(vb);
        }
        let views = b.cols.cast::<CColView>();
        for r in 0..n {
            if !b.live.is_null() && (((*b.live.add(r >> 6)) >> (r & 63)) & 1) == 0 {
                continue;
            }
            let mut key = *b.tid.add(r);
            let _ = crate::plan::host::pg::clear_tuple(slot)?;
            let vis_ok = vis_bits
                .as_ref()
                .is_none_or(|vb| ((vb[r >> 6] >> (r & 63)) & 1) != 0);
            let maybe_bit = !b.maybe.is_null() && (((*b.maybe.add(r >> 6)) >> (r & 63)) & 1) != 0;
            let mut ok = false;
            if columnar && vis_ok && !maybe_bit {
                let _ = crate::plan::s1::hybrid::exec::set_output_tid(sh, key)?;
                ok = true;
                for c in 0..ncols {
                    if !ok {
                        break;
                    }
                    let col = (&(*ptr).cols)[c];
                    if col.kind == HC_CTID {
                        let _ = executor::set_slot_value(slot, c as u64, out_tid_ptr, false)?;
                    } else if let Some((d, isnull)) = decode_view_cell(sh, &col, views, r)? {
                        let _ = executor::set_slot_value(
                            slot,
                            c as u64,
                            d as u64,
                            u64::from(isnull) != 0,
                        )?;
                    } else {
                        ok = false;
                    }
                }
                if ok {
                    let _ = crate::plan::host::pg::store_virtual(slot)?;
                }
            }
            if !ok {
                if !hybrid_heap_check(sh, key, true)? {
                    continue;
                }
                key = (*ptr).fetched_tid;
                let _ = crate::plan::s1::hybrid::exec::set_output_tid(sh, key)?;
                let sc0 = crate::plan::s1::hybrid::exec::float4_datum(&mut [0.0; 4])?;
                for c in 0..ncols {
                    let col = (&(*ptr).cols)[c];
                    if col.kind == HC_SCORE {
                        let _ = executor::set_slot_value(slot, c as u64, sc0, false)?;
                    } else if col.kind == HC_CTID {
                        let _ = executor::set_slot_value(slot, c as u64, out_tid_ptr, false)?;
                    } else {
                        let got = executor::slot_value(heapslot, i64::from(col.attno))?;
                        let _ = executor::set_slot_value(slot, c as u64, got.0, got.1 != 0)?;
                    }
                }
                let _ = crate::plan::host::pg::store_virtual(slot)?;
            }
            let _ = crate::plan::s1::hybrid::exec::or_rows_put(sh, or_rows, slot)?;
            let st = &mut *ptr;
            if st.or_taken.len() < st.or_taken_max {
                st.or_taken.insert(key);
            } else {
                st.or_overflow = true;
            }
        }
        let _ = crate::plan::host::pg::clear_tuple(slot)?;
        let _ = crate::plan::host::pg::switch(old);
        let _ = crate::plan::host::pg::reset_context(chunk_cxt)?;
        Ok(())
    }
}
fn fill_chunk(
    sh: *mut sift_abi::PgNode,
    ptr: *mut RustHybState,
    ranked: bool,
) -> Result<(), SiftError> {
    unsafe {
        let (_, p) = hyb_shell_ptrs(sh)?;
        let wm = (p[19] as i64).max(1) as usize;
        let rows_budget = (wm * 1024 / 2).max(64 * 1024);
        let (chunk_cxt, run, plan, scored, rank, k) = {
            (*ptr).chunk_buf.reset(rows_budget, false);
            (
                (*ptr).chunk_cxt as usize as *mut sift_abi::PgNode,
                (*ptr).run,
                (*ptr).plan,
                (*ptr).scored,
                (*ptr).rank,
                (*ptr).k,
            )
        };
        let _ = crate::plan::host::pg::reset_context(chunk_cxt)?;
        loop {
            if !(*ptr).chunk_buf.empty_and_active() {
                break;
            }
            let has_mit = !(*hyb_matches_ptr(&*ptr)).it.is_null();
            let got = if has_mit {
                if hyb_plan_recheck_needed(plan) {
                    crate::plan::s1::hybrid::exec::emit_chunk(sh, run, 0, 0, 0)? != 0
                } else {
                    crate::plan::s1::hybrid::exec::emit_chunk(sh, run, 1, 0, 0)? != 0
                }
            } else {
                crate::plan::s1::hybrid::exec::emit_chunk(sh, run, 0, 1, u64::from(scored))? != 0
            };
            if !got {
                (*ptr).chunk_buf.chunks_done = true;
                break;
            }
            let fb_rank = if ranked { rank } else { 0 };
            let _ = crate::plan::s1::hybrid::exec::emit_chunk(sh, run, 2, fb_rank, k as u64)?;
        }
        (*ptr).chunk_buf.finish(ranked);
        Ok(())
    }
}
