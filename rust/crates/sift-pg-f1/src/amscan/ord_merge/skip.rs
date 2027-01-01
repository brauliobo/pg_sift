use super::step::str_order;
use super::{Cur, MergeHead, OrdMerge, OrdPend};
use crate::amscan::{
    SIFT_CGORD_STR_MAX, SIFT_GORD_CHECK, SIFT_GORD_EXACT, SIFT_GORD_UNKNOWN, gdead_stat_add, noskip_enabled,
};
use crate::c::sift_host_limit_get;
use crate::scan::gorder::sift_rs_col_gorder_before;
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::PgVec;
const GORD_PEND_MAX: i64 = 1 << 20;
const GORD_SKIP_LEFT: i64 = 32;
const GORD_SKIP_PASSES: c_int = 3;
const GORD_TEXT_SKIP_MIN: u32 = 2048;
impl Cur {
    fn group_load(&mut self, h: &MergeHead) -> Result<bool, SiftError> {
        while self.gnext < self.ngrp {
            let gi = if h.desc { self.ngrp - 1 - self.gnext } else { self.gnext };
            let (gval, vs, ve, ns, ne) = h.group_at(self.src, gi)?;
            self.gval = gval;
            self.ns = ns;
            self.ne = ne;
            self.gnext += 1;
            self.pos = vs;
            self.end = ve;
            self.gnull = false;
            if ve > vs || ne > ns {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(super) fn group_next(&mut self, h: &MergeHead) -> Result<(), SiftError> {
        loop {
            if self.pos < self.end {
                let p = self.pos;
                self.pos += 1;
                let (_, a) = self.at(h, p)?;
                self.have = true;
                self.cls = 1;
                self.k = self.gval;
                self.tid = a;
                return Ok(());
            }
            if !self.gnull && self.ne > self.ns {
                self.gnull = true;
                self.pos = self.ns;
                self.end = self.ne;
                continue;
            }
            if !self.group_load(h)? {
                self.have = false;
                self.region = 2;
                return Ok(());
            }
        }
    }
    /// The `ord`-th group in the order of the scan.
    fn group_ord(&self, h: &MergeHead, ord: u32) -> Result<(i64, u32, u32, u32, u32), SiftError> {
        h.group_at(self.src, if h.desc { self.ngrp - 1 - ord } else { ord })
    }
    /// The entries and the groups of the scan before the group of value `v`.
    fn before_group(&self, h: &MergeHead, v: i64) -> Result<(u32, u32), SiftError> {
        let idx = sift_host::sort::try_partition_point_usize_err::<SiftError>(0, self.ngrp as usize, |mid| {
            let (grp, ..) = h.group_at(self.src, mid as u32)?;
            Ok(if h.desc { grp <= v } else { grp < v })
        })? as u32;
        let prefix = if idx >= self.ngrp {
            self.entries
        } else {
            let (_, vs, _, ns, _) = h.group_at(self.src, idx)?;
            vs + (ns - self.values)
        };
        let groups = if h.desc { self.ngrp - idx } else { idx };
        Ok((if h.desc { self.entries - prefix } else { prefix }, groups))
    }
    /// The entries of the window before the string `s`.
    fn before_str(&self, h: &MergeHead, s: &[u8]) -> Result<u32, SiftError> {
        let rank = h.rank(self.src, s.as_ptr().cast(), s.len() as u32, h.desc)?;
        let pos = h.seek(self.src, self.vs, self.ve, i64::from(rank), false, ptr::null_mut())?;
        Ok(if h.desc { self.ve - pos } else { pos - self.vs })
    }
    fn nth_str<'a>(&mut self, h: &'a MergeHead, m: u32) -> Result<&'a [u8], SiftError> {
        let p = if h.desc { self.ve - 1 - m } else { self.vs + m };
        let (key, _) = self.at(h, p)?;
        h.string(self.src, key)
    }
}
impl OrdMerge<'_> {
    fn push_pending(&mut self, tid: u64, key: i64, cur: usize, check: bool) -> Result<(), SiftError> {
        if self.pend.capacity() == 0 {
            self.pend.reserve(1024)?;
        }
        self.pend.push(OrdPend { tid, key, check, cur })
    }
    fn group_skip(&mut self, k: u32) -> Result<u32, SiftError> {
        let ncur = self.ncur;
        if self.cur[..ncur].iter().any(|c| !c.gm || c.gskip != 0) {
            return Ok(0);
        }
        if !self.pend.is_empty() || self.cur[0].ngrp == 0 {
            return Ok(0);
        }
        // SAFETY: the name is a static string.
        let pend_max = unsafe { sift_host_limit_get(c"skip_pending".as_ptr(), GORD_PEND_MAX) } as u32;
        let (h, cur) = (&self.h, &self.cur[..ncur]);
        let lo = sift_host::sort::try_partition_point_u64_err::<SiftError>(1, u64::from(cur[0].ngrp), |mid| {
            let (grp, ..) = cur[0].group_ord(h, mid as u32)?;
            let mut n = 0u32;
            for c in cur {
                n = n.saturating_add(c.before_group(h, grp)?.0);
            }
            Ok(n <= k)
        })? as u32
            - 1;
        if lo == 0 {
            return Ok(0);
        }
        let v = cur[0].group_ord(h, lo)?.0;
        let take: Vec<u32> = cur.iter().map(|c| Ok(c.before_group(h, v)?.1)).collect::<Result<_, SiftError>>()?;
        let mut addr = PgVec::<u64>::new_in(self.cxt);
        let mut states = PgVec::<c_int>::new_in(self.cxt);
        let mut total = 0u32;
        for (i, &groups) in take.iter().enumerate() {
            for n in 0..groups {
                let (grp, vs, ve, ns, ne) = self.cur[i].group_ord(&self.h, n)?;
                let m = (ve - vs) + (ne - ns);
                if m > pend_max {
                    break;
                }
                addr.resize(m as usize, 0)?;
                states.resize(m as usize, 0)?;
                let mut stuck = false;
                for e in 0..m {
                    let p = if e < ve - vs { vs + e } else { ns + (e - (ve - vs)) };
                    let (h, c) = (&mut self.h, &mut self.cur[i]);
                    let (_, a) = c.at(h, p)?;
                    let ex = h.exact(c.src, a)?;
                    addr[e as usize] = a;
                    states[e as usize] = ex;
                    stuck = ex == SIFT_GORD_UNKNOWN || (ex == SIFT_GORD_CHECK && self.pend.len() as u32 + m > pend_max);
                    if stuck {
                        break;
                    }
                }
                if stuck {
                    break;
                }
                for e in 0..m as usize {
                    if states[e] == SIFT_GORD_EXACT {
                        total += 1;
                    } else if states[e] == SIFT_GORD_CHECK {
                        self.push_pending(addr[e], grp, i, true)?;
                    }
                }
                self.cur[i].gskip = n + 1;
            }
        }
        Ok(total)
    }
    fn seek_far(&mut self) -> Result<(), SiftError> {
        let h = &self.h;
        for c in self.cur[..self.ncur].iter_mut().filter(|c| c.lazy) {
            c.lazy = false;
            let out = h.seek(c.src, c.vs, c.ve, h.far, !h.desc, ptr::null_mut())?;
            if h.desc {
                c.vs = out;
            } else {
                c.ve = out;
            }
        }
        Ok(())
    }
    /// Whether at most `k` entries come before `v`, and how many of each cursor certainly do.
    fn skip_count(&self, v: i64, k: u32, mut clo: Option<&mut [u32]>) -> Result<bool, SiftError> {
        let mut total = 0u64;
        for (i, c) in self.cur[..self.ncur].iter().enumerate() {
            let (mut lo, mut hi, mut ok) = (0u32, 0u32, false);
            // SAFETY: the memo is the buffer of this cursor.
            unsafe {
                host_result!(sift_rs_col_gorder_before(
                    self.h.src(),
                    c.src,
                    self.h.leaf,
                    c.vs,
                    c.ve,
                    v,
                    self.h.desc,
                    &mut lo,
                    &mut hi,
                    c.buf_raw(),
                    &mut ok
                ))?;
            }
            if !ok {
                (lo, hi) = (0, c.ve - c.vs);
            }
            total += u64::from(hi);
            if let Some(clo) = clo.as_deref_mut() {
                clo[i] = lo;
            }
        }
        Ok(total <= u64::from(k))
    }
    fn text_cut(&self, s: &[u8], k: u32, clo: &mut [u32]) -> Result<bool, SiftError> {
        let mut total = 0u64;
        for (c, out) in self.cur[..self.ncur].iter().zip(clo) {
            *out = c.before_str(&self.h, s)?;
            total += u64::from(*out);
        }
        Ok(total <= u64::from(k))
    }
    fn text_skip(&mut self, k: u32, clo: &mut [u32], rounds: c_int, resume: bool) -> Result<bool, SiftError> {
        const FRAC: [f64; 3] = [0.9, 0.5, 0.2];
        let ncur = self.ncur;
        if !resume {
            clo.fill(0);
        }
        let mut cand = vec![0u8; ncur * SIFT_CGORD_STR_MAX];
        let mut clen = vec![0usize; ncur];
        let mut ord = vec![0usize; ncur];
        let mut tmp = vec![0u32; ncur];
        let mut total: u32 = clo.iter().sum();
        let mut f = 0usize;
        for _ in 0..rounds {
            if f >= FRAC.len() || k.saturating_sub(total) <= 32 {
                break;
            }
            let rem: u64 = self.cur[..ncur].iter().zip(&*clo).map(|(c, &n)| u64::from(c.ve - c.vs - n)).sum();
            let mut nc = 0usize;
            for i in 0..ncur {
                if rem == 0 {
                    break;
                }
                let c = &mut self.cur[i];
                let left = u64::from(c.ve - c.vs - clo[i]);
                let q = u64::from(clo[i]) + (FRAC[f] * f64::from(k - total) * (left as f64 / rem as f64)) as u64;
                if q >= u64::from(c.ve - c.vs) {
                    continue;
                }
                let s = c.nth_str(&self.h, q as u32)?;
                cand[nc * SIFT_CGORD_STR_MAX..][..s.len()].copy_from_slice(s);
                clen[nc] = s.len();
                ord[nc] = nc;
                nc += 1;
            }
            let text = |x: usize| &cand[x * SIFT_CGORD_STR_MAX..][..clen[x]];
            let (collid, desc) = (self.h.collid, self.h.desc);
            // The candidate furthest along the scan comes first.
            ord[..nc].sort_by(|&x, &y| {
                let o = str_order(text(x), text(y), collid);
                if desc { o } else { o.reverse() }
            });
            let mut moved = false;
            for &at in &ord[..nc] {
                if self.text_cut(text(at), k, &mut tmp)? {
                    let t: u32 = tmp.iter().sum();
                    if t > total {
                        clo.copy_from_slice(&tmp);
                        total = t;
                        moved = true;
                        break;
                    }
                }
            }
            if !moved {
                f += 1;
            }
        }
        Ok(total > 0)
    }
    fn num_skip(&self, k: u32, clo: &mut [u32]) -> Result<bool, SiftError> {
        let desc = self.h.desc;
        if !self.skip_count(if desc { i64::MAX } else { i64::MIN }, k, None)? {
            return Ok(false);
        }
        let value = |at: u64| at.wrapping_add(i64::MIN as u64) as i64;
        let lo = if desc {
            sift_host::sort::try_partition_point_u64_err::<SiftError>(0, u64::MAX, |mid| {
                Ok(!self.skip_count(value(mid), k, None)?)
            })?
        } else if self.skip_count(i64::MAX, k, None)? {
            u64::MAX
        } else {
            sift_host::sort::try_partition_point_u64_err::<SiftError>(1, u64::MAX, |mid| {
                self.skip_count(value(mid), k, None)
            })? - 1
        };
        let _ = self.skip_count(value(lo), k, Some(clo))?;
        Ok(true)
    }
    /// Takes up to `k` entries off the front without giving them, and returns how many are certainly visible. The
    /// ones the heap has to confirm are [`pending`](Self::pending).
    pub(crate) fn skip(&mut self, k: u32) -> Result<u32, SiftError> {
        if noskip_enabled()
            || self.started
            || self.ends
            || !self.in_arr.is_empty()
            || k == 0
            || self.ncur == 0
            || (self.h.collid != 0 && k < GORD_TEXT_SKIP_MIN)
        {
            return Ok(0);
        }
        if self.gm {
            return if self.h.collid == 0 { self.group_skip(k) } else { Ok(0) };
        }
        let ncur = self.ncur;
        if self.cur[..ncur].iter().any(|c| c.sk != 0 || (self.h.nulls_first && c.ne > c.ns && !self.h.bounded)) {
            return Ok(0);
        }
        self.seek_far()?;
        let mut clo = vec![0u32; ncur];
        let mut done = vec![0u32; ncur];
        // SAFETY: the name is a static string.
        let pend_max = unsafe { sift_host_limit_get(c"skip_pending".as_ptr(), GORD_PEND_MAX) } as usize;
        let (mut total, mut stuck) = (0u32, false);
        let passes = if self.h.collid != 0 { GORD_SKIP_PASSES } else { 1 };
        for pass in 0..passes {
            if stuck {
                break;
            }
            let left = i64::from(k) - i64::from(total) - self.pend.len() as i64;
            if pass > 0 && left < GORD_SKIP_LEFT {
                break;
            }
            let target = done.iter().sum::<u32>() + left as u32;
            clo.copy_from_slice(&done);
            let ok = if self.h.collid != 0 {
                self.text_skip(target, &mut clo, if pass == 0 { 8 } else { 1 }, pass > 0)?
            } else {
                self.num_skip(target, &mut clo)?
            };
            if !ok {
                break;
            }
            stuck = clo.iter().zip(&done).any(|(c, d)| c < d);
            if stuck {
                break;
            }
            for i in 0..ncur {
                let mut n = done[i];
                let target = clo[i];
                for step in n..target {
                    let (h, c) = (&mut self.h, &mut self.cur[i]);
                    let p = if h.desc { c.ve - 1 - step } else { c.vs + step };
                    let (a, kv, compact) = c.peek(h, p)?;
                    let ex = h.exact(c.src, a)?;
                    if ex == SIFT_GORD_EXACT {
                        total += 1;
                    } else if ex == SIFT_GORD_UNKNOWN || (ex == SIFT_GORD_CHECK && self.pend.len() >= pend_max) {
                        break;
                    } else if ex == SIFT_GORD_CHECK {
                        self.push_pending(a, kv, i, !compact)?;
                    }
                    n = step + 1;
                }
                stuck |= n < target;
                done[i] = n;
            }
        }
        let desc = self.h.desc;
        for (c, &d) in self.cur[..ncur].iter_mut().zip(&done) {
            if desc {
                c.ve -= d;
            } else {
                c.vs += d;
            }
            c.sk = d;
            gdead_stat_add(u64::from(d));
        }
        Ok(total)
    }
    /// The string of a pending entry of a text key.
    pub(crate) fn pending_str(&self, p: &OrdPend) -> Result<&[u8], SiftError> {
        self.h.string(self.cur[p.cur].src, p.key)
    }
    pub(crate) fn pending(&self) -> &[OrdPend] {
        &self.pend
    }
    pub(crate) fn pending_done(&mut self) {
        *self.pend = PgVec::new_in(self.cxt);
    }
}
