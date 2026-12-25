//! BM25 segment and heap verification (`sift.verify`, `sift_bm25_check`, `sift_test_wbuf_legacy_summary`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::format::{SIFT_OFFMASK_WORDS, SIFT_SEG_IMMUTABLE};
use sift_bm25::highlight::SeenBlocks;
use sift_host::SiftError;

use super::pg_op;
use super::seg_sql::{meta_ref_from_snap, open_seg_rs, seg_walk_op};
use super::wread::{wbuf_close, wbuf_next, wbuf_open, wbuf_verify};
use crate::bm25_engine::analyze::{
    RsAnalyzer, sift_analyzer_reset, sift_rs_analyzer_create, sift_rs_analyzer_drop,
};
use crate::bm25_engine::analyze_doc::{
    sift_analyzer_spare_terms, sift_rs_analyze_doc, sift_rs_analyzer_expand_prefixes,
};
use crate::bm25_engine::query_api::read_bm25_limits;
use crate::bm25_engine::{SiftAnalyzerConfig, SiftTermFreq};
use crate::flip1_bm25::walk_api::CSiftSegStats;
use crate::flip1_bm25::{SiftSegEntry, SiftTermInfo};
use crate::guard::{host_try, opt_slice};
use crate::r3_bm25_ffi::eval_abi::CSiftWbufDoc;
use crate::r3_bm25_ffi::host_ops::io_ops::{r3_host_dir_segs, r3_seg_maint_budget};
use crate::r3_bm25_ffi::host_ops::live_ops::r3_host_analyzer_cfg_from_index;
use crate::r3_bm25_ffi::host_ops::{
    r3_host_mcxt_create, r3_host_mcxt_current, r3_host_mcxt_delete, r3_host_mcxt_reset,
    r3_host_mcxt_switch, sift_bm25_host_is_utf8, sift_bm25_host_ts_open,
};
use crate::r3_bm25_ffi::liveness::sift_rs_r3_seg_page_live;
use crate::r3_bm25_ffi::livestream::sift_rs_r3_seg_stream;
use crate::r3_bm25_ffi::seg_abi::{CSiftDocChunk, CSiftSegSink, CSiftSegment};
use crate::r3_bm25_ffi::segment::{sift_rs_r3_seg_docs_next, sift_seg_close};

const SIFT_SEG_WBUF_SEALED: u8 = 3;
const SIFT_SB_PAGES: u32 = 256;
const SIFT_WBUF_SUMMARY_OFF: usize = 104;
const SIFT_WBUF_SUMMARY_MAGIC: u32 = 0x5357_4253;
const SIFT_PT_WBUFHEADER: u64 = 6;

/* ---- Verification (`sift.verify` / `sift_bm25_check`) ---- */

struct VerifyBloom {
    bits: Vec<u64>,
    mask: usize,
    seed: u64,
}

impl VerifyBloom {
    fn new(nelems: u64, budget_kb: usize) -> Self {
        let cap_bytes = (budget_kb.max(64) * 1024).min(64 * 1024 * 1024);
        let want_bits = (nelems.max(1).saturating_mul(12)).min((cap_bytes as u64) * 8);
        let words = ((want_bits + 63) / 64).max(64).next_power_of_two() as usize;
        Self {
            bits: vec![0u64; words],
            mask: words * 64 - 1,
            seed: 0x9E37_79B9_7F4A_7C15,
        }
    }
    #[inline]
    fn hashes(&self, th: u64, key: u64, tf: u8) -> (usize, usize) {
        let mut h1 = th.wrapping_mul(0xBF58_476D_1CE4_E5B9)
            ^ key.wrapping_mul(0x94D0_49BB_1331_11EB)
            ^ (u64::from(tf) << 56)
            ^ self.seed;
        h1 ^= h1 >> 30;
        h1 = h1.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h1 ^= h1 >> 27;
        let h2 = h1.wrapping_mul(0x94D0_49BB_1331_11EB) ^ (h1 >> 31);
        ((h1 as usize) & self.mask, (h2 as usize) & self.mask)
    }
    #[inline]
    fn add(&mut self, th: u64, key: u64, tf: u8) {
        let (a, b) = self.hashes(th, key, tf);
        for k in 0..4usize {
            let bit = a.wrapping_add(k.wrapping_mul(b)) & self.mask;
            self.bits[bit >> 6] |= 1u64 << (bit & 63);
        }
    }
    #[inline]
    fn lacks(&self, th: u64, key: u64, tf: u8) -> bool {
        let (a, b) = self.hashes(th, key, tf);
        for k in 0..4usize {
            let bit = a.wrapping_add(k.wrapping_mul(b)) & self.mask;
            if (self.bits[bit >> 6] & (1u64 << (bit & 63))) == 0 {
                return true;
            }
        }
        false
    }
}

