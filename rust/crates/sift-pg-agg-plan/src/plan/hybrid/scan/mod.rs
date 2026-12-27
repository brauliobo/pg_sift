//! Full Rust execution driver for `Sift Hybrid Scan`, driven directly against
//! `HybShell` (`agg_plan_leaf_hybrid.c`, op 50) and `RustHybState`.

#[cfg(feature = "host-pg")]
pub mod rows;

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::pg::{NUMERICOID, TEXTOID, UUIDOID, VARCHAROID, VARHDRSZ};
use sift_host::SiftError;
use sift_planner::hybrid_scan::SIFT_OFFMASK_WORDS;

use crate::guard::opt_slice;
use crate::hooks::pg_op;
use crate::plan::s1::host::{S1Io, s1_ast_6, s1_exec, s1_exec_6, s1_exec_q};
use sift_pg_agg_abi::acc_par_derive::CColView;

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

use crate::plan::consts::{SIFT_TIDB_POINT_MAX, TEXTARRAYOID};
use crate::plan::consts::{TAG_VAR, UUID_LEN};
const SIFT_COLD_BAD_FLAGS: u32 = (1 << 0) | (1 << 1);
const GSEL_EMPTY: u32 = 0;
const GSEL_SPARSE_SEL: u32 = 2;
#[allow(unused_imports)]
use crate::abi::consts::INT4ARRAYOID;
#[allow(unused_imports)]
use crate::abi::consts::INT8ARRAYOID;
use crate::plan::consts::SELF_ITEM_POINTER_ATTNO_INT as SELF_ITEM_POINTER_ATTNO;

