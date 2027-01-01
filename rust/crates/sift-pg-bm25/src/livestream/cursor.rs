use super::doccache::{doccache_init_rs, sbdocs_get_rs};
use super::stream::{stream_group_tf, stream_live_count, stream_slice_add, work_new_rs};
use super::{CSiftSegCursor, CSiftSegReaders, STREAM_SLICES, doccache_release, sift_seg_cursor_close};
use crate::SiftTermInfo;
use crate::host::{
    alloc_typed, check_interrupts_err, mcxt_create, own_box, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset,
    res_out_to_status, res_to_status,
};
use crate::liveness::{seg_live_totals_rs, seg_page_live_rs};
use crate::seg_abi::{
    CSiftSegment, SIFT_FIELD_BASE, SIFT_SB_PAGES, SIFT_SEG_DIRTY, SIFT_SEGFMT_FIELDDL, SIFT_SEGFMT_LIVEROWS,
    SIFT_TERM_POS, seg_cur_next, seg_doc_fields, seg_index_nfields, seg_legacy_field_dl, seg_post_open,
    seg_post_pos_reader, seg_post_pos_record, sift_field_term,
};
use crate::segment::{seg_docs_next_rs, seg_page_rs, sift_seg_release_sb};
use core::ffi::c_int;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
pub(super) fn term_close(c: &mut CSiftSegCursor) {
    unsafe {
        if !c.s.w.is_null() {
            pg_mcxt_reset((*c.s.w).tcxt);
            (*c.s.w).next = (*c.pool).free;
            (*c.pool).free = c.s.w;
        }
        doccache_release(&raw mut c.s.dc);
        c.s.w = ptr::null_mut();
        c.pc = ptr::null_mut();
        c.pr = ptr::null_mut();
    }
}
pub(super) unsafe fn term_open(c: &mut CSiftSegCursor) -> Result<(), SiftError> {
    unsafe {
        let pool = &mut *c.pool;
        let w = if !pool.free.is_null() {
            let head = pool.free;
            pool.free = (*head).next;
            head
        } else {
            if pool.made >= pool.want {
                return Err(SiftError::invariant("sift: merge inputs exceed their planned overlap depth"));
            }
            let nw = work_new_rs(pool.cxt.as_ref())?;
            pool.made += 1;
            nw
        };
        c.s.w = w;
        c.pc = seg_post_open(c.s.seg, &raw const c.found, (*w).tcxt.as_ref(), true);
        c.pr = ptr::null_mut();
        c.s.n = 0;
        c.ri = 0;
        c.group_rank = 0;
        c.g = ptr::null();
    }
    Ok(())
}
pub unsafe fn sift_rs_r3_seg_cursor(
    seg: *mut CSiftSegment,
    pool: *mut CSiftSegReaders,
    lo: *const u8,
    lolen: c_int,
    out: *mut *mut CSiftSegCursor,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cxt = match mcxt_create(pg_mcxt_current().as_ref(), c"sift cursor", true) {
            Ok(c) => c,
            Err(e) => return sift_pg_base::guard::write_error(err, &e),
        };
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cxt);
        let res = (|| -> Result<*mut CSiftSegCursor, SiftError> {
            let raw = alloc_typed::<CSiftSegCursor>(cxt.as_ref(), 1, true, false)?;
            let c = &mut *raw;
            c.cxt = cxt;
            c.pool = pool;
            c.s.seg = seg;
            c.s.dirty = ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0;
            c.s.nf = seg_index_nfields(seg);
            let shared = if !pool.is_null() { &raw mut (*pool).docs } else { ptr::null_mut() };
            doccache_init_rs(&mut c.s.dc, seg, cxt.as_ref(), 0, shared)?;
            c.page = SIFT_SB_PAGES as i32;
            c.wd = SIFT_OFFMASK_WORDS as i32;
            c.next_sb = (*(*seg).hdr).sb_lo;
            if !pool.is_null() {
                let lo = (!lo.is_null()).then(|| opt_slice(lo, lolen.max(0) as usize));
                c.dit = own_box(cxt.as_ref(), (*seg).dict_mut().iter(lo)?)?;
            }
            Ok(raw)
        })();
        drop(_old_mcxt);
        if res.is_err() {
            pg_mcxt_delete(cxt);
        }
        res_out_to_status(res, out, err)
    }
}
pub unsafe fn sift_rs_r3_seg_cursor_doc(
    c: *mut CSiftSegCursor,
    key: *mut u64,
    dl: *mut u16,
    fdl: *mut *const u16,
    out_ok: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        res_out_to_status(
            (|| -> Result<bool, SiftError> {
                let c = &mut *c;
                let seg = &mut *c.s.seg;
                if c.s.nf > 0 && c.s.legacy.is_null() && seg.fmt < SIFT_SEGFMT_FIELDDL {
                    c.s.legacy = seg_legacy_field_dl(seg, c.s.nf, c.cxt.as_ref());
                }
                while c.m == 0 {
                    c.wd += 1;
                    if (c.wd as usize) < SIFT_OFFMASK_WORDS {
                        c.m = c.live[c.wd as usize];
                        continue;
                    }
                    c.page += 1;
                    while (c.page as usize) < SIFT_SB_PAGES {
                        let p = c.page as usize;
                        if ((c.ch.pagemask[p / 64] >> (p % 64)) & 1) != 0 {
                            break;
                        }
                        c.page += 1;
                    }
                    if (c.page as usize) < SIFT_SB_PAGES {
                        seg_page_rs(seg, &c.ch, c.page as usize, c.live.as_mut_ptr(), &raw mut c.row)?;
                        if c.ch.dirty {
                            seg_page_live_rs(seg, &c.ch, c.page as usize, c.live.as_mut_ptr())?;
                        }
                        c.wd = 0;
                        c.m = c.live[0];
                        continue;
                    }
                    if c.docs_started {
                        c.next_sb = c.ch.sb + 1;
                    }
                    let sb_hi = (*seg.hdr).sb_hi;
                    let got = if c.next_sb > sb_hi { false } else { seg_docs_next_rs(seg, c.next_sb, &mut c.ch)? };
                    if !got {
                        sift_seg_release_sb(seg);
                        return Ok(false);
                    }
                    c.docs_started = true;
                    c.ch.dirty = (seg.entry.flags & SIFT_SEG_DIRTY) != 0;
                    c.page = -1;
                    c.wd = SIFT_OFFMASK_WORDS as i32;
                    check_interrupts_err()?;
                }
                let o = (c.wd as usize) * 64 + c.m.trailing_zeros() as usize;
                c.m &= c.m - 1;
                let k = (u64::from(c.ch.sb * (SIFT_SB_PAGES as u32) + (c.page as u32)) << 16) | ((o + 1) as u64);
                *key = k;
                if seg.first_live == 0 {
                    seg.first_live = k;
                }
                *dl = *c.row.add(o);
                if c.s.nf > 0 {
                    seg_doc_fields(seg, &raw const c.ch, c.page, o as i32, c.s.legacy, c.s.nf, c.fdl.as_mut_ptr());
                    *fdl = c.fdl.as_ptr();
                } else {
                    *fdl = ptr::null();
                }
                Ok(true)
            })(),
            out_ok,
            err,
        )
    }
}
pub unsafe fn sift_rs_r3_seg_cursor_term(
    c: *mut CSiftSegCursor,
    term: *mut *const u8,
    len: *mut c_int,
    info: *mut SiftTermInfo,
    out_ok: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let c = &mut *c;
        res_out_to_status(
            (|| -> Result<bool, SiftError> {
                if !c.s.w.is_null() {
                    return Err(SiftError::invariant("sift: a merge input left its postings unread"));
                }
                loop {
                    let dict = (*c.s.seg).dict_mut();
                    let Some((found, meta)) = (*c.dit).advance(dict, None, None)? else {
                        return Ok(false);
                    };
                    (*term, *len, c.found) = (found.as_ptr(), found.len() as c_int, meta);
                    let b0 = found[0];
                    c.s.field = if sift_field_term(b0, c.s.nf.max(0) as usize) {
                        c_int::from(b0 - SIFT_FIELD_BASE)
                    } else {
                        -1
                    };
                    let mut live = true;
                    if c.s.dirty && (c.found.flags & SIFT_TERM_POS) == 0 {
                        term_open(c)?;
                        let cnt = stream_live_count(&mut c.s, c.pc);
                        term_close(c);
                        live = cnt? != 0;
                    }
                    if live {
                        *info = c.found;
                        return Ok(true);
                    }
                }
            })(),
            out_ok,
            err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_r3_seg_cursor_posting(
    c: *mut CSiftSegCursor,
    key: *mut u64,
    tf: *mut u8,
    dl: *mut u16,
    rec: *mut *const u8,
    len: *mut u32,
    out_ok: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        res_out_to_status(
            (|| -> Result<bool, SiftError> {
                let c = &mut *c;
                if c.s.w.is_null() {
                    if c.s.field >= 0 && c.s.legacy.is_null() && (*c.s.seg).fmt < SIFT_SEGFMT_FIELDDL {
                        c.s.legacy = seg_legacy_field_dl(c.s.seg, c.s.nf, c.cxt.as_ref());
                    }
                    term_open(c)?;
                }
                while c.ri == c.s.n {
                    c.s.n = 0;
                    c.ri = 0;
                    if c.g.is_null() || (c.w as usize) == STREAM_SLICES {
                        if !c.g.is_null() {
                            c.group_rank += c.rank;
                        }
                        check_interrupts_err()?;
                        let cur = crate::posting_api::sift_post_cursor(c.pc.cast()).cast();
                        c.g = seg_cur_next(cur);
                        if c.g.is_null() {
                            term_close(c);
                            return Ok(false);
                        }
                        stream_group_tf(&mut c.s, c.pc, &*c.g)?;
                        c.w = 0;
                        c.rank = 0;
                    }
                    let docs = &*sbdocs_get_rs(&mut c.s.dc, (*c.g).gid)?;
                    let w_idx = c.w as usize;
                    c.w += 1;
                    let added = stream_slice_add(&mut c.s, &*c.g, docs, w_idx, c.rank, c.group_rank, ptr::null_mut())?;
                    c.rank += added;
                }
                let (sw, ri) = (&*c.s.w, c.ri as usize);
                *key = *sw.keys.add(ri);
                *tf = *sw.tf.add(ri);
                *dl = *sw.dl.add(ri);
                if (c.found.flags & SIFT_TERM_POS) != 0 {
                    if c.pr.is_null() {
                        c.pr = seg_post_pos_reader(c.pc.cast(), sw.tcxt.as_ref());
                    }
                    *rec = seg_post_pos_record(c.pr, *sw.plen.add(ri), len);
                } else {
                    *rec = ptr::null();
                    *len = 0;
                }
                c.ri += 1;
                Ok(true)
            })(),
            out_ok,
            err,
        )
    }
}
pub unsafe fn sift_rs_r3_seg_live_stats(
    seg: *mut CSiftSegment,
    ndocs: *mut u64,
    sum_dl: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let s = &mut *seg;
        if (s.entry.flags & SIFT_SEG_DIRTY) == 0 || s.fmt >= SIFT_SEGFMT_LIVEROWS {
            return res_to_status(seg_live_totals_rs(s, ndocs, sum_dl), err);
        }
        let mut c = ptr::null_mut();
        let st = sift_rs_r3_seg_cursor(s, ptr::null_mut(), ptr::null(), 0, &raw mut c, &mut *err);
        if st != SiftStatus::Ok {
            return st;
        }
        let (mut n, mut sum) = (0u64, 0u64);
        loop {
            let (mut key, mut dl, mut fdl, mut ok) = (0u64, 0u16, ptr::null(), false);
            let st = sift_rs_r3_seg_cursor_doc(c, &raw mut key, &raw mut dl, &raw mut fdl, &raw mut ok, &mut *err);
            if st != SiftStatus::Ok {
                sift_seg_cursor_close(c);
                return st;
            }
            if !ok {
                break;
            }
            n += 1;
            sum += u64::from(dl);
        }
        sift_seg_cursor_close(c);
        *ndocs = n;
        *sum_dl = sum;
    }
    SiftStatus::Ok
}