struct VerifyCtx {
    seen: Option<SeenBlocks>,
    ndocs: u64,
    sum_dl: u64,
    nelems: u64,
    shared: Vec<[u32; 2]>,
    walk_cx: *mut c_void,
    seg_idx: usize,
}

fn compute_shared_ranges(segs: &[SiftSegEntry]) -> Vec<[u32; 2]> {
    let mut imms: Vec<[u32; 2]> = segs
        .iter()
        .filter(|e| e.kind == SIFT_SEG_IMMUTABLE)
        .map(|e| [e.sb_lo, e.sb_hi])
        .collect();
    imms.sort_unstable();
    let mut out: Vec<[u32; 2]> = Vec::new();
    let mut hi_seen: Option<u32> = None;
    for [lo, hi] in imms {
        if let Some(prev_hi) = hi_seen {
            if lo <= prev_hi {
                let ov_hi = hi.min(prev_hi);
                if let Some(last) = out.last_mut()
                    && lo <= last[1].saturating_add(1)
                {
                    last[1] = last[1].max(ov_hi);
                } else {
                    out.push([lo, ov_hi]);
                }
            }
            hi_seen = Some(prev_hi.max(hi));
        } else {
            hi_seen = Some(hi);
        }
    }
    out
}

fn verify_disjoint_pair(
    seg_a: *mut CSiftSegment,
    seg_b: *mut CSiftSegment,
) -> Result<(), SiftError> {
    let (a_lo, a_hi, a_gen) = unsafe {
        (
            (*(*seg_a).hdr).sb_lo,
            (*(*seg_a).hdr).sb_hi,
            (*seg_a).entry.seg_gen,
        )
    };
    let (b_lo, b_hi, b_gen) = unsafe {
        (
            (*(*seg_b).hdr).sb_lo,
            (*(*seg_b).hdr).sb_hi,
            (*seg_b).entry.seg_gen,
        )
    };
    let mut sb = a_lo.max(b_lo);
    let hi = a_hi.min(b_hi);
    let mut da = unsafe { MaybeUninit::<CSiftDocChunk>::zeroed().assume_init() };
    let mut db = unsafe { MaybeUninit::<CSiftDocChunk>::zeroed().assume_init() };
    while sb <= hi {
        let mut ok_a = false;
        host_try(|eb| unsafe {
            sift_rs_r3_seg_docs_next(seg_a, sb, &raw mut da, &raw mut ok_a, eb)
        })?;
        if !ok_a || da.sb > hi {
            break;
        }
        let mut ok_b = false;
        host_try(|eb| unsafe {
            sift_rs_r3_seg_docs_next(seg_b, da.sb, &raw mut db, &raw mut ok_b, eb)
        })?;
        if ok_b && db.sb == da.sb {
            for p in 0..SIFT_SB_PAGES as usize {
                if ((da.pagemask[p / 64] & db.pagemask[p / 64]) >> (p % 64)) & 1 == 0 {
                    continue;
                }
                let mut pa = [0u64; SIFT_OFFMASK_WORDS];
                let mut pb = [0u64; SIFT_OFFMASK_WORDS];
                host_try(|eb| unsafe {
                    sift_rs_r3_seg_page_live(seg_a, &raw const da, p as c_int, pa.as_mut_ptr(), eb)
                })?;
                host_try(|eb| unsafe {
                    sift_rs_r3_seg_page_live(seg_b, &raw const db, p as c_int, pb.as_mut_ptr(), eb)
                })?;
                for w in 0..SIFT_OFFMASK_WORDS {
                    if (pa[w] & pb[w]) != 0 {
                        return Err(SiftError::CorruptIndex {
                            msg: format!(
                                "Segments {a_gen} and {b_gen} both hold a doc on heap block {}.",
                                da.sb * SIFT_SB_PAGES + (p as u32)
                            ),
                            detail: String::new(),
                        });
                    }
                }
            }
        }
        sb = da.sb + 1;
    }
    Ok(())
}

