//! Safe Rust execution engine for sorted generic & ordered-set aggregates
//! (`src/agg/gen/sort_host.c`): raw float8 T-Digest band bracketing, weighted `mode()`
//! drain, discrete/continuous percentile drain, DISTINCT & top-K cut drain, and pair shipping.

use core::cmp::Ordering;

pub use crate::pg::{SIFT_CUT_DENSE, SIFT_CUT_NONE, SIFT_CUT_RANK, SIFT_CUT_ROWS};
use sift_host::SiftError;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct PctF8Rec {
    pub sid: u32,
    pub pad: u32,
    pub val: f64,
}

#[derive(Copy, Clone, Debug, Default)]
struct TdBandGroup {
    active: bool,
    overflow: bool,
    v_lo: f64,
    v_hi: f64,
    t_lo: i64,
    t_hi: i64,
    below: i64,
}

/// PostgreSQL total order for `float8`: `-NaN`/`NaN` sorts greatest, `-0.0 == 0.0`.
pub use sift_abi::float::f8_order as f8_cmp;

/// Evaluates whether the current sorted tuple passes a `SIFT_CUT_*` limit.
#[inline]
pub(crate) fn cut_keeps(
    cut_kind: i32,
    cut_n: i64,
    is_same_peer: bool,
    seen: &mut u64,
    rank: &mut u64,
    values: &mut u64,
) -> bool {
    *seen += 1;
    match cut_kind {
        SIFT_CUT_ROWS => *seen <= cut_n.max(0) as u64,
        SIFT_CUT_RANK => {
            if *seen == 1 || !is_same_peer {
                *rank = *seen;
            }
            *rank <= cut_n.max(0) as u64
        }
        SIFT_CUT_DENSE => {
            if *seen == 1 || !is_same_peer {
                *values += 1;
            }
            *values <= cut_n.max(0) as u64
        }
        _ => true,
    }
}

/// Assigns compact fixed-width-first tuple column positions `vcol[0..nargs]`.
pub fn assign_vcols(varies: &[bool], fixed_len: &[bool], out: &mut [i32]) -> i32 {
    let mut nv = 0i32;
    for slot in out.iter_mut() {
        *slot = -1;
    }
    let n = varies.len().min(fixed_len.len()).min(out.len());
    for want_fixed in [true, false] {
        for k in 0..n {
            if varies[k] && fixed_len[k] == want_fixed {
                out[k] = nv;
                nv += 1;
            }
        }
    }
    nv
}

/// Host callbacks required by [`GenSortState`].
pub trait GenSortHost {
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
    fn td_ensure_init(&mut self, sid: u32, new_cap: u32) -> Result<(), SiftError>;
    fn td_add(&mut self, sid: u32, val: f64) -> Result<(), SiftError>;
    fn td_quantile(&mut self, sid: u32, q: f64) -> Result<f64, SiftError>;
    fn td_free_host(&mut self) -> Result<(), SiftError>;
    fn raw_file_write(&mut self, recs: &[PctF8Rec]) -> Result<(), SiftError>;
    fn raw_file_rewind(&mut self) -> Result<(), SiftError>;
    fn raw_file_read_chunk(&mut self, buf: &mut [PctF8Rec]) -> Result<usize, SiftError>;
    fn bsort_begin_raw(&mut self) -> Result<(), SiftError>;
    fn bsort_put_raw(&mut self, rec: PctF8Rec) -> Result<(), SiftError>;
    fn bsort_finish(&mut self) -> Result<(), SiftError>;
    fn bsort_next_raw(&mut self) -> Result<Option<PctF8Rec>, SiftError>;
    fn bsort_skip(&mut self, n: i64) -> Result<(), SiftError>;
    fn acc_aux(&mut self, sid: u32) -> Result<Option<i64>, SiftError>;
    fn pct_disc_pos(&mut self, frac: f64, n: i64) -> Result<i64, SiftError>;
    fn pct_positions(&mut self, frac: f64, n: i64) -> Result<(i64, i64), SiftError>;
    fn pct_interpolate(
        &mut self,
        frac: f64,
        n: i64,
        lo: i64,
        hi: i64,
        a: f64,
        b: f64,
    ) -> Result<f64, SiftError>;
    fn keep_f8_result(&mut self, sid: u32, val: f64) -> Result<(), SiftError>;
    fn bsort_next_slot(&mut self) -> Result<Option<u32>, SiftError>;
    fn slot_weighted_pair(&mut self) -> Result<(i64, u64), SiftError>;
    fn datum_eq(&mut self, a: u64, b: u64) -> Result<bool, SiftError>;
    fn datum_copy_r(&mut self, v: u64) -> Result<u64, SiftError>;
    fn datum_free_r(&mut self, v: u64) -> Result<(), SiftError>;
    fn keep_datum_result(&mut self, sid: u32, val: u64, isnull: bool) -> Result<(), SiftError>;
    fn slot_disc_val(&mut self) -> Result<(u64, bool), SiftError>;
    fn slot_load_args(&mut self) -> Result<(), SiftError>;
    fn finish_group(&mut self, sid: u32) -> Result<(), SiftError>;
    fn same_input(&mut self, same_group: bool) -> Result<bool, SiftError>;
    fn advance_current(&mut self, sid: u32) -> Result<(), SiftError>;
    fn emit_each_f8(&mut self, sid: u32, val: f64) -> Result<(), SiftError>;
    fn emit_each_slot(&mut self, sid: u32) -> Result<(), SiftError>;
}

