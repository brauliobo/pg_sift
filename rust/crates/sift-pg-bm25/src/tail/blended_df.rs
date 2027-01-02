use crate::SiftTermInfo;
use crate::dict::DictIter;
use crate::eval_abi::{CEvalLeaf, CLeafTerm, CSiftPlan, CTopTerm, CTopTerms, WIDE_MAX_MAX, eval_max_expansions};
use crate::host::{alloc_typed, check_interrupts_err, pg_alloc_res, pg_pfree};
use crate::liveness::{seg_term_live_rs, seg_term_stats_rs};
use crate::seg_abi::{CSiftSegment, SIFT_MAX_TERM_BYTES, SIFT_SEG_DIRTY, SIFT_TERM_INLINE, seg_sr_release};
use core::cmp::Ordering;

use core::ptr;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use std::collections::BinaryHeap;
/* ---- Wide blended DF & top-term selection ---- */
crate::pg_safe_fns! {
pub(crate) fn tail_wbuf_terms_rs(
    l: &CEvalLeaf,
    out: &mut [core::mem::MaybeUninit<&mut CLeafTerm>],
) -> Result<usize, SiftError> {
        let Some(tab) = l.wbuf_terms().filter(|tab| !tab.is_empty()) else {
            return Ok(0);
        };
        for (idx, e) in tab.values().enumerate() {
            let raw_t = alloc_typed::<CLeafTerm>(None, 1, true, false)?.as_mut_ptr().cast::<CLeafTerm>();
            let tlen = e.term.iter().position(|&b| b == 0).unwrap_or(SIFT_MAX_TERM_BYTES);
            let raw_s = pg_alloc_res(None, tlen + 1, false, false)?;
            let buf = sift_pg_base::guard::opt_slice_mut(raw_s.as_mut_ptr().cast::<u8>(), tlen + 1);
            buf[..tlen].copy_from_slice(&e.term[..tlen]);
            buf[tlen] = 0;
            let lt = &mut *raw_t;
            lt.term = buf.as_mut_ptr().cast();
            lt.len = tlen as i32;
            lt.info.df = e.df;
            lt.info.ldf = e.df;
            out[idx].write(lt);
        }
        Ok(tab.len())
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
        (self.ndocs * (1.0 - self.none.exp())).max(self.max_df).min(self.ndocs)
    }
}
struct TermStream<'a> {
    reader: Option<(&'a mut CSiftSegment, DictIter)>,
    wb: Vec<(Vec<u8>, f64)>,
    iwb: usize,
    more: bool,
    term: Vec<u8>,
    ldf: f64,
    info: SiftTermInfo,
}
fn stream_next(ts: &mut TermStream<'_>, l: &CEvalLeaf, hi: Option<&[u8]>) -> Result<(), SiftError> {
    ts.more = false;
    let Some((seg, it)) = ts.reader.as_mut() else {
        if ts.iwb < ts.wb.len() {
            ts.term.clear();
            ts.term.extend_from_slice(&ts.wb[ts.iwb].0);
            ts.ldf = ts.wb[ts.iwb].1;
            ts.iwb += 1;
            ts.more = true;
        }
        return Ok(());
    };
    unsafe {
        let matcher = &*l.m;

        let dirty = (seg.entry.flags & SIFT_SEG_DIRTY) != 0;
        loop {
            let Some((term, mut info)) = it.advance(seg.dict_mut(), hi, Some(matcher))? else {
                return Ok(());
            };
            if !matcher.matches(term)? {
                continue;
            }
            if dirty && !seg_term_live_rs(seg, &info)? {
                continue;
            }
            seg_term_stats_rs(seg, &mut info)?;
            ts.term.clear();
            ts.term.extend_from_slice(term);
            ts.info = info;
            ts.ldf = f64::from(info.ldf);
            ts.more = true;
            return Ok(());
        }
    }
}
pub(crate) fn tail_wide_blended_df_rs(
    p: &mut CSiftPlan,
    l: &mut CEvalLeaf,
    tt_opt: Option<&mut CTopTerms>,
    nterms_out: Option<&mut u64>,
) -> Result<f64, SiftError> {
    let ns = p.segments.len();
    let mut acc = WideAcc { ndocs: p.stats.ndocs, max_df: 0.0, none: 0.0, first: 0.0, n: 0, saturated: false };
    let mut heap_top: BinaryHeap<TopItem> = BinaryHeap::new();
    let top_cap = tt_opt.as_ref().map_or(0, |t| t.e.max(0) as usize);
    unsafe {
        let (lo, hi) = (*l.m).bounds();
        let mut streams = Vec::with_capacity(ns + 1);
        for seg in p.segments.iter_mut() {
            let it = seg.dict_mut().iter(Some(lo))?;
            streams.push(TermStream {
                reader: Some((seg, it)),
                wb: Vec::new(),
                iwb: 0,
                more: false,
                term: Vec::new(),
                ldf: 0.0,
                info: FromZeros::new_zeroed(),
            });
        }
        let mut wb_terms: Vec<(Vec<u8>, f64)> = Vec::new();
        if let Some(tab) = l.wbuf_terms() {
            for e in tab.values() {
                let tlen = e.term.iter().position(|&b| b == 0).unwrap_or(SIFT_MAX_TERM_BYTES);
                wb_terms.push((e.term[..tlen].to_vec(), f64::from(e.df)));
            }
            sift_host::sort::sort_by(&mut wb_terms[..], &mut |a, b| a.0.cmp(&b.0));
        }
        streams.push(TermStream {
            reader: None,
            wb: wb_terms,
            iwb: 0,
            more: false,
            term: Vec::new(),
            ldf: 0.0,
            info: FromZeros::new_zeroed(),
        });
        let mcxt = p.mcxt.as_ref();
        let all_mb = sift_pg_base::guard::opt_slice_mut(l.all_mb, ns);
        let tail_mb = sift_pg_base::guard::opt_slice_mut(l.tail_mb, ns);
        let res = (|| -> Result<(), SiftError> {
            for ts in &mut streams {
                stream_next(ts, l, hi)?;
            }
            let mut steps = 0u32;
            loop {
                steps = steps.wrapping_add(1);
                if (steps & 1023) == 0 {
                    check_interrupts_err()?;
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
                let mut cur_info: Vec<SiftTermInfo> = vec![FromZeros::new_zeroed(); ns];
                for (i, ts) in streams.iter_mut().enumerate() {
                    if ts.more && ts.term == cur_term {
                        df += ts.ldf;
                        if i < ns && ts.ldf > 0.0 {
                            present.push(i);
                            cur_info[i] = ts.info;
                            if (cur_info[i].flags & SIFT_TERM_INLINE) != 0 && cur_info[i].pos_len > 0 {
                                let pbuf = pg_alloc_res(mcxt, cur_info[i].pos_len as usize, false, false)?
                                    .as_mut_ptr()
                                    .cast::<u8>();
                                sift_pg_base::guard::copy_opt(
                                    cur_info[i].inline_pos,
                                    pbuf,
                                    cur_info[i].pos_len as usize,
                                );
                                cur_info[i].inline_pos = pbuf;
                            }
                        }
                        stream_next(ts, l, hi)?;
                    }
                }
                if df > 0.0 {
                    if top_cap > 0 && !present.is_empty() {
                        let mut mb = 0u8;
                        for &s in &present {
                            mb = mb.max(cur_info[s].max_bound);
                            all_mb[s] = all_mb[s].max(cur_info[s].max_bound);
                        }
                        if heap_top.len() < top_cap {
                            heap_top.push(TopItem { term: cur_term, mb, ldf: df, info: cur_info });
                        } else if let Some(worst) = heap_top.peek()
                            && top_beats(mb, df, &cur_term, worst)
                        {
                            if let Some(evicted) = heap_top.pop() {
                                for (s, inf) in evicted.info.iter().enumerate() {
                                    if inf.ldf > 0 {
                                        tail_mb[s] = tail_mb[s].max(inf.max_bound);
                                    }
                                }
                            }
                            heap_top.push(TopItem { term: cur_term, mb, ldf: df, info: cur_info });
                        } else {
                            for &s in &present {
                                tail_mb[s] = tail_mb[s].max(cur_info[s].max_bound);
                            }
                        }
                    }
                    acc.add(df);
                }
            }
            Ok(())
        })();
        for (seg, _) in streams.into_iter().filter_map(|ts| ts.reader) {
            seg_sr_release(&mut seg.sr);
        }
        res?;
        if let Some(tt) = tt_opt {
            let items: Vec<TopItem> = heap_top.into_vec();
            tt.n = items.len() as i32;
            let dst = sift_pg_base::guard::opt_slice_mut(tt.t, items.len());
            for (slot, item) in dst.iter_mut().zip(items) {
                let raw_t = pg_alloc_res(mcxt, item.term.len().max(1), false, false)?.as_mut_ptr().cast::<u8>();
                let raw_i =
                    alloc_typed::<SiftTermInfo>(mcxt, ns.max(1), false, false)?.as_mut_ptr().cast::<SiftTermInfo>();
                sift_pg_base::guard::copy_opt(item.term.as_ptr(), raw_t, item.term.len());
                sift_pg_base::guard::copy_opt(item.info.as_ptr(), raw_i, ns);
                *slot = CTopTerm {
                    term: raw_t.cast(),
                    len: item.term.len() as i32,
                    mb: item.mb,
                    ldf: item.ldf,
                    info: raw_i,
                };
            }
        }
    }
    if let Some(nt) = nterms_out {
        *nt = acc.n;
    }
    Ok(acc.result())
}
crate::pg_safe_fns! {
pub(crate) fn tail_weigh_top_rs(
    p: &mut CSiftPlan,
    l: &mut CEvalLeaf,
    tt: &mut CTopTerms,
    nterms: Option<&mut u64>,
) -> Result<f64, SiftError> {
        tt.e = eval_max_expansions().clamp(1, WIDE_MAX_MAX);
        tt.n = 0;
        tt.t = alloc_typed::<CTopTerm>(None, tt.e as usize, true, false)?.as_mut_ptr().cast::<CTopTerm>();
        let ns = p.segments.len().max(1);
        l.tail_mb = pg_alloc_res(p.mcxt.as_ref(), ns, true, false)?.as_mut_ptr().cast();
        l.all_mb = pg_alloc_res(p.mcxt.as_ref(), ns, true, false)?.as_mut_ptr().cast();
        tail_wide_blended_df_rs(p, l, Some(tt), nterms)
    }
}
pub(crate) fn tail_top_install_rs(
    p: &CSiftPlan,
    l: &mut CEvalLeaf,
    tt: &mut CTopTerms,
    w: f32,
) -> Result<(), SiftError> {
    unsafe {
        let nt = tt.n.max(0) as usize;
        let items = sift_pg_base::guard::opt_slice_mut(tt.t, nt);
        sift_host::sort::sort_by(&mut items[..], &mut |a, b| {
            let sa = sift_pg_base::guard::opt_slice(a.term.cast::<u8>(), a.len.max(0) as usize);
            let sb = sift_pg_base::guard::opt_slice(b.term.cast::<u8>(), b.len.max(0) as usize);
            sa.cmp(sb)
        });
        let nsegs = p.segments.len();
        let nterms_sl = sift_pg_base::guard::opt_slice_mut(l.nterms, nsegs);
        let terms_sl = sift_pg_base::guard::opt_slice_mut(l.terms, nsegs);
        for s in 0..nsegs {
            let n = items.iter().filter(|it| sift_pg_base::guard::opt_slice(it.info, nsegs)[s].ldf > 0).count();
            nterms_sl[s] = n as i32;
            if n == 0 {
                terms_sl[s] = ptr::null_mut();
                continue;
            }
            let dst = alloc_typed::<CLeafTerm>(p.mcxt.as_ref(), n, true, false)?.as_mut_ptr().cast::<CLeafTerm>();
            terms_sl[s] = dst;
            let dst_sl = sift_pg_base::guard::opt_slice_mut(dst, n);
            let mut idx = 0usize;
            for it in items.iter() {
                let inf = sift_pg_base::guard::opt_slice(it.info, nsegs)[s];
                if inf.ldf == 0 {
                    continue;
                }
                let tbuf =
                    pg_alloc_res(p.mcxt.as_ref(), (it.len as usize).max(1), false, false)?.as_mut_ptr().cast::<u8>();
                sift_pg_base::guard::copy_opt(it.term.cast::<u8>(), tbuf, it.len.max(0) as usize);
                let slot = &mut dst_sl[idx];
                slot.term = tbuf.cast();
                slot.len = it.len;
                slot.info = inf;
                slot.w = w;
                idx += 1;
            }
        }
        for it in items.iter() {
            pg_pfree(it.info);
            pg_pfree(it.term);
        }
        pg_pfree(tt.t);
    }
    Ok(())
}