pub(crate) fn verify_step_segment(
    index: *mut c_void,
    snap: *const c_void,
    entry_ptr: *const SiftSegEntry,
    cxt: *mut c_void,
    vctx_ptr: *mut c_void,
) -> Result<(), SiftError> {
    let entry = unsafe { *entry_ptr };
    let vctx = unsafe { &mut *vctx_ptr.cast::<VerifyCtx>() };
    let seg_idx = vctx.seg_idx;
    vctx.seg_idx += 1;
    if vctx.walk_cx.is_null() {
        let mut nsegs: c_int = 0;
        let segs = unsafe { opt_slice(r3_host_dir_segs(snap, &mut nsegs), nsegs.max(0) as usize) };
        vctx.shared = compute_shared_ranges(segs);
        let mut wcx = ptr::null_mut();
        host_try(|eb| unsafe {
            r3_host_mcxt_create(cxt, c"sift verify walk".as_ptr(), false, &raw mut wcx, eb)
        })?;
        vctx.walk_cx = wcx;
    }
    if entry.kind != SIFT_SEG_IMMUTABLE {
        vctx.nelems += wbuf_verify(index, &entry)?;
        return Ok(());
    }
    vctx.ndocs += entry.ndocs;
    vctx.sum_dl += entry.sum_dl;
    let mut segcx = ptr::null_mut();
    host_try(|eb| unsafe {
        r3_host_mcxt_create(
            cxt,
            c"sift verify segment".as_ptr(),
            false,
            &raw mut segcx,
            eb,
        )
    })?;
    let score_ref = meta_ref_from_snap(snap);
    let mut st = unsafe { MaybeUninit::<CSiftSegStats>::zeroed().assume_init() };
    let seg = match open_seg_rs(index, &entry, segcx, true) {
        Ok(s) => s,
        Err(e) => {
            unsafe { r3_host_mcxt_delete(segcx) };
            return Err(e);
        }
    };
    let old = unsafe { r3_host_mcxt_switch(vctx.walk_cx) };
    let wr = seg_walk_op(
        seg,
        &score_ref,
        true,
        &mut st,
        ptr::null_mut(),
        ptr::null_mut(),
    );
    unsafe {
        r3_host_mcxt_switch(old);
        r3_host_mcxt_reset(vctx.walk_cx);
    }
    let res = wr.and_then(|()| {
        vctx.nelems += st.postings + entry.ndocs;
        if vctx.shared.is_empty() {
            return Ok(());
        }
        let seg_sb_lo = unsafe { (*(*seg).hdr).sb_lo };
        let seg_sb_hi = unsafe { (*(*seg).hdr).sb_hi };
        let budget = unsafe { r3_seg_maint_budget() } / 2;
        let seen = vctx.seen.get_or_insert_with(|| SeenBlocks::new(budget));
        let mut clash = false;
        let mut dc = unsafe { MaybeUninit::<CSiftDocChunk>::zeroed().assume_init() };
        for &[rlo, rhi] in &vctx.shared {
            if clash {
                break;
            }
            let hi = rhi.min(seg_sb_hi);
            let mut sb = rlo.max(seg_sb_lo);
            while sb <= hi && !clash {
                let mut ok = false;
                host_try(|eb| unsafe {
                    sift_rs_r3_seg_docs_next(seg, sb, &raw mut dc, &raw mut ok, eb)
                })?;
                if !ok || dc.sb > hi {
                    break;
                }
                for p in 0..SIFT_SB_PAGES as usize {
                    if ((dc.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                        continue;
                    }
                    let mut live = [0u64; SIFT_OFFMASK_WORDS];
                    host_try(|eb| unsafe {
                        sift_rs_r3_seg_page_live(
                            seg,
                            &raw const dc,
                            p as c_int,
                            live.as_mut_ptr(),
                            eb,
                        )
                    })?;
                    if live.iter().any(|&w| w != 0)
                        && seen.merge_block(dc.sb * SIFT_SB_PAGES + (p as u32), &live)
                    {
                        clash = true;
                        break;
                    }
                }
                sb = dc.sb + 1;
            }
        }
        if clash {
            let mut nsegs: c_int = 0;
            let segs =
                unsafe { opt_slice(r3_host_dir_segs(snap, &mut nsegs), nsegs.max(0) as usize) };
            for e in &segs[..seg_idx.min(segs.len())] {
                if e.kind != SIFT_SEG_IMMUTABLE || e.sb_hi < entry.sb_lo || entry.sb_hi < e.sb_lo {
                    continue;
                }
                let mut ecx = ptr::null_mut();
                host_try(|eb| unsafe {
                    r3_host_mcxt_create(
                        cxt,
                        c"sift verify earlier".as_ptr(),
                        false,
                        &raw mut ecx,
                        eb,
                    )
                })?;
                let pr = open_seg_rs(index, e, ecx, true).and_then(|earlier| {
                    let r = verify_disjoint_pair(earlier, seg);
                    unsafe { sift_seg_close(earlier) };
                    r
                });
                unsafe { r3_host_mcxt_delete(ecx) };
                pr?;
            }
        }
        Ok(())
    });
    unsafe {
        sift_seg_close(seg);
        r3_host_mcxt_delete(segcx);
    }
    res
}

pub(crate) fn verify_step_totals(
    _index: *mut c_void,
    snap: *const c_void,
    vctx_ptr: *mut c_void,
) -> Result<(), SiftError> {
    let vctx = unsafe { &*vctx_ptr.cast::<VerifyCtx>() };
    let r = pg_op(30, 9, |c| c.p[0] = snap.cast_mut())?;
    if vctx.ndocs != r.u[0] || vctx.sum_dl != r.u[1] {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Metapage totals {} docs and {} tokens, segments {} and {}.",
                r.u[0], r.u[1], vctx.ndocs, vctx.sum_dl
            ),
            detail: String::new(),
        });
    }
    Ok(())
}

