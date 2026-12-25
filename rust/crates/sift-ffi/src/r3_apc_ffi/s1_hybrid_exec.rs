//! Full Rust execution driver for `Sift Hybrid Scan`, driven directly against
//! `HybShell` (`agg_plan_leaf_hybrid.c`, op 50) and `RustHybState`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::pg::{NUMERICOID, TEXTOID, UUIDOID, VARCHAROID, VARHDRSZ};
use sift_host::SiftError;
use sift_planner::r3_hybrid::SIFT_OFFMASK_WORDS;

use crate::agg1_exec_ffi::par_derive::CColView;
use crate::guard::opt_slice;
use crate::r3_apv_ffi::s1_host::{S1Io, s1_ast_6, s1_exec, s1_exec_6, s1_exec_q};
use crate::r3_core_ffi::host_cb::pg_op;

use super::hybrid_core::{
    CSiftMatchKeys, hybrid_usable_output_core, match_keys_next_impl, match_pages_next_impl,
    sift_hybrid_tid_of_core,
};
use super::hybrid_exec::check_interrupts;
use super::s1_hybrid_state::{
    CSiftHybridBatch, HC_CTID, HC_SCORE, HC_VAR, HybridCol, RustHybState, SIFT_HYB_ADAPTIVE,
    SIFT_HYB_BM25_TO_COL, SIFT_HYB_COL_TO_BM25, SIFT_HYB_OR, hyb_explain_bool, hyb_explain_int,
    hyb_matches_ptr, hyb_or_taken_max, hyb_plan_recheck_needed, hyb_run_stats, hyb_shell_ptrs,
    hyb_start_or_tail, hyb_state_ptr,
};
use super::s1_hybrid_store::{
    hybrid_bind, hybrid_bind_candidates, hybrid_close, hybrid_explain_strategy, hybrid_finish,
    hybrid_heap_check, hybrid_next_candidate, hybrid_next_hit, hybrid_open, hybrid_open_visibility,
    hybrid_rest_row, hybrid_runtime_route, hybrid_unscored_plan,
};

const TAG_VAR: u64 = 1;
const SIFT_TIDB_POINT_MAX: f64 = 256.0;
const SIFT_COLD_BAD_FLAGS: u32 = (1 << 0) | (1 << 1);
const GSEL_EMPTY: u32 = 0;
const GSEL_SPARSE_SEL: u32 = 2;
const TEXTARRAYOID: u32 = 1009;
const INT4ARRAYOID: u32 = 1007;
const INT8ARRAYOID: u32 = 1016;
const SELF_ITEM_POINTER_ATTNO: i32 = -1;
const UUID_LEN: usize = 16;

