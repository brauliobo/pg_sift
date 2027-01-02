use crate::guard::opt_slice;
use crate::plan::hybrid::bitmask::{CHybridRow, sift_hybrid_tid_of_core};
use crate::plan::hybrid::state::{CSiftAggFoldCol, CSiftHybridBatch, HybShell, PointColBuf, RustHybState};
use crate::plan::hybrid::store::{
    hybrid_heap_check, hybrid_next_candidate, hybrid_next_hit, hybrid_recheck_tid, hybrid_rest_row,
};
use crate::plan::s1::ast;
use crate::plan::s1::exec::executor;
use crate::plan::s1::hybrid::exec;
use core::{mem, ptr};
use sift_abi::PgNode;
use sift_abi::agg::SAGG_C_DATUM;
use sift_abi::col::SIFT_COLTAG_UNSURE;
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::acc_par_derive::CColView;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_planner::hybrid_scan::{hybrid_fold_partition_masks, hybrid_row_cmp};
pub const POINT_BATCH: usize = 256;
pub fn setup_point_cols(sh: HybShell<'_>, st: &mut RustHybState, cols: &[CSiftAggFoldCol]) -> Result<bool, SiftError> {
    unsafe {
        let store_index = crate::pg::node_ptr(st.store_index);
        let indkey_p = if !store_index.is_null() {
            exec::index_key_columns(PgRef::from_raw(store_index))?.as_ptr().cast::<i16>()
        } else {
            ptr::null()
        };
        let mut pcs = Vec::with_capacity(cols.len());
        let mut nviews = 0usize;
        for c in cols {
            let attno = if !indkey_p.is_null() {
                i32::from(sift_pg_base::guard::opt_slice(indkey_p, c.attno as usize)[(c.attno - 1) as usize])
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
                s: Box::new([None; POINT_BATCH]),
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
                s: pc.s.as_ptr().cast(),
                slen: pc.slen.as_ptr(),
                isnull: pc.isnull.as_ptr(),
                tag: pc.tag.as_ptr(),
                _pad2: [0; 24],
                dcode: ptr::null(),
                dict: ptr::null(),
            };
        }
        st.point_cols = pcs;
        st.point_views = views;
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
        if full_rescan || self.rows.capacity().saturating_mul(mem::size_of::<CHybridRow>()) > rows_budget {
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
            let proj = self.chunk_bytes.saturating_add(vbytes).saturating_add(extra_slots);
            if proj > budget {
                nh = true;
                if self.chunk_bytes >= budget || vbytes <= budget {
                    self.chunk_full = true;
                }
            }
        }
        if nh {
            self.rows.push(CHybridRow { key, score, value_at: 0, need_heap: true });
            return None;
        }
        let value_at = self.vals.len();
        self.vals.resize(value_at + ncols, 0);
        self.nulls.resize(value_at + ncols, true);
        self.chunk_bytes = self.chunk_bytes.saturating_add(vbytes).saturating_add(extra_slots);
        self.rows.push(CHybridRow { key, score, value_at, need_heap: false });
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
        let va = if row.need_heap || self.vals.is_empty() { None } else { Some(row.value_at) };
        Some((row, va))
    }
    pub fn empty_and_active(&self) -> bool {
        self.rows.is_empty() && !self.chunks_done
    }
    pub fn sync_mem(&mut self, pg_used: usize, budget: usize) {
        if !self.chunk_full {
            let total = pg_used.saturating_add(self.vals.len().saturating_mul(mem::size_of::<usize>() + 1));
            self.chunk_bytes = total;
            self.chunk_full = total > budget;
        }
    }
}
pub fn hyb_fold_sink_impl(sh: HybShell<'_>, b: &CSiftHybridBatch, is_or: bool) -> Result<(), SiftError> {
    // SAFETY: `b.sel`, `b.live`, `b.maybe`, and `b.tid` cover `b.n` rows for this batch callback.
    unsafe {
        if !b.sel.is_null() && (*b.sel).kind == 0 {
            return Ok(());
        }
        let (ops, fold, recheck_all) = sh.with_state(|st| (st.ops, st.fold, st.recheck_all))?;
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
            let li = opt_slice(b.live, words);
            let mi = if b.maybe.is_null() { None } else { Some(opt_slice(b.maybe, words)) };
            hybrid_fold_partition_masks(li, mi, recheck_all, lo, mo);
        }
        let mut io_f: [f64; 4] = [0.0; 4];
        exec::fold_batch(
            crate::plan::join::pg::u64_p(sh.node().as_ptr()),
            ops,
            fold,
            crate::plan::join::pg::u64_p(b as *const CSiftHybridBatch as *mut CSiftHybridBatch),
            PgRef::from_raw(lo.as_ptr() as *mut PgNode),
            mo.as_ptr() as usize as i64,
            &mut io_f,
        )?;
        if !is_or || n_u == 0 {
            return Ok(());
        }
        let tids = opt_slice(b.tid, n_u);
        let li = opt_slice(b.live, words);
        let mi = if b.maybe.is_null() { None } else { Some(opt_slice(b.maybe, words)) };
        sh.with_state_mut(|st| {
            for (r, &t) in tids.iter().enumerate() {
                if ((li[r >> 6] >> (r & 63)) & 1) == 0 {
                    continue;
                }
                let is_maybe = recheck_all || mi.is_some_and(|m| ((m[r >> 6] >> (r & 63)) & 1) != 0);
                if is_maybe {
                    st.or_overflow = true;
                } else {
                    st.remember_or(t);
                }
            }
        })
    }
}
pub use sift_pg_base::pg::check_interrupts;
fn next_visible_hit(sh: HybShell<'_>) -> Result<Option<(u64, f32)>, SiftError> {
    loop {
        check_interrupts()?;
        let Some((key, score)) = hybrid_next_hit(sh)? else {
            return Ok(None);
        };
        if exec::fetch_visible(sh, key)?.0 != 0 {
            return Ok(Some((key, score)));
        }
    }
}
fn pull_point_row(sh: HybShell<'_>) -> Result<Option<(u64, f32)>, SiftError> {
    let has_mit = sh.with_state(|st| st.has_matches())?;
    if !has_mit {
        return next_visible_hit(sh);
    }
    loop {
        check_interrupts()?;
        let Some((key, score)) = hybrid_next_candidate(sh)? else {
            return Ok(None);
        };
        if hybrid_heap_check(sh, key, true)? {
            return Ok(Some((key, score)));
        }
    }
}
fn pull_or_match_row(sh: HybShell<'_>) -> Result<Option<u64>, SiftError> {
    let has_rank = sh.with_state(|st| st.rank != 0)?;
    if has_rank {
        return Ok(next_visible_hit(sh)?.map(|(k, _)| k));
    }
    loop {
        check_interrupts()?;
        let Some((key, _)) = sh.next_hit(false)? else { return Ok(None) };
        let mut tid = sift_hybrid_tid_of_core(key);
        if hybrid_rest_row(sh, &mut tid)? {
            return Ok(Some(key));
        }
    }
}
fn fill_point_row(st: &mut RustHybState, r: usize) -> Result<(), SiftError> {
    unsafe {
        let (batch_cx, heapslot): (*mut sift_abi::PgNode, *mut sift_abi::PgNode) =
            (super::state::nn_ptr!(st.batch_cx), super::state::nn_ptr!(st.heapslot));
        let (_mcxt, heapslot_ref) =
            { (sift_pg_base::pg::PgMcxtGuard::switch(batch_cx.cast()), PgRef::from_raw(heapslot)) };
        for c in &mut st.point_cols {
            let got = executor::slot_value(heapslot_ref, i64::from(c.attno))?;
            let d = got.0;
            let isnull = got.1 != 0;
            if isnull {
                c.isnull[r] = 1;
                c.tag[r] = 0;
                continue;
            }
            if c.typid == NUMERICOID && ast::numeric_key(d, -1)?.0 != 0 {
                c.isnull[r] = 1;
                c.tag[r] = SIFT_COLTAG_UNSURE;
                continue;
            }
            c.isnull[r] = 0;
            c.tag[r] = 0;
            match c.typid {
                INT2OID => {
                    c.i[r] = i64::from(d as u16 as i16);
                }
                INT4OID | DATEOID => {
                    c.i[r] = i64::from(d as u32 as i32);
                }
                INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => {
                    c.i[r] = d as i64;
                }
                BOOLOID => {
                    c.i[r] = i64::from((d & 0xff) != 0);
                }
                NUMERICOID => {
                    c.i[r] = exec::numeric_key(d, c.scale as u32 as u64)? as i64;
                }
                FLOAT4OID | FLOAT8OID => {
                    let mut io_f: [f64; 4] = [0.0; 4];
                    exec::float4(if c.typid == FLOAT4OID { 1 } else { 3 }, d, &mut io_f)?;
                    c.f[r] = io_f[0];
                }
                _ => {
                    let txt = executor::packed_bytes(d)?;
                    let len = txt.len as u32;
                    let cp = crate::plan::host::pg::context_alloc(core::ptr::null_mut(), u64::from(len.max(1)))?
                        .cast::<u8>();
                    if len > 0 {
                        sift_pg_base::guard::copy_opt(txt.data.cast::<u8>().cast_const(), cp, len as usize);
                    }
                    c.slen[r] = len;
                    c.s[r] = core::ptr::NonNull::new(cp);
                }
            }
        }
        Ok(())
    }
}
fn flush_point_batch(
    sh: HybShell<'_>,
    st: &RustHybState,
    keys: &[u64; POINT_BATCH],
    scores: &[f32; POINT_BATCH],
    live: &[u64; POINT_BATCH / 64],
    n: usize,
) -> Result<(), SiftError> {
    let (ops, fold, batch_cx, views_p) =
        (st.ops, st.fold, super::state::nn_ptr!(st.batch_cx), st.point_views.as_ptr() as usize as i64);
    let mut io_f: [f64; 4] = [n as f64, 0.0, 0.0, 0.0];
    exec::fold_scored(
        sh,
        ops,
        fold,
        super::state::ref_node(keys),
        super::state::ref_node(live),
        views_p,
        scores.as_ptr() as usize as i64,
        &mut io_f,
    )?;
    let _ = crate::plan::host::pg::reset_context(batch_cx)?;
    Ok(())
}
pub fn hyb_point_fold_loop_impl(sh: HybShell<'_>, is_or_matches: bool) -> Result<(), SiftError> {
    let mut keys = [0u64; POINT_BATCH];
    let mut scores = [0f32; POINT_BATCH];
    let mut n = 0usize;
    loop {
        check_interrupts()?;
        let got = if is_or_matches { pull_or_match_row(sh)?.map(|k| (k, 0.0f32)) } else { pull_point_row(sh)? };
        let Some((key, score)) = got else {
            break;
        };
        if n == POINT_BATCH {
            let live = [u64::MAX; POINT_BATCH / 64];
            sh.with_state(|st| flush_point_batch(sh, st, &keys, &scores, &live, n))??;
            n = 0;
        }
        sh.with_state_mut(|st| fill_point_row(st, n))??;
        scores[n] = score;
        keys[n] = key;
        n += 1;
    }
    if n > 0 {
        let mut live = [0u64; POINT_BATCH / 64];
        for r in 0..n {
            live[r >> 6] |= 1u64 << (r & 63);
        }
        sh.with_state(|st| flush_point_batch(sh, st, &keys, &scores, &live, n))??;
    }
    Ok(())
}
pub fn hyb_par_iter_hit_impl(sh: HybShell<'_>) -> Result<Option<(u64, f32)>, SiftError> {
    loop {
        let Some((k, sure)) = sh.next_hit(true)? else { return Ok(None) };
        if !sure {
            let mut tid = sift_hybrid_tid_of_core(k);
            if !hybrid_recheck_tid(sh, &mut tid)? {
                continue;
            }
        }
        return Ok(Some((k, 0.0)));
    }
}