struct HeapDumpCtx {
    bf: VerifyBloom,
    th: u64,
    an: *mut RsAnalyzer,
    pfx_an: *mut RsAnalyzer,
    err: Option<SiftError>,
}

unsafe extern "C" fn dump_docs_cb(
    arg: *mut c_void,
    keys: *const u64,
    _dl: *const u16,
    _fdl: *const u16,
    n: c_int,
) {
    let d = unsafe { &mut *arg.cast::<HeapDumpCtx>() };
    for &k in unsafe { opt_slice(keys, n.max(0) as usize) } {
        d.bf.add(0, k, 0);
    }
}

unsafe extern "C" fn dump_term_cb(
    arg: *mut c_void,
    term: *const u8,
    len: c_int,
    _info: *const SiftTermInfo,
) {
    let d = unsafe { &mut *arg.cast::<HeapDumpCtx>() };
    let bytes = unsafe { opt_slice(term, len.max(0) as usize) };
    d.th = sift_bm25::varint::term_hash64(bytes);
}

unsafe extern "C" fn dump_post_cb(
    arg: *mut c_void,
    keys: *const u64,
    tfs: *const u8,
    _dl: *const u16,
    _pos: *const u8,
    _plen: *const u32,
    n: c_int,
) {
    let d = unsafe { &mut *arg.cast::<HeapDumpCtx>() };
    let ks = unsafe { opt_slice(keys, n.max(0) as usize) };
    let ts = unsafe { opt_slice(tfs, n.max(0) as usize) };
    for i in 0..ks.len() {
        d.bf.add(d.th, ks[i], ts[i]);
    }
}

