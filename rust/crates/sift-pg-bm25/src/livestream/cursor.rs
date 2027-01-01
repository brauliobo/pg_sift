use super::doccache::{doccache_init_rs, sbdocs_get_rs};
use super::stream::{stream_group_tf, stream_live_count, stream_slice_add, work_new_rs};
use super::{CSiftSegCursor, CSiftSegReaders, STREAM_SLICES, doccache_release, sift_seg_cursor_close};
use crate::bitmap_api::cur_next;
use crate::fielddl_api::sift_seg_legacy_field_dl;
use crate::fielddl_api::{sift_seg_doc_fields, sift_seg_index_nfields};
use crate::host::{
    alloc_typed, check_interrupts_err, mcxt_create, own_box, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset,
    res_to_status,
};
use crate::livebounds_api::seg_post_open;
use crate::liveness::{seg_live_totals_rs, seg_page_live_rs};
use crate::pos_api::{sift_post_pos_reader, sift_post_pos_record};
use crate::seg_abi::{
    CSiftSegment, SIFT_FIELD_BASE, SIFT_SB_PAGES, SIFT_SEG_DIRTY, SIFT_SEGFMT_FIELDDL, SIFT_SEGFMT_LIVEROWS,
    SIFT_TERM_POS, sift_field_term,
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
        c.pc = seg_post_open(&mut *c.s.seg, &c.found, (*w).tcxt.as_ref(), true);
        c.pr = ptr::null_mut();
        c.s.n = 0;
        c.ri = 0;
        c.group_rank = 0;
        c.g = ptr::null();
    }
    Ok(())
}
pub(crate) unsafe fn open_cursor<'a>(
    seg: &'a mut CSiftSegment,
    pool: Option<core::ptr::NonNull<CSiftSegReaders>>,
    lo: Option<&[u8]>,
) -> Result<&'a mut CSiftSegCursor, SiftError> {
    unsafe {
        let seg = core::ptr::from_mut(seg);
        let pool = pool.map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr);
        let cxt = mcxt_create(pg_mcxt_current().as_ref(), c"sift cursor", true)?;
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cxt);
        let res = (|| -> Result<&mut CSiftSegCursor, SiftError> {
            let raw = alloc_typed::<CSiftSegCursor>(cxt.as_ref(), 1, true, false)?;
            let c = &mut *raw;
            c.cxt = cxt;
            c.pool = pool;
            c.s.seg = seg;
            c.s.dirty = ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0;
            c.s.nf = sift_seg_index_nfields(seg);
            let shared = if !pool.is_null() { &raw mut (*pool).docs } else { ptr::null_mut() };
            doccache_init_rs(&mut c.s.dc, seg, cxt.as_ref(), 0, shared)?;
            c.page = SIFT_SB_PAGES as i32;
            c.wd = SIFT_OFFMASK_WORDS as i32;
            c.next_sb = (*(*seg).hdr).sb_lo;
            if !pool.is_null() {
                c.dit = own_box(cxt.as_ref(), (*seg).dict_mut().iter(lo)?)?;
            }
            Ok(c)
        })();
        drop(_old_mcxt);
        if res.is_err() {
            pg_mcxt_delete(cxt);
        }
        res
    }
}
impl CSiftSegCursor {
    pub(crate) unsafe fn next_doc(&mut self) -> Result<Option<(u64, u16, &[u16])>, SiftError> {
        unsafe {
            let c = self;
            let seg = &mut *c.s.seg;
            if c.s.nf > 0 && c.s.legacy.is_null() && seg.fmt < SIFT_SEGFMT_FIELDDL {
                c.s.legacy = sift_seg_legacy_field_dl(seg, c.s.nf, c.cxt.as_ref());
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
                    sift_seg_release_sb(&mut *seg);
                    return Ok(None);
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
            if seg.first_live == 0 {
                seg.first_live = k;
            }
            let dl = *c.row.add(o);
            if c.s.nf > 0 {
                sift_seg_doc_fields(seg, &raw const c.ch, c.page, o as i32, c.s.legacy, c.s.nf, c.fdl.as_mut_ptr());
            }
            Ok(Some((k, dl, &c.fdl[..c.s.nf.max(0) as usize])))
        }
    }
    pub(crate) unsafe fn next_term(&mut self) -> Result<Option<(&[u8], u64, bool)>, SiftError> {
        unsafe {
            let c = self;
            if !c.s.w.is_null() {
                return Err(SiftError::invariant("sift: a merge input left its postings unread"));
            }
            loop {
                let dict = (*c.s.seg).dict_mut();
                let Some((found, meta)) = (*c.dit).advance(dict, None, None)? else {
                    return Ok(None);
                };
                c.found = meta;
                let b0 = found[0];
                c.s.field =
                    if sift_field_term(b0, c.s.nf.max(0) as usize) { c_int::from(b0 - SIFT_FIELD_BASE) } else { -1 };
                let mut live = true;
                if c.s.dirty && (c.found.flags & SIFT_TERM_POS) == 0 {
                    term_open(c)?;
                    let cnt = stream_live_count(&mut c.s, c.pc);
                    term_close(c);
                    live = cnt? != 0;
                }
                if live {
                    return Ok(Some((found, u64::from(c.found.df), c.found.flags & SIFT_TERM_POS != 0)));
                }
            }
        }
    }
    pub(crate) unsafe fn next_posting(&mut self) -> Result<Option<(u64, u8, u16)>, SiftError> {
        unsafe {
            let c = self;
            if c.s.w.is_null() {
                if c.s.field >= 0 && c.s.legacy.is_null() && (*c.s.seg).fmt < SIFT_SEGFMT_FIELDDL {
                    c.s.legacy = sift_seg_legacy_field_dl(c.s.seg, c.s.nf, c.cxt.as_ref());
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
                    let cur = crate::posting_api::sift_post_cursor(c.pc);
                    c.g = cur_next(cur);
                    if c.g.is_null() {
                        term_close(c);
                        return Ok(None);
                    }
                    stream_group_tf(&mut c.s, c.pc, &*c.g)?;
                    c.w = 0;
                    c.rank = 0;
                }
                let docs = &*sbdocs_get_rs(&mut c.s.dc, (*c.g).gid)?;
                let w_idx = c.w as usize;
                c.w += 1;
                let added =
                    stream_slice_add(&mut c.s, &*c.g, docs, w_idx, c.rank, c.group_rank, ptr::null_mut(), None)?;
                c.rank += added;
            }
            let (sw, ri) = (&*c.s.w, c.ri as usize);
            c.ri += 1;
            Ok(Some((*sw.keys.add(ri), *sw.tf.add(ri), *sw.dl.add(ri))))
        }
    }
    pub(crate) unsafe fn posting_positions(&mut self) -> &[u8] {
        unsafe {
            let c = self;
            let sw = &*c.s.w;
            let ri = c.ri as usize - 1;
            if (c.found.flags & SIFT_TERM_POS) != 0 {
                if c.pr.is_null() {
                    c.pr = sift_post_pos_reader(c.pc.cast(), crate::host::context_ptr(sw.tcxt.as_ref()));
                }
                let mut len = 0;
                let ptr = sift_post_pos_record(c.pr, *sw.plen.add(ri), &mut len);
                opt_slice(ptr, len as usize)
            } else {
                &[]
            }
        }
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
        let c = match open_cursor(s, None, None) {
            Ok(c) => c,
            Err(e) => return sift_pg_base::guard::write_error(err, &e),
        };
        let (mut n, mut sum) = (0u64, 0u64);
        loop {
            let dl = match c.next_doc() {
                Ok(Some((_, dl, _))) => dl,
                Ok(None) => break,
                Err(e) => {
                    sift_seg_cursor_close(c);
                    return sift_pg_base::guard::write_error(err, &e);
                }
            };
            n += 1;
            sum += u64::from(dl);
        }
        sift_seg_cursor_close(c);
        *ndocs = n;
        *sum_dl = sum;
    }
    SiftStatus::Ok
}
