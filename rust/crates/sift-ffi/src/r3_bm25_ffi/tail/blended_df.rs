//! Blended DF dictionary merging and deferred top-term selection for wide leaves.

use crate::r3_bm25_ffi::status::status_ok;
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use std::collections::BinaryHeap;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::flip1_bm25::SiftTermInfo;

use crate::r3_bm25_ffi::eval_abi::{
    CEvalLeaf, CLeafTerm, CSiftPlan, CTopTerm, CTopTerms, CWbufTermEnt, WIDE_TOP_MAX,
    r3_eval_dict_iter_close, r3_eval_dict_iter_next_skipping, r3_eval_matcher_bounds,
    r3_eval_matcher_match, r3_eval_matcher_skips, r3_eval_max_expansions, r3_eval_mtab_count,
    r3_eval_mtab_dump,
};
use crate::r3_bm25_ffi::host::{check_interrupts, r3_host_alloc, r3_host_pfree};
use crate::r3_bm25_ffi::liveness::{seg_term_stats_rs, sift_rs_r3_seg_term_live};
use crate::r3_bm25_ffi::seg_abi::{
    CSiftSegment, SIFT_MAX_TERM_BYTES, SIFT_SEG_DIRTY, SIFT_TERM_INLINE, r3_seg_dict_iter_new,
    r3_seg_sr_release,
};

/* ---- Wide blended DF & top-term selection ---- */

pub(crate) unsafe fn tail_wbuf_terms_rs(
    l: &CEvalLeaf,
    out: *mut *mut CLeafTerm,
    err: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    if l.mtab.is_null() {
        return Ok(0);
    }
    // SAFETY: `l.mtab` is valid HTAB; `out` has room for `count` pointers.
    unsafe {
        let count = r3_eval_mtab_count(l.mtab).max(0) as usize;
        if count == 0 {
            return Ok(0);
        }
        let mut ents = vec![core::mem::zeroed::<CWbufTermEnt>(); count];
        let got = r3_eval_mtab_dump(l.mtab, ents.as_mut_ptr(), count as c_int) as usize;
        for (idx, e) in ents.iter().take(got).enumerate() {
            let mut raw_t: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(
                ptr::null_mut(),
                size_of::<CLeafTerm>(),
                true,
                false,
                &raw mut raw_t,
                err,
            ))?;
            let tlen = e
                .term
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(SIFT_MAX_TERM_BYTES);
            let mut raw_s: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(
                ptr::null_mut(),
                tlen + 1,
                false,
                false,
                &raw mut raw_s,
                err,
            ))?;
            ptr::copy_nonoverlapping(e.term.as_ptr(), raw_s.cast(), tlen);
            *raw_s.cast::<u8>().add(tlen) = 0;
            let lt = &mut *raw_t.cast::<CLeafTerm>();
            lt.term = raw_s.cast();
            lt.len = tlen as c_int;
            lt.info.df = e.df;
            lt.info.ldf = e.df;
            *out.add(idx) = lt;
        }
        Ok(got as c_int)
    }
}

struct TopItem {
    term: Vec<u8>,
    mb: u8,
    ldf: f64,
    info: Vec<SiftTermInfo>,
}

fn top_beats(mb: u8, ldf: f64, term: &[u8], other: &TopItem) -> bool {
    if mb != other.mb {
        return mb > other.mb;
    }
    if ldf != other.ldf {
        return ldf > other.ldf;
    }
    term < other.term.as_slice()
}

impl PartialEq for TopItem {
    fn eq(&self, other: &Self) -> bool {
        self.mb == other.mb && self.ldf == other.ldf && self.term == other.term
    }
}
impl Eq for TopItem {}
impl Ord for TopItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap of best terms: worst term sits on top of BinaryHeap.
        if top_beats(self.mb, self.ldf, &self.term, other) {
            Ordering::Less
        } else if top_beats(other.mb, other.ldf, &other.term, self) {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    }
}
impl PartialOrd for TopItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct WideAcc {
    ndocs: f64,
    max_df: f64,
    none: f64,
    first: f64,
    n: u64,
    saturated: bool,
}

impl WideAcc {
    fn add(&mut self, df: f64) {
        if self.n == 0 {
            self.first = df;
        }
        self.n += 1;
        if self.ndocs <= 0.0 || self.saturated {
            return;
        }
        if df >= self.ndocs {
            self.saturated = true;
        } else {
            self.max_df = self.max_df.max(df);
            self.none += (1.0 - df / self.ndocs).ln();
        }
    }
    fn result(&self) -> f64 {
        if self.n == 1 {
            return self.first;
        }
        if self.ndocs <= 0.0 {
            return 0.0;
        }
        if self.saturated {
            return self.ndocs;
        }
        (self.ndocs * (1.0 - self.none.exp()))
            .max(self.max_df)
            .min(self.ndocs)
    }
}

