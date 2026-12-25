//! Statement-level write-buffer staging and `sift_aminsert` (split from `wbuf.rs`).

use core::ffi::c_void;
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_bm25::wbuf_codec::{wbuf_fit_piece, wbuf_terms_pos_inlineable};
use sift_bm25::wbuf_read::{SIFT_WBUF_WIDE_WORDS, wbuf_stage_take};
use sift_host::SiftError;

use super::wbuf::{
    BLCKSZ, SELF_PROMOTE_MIN_DOCS, SELF_PROMOTE_SEALED, SIFT_PAGE_PAYLOAD, SIFT_WBUF_FORMAT_WIDE,
    STAGE_BYTES, STAGE_HDR, STAGE_SLOTS, STAGES, StageFill, StagePageBuf, WbufPageHdr,
    WbufStageSlot, append_recs, compute_wide_bloom, get_hint, limit_pages, lock_open_tail,
    page_put_piece, term_sizes, wbuf_append,
};
use super::wbuf_open::wbuf_open_add;
use super::wread::hdr_size;
use super::{Bm25PgCall, pg_op};
use crate::bm25_engine::SiftTermFreq;
use crate::guard::opt_slice;

/* ---- Statement-level page staging ---- */

fn stage_info(page: &mut StagePageBuf) -> Result<(usize, *mut u8), SiftError> {
    let r = pg_op(5, 6, |c| c.p[0] = page.0.as_mut_ptr().cast())?;
    Ok((r.u[0] as usize, r.p[1].cast()))
}

fn stage_clear(page: &mut StagePageBuf) -> Result<(), SiftError> {
    let _ = pg_op(5, 7, |c| {
        c.p[0] = page.0.as_mut_ptr().cast();
        c.u[0] = STAGE_HDR as u64;
    })?;
    Ok(())
}