fn setup_columns(sh: u64, ptr: *mut RustHybState) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (tlist, is_table, store_index, tsch_att_first, scanrelid) = {
            let st = &*ptr;
            (
                st.scan_tlist,
                st.is_table,
                st.store_index,
                st.tsch_att_first,
                st.scanrelid,
            )
        };
        let ncols = pg_op(1, tlist, 0, 0)? as usize;
        let mut cols = Vec::with_capacity(ncols);
        let mut leaves = Vec::with_capacity(ncols);
        let mut covered = true;
        let mut scored = false;

        let (indnatts, indkey_p, first_p) = if !is_table {
            (
                s1_exec_6(50, [sh, 29, store_index, 0, 0, 0], 28, 0)?[0] as usize,
                s1_exec_6(50, [sh, 27, store_index, 0, 0, 0], 28, 0)?[0] as usize as *const i16,
                s1_exec_6(50, [sh, 28, store_index, 0, 0, 0], 28, 0)?[0] as usize as *const c_int,
            )
        } else {
            (0, ptr::null(), ptr::null())
        };
        let indkey = opt_slice(indkey_p, indnatts);

        for idx in 0..ncols {
            let te = pg_op(2, tlist, 0, idx as i64)?;
            let ex = pg_op(18, te, 0, 0)?;
            if pg_op(9, ex, 0, 0)? == TAG_VAR {
                let vp = pg_op(10, ex, 0, 0)?;
                let attno = ((vp >> 16) & 0xffff) as i16 as i32;
                let typid = pg_op(10, ex, 0, 1)? as u32;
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
                    let ci = s1_exec_6(
                        50,
                        [sh, store_index, leaf as u32 as u64, u64::from(typid), 0, 0],
                        6,
                        0,
                    )?;
                    (
                        (ci[0] & 0xffff) as u32,
                        ((ci[0] >> 17) & 1) != 0,
                        ci[1] as i32,
                    )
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
                let sr = s1_ast_6(50, [ex, u64::from(scanrelid), 0, 0, 0, 0], 16, 5)?[0];
                if sr != 1 {
                    return Err(SiftError::InvalidParam {
                        msg: "sift: the hybrid scan outputs scores only".into(),
                    });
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
    let mut vbytes = 0usize;
    for col in cols {
        if col.kind != HC_VAR || col.leaf < 0 {
            continue;
        }
        // SAFETY: `views` covers `col.leaf`.
        let cv = unsafe { &*views.add(col.leaf as usize) };
        let isnull = !cv.isnull.is_null() && unsafe { *cv.isnull.add(r) } != 0;
        if isnull {
            continue;
        }
        let slen = if cv.slen.is_null() {
            0usize
        } else {
            // SAFETY: `cv.slen` covers `r`.
            unsafe { *cv.slen.add(r) as usize }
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

fn decode_view_cell(
    sh: u64,
    col: &HybridCol,
    views: *const CColView,
    r: usize,
) -> Result<Option<(usize, bool)>, SiftError> {
    // SAFETY: `views` covers `col.leaf`.
    let cv_ptr = unsafe { views.add(col.leaf as usize) } as usize as u64;
    let mut io = S1Io {
        a: [sh, 4, cv_ptr, r as u64, u64::from(col.typid), 0],
        i: [29, 0, i64::from(col.scale), 0],
        f: [0.0; 4],
        out: [0; 4],
    };
    let _ = s1_exec(50, &mut io)?;
    if io.out[0] == 0 {
        return Ok(None);
    }
    if io.out[1] != 0 {
        return Ok(Some((0, true)));
    }
    Ok(Some((io.out[2] as usize, false)))
}

#[allow(clippy::too_many_arguments)]
fn keep_row(
    sh: u64,
    ptr: *mut RustHybState,
    views: *const CColView,
    tids: *const u64,
    scores: *const f32,
    maybe: *const u64,
    fetch_heap: bool,
    budget: usize,
    r: usize,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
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
            ((*ptr).cols.len(), (*ptr).chunk_cxt, vb)
        };
        let Some(va) = (*ptr).chunk_buf.push(key, sc, nh, ncols, vbytes, budget) else {
            return Ok(());
        };
        let old = s1_exec_q(1, chunk_cxt, 0, 0, 0, 7)?[0];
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
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        if !all_ok {
            (*ptr).chunk_buf.mark_heap();
        }
        Ok(())
    }
}

fn row_sink(sh: u64, b_ptr: u64) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (ptr, p) = hyb_shell_ptrs(sh)?;
        let budget = ((p[19] as i64).max(1) as usize) * 512;
        let b = &*(b_ptr as usize as *const CSiftHybridBatch);
        let sel_kind = if b.sel.is_null() {
            None
        } else {
            Some((*b.sel).kind)
        };
        if sel_kind == Some(GSEL_EMPTY) {
            return Ok(());
        }
        let (fetch_heap, chunk_cxt) = ((*ptr).fetch_heap, (*ptr).chunk_cxt);
        let views = b.cols.cast::<CColView>();
        if sel_kind == Some(GSEL_SPARSE_SEL) {
            let used = s1_exec_q(1, chunk_cxt, 0, 0, 0, 8)?[0] as usize;
            (*ptr).chunk_buf.sync_mem(used, budget);
            let (nsel, offs_p) = ((*b.sel).nselected as usize, (*b.sel).offsets.as_ptr());
            let offs = slice::from_raw_parts(offs_p, nsel);
            for &off in offs {
                keep_row(
                    sh,
                    ptr,
                    views,
                    b.tid,
                    b.score,
                    b.maybe,
                    fetch_heap,
                    budget,
                    usize::from(off),
                )?;
            }
            return Ok(());
        }
        let n = b.n.max(0) as usize;
        for r in 0..n {
            if (r & 63) == 0 {
                let used = s1_exec_q(1, chunk_cxt, 0, 0, 0, 8)?[0] as usize;
                (*ptr).chunk_buf.sync_mem(used, budget);
            }
            if (((*b.live.add(r >> 6)) >> (r & 63)) & 1) != 0 {
                keep_row(
                    sh, ptr, views, b.tid, b.score, b.maybe, fetch_heap, budget, r,
                )?;
            }
        }
        Ok(())
    }
}

fn or_sink_scan(sh: u64, b_ptr: u64) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let b = &*(b_ptr as usize as *const CSiftHybridBatch);
        let (slot, chunk_cxt, covered, exact_quals, heap, heapslot, or_rows, out_tid_ptr, ncols) = (
            (*ptr).scan_slot,
            (*ptr).chunk_cxt,
            (*ptr).covered,
            (*ptr).exact_quals,
            (*ptr).heap,
            (*ptr).heapslot,
            (*ptr).or_rows,
            (*ptr).out_tid_ptr,
            (*ptr).cols.len(),
        );
        let old = s1_exec_q(1, chunk_cxt, 0, 0, 0, 7)?[0];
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
                if s1_exec_6(50, [sh, 5, heap, u64::from(blk), 0, 0], 29, 0)?[0] != 0 {
                    vb[r >> 6] |= 1u64 << (r & 63);
                }
            }
            if let Some(trusted) = b.vm_trusted
                && s1_exec_6(
                    50,
                    [
                        0,
                        3,
                        trusted as usize as u64,
                        b.vm_arg as usize as u64,
                        0,
                        0,
                    ],
                    29,
                    0,
                )?[0]
                    == 0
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
            let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
            let vis_ok = vis_bits
                .as_ref()
                .is_none_or(|vb| ((vb[r >> 6] >> (r & 63)) & 1) != 0);
            let maybe_bit = !b.maybe.is_null() && (((*b.maybe.add(r >> 6)) >> (r & 63)) & 1) != 0;
            let mut ok = false;
            if columnar && vis_ok && !maybe_bit {
                let _ = s1_exec_6(50, [sh, 17, key, 0, 0, 0], 28, 0)?;
                ok = true;
                for c in 0..ncols {
                    if !ok {
                        break;
                    }
                    let col = (&(*ptr).cols)[c];
                    if col.kind == HC_CTID {
                        let _ = s1_exec_q(2, slot, c as u64, out_tid_ptr, 0, 9)?;
                    } else if let Some((d, isnull)) = decode_view_cell(sh, &col, views, r)? {
                        let _ = s1_exec_q(2, slot, c as u64, d as u64, u64::from(isnull), 9)?;
                    } else {
                        ok = false;
                    }
                }
                if ok {
                    let _ = s1_exec_q(2, slot, 0, 0, 0, 7)?;
                }
            }
            if !ok {
                if !hybrid_heap_check(sh, key, true)? {
                    continue;
                }
                key = (*ptr).fetched_tid;
                let _ = s1_exec_6(50, [sh, 17, key, 0, 0, 0], 28, 0)?;
                let sc0 = s1_exec_6(50, [sh, 22, 0, 0, 0, 0], 29, 0)?[0];
                for c in 0..ncols {
                    let col = (&(*ptr).cols)[c];
                    if col.kind == HC_SCORE {
                        let _ = s1_exec_q(2, slot, c as u64, sc0, 0, 9)?;
                    } else if col.kind == HC_CTID {
                        let _ = s1_exec_q(2, slot, c as u64, out_tid_ptr, 0, 9)?;
                    } else {
                        let got = s1_exec_q(2, heapslot, col.attno as u64, 0, 0, 8)?;
                        let _ = s1_exec_q(2, slot, c as u64, got[0], got[1], 9)?;
                    }
                }
                let _ = s1_exec_q(2, slot, 0, 0, 0, 7)?;
            }
            let _ = s1_exec_6(50, [sh, 6, or_rows, slot, 0, 0], 29, 0)?;

            let st = &mut *ptr;
            if st.or_taken.len() < st.or_taken_max {
                st.or_taken.insert(key);
            } else {
                st.or_overflow = true;
            }
        }
        let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        let _ = s1_exec_q(1, chunk_cxt, 0, 0, 0, 2)?;
        Ok(())
    }
}

