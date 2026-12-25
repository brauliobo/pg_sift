//! Live Rust chunk/fold/point/OR/parallel iterator loops for `Sift Hybrid Scan`
//! and `Sift Hybrid Aggregate` (`r3_apc_ffi::hybrid_exec`).

use core::ptr;
use core::slice;

use sift_abi::agg::SAGG_C_DATUM;
use sift_abi::col::SIFT_COLTAG_UNSURE;
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID,
    TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_planner::r3_hybrid::{
    INVALID_BLOCK_NUMBER, hybrid_fold_partition_masks, hybrid_match_page_next, hybrid_row_cmp,
};

use crate::agg1_exec_ffi::par_derive::CColView;
use crate::c_host::sift_host_check_interrupts;
use crate::guard::{host_try, opt_slice};
use crate::r3_apv_ffi::s1_host::{S1Io, s1_ast_6, s1_exec, s1_exec_6, s1_exec_q};

use super::hybrid_core::{
    CHybridRow, sift_hybrid_point_type, sift_hybrid_tid_of_core, sift_match_page_next,
};
use super::s1_hybrid_state::{
    CSiftAggFoldCol, CSiftHybridBatch, PointColBuf, RustHybState, hyb_matches_ptr, hyb_pm_ptr,
};
use super::s1_hybrid_store::{
    hybrid_heap_check, hybrid_next_candidate, hybrid_next_hit, hybrid_or_remember,
    hybrid_recheck_tid, hybrid_rest_row,
};

pub const POINT_BATCH: usize = 256;

pub(crate) fn setup_point_cols(
    sh: u64,
    ptr: *mut RustHybState,
    cols_p: u64,
    ncols: usize,
) -> Result<bool, SiftError> {
    // SAFETY: `cols_p` holds `ncols` `CSiftAggFoldCol` entries.
    let cols = unsafe { opt_slice(cols_p as usize as *const CSiftAggFoldCol, ncols) };
    // SAFETY: short-lived read.
    let store_index = unsafe { (*ptr).store_index };
    let indkey_p = if store_index != 0 {
        s1_exec_6(50, [sh, 27, store_index, 0, 0, 0], 28, 0)?[0] as usize as *const i16
    } else {
        ptr::null()
    };
    let mut pcs = Vec::with_capacity(ncols);
    let mut nviews = 0usize;
    for c in cols {
        let attno = if !indkey_p.is_null() {
            // SAFETY: `indkey_p` covers `c.attno - 1`.
            i32::from(unsafe { *indkey_p.add((c.attno - 1) as usize) })
        } else {
            c.attno
        };
        let typid = s1_exec_6(50, [sh, 20, attno as u32 as u64, 0, 0, 0], 28, 0)?[0] as u32;
        if !sift_hybrid_point_type(typid) || c.cls == SAGG_C_DATUM {
            return Ok(false);
        }
        pcs.push(PointColBuf {
            attno,
            scale: c.scale,
            typid,
            i: Box::new([0i64; POINT_BATCH]),
            f: Box::new([0.0f64; POINT_BATCH]),
            s: Box::new([ptr::null(); POINT_BATCH]),
            slen: Box::new([0u32; POINT_BATCH]),
            isnull: Box::new([0u8; POINT_BATCH]),
            tag: Box::new([0u8; POINT_BATCH]),
        });
        nviews = nviews.max((c.leaf + 1) as usize);
    }
    let mut views = vec![
        CColView {
            _pad0: [0; 8],
            i: ptr::null(),
            f: ptr::null(),
            s: ptr::null(),
            slen: ptr::null(),
            isnull: ptr::null(),
            tag: ptr::null(),
            _pad2: [0; 24],
            dcode: ptr::null(),
            dict: ptr::null(),
        };
        nviews.max(1)
    ];
    for (ci, c) in cols.iter().enumerate() {
        let pc = &pcs[ci];
        views[c.leaf as usize] = CColView {
            _pad0: [0; 8],
            i: pc.i.as_ptr(),
            f: pc.f.as_ptr(),
            s: pc.s.as_ptr(),
            slen: pc.slen.as_ptr(),
            isnull: pc.isnull.as_ptr(),
            tag: pc.tag.as_ptr(),
            _pad2: [0; 24],
            dcode: ptr::null(),
            dict: ptr::null(),
        };
    }
    // SAFETY: short-lived write.
    unsafe {
        (*ptr).point_cols = pcs;
        (*ptr).point_views = views;
    }
    Ok(true)
}