struct TermStream {
    seg: *mut CSiftSegment,
    it: *mut c_void,
    wb: Vec<(Vec<u8>, f64)>,
    iwb: usize,
    more: bool,
    term: Vec<u8>,
    ldf: f64,
    info: SiftTermInfo,
}

unsafe fn stream_next(
    ts: &mut TermStream,
    l: &CEvalLeaf,
    hi: *const u8,
    hilen: c_int,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    ts.more = false;
    if ts.seg.is_null() {
        if ts.iwb < ts.wb.len() {
            ts.term.clear();
            ts.term.extend_from_slice(&ts.wb[ts.iwb].0);
            ts.ldf = ts.wb[ts.iwb].1;
            ts.iwb += 1;
            ts.more = true;
        }
        return Ok(());
    }
    // SAFETY: `ts.seg`, `ts.it`, and `l.m` are valid.
    unsafe {
        let skipper = if r3_eval_matcher_skips(l.m) {
            l.m
        } else {
            ptr::null_mut()
        };
        let dirty = ((*ts.seg).entry.flags & SIFT_SEG_DIRTY) != 0;
        loop {
            let mut tptr: *const u8 = ptr::null();
            let mut tlen = 0;
            let mut info = core::mem::zeroed::<SiftTermInfo>();
            let mut ok = false;
            status_ok(r3_eval_dict_iter_next_skipping(
                ts.it,
                hi,
                hilen,
                skipper,
                &raw mut tptr,
                &raw mut tlen,
                &raw mut info,
                &raw mut ok,
                err,
            ))?;
            if !ok {
                return Ok(());
            }
            let mut matched = false;
            status_ok(r3_eval_matcher_match(
                l.m,
                tptr,
                tlen,
                &raw mut matched,
                err,
            ))?;
            if !matched {
                continue;
            }
            if dirty {
                let mut live = false;
                status_ok(sift_rs_r3_seg_term_live(
                    ts.seg,
                    &raw const info,
                    &raw mut live,
                    err,
                ))?;
                if !live {
                    continue;
                }
            }
            seg_term_stats_rs(&mut *ts.seg, &mut info, err)?;
            ts.term.clear();
            ts.term
                .extend_from_slice(slice::from_raw_parts(tptr, tlen as usize));
            ts.info = info;
            ts.ldf = f64::from(info.ldf);
            ts.more = true;
            return Ok(());
        }
    }
}