fn fill_chunk(sh: u64, ptr: *mut RustHybState, ranked: bool) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (_, p) = hyb_shell_ptrs(sh)?;
        let wm = (p[19] as i64).max(1) as usize;
        let rows_budget = (wm * 1024 / 2).max(64 * 1024);
        let (chunk_cxt, run, plan, scored, rank, k) = {
            (*ptr).chunk_buf.reset(rows_budget, false);
            (
                (*ptr).chunk_cxt,
                (*ptr).run,
                (*ptr).plan,
                (*ptr).scored,
                (*ptr).rank,
                (*ptr).k,
            )
        };
        let _ = s1_exec_q(1, chunk_cxt, 0, 0, 0, 2)?;
        loop {
            if !(*ptr).chunk_buf.empty_and_active() {
                break;
            }
            let has_mit = !(*hyb_matches_ptr(ptr)).it.is_null();
            let got = if has_mit {
                if hyb_plan_recheck_needed(plan) {
                    s1_exec_6(50, [sh, run, 0, 0, 0, 0], 15, 0)?[0] != 0
                } else {
                    s1_exec_6(50, [sh, run, 1, 0, 0, 0], 15, 0)?[0] != 0
                }
            } else {
                s1_exec_6(50, [sh, run, 0, 1, u64::from(scored), 0], 15, 0)?[0] != 0
            };
            if !got {
                (*ptr).chunk_buf.chunks_done = true;
                break;
            }
            let fb_rank = if ranked { rank } else { 0 };
            let _ = s1_exec_6(50, [sh, run, 2, fb_rank, k as u64, 0], 15, 0)?;
        }
        (*ptr).chunk_buf.finish(ranked);
        Ok(())
    }
}