fn flush_stage_slot(index: *mut c_void, s: &mut WbufStageSlot) -> Result<bool, SiftError> {
    let (used, pdata) = stage_info(&mut s.page)?;
    let total = used.saturating_sub(STAGE_HDR);
    if total == 0 {
        return Ok(false);
    }
    let q = pg_op(6, 0, |c| c.p[0] = index)?;
    if q.b[0] {
        stage_clear(&mut s.page)?;
        return Ok(false);
    }
    let mut hint = unsafe { *get_hint(index)? };
    let (mut buf, lane) = lock_open_tail(index, &mut hint)?;
    let mut crossed = false;
    let binfo = pg_op(5, 0, |c| c.i[1] = i64::from(buf))?;
    let broom = SIFT_PAGE_PAYLOAD.saturating_sub(binfo.u[0] as usize);
    let recs_ptr = unsafe { pdata.add(STAGE_HDR) };
    let rslice = unsafe { opt_slice(recs_ptr, total) };
    let (take_bytes, take_docs, take_dl) = wbuf_stage_take(rslice, broom);
    let sh_bloom = unsafe { (*pdata.cast::<WbufPageHdr>()).bloom };
    let loc = unsafe { *crate::r3_bm25_ffi::host_ops::io_ops::r3_host_rel_locator(index) };
    if take_bytes > 0 {
        let rem = total - take_bytes;
        let ed = pg_op(5, 2, |c| {
            c.p[0] = index;
            c.i[1] = i64::from(buf);
            c.u[0] = u64::from(hint.format);
        })?;
        append_recs(
            ed.p[1],
            ed.p[2].cast(),
            ed.u[0] as usize,
            hint.format,
            &rslice[..take_bytes],
            take_docs,
            take_dl,
            &sh_bloom,
        )?;
        let _ = pg_op(5, 3, |c| {
            c.p[0] = index;
            c.p[1] = ed.p[0];
        })?;
        wbuf_open_add(&loc, hint.seg_gen, u64::from(take_docs), u64::from(take_dl))?;
        if rem > 0 {
            unsafe {
                ptr::copy(recs_ptr.add(take_bytes), recs_ptr, rem);
                let sh = &mut *pdata.cast::<WbufPageHdr>();
                sh.ndocs -= take_docs as u16;
                sh.sum_dl -= take_dl;
            }
            let _ = pg_op(5, 1, |c| {
                c.p[0] = s.page.0.as_mut_ptr().cast();
                c.u[0] = (STAGE_HDR + rem) as u64;
            })?;
        } else {
            stage_clear(&mut s.page)?;
        }
    }
    let (used2, pdata2) = stage_info(&mut s.page)?;
    let rem2 = used2.saturating_sub(STAGE_HDR);
    if rem2 > 0 {
        let sh = unsafe { &*pdata2.cast::<WbufPageHdr>() };
        let mut f = StageFill {
            recs: unsafe { pdata2.add(STAGE_HDR) },
            bytes: rem2,
            ndocs: u32::from(sh.ndocs),
            sum_dl: sh.sum_dl,
            bloom: sh.bloom,
            format: hint.format,
            wide: [0u64; SIFT_WBUF_WIDE_WORDS],
        };
        if hint.format >= SIFT_WBUF_FORMAT_WIDE {
            let binfo2 = pg_op(5, 0, |c| c.i[1] = i64::from(buf))?;
            unsafe {
                compute_wide_bloom(
                    binfo2.p[1].cast(),
                    binfo2.u[0] as usize,
                    hint.format,
                    &[],
                    &mut f.wide,
                );
            }
        }
        let lim = limit_pages(index)?;
        let lr = pg_op(5, 4, |c| {
            c.p[0] = index;
            c.u[0] = hint.seg_gen;
            c.u[1] = u64::from(hint.hdr);
            c.i[1] = i64::from(lane);
            c.i[2] = i64::from(buf);
            c.u[2] = hdr_size(hint.format) as u64;
            c.u[3] = u64::from(lim);
            c.p[1] = (&raw mut f).cast();
            c.b[0] = true;
            c.b[1] = crossed;
        })?;
        buf = lr.i[3] as i32;
        crossed = lr.b[1];
        wbuf_open_add(&loc, hint.seg_gen, u64::from(f.ndocs), u64::from(f.sum_dl))?;
        stage_clear(&mut s.page)?;
    }
    let fin = pg_op(5, 5, |c| c.i[1] = i64::from(buf))?;
    hint.tail[lane as usize] = fin.u[0] as u32;
    unsafe { *get_hint(index)? = hint };
    if crossed {
        let _ = pg_op(6, 1, |c| {
            c.p[0] = index;
            c.b[0] = s.stmt_docs >= SELF_PROMOTE_MIN_DOCS;
        })?;
    }
    Ok(crossed)
}

fn flush_slot_by_idx(idx: usize) -> Result<(), SiftError> {
    let mut slot = STAGES.with(|st| {
        let mut st = st.borrow_mut();
        let relid = st.slots[idx].relid;
        if relid == 0 {
            return None;
        }
        st.slots[idx].relid = 0;
        let mut dummy = WbufStageSlot {
            relid: 0,
            locator: CRelFileLocator {
                spc_oid: 0,
                db_oid: 0,
                rel_number: 0,
            },
            subid: 0,
            stmt_docs: 0,
            page: Box::new(StagePageBuf([0u8; BLCKSZ])),
        };
        core::mem::swap(&mut st.slots[idx], &mut dummy);
        dummy.relid = relid;
        Some(dummy)
    });
    let Some(ref mut s) = slot else {
        return Ok(());
    };
    let open = pg_op(6, 2, |c| c.u[0] = u64::from(s.relid))?;
    if !open.p[0].is_null() {
        let cur_loc =
            unsafe { *crate::r3_bm25_ffi::host_ops::io_ops::r3_host_rel_locator(open.p[0]) };
        let res = if cur_loc.spc_oid == s.locator.spc_oid
            && cur_loc.db_oid == s.locator.db_oid
            && cur_loc.rel_number == s.locator.rel_number
        {
            flush_stage_slot(open.p[0], s).map(|_| ())
        } else {
            Ok(())
        };
        let _ = pg_op(6, 3, |c| c.p[0] = open.p[0]);
        res?;
    }
    Ok(())
}

