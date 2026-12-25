//! Streaming segment export (`sift_seg_stream`) and reader work pool (`CSiftSegReaders`).

use crate::r3_bm25_ffi::status::status_ok;
use crate::st_try;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::SiftTermInfo;

use crate::r3_bm25_ffi::host::{
    check_interrupts, r3_host_alloc, r3_host_mcxt_create, r3_host_mcxt_current,
    r3_host_mcxt_delete, r3_host_mcxt_reset, r3_host_mcxt_switch, r3_host_repalloc,
};
use crate::r3_bm25_ffi::liveness::{seg_live_count_rs, seg_page_live_rs};
use crate::r3_bm25_ffi::seg_abi::{
    CSBDocs, CSiftDocChunk, CSiftSegSink, CSiftSegment, SIFT_BLK_PAGES, SIFT_FIELD_BASE,
    SIFT_KERN_PAD, SIFT_SB_PAGES, SIFT_SEG_DIRTY, SIFT_SEGFMT_FIELDDL, SIFT_TERM_POS,
    r3_seg_cur_next, r3_seg_dict_scan, r3_seg_doc_field_dl, r3_seg_doc_fields, r3_seg_grp_count,
    r3_seg_grp_count_mask, r3_seg_grp_tids, r3_seg_index_nfields, r3_seg_legacy_field_dl,
    r3_seg_post_cursor, r3_seg_post_group_tf, r3_seg_post_open, r3_seg_post_pos_next,
    r3_seg_post_pos_reader, r3_seg_post_rewind, r3_seg_sink_docs, r3_seg_sink_postings,
    r3_seg_sink_term, sift_field_term, sift_key_block,
};
use crate::r3_bm25_ffi::segment::{
    seg_block_field_dl_rs, seg_docs_next_rs, seg_docs_rs, seg_page_rs, seg_sb_dirty_rs,
};

use super::doccache::{doccache_init_rs, docset_init_rs, sbdocs_dl_rs, sbdocs_get_rs};
use super::{
    CSiftSegReaders, CStream, CStreamWork, STREAM_POS_KEEP, STREAM_POSTINGS, STREAM_SLICE_PAGES,
    STREAM_SLICES,
};

