//! Cursor-based live segment merge reader (`CSiftSegCursor`) and live stats.

use crate::r3_bm25_ffi::status::status_ok;
use crate::st_try;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::SiftTermInfo;

use crate::r3_bm25_ffi::host::{
    check_interrupts, r3_host_mcxt_create, r3_host_mcxt_current, r3_host_mcxt_delete,
    r3_host_mcxt_reset, r3_host_mcxt_switch, set_err,
};
use crate::r3_bm25_ffi::liveness::{seg_live_totals_rs, seg_page_live_rs};
use crate::r3_bm25_ffi::seg_abi::{
    CSiftSegment, SIFT_FIELD_BASE, SIFT_SB_PAGES, SIFT_SEG_DIRTY, SIFT_SEGFMT_FIELDDL,
    SIFT_SEGFMT_LIVEROWS, SIFT_TERM_POS, r3_seg_cur_next, r3_seg_dict_iter_new,
    r3_seg_dict_iter_next, r3_seg_doc_fields, r3_seg_index_nfields, r3_seg_legacy_field_dl,
    r3_seg_post_cursor, r3_seg_post_open, r3_seg_post_pos_reader, r3_seg_post_pos_record,
    sift_field_term,
};
use crate::r3_bm25_ffi::segment::{seg_docs_next_rs, seg_page_rs, sift_seg_release_sb};

use super::doccache::{doccache_init_rs, sbdocs_get_rs};
use super::stream::{stream_group_tf, stream_live_count, stream_slice_add, work_new_rs};
use super::{
    CSiftSegCursor, CSiftSegReaders, STREAM_SLICES, doccache_release, sift_seg_cursor_close,
};

pub(super) unsafe fn term_close(c: &mut CSiftSegCursor) {
    // SAFETY: `c.pool` and `c.s.w` are valid when non-null.
    unsafe {
        if !c.s.w.is_null() {
            r3_host_mcxt_reset((*c.s.w).tcxt);
            (*c.s.w).next = (*c.pool).free;
            (*c.pool).free = c.s.w;
        }
        doccache_release(&raw mut c.s.dc);
        c.s.w = ptr::null_mut();
        c.pc = ptr::null_mut();
        c.pr = ptr::null_mut();
    }
}