/// Safe Rust state for `AggGenSort`.
#[derive(Debug)]
pub struct GenSortState {
    pub weighted: bool,
    pub pct_cont: bool,
    pub pct_disc: bool,
    pub pct_desc: bool,
    pub raw_f8: bool,
    pub td_active: bool,
    pub distinct: bool,
    pub rbyval: bool,
    pub fraction: f64,
    pub mem_bytes: u64,
    pub td_cap: u32,
    pub td_max: u32,
    pub cut_kind: i32,
    pub cut_n: i32,
    pub raw_file_n: u64,
    td_init: Vec<bool>,
    raw_buf: Vec<PctF8Rec>,
}

#[derive(Debug, Default)]
pub struct NewArgs {
    pub weighted: bool,
    pub pct_cont: bool,
    pub pct_disc: bool,
    pub pct_desc: bool,
    pub raw_f8: bool,
    pub distinct: bool,
    pub rbyval: bool,
    pub fraction: f64,
    pub mem_bytes: u64,
    pub cut_kind: i32,
    pub cut_n: i32,
}
impl GenSortState {
    pub fn new(
        NewArgs {
            weighted,
            pct_cont,
            pct_disc,
            pct_desc,
            raw_f8,
            distinct,
            rbyval,
            fraction,
            mem_bytes,
            cut_kind,
            cut_n,
        }: NewArgs,
    ) -> Self {
        let td_max = if raw_f8 {
            ((mem_bytes / (32 * 1024)).clamp(1, 128)) as u32
        } else {
            0
        };
        Self {
            weighted,
            pct_cont,
            pct_disc,
            pct_desc,
            raw_f8,
            td_active: raw_f8,
            distinct,
            rbyval,
            fraction,
            mem_bytes,
            td_cap: 0,
            td_max,
            cut_kind,
            cut_n,
            raw_file_n: 0,
            td_init: Vec::new(),
            raw_buf: Vec::new(),
        }
    }

    fn reset_td(&mut self, host: &mut impl GenSortHost) -> Result<(), SiftError> {
        host.td_free_host()?;
        self.td_init.clear();
        self.td_cap = 0;
        self.raw_buf.clear();
        self.raw_buf.shrink_to_fit();
        self.raw_file_n = 0;
        self.td_active = false;
        Ok(())
    }

    fn raw_f8_fallback(
        &mut self,
        host: &mut impl GenSortHost,
        skip: Option<&[bool]>,
    ) -> Result<(), SiftError> {
        host.bsort_begin_raw()?;
        if self.raw_file_n > 0 {
            host.raw_file_rewind()?;
            let mut rem = self.raw_file_n;
            let mut ch = [PctF8Rec::default(); 256];
            while rem > 0 {
                let want = rem.min(ch.len() as u64) as usize;
                let got = host.raw_file_read_chunk(&mut ch[..want])?;
                for &rec in &ch[..got] {
                    if !skip.is_some_and(|s| (rec.sid as usize) < s.len() && s[rec.sid as usize]) {
                        host.bsort_put_raw(rec)?;
                    }
                }
                rem -= got as u64;
                host.check_interrupts()?;
            }
        }
        for i in 0..self.raw_buf.len() {
            let rec = self.raw_buf[i];
            if !skip.is_some_and(|s| (rec.sid as usize) < s.len() && s[rec.sid as usize]) {
                host.bsort_put_raw(rec)?;
            }
        }
        self.reset_td(host)
    }