pub(crate) fn flush_all_stages() -> Result<(), SiftError> {
    let n = STAGES.with(|st| st.borrow().slots.len());
    for i in 0..n {
        flush_slot_by_idx(i)?;
    }
    Ok(())
}

pub(crate) fn staged_any() -> bool {
    STAGES.with(|st| st.borrow().slots.iter().any(|s| s.relid != 0))
}

pub(crate) fn free_stages() {
    STAGES.with(|st| st.borrow_mut().slots.clear());
}

pub(crate) fn stage_subxact(is_abort: bool, is_commit: bool, mine: u32, parent: u32) {
    STAGES.with(|st| {
        for s in &mut st.borrow_mut().slots {
            if s.relid != 0 && s.subid == mine {
                if is_abort {
                    s.relid = 0;
                } else if is_commit {
                    s.subid = parent;
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn stage_append(
    index: *mut c_void,
    relid: u32,
    loc: CRelFileLocator,
    subid: u32,
    tid: [u16; 3],
    terms: &[SiftTermFreq],
    dl: u32,
    fdl: &[u16],
    use_pos: bool,
    stmt_docs: u32,
    deferred_seals: &mut u8,
) -> Result<bool, SiftError> {
    let _ = pg_op(6, 4, |_| {})?;
    let mut slot = {
        let found = STAGES.with(|st| {
            let mut st = st.borrow_mut();
            if let Some(pos) = st.slots.iter().position(|s| s.relid == relid) {
                return Some((pos, false));
            }
            if let Some(pos) = st.slots.iter().position(|s| s.relid == 0) {
                return Some((pos, true));
            }
            if st.slots.len() < STAGE_SLOTS {
                let pos = st.slots.len();
                st.slots.push(WbufStageSlot {
                    relid: 0,
                    locator: loc,
                    subid,
                    stmt_docs: 0,
                    page: Box::new(StagePageBuf([0u8; BLCKSZ])),
                });
                return Some((pos, true));
            }
            None
        });
        let (idx, is_new) = match found {
            Some(v) => v,
            None => {
                let mut best = 0usize;
                let mut best_bytes = 0usize;
                let n = STAGES.with(|st| st.borrow().slots.len());
                for i in 0..n {
                    let b = STAGES.with(|st| {
                        let mut st = st.borrow_mut();
                        stage_info(&mut st.slots[i].page)
                            .map(|(u, _)| u.saturating_sub(STAGE_HDR))
                            .unwrap_or(0)
                    });
                    if i == 0 || b > best_bytes {
                        best = i;
                        best_bytes = b;
                    }
                }
                flush_slot_by_idx(best)?;
                (best, true)
            }
        };
        let mut s = STAGES.with(|st| {
            let mut st = st.borrow_mut();
            let mut tmp = WbufStageSlot {
                relid: 0,
                locator: loc,
                subid,
                stmt_docs: 0,
                page: Box::new(StagePageBuf([0u8; BLCKSZ])),
            };
            core::mem::swap(&mut st.slots[idx], &mut tmp);
            tmp
        });
        if is_new {
            s.relid = relid;
            s.locator = loc;
            s.stmt_docs = 0;
            stage_clear(&mut s.page)?;
        } else if s.locator.spc_oid != loc.spc_oid
            || s.locator.db_oid != loc.db_oid
            || s.locator.rel_number != loc.rel_number
        {
            s.locator = loc;
            s.stmt_docs = 0;
            stage_clear(&mut s.page)?;
        } else if s.subid != subid {
            flush_stage_slot(index, &mut s)?;
        }
        s.subid = subid;
        s.stmt_docs = stmt_docs;
        (idx, s)
    };
    let sizes = term_sizes(terms);
    let store_pos = use_pos && wbuf_terms_pos_inlineable(&sizes, fdl.len(), STAGE_BYTES);
    let mut placed = false;
    let res = (|| -> Result<(), SiftError> {
        for _attempt in 0..2 {
            let (used, pdata) = stage_info(&mut slot.1.page)?;
            let room = STAGE_BYTES.saturating_sub(used.saturating_sub(STAGE_HDR));
            let fit = wbuf_fit_piece(room, &sizes, fdl.len(), store_pos);
            if fit.count == terms.len() as i32 {
                unsafe {
                    page_put_piece(
                        slot.1.page.0.as_mut_ptr().cast(),
                        pdata,
                        used,
                        0,
                        tid,
                        dl,
                        fdl,
                        false,
                        terms,
                        fit.term_bytes,
                        store_pos,
                        fit.pos_bytes,
                        fit.has_empty,
                    )?;
                }
                placed = true;
                return Ok(());
            }
            if flush_stage_slot(index, &mut slot.1)?
                && stmt_docs < SELF_PROMOTE_MIN_DOCS
                && *deferred_seals < SELF_PROMOTE_SEALED
            {
                *deferred_seals += 1;
            }
        }
        Ok(())
    })();
    STAGES.with(|st| {
        let mut st = st.borrow_mut();
        if slot.0 < st.slots.len() {
            core::mem::swap(&mut st.slots[slot.0], &mut slot.1);
        }
    });
    res?;
    if placed {
        return Ok(false);
    }
    wbuf_append(index, tid, terms, dl, fdl)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn aminsert(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let index = c.p[0];
    let values = c.p[1];
    let isnull = c.p[2];
    let heap_tid = c.p[3];
    let heap = c.p[4];
    let index_info = c.p[5];
    let check_unique = c.i[1];
    let prep = pg_op(6, 5, |x| {
        x.p[0] = index;
        x.p[1] = values;
        x.p[2] = isnull;
        x.p[3] = heap_tid;
        x.p[4] = heap;
        x.p[5] = index_info;
        x.i[1] = check_unique;
    })?;
    if prep.b[0] {
        c.b[0] = prep.b[1];
        return Ok(());
    }
    let tid = unsafe { *heap_tid.cast::<[u16; 3]>() };
    let terms = unsafe { opt_slice(prep.p[0].cast::<SiftTermFreq>(), prep.i[1].max(0) as usize) };
    let dl = prep.u[0] as u32;
    let nfields = prep.i[2].max(0) as usize;
    let fdl = unsafe { opt_slice(prep.p[1].cast::<u16>(), nfields) };
    let keyed = prep.b[1];
    let stage_ok = prep.b[2];
    let use_pos = prep.b[3];
    let relid = prep.u[1] as u32;
    let subid = prep.u[2] as u32;
    let stmt_docs = prep.u[3] as u32;
    let mut deferred_seals = prep.u[4] as u8;
    let unique_ret = prep.i[3] != 0;
    let loc = unsafe { *crate::r3_bm25_ffi::host_ops::io_ops::r3_host_rel_locator(index) };
    let crossed = if keyed || !stage_ok {
        wbuf_append(index, tid, terms, dl, fdl)?
    } else {
        stage_append(
            index,
            relid,
            loc,
            subid,
            tid,
            terms,
            dl,
            fdl,
            use_pos,
            stmt_docs,
            &mut deferred_seals,
        )?
    };
    let mut defer = deferred_seals;
    let _ = pg_op(6, 6, |x| {
        x.p[0] = index;
        x.p[1] = prep.p[2];
        x.b[0] = keyed;
        x.i[1] = check_unique;
        x.u[0] = prep.u[5];
    })?;
    if crossed {
        let _ = pg_op(6, 1, |x| {
            x.p[0] = index;
            x.b[0] = stmt_docs >= SELF_PROMOTE_MIN_DOCS;
        })?;
        if stmt_docs < SELF_PROMOTE_MIN_DOCS && defer < SELF_PROMOTE_SEALED {
            defer += 1;
        }
    }
    if defer > 0 && stmt_docs >= SELF_PROMOTE_MIN_DOCS {
        while defer > 0 {
            defer -= 1;
            let _ = pg_op(6, 7, |x| x.p[0] = index)?;
        }
    }
    let _ = pg_op(6, 8, |x| {
        x.p[0] = index_info;
        x.u[0] = u64::from(defer);
    })?;
    c.b[0] = unique_ret;
    Ok(())
}