pub(crate) unsafe fn tail_wide_blended_df_rs(
    p: &CSiftPlan,
    l: &mut CEvalLeaf,
    tt_opt: Option<&mut CTopTerms>,
    nterms_out: Option<&mut u64>,
    err: *mut SiftErrBuf,
) -> Result<f64, SiftStatus> {
    let ns = p.nsegs as usize;
    let mut acc = WideAcc {
        ndocs: p.stats.ndocs,
        max_df: 0.0,
        none: 0.0,
        first: 0.0,
        n: 0,
        saturated: false,
    };
    let mut heap_top: BinaryHeap<TopItem> = BinaryHeap::new();
    let top_cap = tt_opt.as_ref().map_or(0, |t| t.e.max(0) as usize);
    // SAFETY: `p.seg[0..ns]` and `l` are valid.
    unsafe {
        let mut lo: *const u8 = ptr::null();
        let mut hi: *const u8 = ptr::null();
        let mut lolen = 0;
        let mut hilen = 0;
        r3_eval_matcher_bounds(
            l.m,
            &raw mut lo,
            &raw mut lolen,
            &raw mut hi,
            &raw mut hilen,
        );
        let mut streams: Vec<TermStream> = Vec::with_capacity(ns + 1);
        for s in 0..ns {
            let seg = *p.seg.add(s);
            let mut it: *mut c_void = ptr::null_mut();
            let st = r3_seg_dict_iter_new(
                (*seg).dict,
                lo,
                lolen,
                crate::r3_bm25_ffi::host::r3_host_mcxt_current(),
                &raw mut it,
                err,
            );
            if st != SiftStatus::Ok {
                for prev in &streams {
                    if !prev.it.is_null() {
                        r3_eval_dict_iter_close(prev.it);
                    }
                }
                return Err(st);
            }
            streams.push(TermStream {
                seg,
                it,
                wb: Vec::new(),
                iwb: 0,
                more: false,
                term: Vec::new(),
                ldf: 0.0,
                info: core::mem::zeroed(),
            });
        }
        let mut wb_terms: Vec<(Vec<u8>, f64)> = Vec::new();
        if !l.mtab.is_null() {
            let cnt = r3_eval_mtab_count(l.mtab).max(0) as usize;
            if cnt > 0 {
                let mut ents = vec![core::mem::zeroed::<CWbufTermEnt>(); cnt];
                let got = r3_eval_mtab_dump(l.mtab, ents.as_mut_ptr(), cnt as c_int) as usize;
                for e in &ents[..got] {
                    let tlen = e
                        .term
                        .iter()
                        .position(|&b| b == 0)
                        .unwrap_or(SIFT_MAX_TERM_BYTES);
                    wb_terms.push((e.term[..tlen].to_vec(), f64::from(e.df)));
                }
                wb_terms.sort_by(|a, b| a.0.cmp(&b.0));
            }
        }
        streams.push(TermStream {
            seg: ptr::null_mut(),
            it: ptr::null_mut(),
            wb: wb_terms,
            iwb: 0,
            more: false,
            term: Vec::new(),
            ldf: 0.0,
            info: core::mem::zeroed(),
        });

        let res = (|| -> Result<(), SiftStatus> {
            for (idx, ts) in streams.iter_mut().enumerate() {
                let (h, hl) = if idx < ns {
                    (hi, hilen)
                } else {
                    (ptr::null(), 0)
                };
                stream_next(ts, l, h, hl, err)?;
            }
            let mut steps = 0u32;
            loop {
                steps = steps.wrapping_add(1);
                if (steps & 1023) == 0 {
                    check_interrupts(err)?;
                }
                let mut min_idx: Option<usize> = None;
                for (i, ts) in streams.iter().enumerate() {
                    if !ts.more {
                        continue;
                    }
                    if min_idx.is_none_or(|mi| ts.term < streams[mi].term) {
                        min_idx = Some(i);
                    }
                }
                let Some(mi) = min_idx else { break };
                let cur_term = streams[mi].term.clone();
                let mut df = 0.0f64;
                let mut present: Vec<usize> = Vec::new();
                let mut cur_info: Vec<SiftTermInfo> = vec![core::mem::zeroed(); ns];
                for (i, ts) in streams.iter_mut().enumerate() {
                    if ts.more && ts.term == cur_term {
                        df += ts.ldf;
                        if i < ns && ts.ldf > 0.0 {
                            present.push(i);
                            cur_info[i] = ts.info;
                            if (cur_info[i].flags & SIFT_TERM_INLINE) != 0
                                && cur_info[i].pos_len > 0
                            {
                                let mut pbuf: *mut c_void = ptr::null_mut();
                                status_ok(r3_host_alloc(
                                    p.mcxt,
                                    cur_info[i].pos_len as usize,
                                    false,
                                    false,
                                    &raw mut pbuf,
                                    err,
                                ))?;
                                ptr::copy_nonoverlapping(
                                    cur_info[i].inline_pos,
                                    pbuf.cast(),
                                    cur_info[i].pos_len as usize,
                                );
                                cur_info[i].inline_pos = pbuf.cast();
                            }
                        }
                        let (h, hl) = if i < ns {
                            (hi, hilen)
                        } else {
                            (ptr::null(), 0)
                        };
                        stream_next(ts, l, h, hl, err)?;
                    }
                }
                if df > 0.0 {
                    if top_cap > 0 && !present.is_empty() {
                        let mut mb = 0u8;
                        for &s in &present {
                            mb = mb.max(cur_info[s].max_bound);
                            let slot = l.all_mb.add(s);
                            *slot = (*slot).max(cur_info[s].max_bound);
                        }
                        if heap_top.len() < top_cap {
                            heap_top.push(TopItem {
                                term: cur_term,
                                mb,
                                ldf: df,
                                info: cur_info,
                            });
                        } else if let Some(worst) = heap_top.peek()
                            && top_beats(mb, df, &cur_term, worst)
                        {
                            if let Some(evicted) = heap_top.pop() {
                                for (s, inf) in evicted.info.iter().enumerate() {
                                    if inf.ldf > 0 {
                                        let slot = l.tail_mb.add(s);
                                        *slot = (*slot).max(inf.max_bound);
                                    }
                                }
                            }
                            heap_top.push(TopItem {
                                term: cur_term,
                                mb,
                                ldf: df,
                                info: cur_info,
                            });
                        } else {
                            for &s in &present {
                                let slot = l.tail_mb.add(s);
                                *slot = (*slot).max(cur_info[s].max_bound);
                            }
                        }
                    }
                    acc.add(df);
                }
            }
            Ok(())
        })();
        for (s, st_item) in streams.iter().enumerate().take(ns) {
            r3_eval_dict_iter_close(st_item.it);
            r3_seg_sr_release(&raw mut (*(*p.seg.add(s))).sr);
        }
        res?;
        if let Some(tt) = tt_opt {
            let items: Vec<TopItem> = heap_top.into_vec();
            tt.n = items.len() as c_int;
            for (idx, item) in items.into_iter().enumerate() {
                let mut raw_t: *mut c_void = ptr::null_mut();
                status_ok(r3_host_alloc(
                    p.mcxt,
                    item.term.len().max(1),
                    false,
                    false,
                    &raw mut raw_t,
                    err,
                ))?;
                ptr::copy_nonoverlapping(item.term.as_ptr(), raw_t.cast(), item.term.len());
                let raw_i = crate::r3_bm25_ffi::host::host_alloc_typed::<SiftTermInfo>(
                    p.mcxt,
                    ns.max(1),
                    false,
                    false,
                    err,
                )?;
                ptr::copy_nonoverlapping(item.info.as_ptr(), raw_i, ns);
                *tt.t.add(idx) = CTopTerm {
                    term: raw_t.cast(),
                    len: item.term.len() as c_int,
                    mb: item.mb,
                    ldf: item.ldf,
                    info: raw_i.cast(),
                };
            }
        }
        if let Some(nt) = nterms_out {
            *nt = acc.n;
        }
        Ok(acc.result())
    }
}