    /// Inserts one `float8` percentile value in `raw_f8` mode.
    pub fn put_raw_f8(
        &mut self,
        host: &mut impl GenSortHost,
        sid: u32,
        val: f64,
    ) -> Result<(), SiftError> {
        let rec = PctF8Rec { sid, pad: 0, val };
        if !self.td_active {
            return host.bsort_put_raw(rec);
        }
        let max_buf = ((self.mem_bytes / 2) / 16).max(1024) as usize;
        if sid >= self.td_max {
            self.raw_f8_fallback(host, None)?;
            return host.bsort_put_raw(rec);
        }
        if sid >= self.td_cap {
            let nc = (if self.td_cap > 0 { self.td_cap * 2 } else { 8 })
                .max(sid + 1)
                .min(self.td_max);
            self.td_init.resize(nc as usize, false);
            self.td_cap = nc;
            host.td_ensure_init(sid, nc)?;
        }
        if !self.td_init[sid as usize] {
            host.td_ensure_init(sid, self.td_cap)?;
            self.td_init[sid as usize] = true;
        }
        host.td_add(sid, val)?;
        if self.raw_buf.len() >= max_buf {
            host.raw_file_write(&self.raw_buf)?;
            self.raw_file_n += self.raw_buf.len() as u64;
            self.raw_buf.clear();
        }
        self.raw_buf.push(rec);
        Ok(())
    }

    fn drain_pct_raw(&self, host: &mut impl GenSortHost) -> Result<(), SiftError> {
        while let Some(mut rec) = host.bsort_next_raw()? {
            let sid = rec.sid;
            let n = host.acc_aux(sid)?.unwrap_or(0);
            host.check_interrupts()?;
            if self.pct_disc {
                let pos = host.pct_disc_pos(self.fraction, n)?;
                if pos > 0 {
                    host.bsort_skip(pos - 1)?;
                    if let Some(r2) = host.bsort_next_raw()? {
                        rec = r2;
                    }
                }
                host.keep_f8_result(sid, rec.val)?;
                if pos + 1 < n {
                    host.bsort_skip(n - pos - 1)?;
                }
            } else {
                let (lo, hi) = host.pct_positions(self.fraction, n)?;
                if lo > 0 {
                    host.bsort_skip(lo - 1)?;
                    if let Some(r2) = host.bsort_next_raw()? {
                        rec = r2;
                    }
                }
                let first = rec.val;
                let mut second = first;
                if lo != hi
                    && let Some(r2) = host.bsort_next_raw()?
                {
                    second = r2.val;
                }
                let interp = host.pct_interpolate(self.fraction, n, lo, hi, first, second)?;
                host.keep_f8_result(sid, interp)?;
                if hi + 1 < n {
                    host.bsort_skip(n - hi - 1)?;
                }
            }
        }
        Ok(())
    }

    fn filter_td_chunk(
        bg: &mut [TdBandGroup],
        recs: &[PctF8Rec],
        band: &mut Vec<PctF8Rec>,
        max_cap: usize,
    ) {
        for &r in recs {
            let sid = r.sid as usize;
            if sid >= bg.len() {
                continue;
            }
            let g = &mut bg[sid];
            if !g.active || g.overflow {
                continue;
            }
            if f8_cmp(r.val, g.v_lo) == Ordering::Less {
                g.below += 1;
            } else if f8_cmp(r.val, g.v_hi) != Ordering::Greater {
                if band.len() >= max_cap {
                    g.overflow = true;
                } else {
                    band.push(r);
                }
            }
        }
    }