pub(super) unsafe fn work_new_rs(
    mcxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut CStreamWork, SiftStatus> {
    // SAFETY: allocates `CStreamWork` in its own child context.
    unsafe {
        let mut cxt: *mut c_void = ptr::null_mut();
        status_ok(r3_host_mcxt_create(
            mcxt,
            c"sift stream work".as_ptr(),
            true,
            &raw mut cxt,
            err,
        ))?;
        let mut raw: *mut c_void = ptr::null_mut();
        let st = r3_host_alloc(
            cxt,
            size_of::<CStreamWork>(),
            true,
            false,
            &raw mut raw,
            err,
        );
        if st != SiftStatus::Ok {
            r3_host_mcxt_delete(cxt);
            return Err(st);
        }
        let w = &mut *raw.cast::<CStreamWork>();
        w.cxt = cxt;
        let st = r3_host_mcxt_create(
            cxt,
            c"sift stream term".as_ptr(),
            false,
            &raw mut w.tcxt,
            err,
        );
        if st != SiftStatus::Ok {
            r3_host_mcxt_delete(cxt);
            return Err(st);
        }
        Ok(raw.cast())
    }
}

unsafe fn regrow_in<T>(
    cxt: *mut c_void,
    ptr_ref: &mut *mut T,
    bytes: usize,
    huge: bool,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let mut nb: *mut c_void = ptr::null_mut();
    // SAFETY: allocates or reallocates in `cxt`.
    status_ok(unsafe {
        if (*ptr_ref).is_null() {
            r3_host_alloc(cxt, bytes, false, huge, &raw mut nb, err)
        } else {
            r3_host_repalloc((*ptr_ref).cast(), bytes, huge, &raw mut nb, err)
        }
    })?;
    *ptr_ref = nb.cast();
    Ok(())
}

pub(super) unsafe fn stream_slice_add(
    s: &mut CStream,
    g: &SiftGrp,
    e: &CSBDocs,
    w_idx: usize,
    rank: u32,
    group_rank: u32,
    pr: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: `s.w`, `s.seg`, `g`, `e` are valid.
    unsafe {
        let mut mask = [0u64; 4];
        let word = (w_idx * STREAM_SLICE_PAGES) / 64;
        let bit_shift = (w_idx * STREAM_SLICE_PAGES) % 64;
        let slice_bits = ((1u64 << STREAM_SLICE_PAGES) - 1) << bit_shift;
        mask[word] = g.pages[word] & slice_bits;
        if mask[word] == 0 {
            return Ok(0);
        }
        let sw = &mut *s.w;
        let cnt = r3_seg_grp_count_mask(g, mask.as_ptr());
        if cnt > sw.tcap {
            sw.tcap = cnt
                .max(256u32.max(sw.tcap.saturating_mul(2)))
                .min(STREAM_POSTINGS);
            regrow_in(
                sw.cxt,
                &mut sw.tids,
                (sw.tcap as usize) * size_of::<u64>(),
                false,
                err,
            )?;
        }
        let k = r3_seg_grp_tids(g, mask.as_ptr(), sw.tids);
        let mut dc = core::mem::zeroed::<CSiftDocChunk>();
        if k > 0 && s.field >= 0 {
            seg_docs_rs(&mut *s.seg, g.gid, &mut dc, err)?;
        }
        if s.n + k > sw.pcap {
            sw.pcap = (s.n + k)
                .max(256u32.max(sw.pcap.saturating_mul(2)))
                .min(STREAM_POSTINGS);
            let cap = sw.pcap as usize;
            regrow_in(sw.cxt, &mut sw.keys, cap * size_of::<u64>(), false, err)?;
            regrow_in(sw.cxt, &mut sw.tf, cap, false, err)?;
            regrow_in(sw.cxt, &mut sw.dl, cap * size_of::<u16>(), false, err)?;
            regrow_in(sw.cxt, &mut sw.plen, cap * size_of::<u32>(), false, err)?;
        }
        let mut fdl_row: *const u16 = ptr::null();
        let mut field_page = -1i32;
        for j in 0..k {
            let tid = *sw.tids.add(j as usize);
            let mut dl = sbdocs_dl_rs(&s.dc, e, tid, err)?;
            let mut rlen = 0u32;
            let mut rec: *const u8 = ptr::null();
            if !pr.is_null() {
                status_ok(r3_seg_post_pos_next(pr, &raw mut rlen, &raw mut rec, err))?;
            }
            if dl == 0 {
                continue;
            }
            if !rec.is_null() {
                let ulen = rlen as usize;
                if s.poslen + ulen > sw.poscap {
                    sw.poscap = (s.poslen + ulen).max(1024usize.max(sw.poscap.saturating_mul(2)));
                    regrow_in(sw.cxt, &mut sw.pos, sw.poscap, true, err)?;
                }
                if ulen > 0 {
                    ptr::copy_nonoverlapping(rec, sw.pos.add(s.poslen), ulen);
                }
                s.poslen += ulen;
                *sw.plen.add(s.n as usize) = rlen;
            } else if s.sink.is_null() {
                *sw.plen.add(s.n as usize) = group_rank + rank + j;
            }
            *sw.keys.add(s.n as usize) = tid;
            *sw.tf.add(s.n as usize) = *sw.gtf.add((rank + j) as usize);
            if s.field >= 0 {
                let page = (sift_key_block(tid) as usize) & (SIFT_SB_PAGES - 1);
                let off = (tid & 0xFFFF) as usize - 1;
                if !s.legacy.is_null() {
                    status_ok(r3_seg_doc_field_dl(
                        s.seg,
                        &raw const dc,
                        page as c_int,
                        off as c_int,
                        s.legacy,
                        s.nf,
                        s.field,
                        &raw mut dl,
                        err,
                    ))?;
                } else {
                    if page as i32 != field_page {
                        let mut rows = [ptr::null::<u16>(); SIFT_BLK_PAGES];
                        let pg = page % SIFT_BLK_PAGES;
                        seg_block_field_dl_rs(
                            &mut *s.seg,
                            &dc,
                            page / SIFT_BLK_PAGES,
                            1u32 << pg,
                            s.field as usize,
                            rows.as_mut_ptr(),
                            err,
                        )?;
                        fdl_row = rows[pg];
                        field_page = page as i32;
                    }
                    dl = *fdl_row.add(off);
                }
            }
            *sw.dl.add(s.n as usize) = dl;
            s.n += 1;
            if s.streaming && s.poslen >= STREAM_POS_KEEP {
                stream_flush_rs(s, true, err)?;
            }
        }
        Ok(k)
    }
}

unsafe fn stream_flush_rs(
    s: &mut CStream,
    haspos: bool,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if s.n > 0 {
        // SAFETY: `s.sink` and `s.w` are valid.
        unsafe {
            if let Some(cb) = (*s.sink).postings {
                let sw = &*s.w;
                status_ok(r3_seg_sink_postings(
                    cb,
                    s.arg,
                    sw.keys,
                    sw.tf,
                    sw.dl,
                    if haspos { sw.pos } else { ptr::null() },
                    if haspos { sw.plen } else { ptr::null() },
                    s.n as c_int,
                    err,
                ))?;
            }
        }
    }
    s.n = 0;
    s.poslen = 0;
    Ok(())
}

pub(super) unsafe fn stream_group_tf(
    s: &mut CStream,
    pc: *mut c_void,
    g: &SiftGrp,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `s.w` is valid.
    unsafe {
        let k = r3_seg_grp_count(g);
        let sw = &mut *s.w;
        if k > sw.gcap {
            sw.gcap = k
                .max(256u32.max(sw.gcap.saturating_mul(2)))
                .min(STREAM_POSTINGS);
            regrow_in(
                sw.cxt,
                &mut sw.gtf,
                (sw.gcap as usize) + SIFT_KERN_PAD,
                false,
                err,
            )?;
        }
        status_ok(r3_seg_post_group_tf(pc, sw.gtf, err))?;
    }
    Ok(())
}

#[inline]
unsafe fn cur_next_grp(
    cur: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<Option<*const SiftGrp>, SiftStatus> {
    let mut g: *const SiftGrp = ptr::null();
    // SAFETY: `cur` and `err` are valid.
    status_ok(unsafe { r3_seg_cur_next(cur, &raw mut g, err) })?;
    Ok((!g.is_null()).then_some(g))
}

pub(super) unsafe fn stream_live_count(
    s: &mut CStream,
    pc: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    let mut live = 0u64;
    // SAFETY: `pc` and `s.seg` are valid.
    unsafe {
        let cur = r3_seg_post_cursor(pc);
        while let Some(g) = cur_next_grp(cur, err)? {
            let gr = &*g;
            live += if seg_sb_dirty_rs(&mut *s.seg, gr.gid, err)? {
                seg_live_count_rs(&mut *s.seg, gr, gr.pages.as_ptr(), err)?
            } else {
                u64::from(r3_seg_grp_count(gr))
            };
        }
        r3_seg_post_rewind(pc);
    }
    Ok(live)
}

pub(super) struct StreamTermEnv {
    s: *mut CStream,
    err: *mut SiftErrBuf,
    status: SiftStatus,
}

pub(super) unsafe extern "C" fn stream_term_cb(
    arg: *mut c_void,
    term: *const u8,
    len: c_int,
    info: *const SiftTermInfo,
) -> bool {
    // SAFETY: `arg` points to `StreamTermEnv` on `sift_rs_r3_seg_stream` stack.
    unsafe {
        let env = &mut *arg.cast::<StreamTermEnv>();
        if env.status != SiftStatus::Ok {
            return false;
        }
        let s = &mut *env.s;
        let err = env.err;
        let res = (|| -> Result<(), SiftStatus> {
            let mut pc: *mut c_void = ptr::null_mut();
            status_ok(r3_seg_post_open(
                s.seg,
                info,
                (*s.w).tcxt,
                true,
                &raw mut pc,
                err,
            ))?;
            let mut live = *info;
            let haspos = (live.flags & SIFT_TERM_POS) != 0;
            let buffered = s.dirty && !haspos && live.df <= STREAM_POSTINGS;
            let mut pr: *mut c_void = ptr::null_mut();
            if haspos {
                status_ok(r3_seg_post_pos_reader(pc, (*s.w).tcxt, &raw mut pr, err))?;
            }
            s.field = if (*s.sink).field_posting_dl && sift_field_term(*term, s.nf.max(0) as usize)
            {
                c_int::from(*term - SIFT_FIELD_BASE)
            } else {
                -1
            };
            if s.dirty && !buffered {
                live.df = stream_live_count(s, pc, err)? as u32;
            }
            if !buffered
                && live.df > 0
                && let Some(cb) = (*s.sink).term
            {
                status_ok(r3_seg_sink_term(cb, s.arg, term, len, &raw const live, err))?;
            }
            s.streaming = !buffered;
            if buffered || live.df > 0 {
                let cur = r3_seg_post_cursor(pc);
                while let Some(g_ptr) = cur_next_grp(cur, err)? {
                    let g = &*g_ptr;
                    let docs = &*sbdocs_get_rs(&mut s.dc, g.gid, err)?;
                    stream_group_tf(s, pc, g, err)?;
                    let mut rank = 0u32;
                    for w_idx in 0..STREAM_SLICES {
                        rank += stream_slice_add(s, g, docs, w_idx, rank, 0, pr, err)?;
                        if !buffered {
                            stream_flush_rs(s, haspos, err)?;
                        }
                    }
                }
            }
            if buffered && s.n > 0 {
                live.df = s.n;
                if let Some(cb) = (*s.sink).term {
                    status_ok(r3_seg_sink_term(cb, s.arg, term, len, &raw const live, err))?;
                }
                stream_flush_rs(s, haspos, err)?;
            }
            r3_host_mcxt_reset((*s.w).tcxt);
            check_interrupts(err)?;
            Ok(())
        })();
        if let Err(st) = res {
            env.status = st;
            return false;
        }
        true
    }
}

/// Hands the first `n` gathered documents to the sink's `docs` callback, when it has one.
///
/// # Safety
/// `s.sink` is valid, and `keys`, `dl` and, with fields, `fdl` hold `n` documents.
unsafe fn flush_docs(
    s: &CStream,
    keys: &[u64],
    dl: &[u16],
    fdl: &[u16],
    n: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds the sink and buffer contract.
    let Some(cb) = (unsafe { (*s.sink).docs }) else {
        return Ok(());
    };
    let fp = if s.nf > 0 { fdl.as_ptr() } else { ptr::null() };
    // SAFETY: caller upholds the sink and buffer contract.
    status_ok(unsafe {
        r3_seg_sink_docs(cb, s.arg, keys.as_ptr(), dl.as_ptr(), fp, n as c_int, err)
    })
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_readers(
    budget: usize,
    depth: c_int,
    out: *mut *mut CSiftSegReaders,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates `CSiftSegReaders` in current context.
    unsafe {
        let cur = r3_host_mcxt_current();
        let raw = match crate::r3_bm25_ffi::host::host_alloc_typed::<CSiftSegReaders>(
            cur, 1, true, false, err,
        ) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let pool = &mut *raw;
        pool.cxt = cur;
        pool.want = depth;
        let dcxt =
            match crate::r3_bm25_ffi::host::host_mcxt_create(cur, c"sift doc cache", true, err) {
                Ok(c) => c,
                Err(st) => return st,
            };
        if let Err(st) = docset_init_rs(&mut pool.docs, dcxt, budget, true, err) {
            return st;
        }
        *out = raw.cast();
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_stream(
    seg: *mut CSiftSegment,
    budget: usize,
    sink: *const CSiftSegSink,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let mut cxt: *mut c_void = ptr::null_mut();
        st_try!(r3_host_mcxt_create(
            r3_host_mcxt_current(),
            c"sift stream".as_ptr(),
            false,
            &raw mut cxt,
            err,
        ));
        let old = r3_host_mcxt_switch(cxt);
        let res = (|| -> Result<(), SiftStatus> {
            let mut s = core::mem::zeroed::<CStream>();
            s.seg = seg;
            s.sink = sink;
            s.arg = arg;
            s.dirty = ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0;
            doccache_init_rs(
                &mut s.dc,
                seg,
                cxt,
                if (*sink).term.is_some() { budget } else { 0 },
                ptr::null_mut(),
                err,
            )?;
            status_ok(r3_seg_index_nfields(seg, &raw mut s.nf, err))?;
            if s.nf > 0 && (*seg).fmt < SIFT_SEGFMT_FIELDDL {
                status_ok(r3_seg_legacy_field_dl(
                    seg,
                    s.nf,
                    cxt,
                    &raw mut s.legacy,
                    err,
                ))?;
            }
            s.w = work_new_rs(cxt, err)?;
            /* Stream live docs */
            let mut keys = [0u64; 1024];
            let mut dl = [0u16; 1024];
            let mut fdl_vec = if s.nf > 0 {
                vec![0u16; 1024 * (s.nf as usize)]
            } else {
                Vec::new()
            };
            let mut n = 0usize;
            let mut sb = (*(*seg).hdr).sb_lo;
            let sb_hi = (*(*seg).hdr).sb_hi;
            let mut ch = core::mem::zeroed::<CSiftDocChunk>();
            while sb <= sb_hi && seg_docs_next_rs(&mut *seg, sb, &mut ch, err)? {
                ch.dirty = ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0;
                for p in 0..SIFT_SB_PAGES {
                    if ((ch.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                        continue;
                    }
                    let mut live = [0u64; SIFT_OFFMASK_WORDS];
                    let mut row: *const u16 = ptr::null();
                    seg_page_rs(&mut *seg, &ch, p, live.as_mut_ptr(), &raw mut row, err)?;
                    if ch.dirty {
                        seg_page_live_rs(&mut *seg, &ch, p, live.as_mut_ptr(), err)?;
                    }
                    for (wd, &lw) in live.iter().enumerate().take(SIFT_OFFMASK_WORDS) {
                        let mut m = lw;
                        while m != 0 {
                            let o = wd * 64 + m.trailing_zeros() as usize;
                            keys[n] = (u64::from(ch.sb * (SIFT_SB_PAGES as u32) + (p as u32))
                                << 16)
                                | ((o + 1) as u64);
                            if s.nf > 0 {
                                status_ok(r3_seg_doc_fields(
                                    seg,
                                    &raw const ch,
                                    p as c_int,
                                    o as c_int,
                                    s.legacy,
                                    s.nf,
                                    fdl_vec.as_mut_ptr().add(n * (s.nf as usize)),
                                    err,
                                ))?;
                            }
                            dl[n] = *row.add(o);
                            n += 1;
                            if n == 1024 {
                                flush_docs(&s, &keys, &dl, &fdl_vec, n, err)?;
                                n = 0;
                            }
                            m &= m - 1;
                        }
                    }
                }
                check_interrupts(err)?;
                sb = ch.sb + 1;
            }
            if n > 0 {
                flush_docs(&s, &keys, &dl, &fdl_vec, n, err)?;
            }
            if (*sink).term.is_some() {
                let mut env = StreamTermEnv {
                    s: &raw mut s,
                    err,
                    status: SiftStatus::Ok,
                };
                let st = r3_seg_dict_scan((*seg).dict, stream_term_cb, (&raw mut env).cast(), err);
                if env.status != SiftStatus::Ok {
                    return Err(env.status);
                }
                if st != SiftStatus::Ok {
                    return Err(st);
                }
            }
            Ok(())
        })();
        r3_host_mcxt_switch(old);
        r3_host_mcxt_delete(cxt);
        res.err().unwrap_or(SiftStatus::Ok)
    }
}