pub(crate) unsafe fn tail_weigh_top_rs(
    p: &CSiftPlan,
    l: &mut CEvalLeaf,
    tt: &mut CTopTerms,
    nterms: Option<&mut u64>,
    err: *mut SiftErrBuf,
) -> Result<f64, SiftStatus> {
    // SAFETY: allocates top-term arrays and calls `tail_wide_blended_df_rs`.
    unsafe {
        tt.e = r3_eval_max_expansions().clamp(1, WIDE_TOP_MAX);
        tt.n = 0;
        let mut raw_t: *mut c_void = ptr::null_mut();
        status_ok(r3_host_alloc(
            ptr::null_mut(),
            (tt.e as usize) * size_of::<CTopTerm>(),
            true,
            false,
            &raw mut raw_t,
            err,
        ))?;
        tt.t = raw_t.cast();
        let ns = p.nsegs.max(1) as usize;
        let mut raw_tm: *mut c_void = ptr::null_mut();
        status_ok(r3_host_alloc(p.mcxt, ns, true, false, &raw mut raw_tm, err))?;
        l.tail_mb = raw_tm.cast();
        let mut raw_am: *mut c_void = ptr::null_mut();
        status_ok(r3_host_alloc(p.mcxt, ns, true, false, &raw mut raw_am, err))?;
        l.all_mb = raw_am.cast();
        tail_wide_blended_df_rs(p, l, Some(tt), nterms, err)
    }
}

pub(crate) unsafe fn tail_top_install_rs(
    p: &CSiftPlan,
    l: &mut CEvalLeaf,
    tt: &mut CTopTerms,
    w: f32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `tt.t[0..tt.n]` is valid.
    unsafe {
        let nt = tt.n.max(0) as usize;
        let items = slice::from_raw_parts_mut(tt.t, nt);
        items.sort_by(|a, b| {
            let sa = slice::from_raw_parts(a.term.cast::<u8>(), a.len as usize);
            let sb = slice::from_raw_parts(b.term.cast::<u8>(), b.len as usize);
            sa.cmp(sb)
        });
        for s in 0..(p.nsegs as usize) {
            let n = items.iter().filter(|it| (*it.info.add(s)).ldf > 0).count();
            *l.nterms.add(s) = n as c_int;
            if n == 0 {
                *l.terms.add(s) = ptr::null_mut();
                continue;
            }
            let mut raw_lt: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(
                p.mcxt,
                n * size_of::<CLeafTerm>(),
                true,
                false,
                &raw mut raw_lt,
                err,
            ))?;
            let dst = raw_lt.cast::<CLeafTerm>();
            *l.terms.add(s) = dst;
            let mut idx = 0usize;
            for it in items.iter() {
                let inf = *it.info.add(s);
                if inf.ldf == 0 {
                    continue;
                }
                let mut tbuf: *mut c_void = ptr::null_mut();
                status_ok(r3_host_alloc(
                    p.mcxt,
                    (it.len as usize).max(1),
                    false,
                    false,
                    &raw mut tbuf,
                    err,
                ))?;
                ptr::copy_nonoverlapping(it.term.cast::<u8>(), tbuf.cast(), it.len as usize);
                let slot = &mut *dst.add(idx);
                slot.term = tbuf.cast();
                slot.len = it.len;
                slot.info = inf;
                slot.w = w;
                idx += 1;
            }
        }
        for it in items.iter() {
            r3_host_pfree(it.info.cast());
            r3_host_pfree(it.term.cast());
        }
        r3_host_pfree(tt.t.cast());
    }
    Ok(())
}