    fn drain_td(&mut self, host: &mut impl GenSortHost, nsid: u32) -> Result<(), SiftError> {
        let ng = self.td_cap.min(nsid) as usize;
        if ng == 0 || (self.raw_buf.is_empty() && self.raw_file_n == 0) {
            return self.reset_td(host);
        }
        let qc = if self.pct_desc {
            1.0 - self.fraction
        } else {
            self.fraction
        };
        let ql = (qc - 0.015).max(0.0);
        let qh = (qc + 0.015).min(1.0);
        let max_cap = ((self.mem_bytes / 4) / 16).max(2048) as usize;
        let mut bg = vec![TdBandGroup::default(); ng];
        let mut solved = vec![false; ng];
        for (sid, slot) in bg.iter_mut().enumerate() {
            if !self.td_init.get(sid).copied().unwrap_or(false) {
                continue;
            }
            let Some(n) = host.acc_aux(sid as u32)? else {
                continue;
            };
            if n <= 0 {
                continue;
            }
            let mut v_lo = host.td_quantile(sid as u32, ql)?;
            let mut v_hi = host.td_quantile(sid as u32, qh)?;
            if f8_cmp(v_lo, v_hi) == Ordering::Greater {
                core::mem::swap(&mut v_lo, &mut v_hi);
            }
            let (t_lo, t_hi) = if self.pct_disc {
                let dp = host.pct_disc_pos(self.fraction, n)?;
                let t = if self.pct_desc { n - 1 - dp } else { dp };
                (t, t)
            } else {
                let (lo, hi) = host.pct_positions(self.fraction, n)?;
                if self.pct_desc {
                    (n - 1 - hi, n - 1 - lo)
                } else {
                    (lo, hi)
                }
            };
            *slot = TdBandGroup {
                active: true,
                overflow: false,
                v_lo,
                v_hi,
                t_lo,
                t_hi,
                below: 0,
            };
        }
        let mut band = Vec::new();
        if self.raw_file_n > 0 {
            host.raw_file_rewind()?;
            let mut rem = self.raw_file_n;
            let mut ch = [PctF8Rec::default(); 256];
            while rem > 0 {
                let want = rem.min(ch.len() as u64) as usize;
                let got = host.raw_file_read_chunk(&mut ch[..want])?;
                Self::filter_td_chunk(&mut bg, &ch[..got], &mut band, max_cap);
                rem -= got as u64;
                host.check_interrupts()?;
            }
        }
        Self::filter_td_chunk(&mut bg, &self.raw_buf, &mut band, max_cap);
        sift_host::sort::sort_unstable_by(&mut band[..], &mut |a, b| {
            a.sid.cmp(&b.sid).then_with(|| f8_cmp(a.val, b.val))
        });
        let mut pos = 0usize;
        let mut need_fb = false;
        for sid in 0..ng {
            let st = pos;
            pos += band[pos..]
                .iter()
                .take_while(|v| v.sid == sid as u32)
                .count();
            let g = bg[sid];
            if !g.active {
                continue;
            }
            let count = (pos - st) as i64;
            if !g.overflow && g.below <= g.t_lo && g.t_hi < g.below + count {
                let sl = &band[st..pos];
                let res = if self.pct_disc {
                    sl[(g.t_lo - g.below) as usize].val
                } else {
                    let n = host.acc_aux(sid as u32)?.unwrap_or(0);
                    let (lo, hi) = host.pct_positions(self.fraction, n)?;
                    let a_idx = (if self.pct_desc { g.t_hi } else { g.t_lo } - g.below) as usize;
                    let b_idx = (if self.pct_desc { g.t_lo } else { g.t_hi } - g.below) as usize;
                    host.pct_interpolate(self.fraction, n, lo, hi, sl[a_idx].val, sl[b_idx].val)?
                };
                host.keep_f8_result(sid as u32, res)?;
                solved[sid] = true;
            } else {
                need_fb = true;
            }
        }
        if need_fb {
            self.raw_f8_fallback(host, Some(&solved))?;
            host.bsort_finish()?;
            return self.drain_pct_raw(host);
        }
        self.reset_td(host)
    }

    fn mode_update_best(
        &self,
        host: &mut impl GenSortHost,
        val: u64,
        cnt: i64,
        best: &mut u64,
        nbest: &mut i64,
    ) -> Result<(), SiftError> {
        if cnt > *nbest {
            if *nbest > 0 && !self.rbyval {
                host.datum_free_r(*best)?;
            }
            *best = val;
            *nbest = cnt;
        } else if !self.rbyval {
            host.datum_free_r(val)?;
        }
        Ok(())
    }

