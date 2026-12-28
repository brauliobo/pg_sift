use super::doccache::{doccache_init_rs, docset_init_rs, sbdocs_dl_rs, sbdocs_get_rs};
use super::{
    CSiftSegReaders, CStream, CStreamWork, STREAM_POS_KEEP, STREAM_POSTINGS, STREAM_SLICE_PAGES,
    STREAM_SLICES,
};
use crate::SiftTermInfo;
use crate::host::{
    check_interrupts, pg_alloc, pg_mcxt_create, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset,
    pg_mcxt_switch, pg_repalloc,
};
use crate::liveness::{seg_live_count_rs, seg_page_live_rs};
use crate::seg_abi::{
    CSBDocs, CSiftDocChunk, CSiftSegSink, CSiftSegment, SIFT_BLK_PAGES, SIFT_FIELD_BASE,
    SIFT_KERN_PAD, SIFT_SB_PAGES, SIFT_SEG_DIRTY, SIFT_SEGFMT_FIELDDL, SIFT_TERM_POS,
    SegDocFieldDlArgs, SegDocFieldsArgs, SegSinkPostingsArgs, seg_cur_next, seg_dict_scan,
    seg_doc_field_dl, seg_doc_fields, seg_index_nfields, seg_legacy_field_dl, seg_post_group_tf,
    seg_post_open, seg_post_pos_next, seg_post_pos_reader, seg_sink_docs, seg_sink_postings,
    seg_sink_term, sift_field_term, sift_key_block,
};
use crate::segment::{
    seg_block_field_dl_rs, seg_docs_next_rs, seg_docs_rs, seg_page_rs, seg_sb_dirty_rs,
};
use crate::status::status_ok;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
pub(super) unsafe fn work_new_rs(
    mcxt: *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> Result<*mut CStreamWork, SiftStatus> {
    unsafe {
        let mut cxt = ptr::null_mut();
        status_ok(pg_mcxt_create(
            mcxt,
            c"sift stream work".as_ptr(),
            true,
            &raw mut cxt,
            err,
        ))?;
        let mut raw = ptr::null_mut();
        let st = pg_alloc(
            cxt,
            size_of::<CStreamWork>(),
            true,
            false,
            &raw mut raw,
            err,
        );
        if st != SiftStatus::Ok {
            pg_mcxt_delete(cxt);
            return Err(st);
        }
        let w = &mut *raw.cast::<CStreamWork>();
        w.cxt = cxt;
        let st = pg_mcxt_create(
            cxt,
            c"sift stream term".as_ptr(),
            false,
            &raw mut w.tcxt,
            err,
        );
        if st != SiftStatus::Ok {
            pg_mcxt_delete(cxt);
            return Err(st);
        }
        Ok(raw.cast())
    }
}
unsafe fn regrow_in<T>(
    cxt: *mut sift_abi::HostMemCtx,
    ptr_ref: &mut *mut T,
    bytes: usize,
    huge: bool,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let mut nb = ptr::null_mut();
    status_ok(unsafe {
        if (*ptr_ref).is_null() {
            pg_alloc(cxt, bytes, false, huge, &raw mut nb, err)
        } else {
            pg_repalloc((*ptr_ref).cast(), bytes, huge, &raw mut nb, err)
        }
    })?;
    *ptr_ref = nb.cast();
    Ok(())
}
pub(super) struct StreamSliceAddArgs<'a0, 'a1, 'a2> {
    pub(super) s: &'a0 mut CStream,
    pub(super) g: &'a1 SiftGrp,
    pub(super) e: &'a2 CSBDocs,
    pub(super) w_idx: usize,
    pub(super) rank: u32,
    pub(super) group_rank: u32,
    pub(super) pr: *mut c_void,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn stream_slice_add(
    StreamSliceAddArgs {
        s,
        g,
        e,
        w_idx,
        rank,
        group_rank,
        pr,
        err,
    }: StreamSliceAddArgs<'_, '_, '_>,
) -> Result<u32, SiftStatus> {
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
        let cnt = crate::chunk::sift_grp_count_mask(g, mask.as_ptr()) as u32;
        if cnt > sw.tcap {
            sw.tcap = cnt
                .max(256u32.max(sw.tcap.saturating_mul(2)))
                .min(STREAM_POSTINGS);
            regrow_in(
                sw.cxt,
                &mut sw.tids,
                (sw.tcap as usize) * size_of::<u64>(),
                false,
                &mut *err,
            )?;
        }
        let k = crate::chunk::sift_grp_tids(g, mask.as_ptr(), sw.tids);
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        if k > 0 && s.field >= 0 {
            seg_docs_rs(&mut *s.seg, g.gid, &mut dc, err)?;
        }
        if s.n + k > sw.pcap {
            sw.pcap = (s.n + k)
                .max(256u32.max(sw.pcap.saturating_mul(2)))
                .min(STREAM_POSTINGS);
            let cap = sw.pcap as usize;
            regrow_in(
                sw.cxt,
                &mut sw.keys,
                cap * size_of::<u64>(),
                false,
                &mut *err,
            )?;
            regrow_in(sw.cxt, &mut sw.tf, cap, false, &mut *err)?;
            regrow_in(sw.cxt, &mut sw.dl, cap * size_of::<u16>(), false, &mut *err)?;
            regrow_in(
                sw.cxt,
                &mut sw.plen,
                cap * size_of::<u32>(),
                false,
                &mut *err,
            )?;
        }
        let mut fdl_row: *const u16 = ptr::null();
        let mut field_page = -1i32;
        for j in 0..k {
            let tid = *sw.tids.add(j as usize);
            let mut dl = sbdocs_dl_rs(&s.dc, e, tid, &mut *err)?;
            let (mut rlen, mut rec) = (0u32, ptr::null());
            if !pr.is_null() {
                status_ok(seg_post_pos_next(
                    pr,
                    &raw mut rlen,
                    &raw mut rec,
                    &mut *err,
                ))?;
            }
            if dl == 0 {
                continue;
            }
            if !rec.is_null() {
                let ulen = rlen as usize;
                if s.poslen + ulen > sw.poscap {
                    sw.poscap = (s.poslen + ulen).max(1024usize.max(sw.poscap.saturating_mul(2)));
                    regrow_in(sw.cxt, &mut sw.pos, sw.poscap, true, &mut *err)?;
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
                    status_ok(seg_doc_field_dl(SegDocFieldDlArgs {
                        seg: s.seg,
                        dc: &raw const dc,
                        page: page as i32,
                        off: off as i32,
                        legacy: s.legacy,
                        nf: s.nf,
                        field: s.field,
                        out: &raw mut dl,
                        _err: &mut *err,
                    }))?;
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
        unsafe {
            if let Some(cb) = (*s.sink).postings {
                let sw = &*s.w;
                status_ok(seg_sink_postings(SegSinkPostingsArgs {
                    cb,
                    arg: s.arg,
                    keys: sw.keys,
                    tf: sw.tf,
                    dl: sw.dl,
                    pos: if haspos { sw.pos } else { ptr::null() },
                    plen: if haspos { sw.plen } else { ptr::null() },
                    n: s.n as i32,
                    err: &mut *err,
                }))?;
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
    unsafe {
        let k = crate::chunk::sift_grp_count(g) as u32;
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
                &mut *err,
            )?;
        }
        status_ok(seg_post_group_tf(pc, sw.gtf, err))?;
    }
    Ok(())
}
#[inline]
unsafe fn cur_next_grp(
    cur: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<Option<*const SiftGrp>, SiftStatus> {
    let mut g = ptr::null();
    status_ok(unsafe { seg_cur_next(cur, &raw mut g, err) })?;
    Ok((!g.is_null()).then_some(g))
}
pub(super) unsafe fn stream_live_count(
    s: &mut CStream,
    pc: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    let mut live = 0u64;
    unsafe {
        let cur = crate::posting_api::sift_post_cursor(pc.cast()).cast();
        while let Some(g) = cur_next_grp(cur, err)? {
            let gr = &*g;
            live += if seg_sb_dirty_rs(&mut *s.seg, gr.gid, err)? {
                seg_live_count_rs(&mut *s.seg, gr, gr.pages.as_ptr(), &mut *err)?
            } else {
                u64::from(crate::chunk::sift_grp_count(gr) as u32)
            };
        }
        crate::posting_tf_api::sift_post_rewind(pc.cast());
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
    unsafe {
        let env = &mut *arg.cast::<StreamTermEnv>();
        if env.status != SiftStatus::Ok {
            return false;
        }
        let s = &mut *env.s;
        let err = env.err;
        let res = (|| -> Result<(), SiftStatus> {
            let mut pc = ptr::null_mut();
            status_ok(seg_post_open(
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
            let mut pr = ptr::null_mut();
            if haspos {
                status_ok(seg_post_pos_reader(
                    pc.cast(),
                    (*s.w).tcxt,
                    &raw mut pr,
                    err,
                ))?;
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
                status_ok(seg_sink_term(cb, s.arg, term, len, &raw const live, err))?;
            }
            s.streaming = !buffered;
            if buffered || live.df > 0 {
                let cur = crate::posting_api::sift_post_cursor(pc.cast()).cast();
                while let Some(g_ptr) = cur_next_grp(cur, err)? {
                    let g = &*g_ptr;
                    let docs = &*sbdocs_get_rs(&mut s.dc, g.gid, err)?;
                    stream_group_tf(s, pc, g, err)?;
                    let mut rank = 0u32;
                    for w_idx in 0..STREAM_SLICES {
                        rank += stream_slice_add(StreamSliceAddArgs {
                            s,
                            g,
                            e: docs,
                            w_idx,
                            rank,
                            group_rank: 0,
                            pr,
                            err,
                        })?;
                        if !buffered {
                            stream_flush_rs(s, haspos, err)?;
                        }
                    }
                }
            }
            if buffered && s.n > 0 {
                live.df = s.n;
                if let Some(cb) = (*s.sink).term {
                    status_ok(seg_sink_term(cb, s.arg, term, len, &raw const live, err))?;
                }
                stream_flush_rs(s, haspos, err)?;
            }
            pg_mcxt_reset((*s.w).tcxt);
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
unsafe fn flush_docs(
    s: &CStream,
    keys: &[u64],
    dl: &[u16],
    fdl: &[u16],
    n: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let Some(cb) = (*s.sink).docs else {
            return Ok(());
        };
        let fp = if s.nf > 0 { fdl.as_ptr() } else { ptr::null() };
        status_ok(seg_sink_docs(
            cb,
            s.arg,
            keys.as_ptr(),
            dl.as_ptr(),
            fp,
            n as i32,
            err,
        ))
    }
}
pub unsafe fn sift_rs_r3_seg_readers(
    budget: usize,
    depth: c_int,
    out: *mut *mut CSiftSegReaders,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cur = pg_mcxt_current();
        let raw = match crate::host::host_alloc_typed::<CSiftSegReaders>(cur, 1, true, false, err) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let pool = &mut *raw;
        pool.cxt = cur;
        pool.want = depth;
        let dcxt = match crate::host::host_mcxt_create(cur, c"sift doc cache", true, err) {
            Ok(c) => c,
            Err(st) => return st,
        };
        if let Err(st) = docset_init_rs(&mut pool.docs, dcxt, budget, true, err) {
            return st;
        }
        *out = raw;
    }
    SiftStatus::Ok
}
pub unsafe fn sift_rs_r3_seg_stream(
    seg: *mut CSiftSegment,
    budget: usize,
    sink: *const CSiftSegSink,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut cxt = ptr::null_mut();
        crate::try_status!(pg_mcxt_create(
            pg_mcxt_current(),
            c"sift stream".as_ptr(),
            false,
            &raw mut cxt,
            err,
        ));
        let old = pg_mcxt_switch(cxt);
        let res = (|| -> Result<(), SiftStatus> {
            let mut s = <CStream as FromZeros>::new_zeroed();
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
            status_ok(seg_index_nfields(seg, &raw mut s.nf, err))?;
            if s.nf > 0 && (*seg).fmt < SIFT_SEGFMT_FIELDDL {
                status_ok(seg_legacy_field_dl(seg, s.nf, cxt, &raw mut s.legacy, err))?;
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
            let mut ch = <CSiftDocChunk as FromZeros>::new_zeroed();
            while sb <= sb_hi && seg_docs_next_rs(&mut *seg, sb, &mut ch, err)? {
                ch.dirty = ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0;
                for p in 0..SIFT_SB_PAGES {
                    if ((ch.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                        continue;
                    }
                    let mut live = [0u64; SIFT_OFFMASK_WORDS];
                    let mut row = ptr::null();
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
                                status_ok(seg_doc_fields(SegDocFieldsArgs {
                                    seg: &mut *seg,
                                    dc: &raw const ch,
                                    page: p as i32,
                                    off: o as i32,
                                    legacy: s.legacy,
                                    nf: s.nf,
                                    out: fdl_vec.as_mut_ptr().add(n * (s.nf as usize)),
                                    _err: err,
                                }))?;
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
                let st = seg_dict_scan((*seg).dict, stream_term_cb, (&raw mut env).cast(), err);
                if env.status != SiftStatus::Ok {
                    return Err(env.status);
                }
                st.into_result()?;
            }
            Ok(())
        })();
        pg_mcxt_switch(old);
        pg_mcxt_delete(cxt);
        res.err().unwrap_or(SiftStatus::Ok)
    }
}