/// Callback invoked from `op 30 sub 8` for each live heap tuple during `verify(heapallindexed)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_heap_check_doc_cb(
    arg: *mut c_void,
    tid: *const CItemPointerData,
    text_ptr: *const c_char,
    text_len: c_int,
) -> bool {
    let d = unsafe { &mut *arg.cast::<HeapDumpCtx>() };
    if d.err.is_some() {
        return false;
    }
    let t = unsafe { *tid };
    let blk = (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo);
    let key = (u64::from(blk) << 16) | u64::from(t.ip_posid);
    if d.bf.lacks(0, key, 0) {
        d.err = Some(SiftError::CorruptIndex {
            msg: format!(
                "Live heap tuple ({blk},{}) is absent from the index.",
                t.ip_posid
            ),
            detail: String::new(),
        });
        return false;
    }
    let lim = read_bm25_limits();
    let mut terms: *mut SiftTermFreq = ptr::null_mut();
    let mut dl = 0u32;
    let mut nt = 0i32;
    let r = host_try(|eb| unsafe {
        sift_rs_analyze_doc(
            d.an,
            text_ptr,
            text_len,
            &raw const lim,
            &raw mut terms,
            &raw mut dl,
            &raw mut nt,
            eb,
        )
    });
    if let Err(e) = r {
        d.err = Some(e);
        return false;
    }
    let ts = unsafe { opt_slice(terms, nt.max(0) as usize) };
    for tf in ts {
        let tb = unsafe { opt_slice(tf.term.cast::<u8>(), tf.len.max(0) as usize) };
        let th = sift_bm25::varint::term_hash64(tb);
        if d.bf.lacks(th, key, tf.tf) {
            unsafe { sift_analyzer_reset(d.an) };
            d.err = Some(SiftError::CorruptIndex {
                msg: format!(
                    "Term \"{}\" (tf {}) of heap tuple ({blk},{}) is absent from the index.",
                    String::from_utf8_lossy(tb),
                    tf.tf,
                    t.ip_posid
                ),
                detail: String::new(),
            });
            return false;
        }
    }
    unsafe { sift_analyzer_reset(d.an) };
    true
}