    fn drain_weighted(&self, host: &mut impl GenSortHost) -> Result<(), SiftError> {
        let mut cur = u32::MAX;
        let mut val = 0u64;
        let mut best = 0u64;
        let mut cnt = 0i64;
        let mut nbest = 0i64;
        while let Some(sid) = host.bsort_next_slot()? {
            let (c, v) = host.slot_weighted_pair()?;
            host.check_interrupts()?;
            if sid != cur {
                if cur != u32::MAX {
                    self.mode_update_best(host, val, cnt, &mut best, &mut nbest)?;
                    host.keep_datum_result(cur, best, false)?;
                    if !self.rbyval {
                        host.datum_free_r(best)?;
                    }
                    val = 0;
                    best = 0;
                    cnt = 0;
                    nbest = 0;
                }
                cur = sid;
            }
            let eq = cnt > 0 && host.datum_eq(val, v)?;
            if eq {
                cnt += c;
            } else {
                if cnt > 0 {
                    self.mode_update_best(host, val, cnt, &mut best, &mut nbest)?;
                }
                val = host.datum_copy_r(v)?;
                cnt = c;
            }
        }
        if cur != u32::MAX {
            self.mode_update_best(host, val, cnt, &mut best, &mut nbest)?;
            host.keep_datum_result(cur, best, false)?;
            if !self.rbyval {
                host.datum_free_r(best)?;
            }
        }
        Ok(())
    }

    fn drain_pct_disc(&self, host: &mut impl GenSortHost) -> Result<(), SiftError> {
        while let Some(sid) = host.bsort_next_slot()? {
            let n = host.acc_aux(sid)?.unwrap_or(0);
            let pos = host.pct_disc_pos(self.fraction, n)?;
            host.check_interrupts()?;
            if pos > 0 {
                host.bsort_skip(pos - 1)?;
                let _ = host.bsort_next_slot()?;
            }
            let (v, isnull) = host.slot_disc_val()?;
            host.keep_datum_result(sid, v, isnull)?;
            if pos + 1 < n {
                host.bsort_skip(n - pos - 1)?;
            }
        }
        Ok(())
    }

    /// Runs the full `agg_gen_sort_drain` state machine.
    pub fn drain(&mut self, host: &mut impl GenSortHost, nsid: u32) -> Result<(), SiftError> {
        if self.raw_f8 && self.td_active {
            return self.drain_td(host, nsid);
        }
        host.bsort_finish()?;
        if self.weighted {
            return self.drain_weighted(host);
        }
        if self.raw_f8 {
            return self.drain_pct_raw(host);
        }
        if self.pct_disc {
            return self.drain_pct_disc(host);
        }
        let mut seen = 0u64;
        let mut rank = 0u64;
        let mut values = 0u64;
        let mut cur = u32::MAX;
        while let Some(sid) = host.bsort_next_slot()? {
            host.check_interrupts()?;
            host.slot_load_args()?;
            if sid != cur && cur != u32::MAX {
                host.finish_group(cur)?;
            }
            if self.distinct && host.same_input(sid == cur)? {
                continue;
            }
            if sid != cur {
                seen = 0;
                rank = 0;
                values = 0;
            }
            cur = sid;
            let sp = if self.cut_kind != SIFT_CUT_NONE && self.cut_kind != SIFT_CUT_ROWS {
                host.same_input(seen > 0)?
            } else {
                false
            };
            if !cut_keeps(
                self.cut_kind,
                i64::from(self.cut_n),
                sp,
                &mut seen,
                &mut rank,
                &mut values,
            ) {
                continue;
            }
            host.advance_current(sid)?;
        }
        if cur != u32::MAX {
            host.finish_group(cur)?;
        }
        Ok(())
    }

    /// Runs `agg_gen_sort_each`.
    pub fn each(&mut self, host: &mut impl GenSortHost) -> Result<(), SiftError> {
        if self.raw_f8 && self.td_active {
            self.raw_f8_fallback(host, None)?;
        }
        host.bsort_finish()?;
        if self.raw_f8 {
            while let Some(rec) = host.bsort_next_raw()? {
                host.check_interrupts()?;
                host.emit_each_f8(rec.sid, rec.val)?;
            }
            return Ok(());
        }
        while let Some(sid) = host.bsort_next_slot()? {
            host.check_interrupts()?;
            host.emit_each_slot(sid)?;
        }
        Ok(())
    }
}
