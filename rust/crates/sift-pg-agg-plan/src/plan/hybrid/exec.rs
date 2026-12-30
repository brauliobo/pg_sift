use crate::guard::opt_slice;
use crate::plan::hybrid::bitmask::{CHybridRow, sift_hybrid_tid_of_core, sift_match_page_next};
use crate::plan::hybrid::state::{
    CSiftAggFoldCol, CSiftHybridBatch, PointColBuf, RustHybState, hyb_matches_ptr, hyb_pm_ptr,
};
use crate::plan::hybrid::store::{
    hybrid_heap_check, hybrid_next_candidate, hybrid_next_hit, hybrid_or_remember,
    hybrid_recheck_tid, hybrid_rest_row,
};
use crate::plan::s1::ast;
use crate::plan::s1::exec::executor;
use crate::plan::s1::hybrid::exec;
use core::mem;
use core::ptr;
use sift_abi::agg::SAGG_C_DATUM;
use sift_abi::col::SIFT_COLTAG_UNSURE;
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID,
    TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::acc_par_derive::CColView;
use sift_planner::hybrid_scan::{
    INVALID_BLOCK_NUMBER, hybrid_fold_partition_masks, hybrid_match_page_next, hybrid_row_cmp,
};
pub const POINT_BATCH: usize = 256;
pub fn setup_point_cols(
    sh: *mut sift_abi::PgNode,
    ptr: *mut RustHybState,
    cols_p: *mut sift_abi::PgNode,
    ncols: usize,
) -> Result<bool, SiftError> {
    unsafe {
        let (cols, store_index) = (
            {
                let ptr: *const CSiftAggFoldCol = cols_p.cast();
                opt_slice(ptr, ncols)
            },
            (*ptr).store_index as usize as *mut sift_abi::PgNode,
        );
        let indkey_p = if !store_index.is_null() {
            exec::index_key_columns(store_index)?.cast::<i16>()
        } else {
            ptr::null()
        };
        let mut pcs = Vec::with_capacity(ncols);
        let mut nviews = 0usize;
        for c in cols {
            let attno = if !indkey_p.is_null() {
                i32::from(*indkey_p.add((c.attno - 1) as usize))
            } else {
                c.attno
            };
            let typid = exec::scan_column_type(sh, attno as u32 as u64)? as u32;
            if !sift_planner::hybrid_scan::hybrid_point_type(typid) || c.cls == SAGG_C_DATUM {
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
        (*ptr).point_cols = pcs;
        (*ptr).point_views = views;
        Ok(true)
    }
}
#[derive(Debug, Default)]
pub struct HybridChunkBuf {
    pub rows: Vec<CHybridRow>,
    pub vals: Vec<usize>,
    pub nulls: Vec<bool>,
    pub pos: usize,
    pub chunk_bytes: usize,
    pub chunk_full: bool,
    pub chunks_done: bool,
}
impl HybridChunkBuf {
    pub fn reset(&mut self, rows_budget: usize, full_rescan: bool) {
        self.rows.clear();
        if full_rescan
            || self
                .rows
                .capacity()
                .saturating_mul(mem::size_of::<CHybridRow>())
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
    pub fn push(
        &mut self,
        key: u64,
        score: f32,
        need_heap: bool,
        ncols: usize,
        vbytes: usize,
        budget: usize,
    ) -> Option<usize> {
        let mut nh = need_heap || self.chunk_full;
        let extra_slots = ncols.saturating_mul(mem::size_of::<usize>() + 1);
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
    pub fn mark_heap(&mut self) {
        if let Some(last) = self.rows.last_mut() {
            last.need_heap = true;
        }
    }
    pub fn finish(&mut self, ranked: bool) -> usize {
        if ranked && self.rows.len() > 1 {
            sift_host::sort::sort_unstable_by(&mut self.rows[..], &mut |a, b| {
                hybrid_row_cmp(a.score, a.key, b.score, b.key)
            });
        }
        self.rows.len()
    }
    pub fn pop(&mut self) -> Option<(CHybridRow, Option<usize>)> {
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
    pub fn empty_and_active(&self) -> bool {
        self.rows.is_empty() && !self.chunks_done
    }
    pub fn sync_mem(&mut self, pg_used: usize, budget: usize) {
        if !self.chunk_full {
            let total =
                pg_used.saturating_add(self.vals.len().saturating_mul(mem::size_of::<usize>() + 1));
            self.chunk_bytes = total;
            self.chunk_full = total > budget;
        }
    }
}
pub fn hyb_fold_sink_impl(
    sh: u64,
    ptr: *mut RustHybState,
    b_ptr: u64,
    is_or: bool,
) -> Result<(), SiftError> {
    unsafe {
        let b = &*(b_ptr as usize as *const CSiftHybridBatch);
        if !b.sel.is_null() {
            if (*b.sel).kind == 0 {
                return Ok(());
            }
        }
        let (ops, fold, recheck_all) = ((*ptr).ops, (*ptr).fold, (*ptr).recheck_all);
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
            let li = crate::guard::opt_slice(b.live, words);
            let mi = if b.maybe.is_null() {
                None
            } else {
                Some(crate::guard::opt_slice(b.maybe, words))
            };
            hybrid_fold_partition_masks(li, mi, recheck_all, lo, mo);
        }
        let mut io_f: [f64; 4] = [0.0; 4];
        exec::fold_batch(
            sh,
            ops,
            fold,
            b_ptr,
            lo.as_ptr().cast_mut().cast(),
            mo.as_ptr() as usize as i64,
            &mut io_f,
        )?;
        if !is_or || n_u == 0 {
            return Ok(());
        }
        let tids = crate::guard::opt_slice(b.tid, n_u);
        let li = crate::guard::opt_slice(b.live, words);
        let mi = if b.maybe.is_null() {
            None
        } else {
            Some(crate::guard::opt_slice(b.maybe, words))
        };
        for (r, &t) in tids.iter().enumerate() {
            if ((li[r >> 6] >> (r & 63)) & 1) == 0 {
                continue;
            }
            let is_maybe = recheck_all || mi.is_some_and(|m| ((m[r >> 6] >> (r & 63)) & 1) != 0);
            if is_maybe {
                (*ptr).or_overflow = true;
            } else {
                hybrid_or_remember(sh as usize as *mut sift_abi::PgNode, t)?;
            }
        }
        Ok(())
    }
}
pub use sift_pg_base::pg::check_interrupts;
fn pull_point_row(
    sh: *mut sift_abi::PgNode,
    ptr: &RustHybState,
) -> Result<Option<(u64, f32)>, SiftError> {
    let has_mit = unsafe { !(*hyb_matches_ptr(ptr)).it.is_null() };
    loop {
        check_interrupts()?;
        let (mut key, mut score) = (0u64, 0.0f32);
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
        if exec::fetch_visible(sh, key)?.0 == 0 {
            continue;
        }
        return Ok(Some((key, score)));
    }
}
fn pull_or_match_row(
    sh: *mut sift_abi::PgNode,
    ptr: *mut RustHybState,
) -> Result<Option<u64>, SiftError> {
    unsafe {
        let (has_rank, it) = ((*ptr).rank != 0, (*ptr).agg_it);
        loop {
            check_interrupts()?;
            let (mut key, mut score) = (0u64, 0.0f32);
            if has_rank {
                if !hybrid_next_hit(sh, &mut key, &mut score)? {
                    return Ok(None);
                }
                if exec::fetch_visible(sh, key)?.0 == 0 {
                    continue;
                }
                return Ok(Some(key));
            }
            loop {
                let got =
                    sift_match_page_next(hyb_pm_ptr(&*ptr), &raw mut (*ptr).agg_pm_word, &mut key);
                if got {
                    break;
                }
                let pm_u = (*ptr).pm_ptr;
                if exec::iter_next(it, pm_u)? == 0 {
                    return Ok(None);
                }
                (*ptr).agg_pm_word = 0;
            }
            let mut tid = sift_hybrid_tid_of_core(key);
            if !hybrid_rest_row(sh, (&raw mut tid).cast())? {
                continue;
            }
            return Ok(Some(key));
        }
    }
}
fn fill_point_row(ptr: *mut RustHybState, r: usize) -> Result<(), SiftError> {
    unsafe {
        let (batch_cx, heapslot, ncols) = (
            (*ptr).batch_cx as usize as *mut sift_abi::PgNode,
            (*ptr).heapslot as usize as *mut sift_abi::PgNode,
            (*ptr).point_cols.len(),
        );
        let old = crate::plan::host::pg::switch(batch_cx);
        for ci in 0..ncols {
            let (attno, typid, scale) = {
                let c = &(&(*ptr).point_cols)[ci];
                (c.attno, c.typid, c.scale)
            };
            let got = executor::slot_value(heapslot, i64::from(attno))?;
            let d = got.0;
            let isnull = got.1 != 0;
            if isnull {
                {
                    let c = &mut (&mut (*ptr).point_cols)[ci];
                    c.isnull[r] = 1;
                    c.tag[r] = 0;
                }
                continue;
            }
            if typid == NUMERICOID && ast::numeric_key(d, -1)?.0 != 0 {
                {
                    let c = &mut (&mut (*ptr).point_cols)[ci];
                    c.isnull[r] = 1;
                    c.tag[r] = SIFT_COLTAG_UNSURE;
                }
                continue;
            }
            {
                let c = &mut (&mut (*ptr).point_cols)[ci];
                c.isnull[r] = 0;
                c.tag[r] = 0;
            }
            match typid {
                INT2OID => {
                    (&mut (*ptr).point_cols)[ci].i[r] = i64::from(d as u16 as i16);
                }
                INT4OID | DATEOID => {
                    (&mut (*ptr).point_cols)[ci].i[r] = i64::from(d as u32 as i32);
                }
                INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => {
                    (&mut (*ptr).point_cols)[ci].i[r] = d as i64;
                }
                BOOLOID => {
                    (&mut (*ptr).point_cols)[ci].i[r] = i64::from((d & 0xff) != 0);
                }
                NUMERICOID => {
                    let v = exec::numeric_key(d, scale as u32 as u64)? as i64;
                    (&mut (*ptr).point_cols)[ci].i[r] = v;
                }
                FLOAT4OID | FLOAT8OID => {
                    let mut io_f: [f64; 4] = [0.0; 4];
                    exec::float4(if typid == FLOAT4OID { 1 } else { 3 }, d, &mut io_f)?;
                    (&mut (*ptr).point_cols)[ci].f[r] = io_f[0];
                }
                _ => {
                    let txt = executor::packed_bytes(d)?;
                    let len = txt.1 as u32;
                    let cp = crate::plan::host::pg::context_alloc(
                        core::ptr::null_mut(),
                        u64::from(len.max(1)),
                    )?
                    .cast::<u8>();
                    if len > 0 {
                        sift_pg_base::guard::copy_opt(
                            txt.0 as usize as *const u8,
                            cp,
                            len as usize,
                        );
                    }
                    {
                        let c = &mut (&mut (*ptr).point_cols)[ci];
                        c.slen[r] = len;
                        c.s[r] = cp.cast_const();
                    }
                }
            }
        }
        let _ = crate::plan::host::pg::switch(old);
        Ok(())
    }
}
fn flush_point_batch(
    sh: *mut sift_abi::PgNode,
    ptr: &mut RustHybState,
    keys: &[u64; POINT_BATCH],
    scores: &[f32; POINT_BATCH],
    live: &[u64; POINT_BATCH / 64],
    n: usize,
) -> Result<(), SiftError> {
    let (ops, fold, batch_cx, views_p) = {
        (
            ptr.ops,
            ptr.fold,
            ptr.batch_cx as usize as *mut sift_abi::PgNode,
            ptr.point_views.as_ptr() as usize as i64,
        )
    };
    let mut io_f: [f64; 4] = [n as f64, 0.0, 0.0, 0.0];
    exec::fold_scored(
        sh,
        ops,
        fold,
        keys.as_ptr().cast_mut().cast(),
        live.as_ptr().cast_mut().cast(),
        views_p,
        scores.as_ptr() as usize as i64,
        &mut io_f,
    )?;
    let _ = crate::plan::host::pg::reset_context(batch_cx)?;
    Ok(())
}
pub fn hyb_point_fold_loop_impl(
    sh: *mut sift_abi::PgNode,
    ptr: *mut RustHybState,
    is_or_matches: bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut keys = [0u64; POINT_BATCH];
        let mut scores = [0f32; POINT_BATCH];
        let mut n = 0usize;
        loop {
            check_interrupts()?;
            let got = if is_or_matches {
                pull_or_match_row(sh, ptr)?.map(|k| (k, 0.0f32))
            } else {
                pull_point_row(sh, &*ptr)?
            };
            let Some((key, score)) = got else {
                break;
            };
            if n == POINT_BATCH {
                let live = [u64::MAX; POINT_BATCH / 64];
                flush_point_batch(sh, &mut *(ptr), &keys, &scores, &live, n)?;
                n = 0;
            }
            fill_point_row(ptr, n)?;
            scores[n] = score;
            keys[n] = key;
            n += 1;
        }
        if n > 0 {
            let mut live = [0u64; POINT_BATCH / 64];
            for r in 0..n {
                live[r >> 6] |= 1u64 << (r & 63);
            }
            flush_point_batch(sh, &mut *(ptr), &keys, &scores, &live, n)?;
        }
        Ok(())
    }
}
pub unsafe fn hyb_par_iter_hit_impl(
    sh: *mut sift_abi::PgNode,
    ptr: *mut RustHybState,
    key_out: *mut u64,
    score_out: *mut f32,
) -> Result<bool, SiftError> {
    unsafe {
        *score_out = 0.0;
        let (it, pm_u, blk_lo, blk_hi) = (
            (*ptr).agg_it,
            (*ptr).pm_ptr,
            (*ptr).par_blk_lo,
            (*ptr).par_blk_hi,
        );
        loop {
            let k = loop {
                let hit = {
                    let pm_ref = &mut *hyb_pm_ptr(&*ptr);
                    hybrid_match_page_next(&mut pm_ref.offmask, pm_ref.blk, &mut (*ptr).agg_pm_word)
                };
                if let Some(hit) = hit {
                    break hit;
                }
                if exec::iter_next(it, pm_u)? == 0 {
                    return Ok(false);
                }
                let blk = (*hyb_pm_ptr(&*ptr)).blk;
                if blk < blk_lo {
                    continue;
                }
                if blk_hi != INVALID_BLOCK_NUMBER && blk >= blk_hi {
                    return Ok(false);
                }
                (*ptr).agg_pm_word = 0;
            };
            let off = (k & 0xFFFF) as usize;
            let sure = {
                let pm_ref = &*hyb_pm_ptr(&*ptr);
                !pm_ref.recheck
                    || (off > 0 && ((pm_ref.sure[(off - 1) >> 6] >> ((off - 1) & 63)) & 1) != 0)
            };
            if !sure {
                let mut tid = sift_hybrid_tid_of_core(k);
                if !hybrid_recheck_tid(sh, (&raw mut tid).cast())? {
                    continue;
                }
            }
            *key_out = k;
            return Ok(true);
        }
    }
}