pub(crate) fn verify_step_heap(
    index: *mut c_void,
    snap: *const c_void,
    snapshot: *mut c_void,
    cxt: *mut c_void,
    vctx_ptr: *mut c_void,
) -> Result<(), SiftError> {
    let vctx = unsafe { &*vctx_ptr.cast::<VerifyCtx>() };
    let mut cfg = unsafe { MaybeUninit::<SiftAnalyzerConfig>::zeroed().assume_init() };
    host_try(|eb| unsafe { r3_host_analyzer_cfg_from_index(index, &raw mut cfg, eb) })?;
    let utf8 = unsafe { sift_bm25_host_is_utf8() };
    let mut ts = ptr::null_mut();
    if cfg.stemmer == 2 {
        host_try(|eb| unsafe {
            sift_bm25_host_ts_open(cfg.tsconfig.as_ptr(), cxt, &raw mut ts, eb)
        })?;
    }
    let an = unsafe { sift_rs_analyzer_create(&raw const cfg, utf8, ts) };
    if an.is_null() {
        return Err(SiftError::Oom {
            msg: "failed to allocate verify analyzer".to_owned(),
            hint: String::new(),
        });
    }
    let budget_kb = unsafe { r3_seg_maint_budget() } / 1024;
    let mut ctx = HeapDumpCtx {
        bf: VerifyBloom::new(vctx.nelems, budget_kb),
        th: 0,
        an,
        pfx_an: if cfg.prefix_len != 0 {
            an
        } else {
            ptr::null_mut()
        },
        err: None,
    };
    let mut nsegs: c_int = 0;
    let segs =
        unsafe { opt_slice(r3_host_dir_segs(snap, &mut nsegs), nsegs.max(0) as usize) }.to_vec();
    let lim = read_bm25_limits();
    let res = (|| -> Result<(), SiftError> {
        let sink = CSiftSegSink {
            docs: Some(dump_docs_cb),
            term: Some(dump_term_cb),
            postings: Some(dump_post_cb),
            field_posting_dl: false,
        };
        for e in &segs {
            if e.kind == SIFT_SEG_IMMUTABLE {
                let mut scx = ptr::null_mut();
                host_try(|eb| unsafe {
                    r3_host_mcxt_create(
                        cxt,
                        c"sift verify heap seg".as_ptr(),
                        false,
                        &raw mut scx,
                        eb,
                    )
                })?;
                let sr = open_seg_rs(index, e, scx, false).and_then(|seg| {
                    let old = unsafe { r3_host_mcxt_switch(scx) };
                    let r = host_try(|eb| unsafe {
                        sift_rs_r3_seg_stream(
                            seg,
                            r3_seg_maint_budget() / 2,
                            &raw const sink,
                            (&raw mut ctx).cast(),
                            eb,
                        )
                    });
                    unsafe {
                        r3_host_mcxt_switch(old);
                        sift_seg_close(seg);
                    }
                    r
                });
                unsafe { r3_host_mcxt_delete(scx) };
                sr?;
            } else {
                let cur = unsafe { r3_host_mcxt_current() };
                let r = wbuf_open(index, e, cur, None, ptr::null_mut())?;
                let mut doc = CSiftWbufDoc::zeroed();
                let wr = (|| -> Result<(), SiftError> {
                    while wbuf_next(unsafe { &mut *r }, &mut doc)? {
                        if doc.deleted {
                            continue;
                        }
                        let blk = (u32::from(doc.tid.bi_hi) << 16) | u32::from(doc.tid.bi_lo);
                        let key = (u64::from(blk) << 16) | u64::from(doc.tid.ip_posid);
                        ctx.bf.add(0, key, 0);
                        let nt = doc.nterms as usize;
                        let lens = unsafe { opt_slice(doc.len, nt) };
                        let tfs = unsafe { opt_slice(doc.tf, nt) };
                        let hashes = unsafe { opt_slice(doc.hash, nt) };
                        if !ctx.pfx_an.is_null() && nt > 0 {
                            let spare = unsafe {
                                sift_analyzer_spare_terms(ctx.pfx_an, doc.nterms as usize)
                            };
                            let mut off = 0usize;
                            for i in 0..nt {
                                unsafe {
                                    *spare.add(i) = SiftTermFreq {
                                        term: doc.terms.add(off).cast(),
                                        len: u16::from(lens[i]),
                                        tf: tfs[i],
                                        hash: hashes[i],
                                        pos: ptr::null(),
                                        poslen: 0,
                                        r#ref: 0,
                                    };
                                }
                                off += usize::from(lens[i]);
                            }
                            let mut out_t = ptr::null_mut();
                            let mut out_n = 0i32;
                            host_try(|eb| unsafe {
                                sift_rs_analyzer_expand_prefixes(
                                    ctx.pfx_an,
                                    spare,
                                    doc.nterms as c_int,
                                    &raw const lim,
                                    &raw mut out_t,
                                    &raw mut out_n,
                                    eb,
                                )
                            })?;
                            for tf in unsafe { opt_slice(out_t, out_n.max(0) as usize) } {
                                let tb = unsafe {
                                    opt_slice(tf.term.cast::<u8>(), tf.len.max(0) as usize)
                                };
                                ctx.bf.add(sift_bm25::varint::term_hash64(tb), key, tf.tf);
                            }
                            unsafe { sift_analyzer_reset(ctx.pfx_an) };
                        } else {
                            let mut off = 0usize;
                            for i in 0..nt {
                                let tb = unsafe {
                                    opt_slice(doc.terms.cast::<u8>().add(off), usize::from(lens[i]))
                                };
                                ctx.bf.add(sift_bm25::varint::term_hash64(tb), key, tfs[i]);
                                off += usize::from(lens[i]);
                            }
                        }
                    }
                    Ok(())
                })();
                unsafe { wbuf_close(r) };
                wr?;
            }
        }
        let _ = pg_op(30, 8, |c| {
            c.p[0] = index;
            c.p[1] = snapshot;
            c.p[2] = cxt;
            c.p[3] = (&raw mut ctx).cast();
        })?;
        if let Some(e) = ctx.err.take() {
            return Err(e);
        }
        Ok(())
    })();
    unsafe { sift_rs_analyzer_drop(an.cast()) };
    res
}