pub(super) unsafe fn term_open(
    c: &mut CSiftSegCursor,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `c.pool` is valid.
    unsafe {
        let pool = &mut *c.pool;
        let w = if !pool.free.is_null() {
            let head = pool.free;
            pool.free = (*head).next;
            head
        } else {
            if pool.made >= pool.want {
                return Err(set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "sift: merge inputs exceed their planned overlap depth",
                ));
            }
            let nw = work_new_rs(pool.cxt, err)?;
            pool.made += 1;
            nw
        };
        c.s.w = w;
        status_ok(r3_seg_post_open(
            c.s.seg,
            &raw const c.found,
            (*w).tcxt,
            true,
            &raw mut c.pc,
            err,
        ))?;
        c.pr = ptr::null_mut();
        c.s.n = 0;
        c.ri = 0;
        c.group_rank = 0;
        c.g = ptr::null();
    }
    Ok(())
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_cursor(
    seg: *mut CSiftSegment,
    pool: *mut CSiftSegReaders,
    lo: *const u8,
    lolen: c_int,
    out: *mut *mut CSiftSegCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let mut cxt: *mut c_void = ptr::null_mut();
        st_try!(r3_host_mcxt_create(
            r3_host_mcxt_current(),
            c"sift cursor".as_ptr(),
            true,
            &raw mut cxt,
            err,
        ));
        let old = r3_host_mcxt_switch(cxt);
        let res = (|| -> Result<*mut CSiftSegCursor, SiftStatus> {
            let raw = crate::r3_bm25_ffi::host::host_alloc_typed::<CSiftSegCursor>(
                cxt, 1, true, false, err,
            )?;
            let c = &mut *raw;
            c.cxt = cxt;
            c.pool = pool;
            c.s.seg = seg;
            c.s.dirty = ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0;
            status_ok(r3_seg_index_nfields(seg, &raw mut c.s.nf, err))?;
            let shared = if !pool.is_null() {
                &raw mut (*pool).docs
            } else {
                ptr::null_mut()
            };
            doccache_init_rs(&mut c.s.dc, seg, cxt, 0, shared, err)?;
            c.page = SIFT_SB_PAGES as c_int;
            c.wd = SIFT_OFFMASK_WORDS as c_int;
            c.next_sb = (*(*seg).hdr).sb_lo;
            if !pool.is_null() {
                status_ok(r3_seg_dict_iter_new(
                    (*seg).dict,
                    lo,
                    lolen,
                    cxt,
                    &raw mut c.dit,
                    err,
                ))?;
            }
            Ok(raw.cast())
        })();
        r3_host_mcxt_switch(old);
        match res {
            Ok(p) => {
                *out = p;
                SiftStatus::Ok
            }
            Err(st) => {
                r3_host_mcxt_delete(cxt);
                st
            }
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_cursor_doc(
    c: *mut CSiftSegCursor,
    key: *mut u64,
    dl: *mut u16,
    fdl: *mut *const u16,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let c = &mut *c;
        let seg = &mut *c.s.seg;
        if c.s.nf > 0 && c.s.legacy.is_null() && seg.fmt < SIFT_SEGFMT_FIELDDL {
            st_try!(r3_seg_legacy_field_dl(
                seg,
                c.s.nf,
                c.cxt,
                &raw mut c.s.legacy,
                err
            ));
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
                if let Err(st) = seg_page_rs(
                    seg,
                    &c.ch,
                    c.page as usize,
                    c.live.as_mut_ptr(),
                    &raw mut c.row,
                    err,
                ) {
                    return st;
                }
                if c.ch.dirty
                    && let Err(st) =
                        seg_page_live_rs(seg, &c.ch, c.page as usize, c.live.as_mut_ptr(), err)
                {
                    return st;
                }
                c.wd = 0;
                c.m = c.live[0];
                continue;
            }
            if c.docs_started {
                c.next_sb = c.ch.sb + 1;
            }
            let sb_hi = (*seg.hdr).sb_hi;
            let got = if c.next_sb > sb_hi {
                false
            } else {
                match seg_docs_next_rs(seg, c.next_sb, &mut c.ch, err) {
                    Ok(b) => b,
                    Err(st) => return st,
                }
            };
            if !got {
                sift_seg_release_sb(seg);
                *out_ok = false;
                return SiftStatus::Ok;
            }
            c.docs_started = true;
            c.ch.dirty = (seg.entry.flags & SIFT_SEG_DIRTY) != 0;
            c.page = -1;
            c.wd = SIFT_OFFMASK_WORDS as c_int;
            if let Err(st) = check_interrupts(err) {
                return st;
            }
        }
        let o = (c.wd as usize) * 64 + c.m.trailing_zeros() as usize;
        c.m &= c.m - 1;
        let k = (u64::from(c.ch.sb * (SIFT_SB_PAGES as u32) + (c.page as u32)) << 16)
            | ((o + 1) as u64);
        *key = k;
        if seg.first_live == 0 {
            seg.first_live = k;
        }
        *dl = *c.row.add(o);
        if c.s.nf > 0 {
            st_try!(r3_seg_doc_fields(
                seg,
                &raw const c.ch,
                c.page,
                o as c_int,
                c.s.legacy,
                c.s.nf,
                c.fdl.as_mut_ptr(),
                err,
            ));
            *fdl = c.fdl.as_ptr();
        } else {
            *fdl = ptr::null();
        }
        *out_ok = true;
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_cursor_term(
    c: *mut CSiftSegCursor,
    term: *mut *const u8,
    len: *mut c_int,
    info: *mut SiftTermInfo,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let c = &mut *c;
        if !c.s.w.is_null() {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "sift: a merge input left its postings unread",
            );
        }
        loop {
            let mut ok = false;
            let st = r3_seg_dict_iter_next(c.dit, term, len, &raw mut c.found, &raw mut ok, err);
            crate::try_status!(st);
            if !ok {
                *out_ok = false;
                return SiftStatus::Ok;
            }
            let b0 = **term;
            c.s.field = if sift_field_term(b0, c.s.nf.max(0) as usize) {
                c_int::from(b0 - SIFT_FIELD_BASE)
            } else {
                -1
            };
            let mut live = true;
            if c.s.dirty && (c.found.flags & SIFT_TERM_POS) == 0 {
                if let Err(st) = term_open(c, err) {
                    return st;
                }
                let cnt = match stream_live_count(&mut c.s, c.pc, err) {
                    Ok(n) => n,
                    Err(st) => {
                        term_close(c);
                        return st;
                    }
                };
                term_close(c);
                live = cnt != 0;
            }
            if live {
                *info = c.found;
                *out_ok = true;
                return SiftStatus::Ok;
            }
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_r3_seg_cursor_posting(
    c: *mut CSiftSegCursor,
    key: *mut u64,
    tf: *mut u8,
    dl: *mut u16,
    rec: *mut *const u8,
    len: *mut u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let c = &mut *c;
        if c.s.w.is_null() {
            if c.s.field >= 0 && c.s.legacy.is_null() && (*c.s.seg).fmt < SIFT_SEGFMT_FIELDDL {
                st_try!(r3_seg_legacy_field_dl(
                    c.s.seg,
                    c.s.nf,
                    c.cxt,
                    &raw mut c.s.legacy,
                    err
                ));
            }
            if let Err(st) = term_open(c, err) {
                return st;
            }
        }
        while c.ri == c.s.n {
            c.s.n = 0;
            c.ri = 0;
            if c.g.is_null() || (c.w as usize) == STREAM_SLICES {
                if !c.g.is_null() {
                    c.group_rank += c.rank;
                }
                if let Err(st) = check_interrupts(err) {
                    return st;
                }
                let cur = r3_seg_post_cursor(c.pc);
                let mut g: *const SiftGrp = ptr::null();
                let st = r3_seg_cur_next(cur, &raw mut g, err);
                crate::try_status!(st);
                c.g = g;
                if c.g.is_null() {
                    term_close(c);
                    *out_ok = false;
                    return SiftStatus::Ok;
                }
                if let Err(st) = stream_group_tf(&mut c.s, c.pc, &*c.g, err) {
                    return st;
                }
                c.w = 0;
                c.rank = 0;
            }
            let docs = match sbdocs_get_rs(&mut c.s.dc, (*c.g).gid, err) {
                Ok(d) => &*d,
                Err(st) => return st,
            };
            let w_idx = c.w as usize;
            c.w += 1;
            let added = match stream_slice_add(
                &mut c.s,
                &*c.g,
                docs,
                w_idx,
                c.rank,
                c.group_rank,
                ptr::null_mut(),
                err,
            ) {
                Ok(k) => k,
                Err(st) => return st,
            };
            c.rank += added;
        }
        let sw = &*c.s.w;
        let ri = c.ri as usize;
        *key = *sw.keys.add(ri);
        *tf = *sw.tf.add(ri);
        *dl = *sw.dl.add(ri);
        if (c.found.flags & SIFT_TERM_POS) != 0 {
            if c.pr.is_null() {
                st_try!(r3_seg_post_pos_reader(c.pc, sw.tcxt, &raw mut c.pr, err));
            }
            st_try!(r3_seg_post_pos_record(
                c.pr,
                *sw.plen.add(ri),
                len,
                rec,
                err
            ));
        } else {
            *rec = ptr::null();
            *len = 0;
        }
        c.ri += 1;
        *out_ok = true;
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_live_stats(
    seg: *mut CSiftSegment,
    ndocs: *mut u64,
    sum_dl: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let s = &mut *seg;
        if (s.entry.flags & SIFT_SEG_DIRTY) == 0 || s.fmt >= SIFT_SEGFMT_LIVEROWS {
            return seg_live_totals_rs(s, ndocs, sum_dl, err)
                .err()
                .unwrap_or(SiftStatus::Ok);
        }
        let mut c: *mut CSiftSegCursor = ptr::null_mut();
        st_try!(sift_rs_r3_seg_cursor(
            s,
            ptr::null_mut(),
            ptr::null(),
            0,
            &raw mut c,
            err
        ));
        let mut n = 0u64;
        let mut sum = 0u64;
        loop {
            let mut key = 0u64;
            let mut dl = 0u16;
            let mut fdl: *const u16 = ptr::null();
            let mut ok = false;
            let st = sift_rs_r3_seg_cursor_doc(
                c,
                &raw mut key,
                &raw mut dl,
                &raw mut fdl,
                &raw mut ok,
                err,
            );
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