/// Rust-owned chunk buffer for `Sift Hybrid Scan` Direction B.
#[derive(Debug, Default)]
pub(crate) struct HybridChunkBuf {
    pub rows: Vec<CHybridRow>,
    pub vals: Vec<usize>,
    pub nulls: Vec<bool>,
    pub pos: usize,
    pub chunk_bytes: usize,
    pub chunk_full: bool,
    pub chunks_done: bool,
}

impl HybridChunkBuf {
    pub(crate) fn reset(&mut self, rows_budget: usize, full_rescan: bool) {
        self.rows.clear();
        if full_rescan
            || self
                .rows
                .capacity()
                .saturating_mul(core::mem::size_of::<CHybridRow>())
                > rows_budget
        {
            self.rows = Vec::new();
        }
        self.vals.clear();
        self.nulls.clear();
        self.pos = 0;
        self.chunk_bytes = 0;
        self.chunk_full = false;
        if full_rescan {
            self.chunks_done = false;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push(
        &mut self,
        key: u64,
        score: f32,
        need_heap: bool,
        ncols: usize,
        vbytes: usize,
        budget: usize,
    ) -> Option<usize> {
        let mut nh = need_heap || self.chunk_full;
        let extra_slots = ncols.saturating_mul(core::mem::size_of::<usize>() + 1);
        if !nh {
            let proj = self
                .chunk_bytes
                .saturating_add(vbytes)
                .saturating_add(extra_slots);
            if proj > budget {
                nh = true;
                if self.chunk_bytes >= budget || vbytes <= budget {
                    self.chunk_full = true;
                }
            }
        }
        if nh {
            self.rows.push(CHybridRow {
                key,
                score,
                value_at: 0,
                need_heap: true,
            });
            return None;
        }
        let value_at = self.vals.len();
        self.vals.resize(value_at + ncols, 0);
        self.nulls.resize(value_at + ncols, true);
        self.chunk_bytes = self
            .chunk_bytes
            .saturating_add(vbytes)
            .saturating_add(extra_slots);
        self.rows.push(CHybridRow {
            key,
            score,
            value_at,
            need_heap: false,
        });
        Some(value_at)
    }

    pub(crate) fn mark_heap(&mut self) {
        if let Some(last) = self.rows.last_mut() {
            last.need_heap = true;
        }
    }

    pub(crate) fn finish(&mut self, ranked: bool) -> usize {
        if ranked && self.rows.len() > 1 {
            self.rows
                .sort_unstable_by(|a, b| hybrid_row_cmp(a.score, a.key, b.score, b.key));
        }
        self.rows.len()
    }

    pub(crate) fn pop(&mut self) -> Option<(CHybridRow, Option<usize>)> {
        if self.pos >= self.rows.len() {
            return None;
        }
        let row = self.rows[self.pos];
        self.pos += 1;
        let va = if row.need_heap || self.vals.is_empty() {
            None
        } else {
            Some(row.value_at)
        };
        Some((row, va))
    }

    pub(crate) fn empty_and_active(&self) -> bool {
        self.rows.is_empty() && !self.chunks_done
    }

    pub(crate) fn sync_mem(&mut self, pg_used: usize, budget: usize) {
        if !self.chunk_full {
            let total = pg_used.saturating_add(
                self.vals
                    .len()
                    .saturating_mul(core::mem::size_of::<usize>() + 1),
            );
            self.chunk_bytes = total;
            self.chunk_full = total > budget;
        }
    }
}

/// Partitions `live`/`maybe` masks and dispatches `fold_batch_scored` (plus optional OR-remember).
pub(crate) fn hyb_fold_sink_impl(
    sh: u64,
    ptr: *mut RustHybState,
    b_ptr: u64,
    is_or: bool,
) -> Result<(), SiftError> {
    // SAFETY: `b_ptr` is a valid `CSiftHybridBatch *`.
    let b = unsafe { &*(b_ptr as usize as *const CSiftHybridBatch) };
    if !b.sel.is_null() {
        // SAFETY: non-null `b.sel` points to `SiftGranuleSelC`.
        if unsafe { (*b.sel).kind } == 0 {
            return Ok(());
        }
    }
    // SAFETY: short-lived read.
    let (ops, fold, recheck_all) = unsafe { ((*ptr).ops, (*ptr).fold, (*ptr).recheck_all) };
    let n_u = b.n.max(0) as usize;
    let words = n_u.div_ceil(64);
    let mut live_buf = [0u64; 64];
    let mut maybe_buf = [0u64; 64];
    let mut live_vec: Vec<u64>;
    let mut maybe_vec: Vec<u64>;
    let (lo, mo): (&mut [u64], &mut [u64]) = if words <= 64 {
        (&mut live_buf[..words], &mut maybe_buf[..words])
    } else {
        live_vec = vec![0u64; words];
        maybe_vec = vec![0u64; words];
        (live_vec.as_mut_slice(), maybe_vec.as_mut_slice())
    };
    if words > 0 {
        // SAFETY: `b.live` has `words` words.
        let li = unsafe { slice::from_raw_parts(b.live, words) };
        let mi = if b.maybe.is_null() {
            None
        } else {
            // SAFETY: non-null `b.maybe` has `words` words.
            Some(unsafe { slice::from_raw_parts(b.maybe, words) })
        };
        hybrid_fold_partition_masks(li, mi, recheck_all, lo, mo);
    }
    let mut io = S1Io {
        a: [sh, ops, 2, fold, b_ptr, lo.as_ptr() as usize as u64],
        i: [22, 0, mo.as_ptr() as usize as i64, 0],
        f: [0.0; 4],
        out: [0; 4],
    };
    let _ = s1_exec(50, &mut io)?;
    if !is_or || n_u == 0 {
        return Ok(());
    }
    // SAFETY: `b.tid` has `n_u` entries, `b.live` has `words` words.
    let tids = unsafe { slice::from_raw_parts(b.tid, n_u) };
    // SAFETY: `b.live` has `words` words.
    let li = unsafe { slice::from_raw_parts(b.live, words) };
    let mi = if b.maybe.is_null() {
        None
    } else {
        // SAFETY: non-null `b.maybe` has `words` words.
        Some(unsafe { slice::from_raw_parts(b.maybe, words) })
    };
    for (r, &t) in tids.iter().enumerate() {
        if ((li[r >> 6] >> (r & 63)) & 1) == 0 {
            continue;
        }
        let is_maybe = recheck_all || mi.is_some_and(|m| ((m[r >> 6] >> (r & 63)) & 1) != 0);
        if is_maybe {
            // SAFETY: short-lived write.
            unsafe { (*ptr).or_overflow = true };
        } else {
            hybrid_or_remember(sh, t)?;
        }
    }
    Ok(())
}

pub(crate) fn check_interrupts() -> Result<(), SiftError> {
    host_try(|eb| {
        // SAFETY: invokes PG `CHECK_FOR_INTERRUPTS` inside `SIFT_HOST_TRY`.
        unsafe { sift_host_check_interrupts(eb) }
    })
}

fn pull_point_row(sh: u64, ptr: *mut RustHybState) -> Result<Option<(u64, f32)>, SiftError> {
    // SAFETY: reading `sh->matches.it`.
    let has_mit = unsafe { !(*hyb_matches_ptr(ptr)).it.is_null() };
    loop {
        check_interrupts()?;
        let mut key = 0u64;
        let mut score = 0.0f32;
        if has_mit {
            if !hybrid_next_candidate(sh, &mut key, &mut score)? {
                return Ok(None);
            }
            if !hybrid_heap_check(sh, key, true)? {
                continue;
            }
            return Ok(Some((key, score)));
        }
        if !hybrid_next_hit(sh, &mut key, &mut score)? {
            return Ok(None);
        }
        if s1_exec_6(50, [sh, key, 0, 0, 0, 0], 17, 0)?[0] == 0 {
            continue;
        }
        return Ok(Some((key, score)));
    }
}

fn pull_or_match_row(sh: u64, ptr: *mut RustHybState) -> Result<Option<u64>, SiftError> {
    // SAFETY: short-lived read.
    let (has_rank, it) = unsafe { ((*ptr).rank != 0, (*ptr).agg_it) };
    loop {
        check_interrupts()?;
        let mut key = 0u64;
        let mut score = 0.0f32;
        if has_rank {
            if !hybrid_next_hit(sh, &mut key, &mut score)? {
                return Ok(None);
            }
            if s1_exec_6(50, [sh, key, 0, 0, 0, 0], 17, 0)?[0] == 0 {
                continue;
            }
            return Ok(Some(key));
        }
        loop {
            // SAFETY: `pm` and `agg_pm_word` are owned by `sh`/`ptr`.
            let got = unsafe {
                sift_match_page_next(
                    hyb_pm_ptr(ptr),
                    &raw mut (*ptr).agg_pm_word,
                    &mut key,
                )
            };
            if got {
                break;
            }
            // SAFETY: `pm_ptr` points to `sh->pm`.
            let pm_u = unsafe { (*ptr).pm_ptr };
            if s1_exec_6(50, [0, 0, it, pm_u, 0, 0], 29, 0)?[0] == 0 {
                return Ok(None);
            }
            // SAFETY: short-lived write.
            unsafe { (*ptr).agg_pm_word = 0 };
        }
        let mut tid = sift_hybrid_tid_of_core(key);
        if !hybrid_rest_row(sh, (&raw mut tid) as usize as u64)? {
            continue;
        }
        return Ok(Some(key));
    }
}

fn fill_point_row(sh: u64, ptr: *mut RustHybState, r: usize) -> Result<(), SiftError> {
    // SAFETY: short-lived read.
    let (batch_cx, heapslot, ncols) = unsafe { ((*ptr).batch_cx, (*ptr).heapslot, (*ptr).point_cols.len()) };
    let old = s1_exec_q(1, batch_cx, 0, 0, 0, 7)?[0];
    for ci in 0..ncols {
        // SAFETY: `point_cols` is not re-entered during `slot_getattr`/datum helpers.
        let (attno, typid, scale) = unsafe {
            let c = &(&(*ptr).point_cols)[ci];
            (c.attno, c.typid, c.scale)
        };
        let got = s1_exec_q(2, heapslot, attno as u64, 0, 0, 8)?;
        let d = got[0];
        let isnull = got[1] != 0;
        if isnull {
            // SAFETY: short-lived write to column `ci`, row `r`.
            unsafe {
                let c = &mut (&mut (*ptr).point_cols)[ci];
                c.isnull[r] = 1;
                c.tag[r] = 0;
            }
            continue;
        }
        if typid == NUMERICOID && s1_ast_6(6, [d, 0, 0, 0, 0, 0], -1, 0)?[0] != 0 {
            // SAFETY: short-lived write to column `ci`, row `r`.
            unsafe {
                let c = &mut (&mut (*ptr).point_cols)[ci];
                c.isnull[r] = 1;
                c.tag[r] = SIFT_COLTAG_UNSURE;
            }
            continue;
        }
        // SAFETY: short-lived write to column `ci`, row `r`.
        unsafe {
            let c = &mut (&mut (*ptr).point_cols)[ci];
            c.isnull[r] = 0;
            c.tag[r] = 0;
        }
        match typid {
            INT2OID => {
                // SAFETY: short-lived write.
                unsafe { (&mut (*ptr).point_cols)[ci].i[r] = i64::from(d as u16 as i16) };
            }
            INT4OID | DATEOID => {
                // SAFETY: short-lived write.
                unsafe { (&mut (*ptr).point_cols)[ci].i[r] = i64::from(d as u32 as i32) };
            }
            INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => {
                // SAFETY: short-lived write.
                unsafe { (&mut (*ptr).point_cols)[ci].i[r] = d as i64 };
            }
            BOOLOID => {
                // SAFETY: short-lived write.
                unsafe { (&mut (*ptr).point_cols)[ci].i[r] = i64::from((d & 0xff) != 0) };
            }
            NUMERICOID => {
                let v = s1_exec_6(50, [sh, 22, 2, d, scale as u32 as u64, 0], 29, 0)?[0] as i64;
                // SAFETY: short-lived write.
                unsafe { (&mut (*ptr).point_cols)[ci].i[r] = v };
            }
            FLOAT4OID => {
                let mut io = S1Io { a: [sh, 22, 1, d, 0, 0], i: [29, 0, 0, 0], f: [0.0; 4], out: [0; 4] };
                let _ = s1_exec(50, &mut io)?;
                // SAFETY: short-lived write.
                unsafe { (&mut (*ptr).point_cols)[ci].f[r] = io.f[0] };
            }
            FLOAT8OID => {
                let mut io = S1Io { a: [sh, 22, 3, d, 0, 0], i: [29, 0, 0, 0], f: [0.0; 4], out: [0; 4] };
                let _ = s1_exec(50, &mut io)?;
                // SAFETY: short-lived write.
                unsafe { (&mut (*ptr).point_cols)[ci].f[r] = io.f[0] };
            }
            _ => {
                let txt = s1_exec_6(3, [d, 0, 0, 0, 0, 0], 12, 0)?;
                let len = txt[1] as u32;
                let cp = s1_exec_6(1, [0, u64::from(len.max(1)), 0, 0, 0, 0], 0, 0)?[0] as usize as *mut u8;
                if len > 0 {
                    // SAFETY: `txt[0]` and `cp` are non-overlapping for `len` bytes.
                    unsafe { ptr::copy_nonoverlapping(txt[0] as usize as *const u8, cp, len as usize) };
                }
                // SAFETY: short-lived write.
                unsafe {
                    let c = &mut (&mut (*ptr).point_cols)[ci];
                    c.slen[r] = len;
                    c.s[r] = cp.cast_const();
                }
            }
        }
    }
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    Ok(())
}

fn flush_point_batch(
    sh: u64,
    ptr: *mut RustHybState,
    keys: &[u64; POINT_BATCH],
    scores: &[f32; POINT_BATCH],
    live: &[u64; POINT_BATCH / 64],
    n: usize,
) -> Result<(), SiftError> {
    // SAFETY: short-lived read.
    let (ops, fold, batch_cx, views_p) = unsafe {
        ((*ptr).ops, (*ptr).fold, (*ptr).batch_cx, (*ptr).point_views.as_ptr() as usize as i64)
    };
    let mut io = S1Io {
        a: [
            sh,
            ops,
            3,
            fold,
            keys.as_ptr() as usize as u64,
            live.as_ptr() as usize as u64,
        ],
        i: [22, 0, views_p, scores.as_ptr() as usize as i64],
        f: [n as f64, 0.0, 0.0, 0.0],
        out: [0; 4],
    };
    let _ = s1_exec(50, &mut io)?;
    let _ = s1_exec_q(1, batch_cx, 0, 0, 0, 2)?;
    Ok(())
}

/// Runs the 256-row batched point-fold or OR-matches-fold loop in Rust.
pub(crate) fn hyb_point_fold_loop_impl(
    sh: u64,
    ptr: *mut RustHybState,
    is_or_matches: bool,
) -> Result<(), SiftError> {
    let mut keys = [0u64; POINT_BATCH];
    let mut scores = [0f32; POINT_BATCH];
    let mut n = 0usize;

    loop {
        check_interrupts()?;
        let got = if is_or_matches {
            pull_or_match_row(sh, ptr)?.map(|k| (k, 0.0f32))
        } else {
            pull_point_row(sh, ptr)?
        };
        let Some((key, score)) = got else {
            break;
        };
        if n == POINT_BATCH {
            let live = [u64::MAX; POINT_BATCH / 64];
            flush_point_batch(sh, ptr, &keys, &scores, &live, n)?;
            n = 0;
        }
        fill_point_row(sh, ptr, n)?;
        scores[n] = score;
        keys[n] = key;
        n += 1;
    }
    if n > 0 {
        let mut live = [0u64; POINT_BATCH / 64];
        for r in 0..n {
            live[r >> 6] |= 1u64 << (r & 63);
        }
        flush_point_batch(sh, ptr, &keys, &scores, &live, n)?;
    }
    Ok(())
}

/// Parallel block-range BM25 match hit iterator (`par_iter_hit`).
///
/// # Safety
/// Output pointers must be writable.
pub(crate) unsafe fn hyb_par_iter_hit_impl(
    sh: u64,
    ptr: *mut RustHybState,
    key_out: *mut u64,
    score_out: *mut f32,
) -> Result<bool, SiftError> {
    // SAFETY: output pointer is writable.
    unsafe { *score_out = 0.0 };
    // SAFETY: short-lived read.
    let (it, pm_u, blk_lo, blk_hi) = unsafe { ((*ptr).agg_it, (*ptr).pm_ptr, (*ptr).par_blk_lo, (*ptr).par_blk_hi) };
    loop {
        let k = loop {
            // SAFETY: short-lived access to `sh->pm` and `agg_pm_word`.
            let hit = unsafe {
                let pm_ref = &mut *hyb_pm_ptr(ptr);
                hybrid_match_page_next(&mut pm_ref.offmask, pm_ref.blk, &mut (*ptr).agg_pm_word)
            };
            if let Some(hit) = hit {
                break hit;
            }
            if s1_exec_6(50, [0, 0, it, pm_u, 0, 0], 29, 0)?[0] == 0 {
                return Ok(false);
            }
            // SAFETY: reading `sh->pm.blk`.
            let blk = unsafe { (*hyb_pm_ptr(ptr)).blk };
            if blk < blk_lo {
                continue;
            }
            if blk_hi != INVALID_BLOCK_NUMBER && blk >= blk_hi {
                return Ok(false);
            }
            // SAFETY: short-lived write.
            unsafe { (*ptr).agg_pm_word = 0 };
        };
        let off = (k & 0xFFFF) as usize;
        // SAFETY: reading `sh->pm`.
        let sure = unsafe {
            let pm_ref = &*hyb_pm_ptr(ptr);
            !pm_ref.recheck
                || (off > 0 && ((pm_ref.sure[(off - 1) >> 6] >> ((off - 1) & 63)) & 1) != 0)
        };
        if !sure {
            let mut tid = sift_hybrid_tid_of_core(k);
            if !hybrid_recheck_tid(sh, (&raw mut tid) as usize as u64)? {
                continue;
            }
        }
        // SAFETY: output pointer is writable.
        unsafe { *key_out = k };
        return Ok(true);
    }
}