pub(crate) fn bm25_check(
    ck: *mut c_void,
    indexoid: u32,
    heapallindexed: bool,
) -> Result<(), SiftError> {
    let mut vctx = VerifyCtx {
        seen: None,
        ndocs: 0,
        sum_dl: 0,
        nelems: 0,
        shared: Vec::new(),
        walk_cx: ptr::null_mut(),
        seg_idx: 0,
    };
    let _ = pg_op(30, 7, |c| {
        c.p[0] = ck;
        c.u[0] = u64::from(indexoid);
        c.b[0] = heapallindexed;
        c.p[1] = (&raw mut vctx).cast();
    })?;
    Ok(())
}

pub(crate) fn sql_sift_verify(fcinfo: *mut c_void, out: *mut u64) -> Result<(), SiftError> {
    let r = pg_op(30, 7, |c| {
        c.p[0] = fcinfo;
        c.b[1] = true;
    })?;
    if r.b[0] {
        unsafe { *out = r.u[0] };
        return Ok(());
    }
    bm25_check(ptr::null_mut(), r.u[1] as u32, r.b[1])
}

pub(crate) fn sql_test_wbuf_legacy_summary(
    fcinfo: *mut c_void,
    out: *mut u64,
) -> Result<(), SiftError> {
    let beg = pg_op(30, 0, |c| {
        c.p[0] = fcinfo;
        c.p[1] = c"test_wbuf_legacy_summary".as_ptr().cast_mut().cast();
    })?;
    let index = beg.p[1];
    let snap = beg.p[2];
    let mut nsegs: c_int = 0;
    let segs =
        unsafe { opt_slice(r3_host_dir_segs(snap, &mut nsegs), nsegs.max(0) as usize) }.to_vec();
    let mut rw = 0i32;
    let res = (|| -> Result<(), SiftError> {
        for e in &segs {
            if e.kind != SIFT_SEG_WBUF_SEALED {
                continue;
            }
            let r = pg_op(2, 0, |c| {
                c.p[0] = index;
                c.u[0] = u64::from(e.header_blk);
                c.i[1] = 2; // BUFFER_LOCK_EXCLUSIVE
            })?;
            let buf = r.i[2];
            if r.b[0]
                && r.u[1] == SIFT_PT_WBUFHEADER
                && r.u[2] == e.seg_gen
                && (r.u[3] as usize) >= SIFT_WBUF_SUMMARY_OFF + 32
            {
                let mut raw = [0u8; 32];
                unsafe {
                    ptr::copy_nonoverlapping(
                        r.p[1].cast::<u8>().add(SIFT_WBUF_SUMMARY_OFF),
                        raw.as_mut_ptr(),
                        32,
                    );
                }
                let magic = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
                if magic == SIFT_WBUF_SUMMARY_MAGIC {
                    raw[4..8].fill(0);
                    let _ = pg_op(2, 2, |c| {
                        c.p[0] = index;
                        c.i[1] = buf;
                        c.p[1] = raw.as_ptr().cast_mut().cast();
                        c.b[0] = false;
                    })?;
                    rw += 1;
                }
            }
            let _ = pg_op(2, 1, |c| c.i[1] = buf);
            break;
        }
        Ok(())
    })();
    let _ = pg_op(10, 2, |c| c.p[0] = snap);
    let _ = pg_op(30, 3, |c| c.p[0] = index);
    res?;
    unsafe { *out = rw as u64 };
    Ok(())
}

pub(crate) fn dispatch_entry(id: i32, c: &mut super::Bm25PgCall) -> Result<(), SiftError> {
    let _ = (id, c);
    Err(SiftError::Invariant {
        msg: format!("unknown seg_sql entry id {id}"),
    })
}