fn setup_columns(sh: u64, ptr: *mut RustHybState) -> Result<(), SiftError> {
    // SAFETY: short-lived read.
    let (tlist, is_table, store_index, tsch_att_first, scanrelid) = unsafe {
        let st = &*ptr;
        (st.scan_tlist, st.is_table, st.store_index, st.tsch_att_first, st.scanrelid)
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
    // SAFETY: `indkey_p` covers `indnatts` `AttrNumber`s when `!is_table`.
    let indkey = unsafe { opt_slice(indkey_p, indnatts) };

    for idx in 0..ncols {
        let te = pg_op(2, tlist, 0, idx as i64)?;
        let ex = pg_op(18, te, 0, 0)?;
        if pg_op(9, ex, 0, 0)? == TAG_VAR {
            let vp = pg_op(10, ex, 0, 0)?;
            let attno = ((vp >> 16) & 0xffff) as i16 as i32;
            let typid = pg_op(10, ex, 0, 1)? as u32;
            if attno == SELF_ITEM_POINTER_ATTNO {
                cols.push(HybridCol { kind: HC_CTID, attno, typid, scale: 0, leaf: -1 });
                continue;
            }
            let leaf = if is_table {
                // SAFETY: `tsch_att_first` covers `attno`.
                unsafe { *tsch_att_first.add(attno as usize) }
            } else {
                let mut found = -1;
                for (i, &k) in indkey.iter().enumerate() {
                    if i32::from(k) == attno {
                        // SAFETY: `first_p` covers `i + 1`.
                        found = unsafe { *first_p.add(i + 1) };
                    }
                }
                found
            };
            let (cflags, num_ok, scale) = if !is_table && leaf >= 0 {
                let ci = s1_exec_6(50, [sh, store_index, leaf as u32 as u64, u64::from(typid), 0, 0], 6, 0)?;
                ((ci[0] & 0xffff) as u32, ((ci[0] >> 17) & 1) != 0, ci[1] as i32)
            } else {
                (0u32, false, 0i32)
            };
            if num_ok {
                leaves.push(leaf);
                cols.push(HybridCol { kind: HC_VAR, attno, typid, scale, leaf });
            } else if leaf >= 0 && hybrid_usable_output_core(is_table, typid, cflags, SIFT_COLD_BAD_FLAGS) {
                leaves.push(leaf);
                cols.push(HybridCol { kind: HC_VAR, attno, typid, scale: 0, leaf });
            } else {
                covered = false;
                cols.push(HybridCol { kind: HC_VAR, attno, typid, scale: 0, leaf });
            }
        } else {
            let sr = s1_ast_6(50, [ex, u64::from(scanrelid), 0, 0, 0, 0], 16, 5)?[0];
            if sr != 1 {
                return Err(SiftError::InvalidParam {
                    msg: "sift: the hybrid scan outputs scores only".into(),
                });
            }
            scored = true;
            cols.push(HybridCol { kind: HC_SCORE, attno: 0, typid: 0, scale: 0, leaf: -1 });
        }
    }
    // SAFETY: short-lived write.
    unsafe {
        (*ptr).cols = cols;
        (*ptr).leaves = leaves;
        (*ptr).covered = covered;
        (*ptr).scored = scored;
    }
    Ok(())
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
    // SAFETY: `tids` covers `r`.
    let key = unsafe { *tids.add(r) };
    // SAFETY: `scores` is null or covers `r`.
    let sc = if scores.is_null() { 0.0 } else { unsafe { *scores.add(r) } };
    let nh = fetch_heap
        || (!maybe.is_null()
            // SAFETY: `maybe` covers `r / 64`.
            && ((unsafe { *maybe.add(r >> 6) } >> (r & 63)) & 1) != 0);
    // SAFETY: short-lived read of `cols` & `chunk_cxt`.
    let (ncols, chunk_cxt, vbytes) = unsafe {
        let vb = if !nh { view_row_bytes(&(*ptr).cols, views, r) } else { 0 };
        ((*ptr).cols.len(), (*ptr).chunk_cxt, vb)
    };
    // SAFETY: short-lived mutation of `chunk_buf`.
    let Some(va) = (unsafe { (*ptr).chunk_buf.push(key, sc, nh, ncols, vbytes, budget) }) else {
        return Ok(());
    };
    let old = s1_exec_q(1, chunk_cxt, 0, 0, 0, 7)?[0];
    let mut all_ok = true;
    for c in 0..ncols {
        // SAFETY: `cols` is immutable after `open`.
        let col = unsafe { (&(*ptr).cols)[c] };
        if col.kind != HC_VAR {
            continue;
        }
        match decode_view_cell(sh, &col, views, r)? {
            Some((d, isnull)) => {
                // SAFETY: `va + c` is in bounds of `chunk_buf.vals`/`nulls`.
                unsafe {
                    let cb = &mut (*ptr).chunk_buf;
                    cb.vals[va + c] = d;
                    cb.nulls[va + c] = isnull;
                }
            }
            None => {
                all_ok = false;
            }
        }
    }
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    if !all_ok {
        // SAFETY: short-lived mutation.
        unsafe { (*ptr).chunk_buf.mark_heap() };
    }
    Ok(())
}

fn row_sink(sh: u64, b_ptr: u64) -> Result<(), SiftError> {
    let (ptr, p) = hyb_shell_ptrs(sh)?;
    let budget = ((p[19] as i64).max(1) as usize) * 512;
    // SAFETY: `b_ptr` points to `CSiftHybridBatch`.
    let b = unsafe { &*(b_ptr as usize as *const CSiftHybridBatch) };
    let sel_kind = if b.sel.is_null() {
        None
    } else {
        // SAFETY: non-null `b.sel` points to `SiftGranuleSelC`.
        Some(unsafe { (*b.sel).kind })
    };
    if sel_kind == Some(GSEL_EMPTY) {
        return Ok(());
    }
    // SAFETY: short-lived read.
    let (fetch_heap, chunk_cxt) = unsafe { ((*ptr).fetch_heap, (*ptr).chunk_cxt) };
    let views = b.cols.cast::<CColView>();
    if sel_kind == Some(GSEL_SPARSE_SEL) {
        let used = s1_exec_q(1, chunk_cxt, 0, 0, 0, 8)?[0] as usize;
        // SAFETY: short-lived mutation.
        unsafe { (*ptr).chunk_buf.sync_mem(used, budget) };
        // SAFETY: non-null `b.sel` holds `nselected` offsets.
        let (nsel, offs_p) = unsafe { ((*b.sel).nselected as usize, (*b.sel).offsets.as_ptr()) };
        // SAFETY: `offs_p` covers `nsel` `u16`s.
        let offs = unsafe { slice::from_raw_parts(offs_p, nsel) };
        for &off in offs {
            keep_row(sh, ptr, views, b.tid, b.score, b.maybe, fetch_heap, budget, usize::from(off))?;
        }
        return Ok(());
    }
    let n = b.n.max(0) as usize;
    for r in 0..n {
        if (r & 63) == 0 {
            let used = s1_exec_q(1, chunk_cxt, 0, 0, 0, 8)?[0] as usize;
            // SAFETY: short-lived mutation.
            unsafe { (*ptr).chunk_buf.sync_mem(used, budget) };
        }
        // SAFETY: `b.live` covers `r / 64`.
        if ((unsafe { *b.live.add(r >> 6) } >> (r & 63)) & 1) != 0 {
            keep_row(sh, ptr, views, b.tid, b.score, b.maybe, fetch_heap, budget, r)?;
        }
    }
    Ok(())
}

fn or_sink_scan(sh: u64, b_ptr: u64) -> Result<(), SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    // SAFETY: `b_ptr` points to `CSiftHybridBatch`.
    let b = unsafe { &*(b_ptr as usize as *const CSiftHybridBatch) };
    // SAFETY: short-lived read.
    let (slot, chunk_cxt, covered, exact_quals, heap, heapslot, or_rows, out_tid_ptr, ncols) = unsafe {
        (
            (*ptr).scan_slot,
            (*ptr).chunk_cxt,
            (*ptr).covered,
            (*ptr).exact_quals,
            (*ptr).heap,
            (*ptr).heapslot,
            (*ptr).or_rows,
            (*ptr).out_tid_ptr,
            (*ptr).cols.len(),
        )
    };
    let old = s1_exec_q(1, chunk_cxt, 0, 0, 0, 7)?[0];
    let columnar = !b.cols.is_null() && covered && exact_quals;
    let n = b.n.max(0) as usize;
    let words = n.div_ceil(64).max(1);
    let mut vis_bits: Option<Vec<u64>> = None;
    if columnar && !b.exact_vis {
        let mut vb = vec![0u64; words];
        for r in 0..n {
            let live_ok = b.live.is_null()
                // SAFETY: `b.live` covers `r / 64`.
                || ((unsafe { *b.live.add(r >> 6) } >> (r & 63)) & 1) != 0;
            if !live_ok {
                continue;
            }
            // SAFETY: `b.tid` covers `r`.
            let blk = (unsafe { *b.tid.add(r) } >> 16) as u32;
            if s1_exec_6(50, [sh, 5, heap, u64::from(blk), 0, 0], 29, 0)?[0] != 0 {
                vb[r >> 6] |= 1u64 << (r & 63);
            }
        }
        if !b.vm_trusted.is_null()
            && s1_exec_6(50, [0, 3, b.vm_trusted as usize as u64, b.vm_arg as usize as u64, 0, 0], 29, 0)?[0] == 0
        {
            vb.fill(0);
        }
        vis_bits = Some(vb);
    }
    let views = b.cols.cast::<CColView>();
    for r in 0..n {
        if !b.live.is_null()
            // SAFETY: `b.live` covers `r / 64`.
            && ((unsafe { *b.live.add(r >> 6) } >> (r & 63)) & 1) == 0
        {
            continue;
        }
        // SAFETY: `b.tid` covers `r`.
        let mut key = unsafe { *b.tid.add(r) };
        let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
        let vis_ok = vis_bits.as_ref().is_none_or(|vb| ((vb[r >> 6] >> (r & 63)) & 1) != 0);
        let maybe_bit = !b.maybe.is_null()
            // SAFETY: `b.maybe` covers `r / 64`.
            && ((unsafe { *b.maybe.add(r >> 6) } >> (r & 63)) & 1) != 0;
        let mut ok = false;
        if columnar && vis_ok && !maybe_bit {
            let _ = s1_exec_6(50, [sh, 17, key, 0, 0, 0], 28, 0)?;
            ok = true;
            for c in 0..ncols {
                if !ok {
                    break;
                }
                // SAFETY: `cols` is immutable.
                let col = unsafe { (&(*ptr).cols)[c] };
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
            // SAFETY: short-lived read.
            key = unsafe { (*ptr).fetched_tid };
            let _ = s1_exec_6(50, [sh, 17, key, 0, 0, 0], 28, 0)?;
            let sc0 = s1_exec_6(50, [sh, 22, 0, 0, 0, 0], 29, 0)?[0];
            for c in 0..ncols {
                // SAFETY: `cols` is immutable.
                let col = unsafe { (&(*ptr).cols)[c] };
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
        // SAFETY: short-lived mutation of `or_taken`.
        unsafe {
            let st = &mut *ptr;
            if st.or_taken.len() < st.or_taken_max {
                st.or_taken.insert(key);
            } else {
                st.or_overflow = true;
            }
        }
    }
    let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    let _ = s1_exec_q(1, chunk_cxt, 0, 0, 0, 2)?;
    Ok(())
}

fn fill_chunk(sh: u64, ptr: *mut RustHybState, ranked: bool) -> Result<(), SiftError> {
    let (_, p) = hyb_shell_ptrs(sh)?;
    let wm = (p[19] as i64).max(1) as usize;
    let rows_budget = (wm * 1024 / 2).max(64 * 1024);
    // SAFETY: short-lived read & reset.
    let (chunk_cxt, run, plan, scored, rank, k) = unsafe {
        (*ptr).chunk_buf.reset(rows_budget, false);
        ((*ptr).chunk_cxt, (*ptr).run, (*ptr).plan, (*ptr).scored, (*ptr).rank, (*ptr).k)
    };
    let _ = s1_exec_q(1, chunk_cxt, 0, 0, 0, 2)?;
    loop {
        // SAFETY: short-lived check.
        if unsafe { !(*ptr).chunk_buf.empty_and_active() } {
            break;
        }
        // SAFETY: reading `sh->matches.it`.
        let has_mit = unsafe { !(*hyb_matches_ptr(ptr)).it.is_null() };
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
            // SAFETY: short-lived write.
            unsafe { (*ptr).chunk_buf.chunks_done = true };
            break;
        }
        let fb_rank = if ranked { rank } else { 0 };
        let _ = s1_exec_6(50, [sh, run, 2, fb_rank, k as u64, 0], 15, 0)?;
    }
    // SAFETY: short-lived finish.
    unsafe { (*ptr).chunk_buf.finish(ranked) };
    Ok(())
}

fn start_scan(sh: u64, ptr: *mut RustHybState) -> Result<(), SiftError> {
    // SAFETY: short-lived read.
    let cxt = unsafe { (*ptr).cxt };
    let old = s1_exec_q(1, cxt, 0, 0, 0, 7)?[0];
    if !hybrid_bind(sh)? {
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(());
    }
    let (_, p) = hyb_shell_ptrs(sh)?;
    let wm_kb = p[19] as i64;
    // SAFETY: short-lived read.
    let (dir, has_par_scan, covered, or_col_empty, heap, text_index, plan) = unsafe {
        (
            (*ptr).dir,
            (*ptr).has_par_scan,
            (*ptr).covered,
            (*ptr).or_col_empty,
            (*ptr).heap,
            (*ptr).text_index,
            (*ptr).plan,
        )
    };
    if dir == SIFT_HYB_OR {
        let dv = s1_exec_6(50, [sh, 13, plan, 0, 0, 0], 29, 0)?[0];
        let _ = s1_exec_6(50, [sh, 10, heap, text_index, dv, 0], 28, 0)?;
        let ts = s1_exec_6(50, [sh, 5, 0, 0, 0, 0], 28, 0)?;
        // SAFETY: short-lived update.
        unsafe {
            (*ptr).vis_open = true;
            (*ptr).or_rows = ts[0];
            (*ptr).or_slot = ts[1];
            (*ptr).or_taken_max = hyb_or_taken_max(wm_kb);
            (*ptr).or_taken.clear();
            (*ptr).scan_columns = covered;
        }
        hyb_start_or_tail(sh, ptr, or_col_empty, false)?;
    } else if has_par_scan {
        // SAFETY: short-lived update.
        let (exact_quals, host, is_table) = unsafe {
            (*ptr).dir = SIFT_HYB_BM25_TO_COL;
            (*ptr).resolved = true;
            (*ptr).point = false;
            (*ptr).fetch_heap = !(*ptr).covered || !(*ptr).exact_quals;
            ((*ptr).exact_quals, (*ptr).host, (*ptr).is_table)
        };
        let _ = s1_exec_6(50, [sh, 7, u64::from(host), u64::from(is_table), u64::from(exact_quals), 0], 28, 0)?;
        let budget = (wm_kb.max(1) as u64) * 1024 / 2;
        let run = s1_exec_6(50, [sh, cxt, u64::from(SIFT_HYB_BM25_TO_COL), budget, 0, 1], 13, 0)?[0];
        // SAFETY: short-lived write.
        unsafe { (*ptr).run = run };
        hybrid_open_visibility(sh)?;
        let it = s1_exec_6(50, [sh, plan, 1, 0, 0, 0], 12, 0)?[0];
        // SAFETY: short-lived write.
        unsafe {
            let mk = &mut *hyb_matches_ptr(ptr);
            mk.it = it as usize as *mut c_void;
            mk.word = SIFT_OFFMASK_WORDS as c_int;
        }
    } else if hybrid_runtime_route(sh, false)? {
        // SAFETY: short-lived read.
        let (dir2, ranked, scored, ties, k, exact_quals, host, is_table, plan2) = unsafe {
            (
                (*ptr).dir,
                (*ptr).ranked,
                (*ptr).scored,
                (*ptr).ties,
                (*ptr).k,
                (*ptr).exact_quals,
                (*ptr).host,
                (*ptr).is_table,
                (*ptr).plan,
            )
        };
        let a = dir2 == SIFT_HYB_COL_TO_BM25;
        let plan_docs = if plan2 != 0 {
            let mut io = S1Io { a: [sh, 17, plan2, 0, 0, 0], i: [29, 0, 0, 0], f: [0.0; 4], out: [0; 4] };
            let _ = s1_exec(50, &mut io)?;
            io.f[0]
        } else {
            0.0
        };
        let point = !a && plan_docs <= SIFT_TIDB_POINT_MAX;
        // SAFETY: short-lived update.
        unsafe {
            (*ptr).point = point;
            (*ptr).fetch_heap = !(*ptr).covered || !exact_quals;
        }
        let _ = s1_exec_6(50, [sh, 7, u64::from(host), u64::from(is_table), u64::from(exact_quals), 0], 28, 0)?;
        if !a && !point && !ranked && !scored {
            hybrid_unscored_plan(sh)?;
        }
        let budget = (wm_kb.max(1) as u64) * 1024 / 2;
        let lim_and_bc = if a {
            0u64
        } else {
            1u64 | (((if ranked { k.max(0) as u64 } else { 0 }) << 1))
        };
        let run = s1_exec_6(50, [sh, cxt, u64::from(dir2), budget, 0, lim_and_bc], 13, 0)?[0];
        // SAFETY: short-lived write.
        unsafe { (*ptr).run = run };
        if a {
            let br = s1_exec_6(50, [sh, run, 0, 0, 0, 0], 14, 0)?;
            if (br[1] & 1) == 0 {
                hybrid_bind_candidates(sh, br[0], ranked || scored)?;
                hybrid_open_visibility(sh)?;
                if ranked || scored {
                    // SAFETY: short-lived read.
                    let p3 = unsafe { (*ptr).plan };
                    let rk = s1_exec_6(50, [sh, p3, k as u64, 0, u64::from(ties), 0], 11, 0)?[0];
                    // SAFETY: short-lived write.
                    unsafe { (*ptr).rank = rk };
                }
            }
        } else {
            hybrid_open_visibility(sh)?;
            // SAFETY: short-lived read.
            let p3 = unsafe { (*ptr).plan };
            if point || ranked || scored || hyb_plan_recheck_needed(p3) {
                let vcb = if point { 2u64 } else { 1u64 };
                let rk = s1_exec_6(50, [sh, p3, k as u64, vcb, 0, 0], 11, 0)?[0];
                // SAFETY: short-lived write.
                unsafe { (*ptr).rank = rk };
            } else {
                let it = s1_exec_6(50, [sh, p3, 0, 0, 0, 0], 12, 0)?[0];
                // SAFETY: short-lived write.
                unsafe { (*hyb_matches_ptr(ptr)).it = it as usize as *mut c_void };
            }
        }
    }
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    Ok(())
}

fn store_row(
    sh: u64,
    ptr: *mut RustHybState,
    slot: u64,
    val_at: Option<usize>,
    key: u64,
    score: f32,
) -> Result<(), SiftError> {
    let _ = s1_exec_6(50, [sh, 17, key, 0, 0, 0], 28, 0)?;
    // SAFETY: short-lived read.
    let (ncols, out_tid_ptr, heapslot) = unsafe { ((*ptr).cols.len(), (*ptr).out_tid_ptr, (*ptr).heapslot) };
    let mut score_datum = None;
    for c in 0..ncols {
        // SAFETY: `cols` is immutable.
        let col = unsafe { (&(*ptr).cols)[c] };
        if col.kind == HC_SCORE {
            let sd = match score_datum {
                Some(d) => d,
                None => {
                    let mut io = S1Io {
                        a: [sh, 22, 0, 0, 0, 0],
                        i: [29, 0, 0, 0],
                        f: [f64::from(score), 0.0, 0.0, 0.0],
                        out: [0; 4],
                    };
                    let _ = s1_exec(50, &mut io)?;
                    score_datum = Some(io.out[0]);
                    io.out[0]
                }
            };
            let _ = s1_exec_q(2, slot, c as u64, sd, 0, 9)?;
        } else if col.kind == HC_CTID {
            let _ = s1_exec_q(2, slot, c as u64, out_tid_ptr, 0, 9)?;
        } else if let Some(va) = val_at {
            // SAFETY: `va + c` is in bounds of `chunk_buf.vals`/`nulls`.
            let (d, nl) = unsafe {
                let cb = &(*ptr).chunk_buf;
                (cb.vals[va + c], cb.nulls[va + c])
            };
            let _ = s1_exec_q(2, slot, c as u64, d as u64, u64::from(nl), 9)?;
        } else {
            let got = s1_exec_q(2, heapslot, col.attno as u64, 0, 0, 8)?;
            let _ = s1_exec_q(2, slot, c as u64, got[0], got[1], 9)?;
        }
    }
    let _ = s1_exec_q(2, slot, 0, 0, 0, 7)?;
    Ok(())
}

fn next_a(sh: u64, ptr: *mut RustHybState, slot: u64, has_rank: bool) -> Result<u64, SiftError> {
    if !has_rank {
        return Ok(0);
    }
    let mut key = 0u64;
    let mut sc = 0.0f32;
    if !hybrid_next_hit(sh, &mut key, &mut sc)? {
        return Ok(0);
    }
    if s1_exec_6(50, [sh, key, 0, 0, 0, 0], 17, 0)?[0] == 0 {
        return Err(SiftError::InvalidParam {
            msg: "sift: a hit of the hybrid scan is no longer visible".into(),
        });
    }
    store_row(sh, ptr, slot, None, key, sc)?;
    Ok(slot)
}

fn hybrid_next(sh: u64, slot: u64) -> Result<u64, SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    // SAFETY: short-lived check.
    if unsafe { !(*ptr).started } {
        start_scan(sh, ptr)?;
    }
    let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
    check_interrupts()?;
    // SAFETY: short-lived read.
    let (empty, dir, has_rank, has_it, point, ranked, or_matches, or_rows, or_slot) = unsafe {
        (
            (*ptr).empty,
            (*ptr).dir,
            (*ptr).rank != 0,
            !(*hyb_matches_ptr(ptr)).it.is_null(),
            (*ptr).point,
            (*ptr).ranked,
            (*ptr).or_matches,
            (*ptr).or_rows,
            (*ptr).or_slot,
        )
    };
    if empty {
        return Ok(0);
    }
    if dir == SIFT_HYB_OR {
        if !or_matches {
            if s1_exec_6(50, [sh, 7, or_rows, or_slot, 0, 0], 29, 0)?[0] != 0 {
                return Ok(s1_exec_q(2, slot, or_slot, 0, 0, 11)?[0]);
            }
            // SAFETY: short-lived write.
            unsafe { (*ptr).or_matches = true };
        }
        if has_rank {
            return next_a(sh, ptr, slot, true);
        }
        // SAFETY: `matches_ptr` points to `sh->matches`.
        let mk_ptr = unsafe { (*ptr).matches_ptr as usize as *mut CSiftMatchKeys };
        loop {
            let mut key = 0u64;
            let mut sc = 0.0f32;
            // SAFETY: `mk_ptr` is valid `&mut sh->matches`.
            if !unsafe { match_keys_next_impl(mk_ptr, &mut key, &mut sc)? } {
                return Ok(0);
            }
            let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
            check_interrupts()?;
            let mut tid = sift_hybrid_tid_of_core(key);
            if hybrid_rest_row(sh, (&raw mut tid) as usize as u64)? {
                store_row(sh, ptr, slot, None, key, 0.0)?;
                return Ok(slot);
            }
        }
    }
    if dir == SIFT_HYB_COL_TO_BM25 && has_it {
        loop {
            let mut key = 0u64;
            let mut sc = 0.0f32;
            if !hybrid_next_candidate(sh, &mut key, &mut sc)? {
                return Ok(0);
            }
            let mut tid = sift_hybrid_tid_of_core(key);
            let mut vio = S1Io {
                a: [sh, (&raw mut tid) as usize as u64, 0, 0, 0, 0],
                i: [0, 0, 0, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            super::s1_hybrid_store::dispatch(238, &mut vio)?;
            if vio.out[0] != 0 {
                // SAFETY: short-lived read.
                let fetched = unsafe { (*ptr).fetched };
                if fetched || s1_exec_6(50, [sh, key, 0, 0, 0, 0], 17, 0)?[0] != 0 {
                    store_row(sh, ptr, slot, None, key, 0.0)?;
                    return Ok(slot);
                }
            }
        }
    }
    if dir == SIFT_HYB_COL_TO_BM25 || point {
        return next_a(sh, ptr, slot, has_rank);
    }
    loop {
        let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
        check_interrupts()?;
        // SAFETY: short-lived pop.
        let popped = match unsafe { (*ptr).chunk_buf.pop() } {
            Some(x) => x,
            None => {
                fill_chunk(sh, ptr, ranked)?;
                // SAFETY: short-lived pop.
                match unsafe { (*ptr).chunk_buf.pop() } {
                    Some(x) => x,
                    None => return Ok(0),
                }
            }
        };
        let (row, val_at) = popped;
        if !row.need_heap || s1_exec_6(50, [sh, row.key, 0, 0, 0, 0], 17, 0)?[0] != 0 {
            store_row(sh, ptr, slot, val_at, row.key, row.score)?;
            return Ok(slot);
        }
    }
}

pub(crate) fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    match entry {
        250 => {
            let (sh, estate) = (r.a[0], r.a[1]);
            let (_, p) = hyb_shell_ptrs(sh)?;
            let ptr = hybrid_open(sh, estate, p[2])?;
            setup_columns(sh, ptr)?;
        }
        251 => r.out[0] = hybrid_next(r.a[0], r.a[1])?,
        252 => {
            let sh = r.a[0];
            let ptr = hyb_state_ptr(sh)?;
            hybrid_finish(sh)?;
            // SAFETY: short-lived reset.
            let cxt = unsafe {
                let st = &mut *ptr;
                st.chunk_buf.reset(0, true);
                st.or_matches = false;
                st.or_overflow = false;
                st.empty = false;
                st.point = false;
                st.granules_seen = 0;
                st.granules_skipped = 0;
                st.parts_skipped = 0;
                st.point_verifies = 0;
                if st.adaptive {
                    st.dir = SIFT_HYB_ADAPTIVE;
                    st.resolved = false;
                }
                st.cxt
            };
            let _ = s1_exec_q(1, cxt, 0, 0, 0, 2)?;
            let _ = s1_exec_6(50, [sh, 18, 0, 0, 0, 0], 28, 0)?;
        }
        253 => {
            let sh = r.a[0];
            hybrid_finish(sh)?;
            hybrid_close(sh)?;
        }
        254 => {
            let (sh, ancestors, es) = (r.a[0], r.a[1], r.a[2]);
            hybrid_explain_strategy(sh, ancestors, es)?;
            let fl = s1_exec_6(50, [sh, 21, es, 0, 0, 0], 28, 0)?[0];
            if (fl & 1) == 0 {
                return Ok(());
            }
            let ptr = hyb_state_ptr(sh)?;
            // SAFETY: short-lived read.
            let (started, run, stats, parts_skipped, point, point_verifies, dir, empty) = unsafe {
                (
                    (*ptr).started,
                    (*ptr).run,
                    (*ptr).stats,
                    (*ptr).parts_skipped,
                    (*ptr).point,
                    (*ptr).point_verifies,
                    (*ptr).dir,
                    (*ptr).empty,
                )
            };
            let s = if started && run != 0 { hyb_run_stats(sh, run)? } else { stats };
            hyb_explain_int(es, c"Candidate Row Batches", None, s.chunks as i64)?;
            hyb_explain_int(es, c"Candidate Tuple IDs", None, s.bridge_tids as i64)?;
            hyb_explain_int(es, c"Exact Candidate Pages", None, s.pages_exact as i64)?;
            hyb_explain_int(es, c"Lossy Candidate Pages", None, s.pages_lossy as i64)?;
            hyb_explain_int(es, c"Granules Skipped", None, s.granules_skipped as i64)?;
            hyb_explain_int(es, c"Granules Considered", None, s.granules_seen as i64)?;
            if parts_skipped > 0 {
                hyb_explain_int(es, c"Storage Parts Skipped", None, parts_skipped as i64)?;
            }
            hyb_explain_int(es, c"Rows Probed", None, s.rows_probed as i64)?;
            let returned = if point {
                point_verifies
            } else if dir == SIFT_HYB_BM25_TO_COL {
                s.rows_emitted
            } else {
                s.zero_heap_rows + s.heap_verifies
            };
            hyb_explain_int(es, c"Rows Returned", None, returned as i64)?;
            if dir == SIFT_HYB_COL_TO_BM25 {
                hyb_explain_bool(es, c"Candidate Point Lookup", s.point)?;
                hyb_explain_bool(es, c"Empty Candidate Set", s.empty || empty)?;
                hyb_explain_int(es, c"Heap Rechecks", None, s.heap_verifies as i64)?;
                hyb_explain_int(es, c"Lossy Candidate Rechecks", None, s.lossy_rechecks as i64)?;
            }
        }
        255 => {
            let (sh, pcxt, chunk) = (r.a[0], r.a[1], r.a[2]);
            let ptr = hyb_state_ptr(sh)?;
            // SAFETY: short-lived read.
            let (heap, text_index) = unsafe { ((*ptr).heap, (*ptr).text_index) };
            match r.i[0] {
                0 => {
                    let nw = s1_exec_6(50, [sh, 6, heap, pcxt, 0, 0], 28, 0)?[1];
                    r.out[0] = s1_exec_6(50, [sh, 18, nw, 0, 0, 0], 29, 0)?[0];
                }
                1 => {
                    let _ = s1_exec_6(50, [sh, 1, pcxt, chunk, heap, text_index], 21, 0)?;
                    // SAFETY: short-lived write.
                    unsafe { (*ptr).has_par_scan = true };
                }
                2 => {
                    let _ = s1_exec_6(50, [sh, 2, pcxt, chunk, heap, text_index], 21, 0)?;
                    // SAFETY: short-lived write.
                    unsafe { (*ptr).has_par_scan = true };
                }
                _ => {
                    let _ = s1_exec_6(50, [sh, 3, 0, chunk, 0, 0], 21, 0)?;
                    // SAFETY: short-lived write.
                    unsafe { (*ptr).has_par_scan = true };
                }
            }
        }
        256 => {
            if r.i[0] == 0 {
                row_sink(r.a[0], r.a[1])?;
            } else {
                or_sink_scan(r.a[0], r.a[1])?;
            }
        }
        257 => {
            let ok = if r.i[0] == 0 {
                // SAFETY: caller provides valid pointers.
                unsafe {
                    match_keys_next_impl(
                        r.a[0] as usize as *mut CSiftMatchKeys,
                        r.a[1] as usize as *mut u64,
                        r.a[2] as usize as *mut f32,
                    )?
                }
            } else {
                // SAFETY: caller provides valid pointers.
                unsafe {
                    match_pages_next_impl(
                        r.a[0] as usize as *mut CSiftMatchKeys,
                        r.a[1] as usize as *mut u32,
                        r.a[2] as usize as *mut u64,
                    )?
                }
            };
            r.out[0] = u64::from(ok);
        }
        260..=267 => super::s1_hybrid_agg::dispatch(entry, r)?,
        _ => {
            return Err(SiftError::InvalidParam {
                msg: format!("s1_hybrid_exec: unknown entry {entry}"),
            });
        }
    }
    Ok(())
}
