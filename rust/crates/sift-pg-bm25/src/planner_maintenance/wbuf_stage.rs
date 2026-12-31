use super::wbuf::{
    BLCKSZ, SELF_PROMOTE_MIN_DOCS, SELF_PROMOTE_SEALED, SIFT_PAGE_PAYLOAD, SIFT_WBUF_FORMAT_WIDE, STAGE_BYTES,
    STAGE_HDR, STAGE_SLOTS, STAGES, StageFill, StagePageBuf, WbufPageHeader, WbufStageSlot, append_recs,
    compute_wide_bloom, get_hint, limit_pages, lock_open_tail, page_put_piece, wbuf_append, with_term_sizes,
};
use super::wbuf_open::wbuf_open_add;
use super::wread::hdr_size;
use super::{hook_dispatch, host};
use crate::SiftTermFreq;
use crate::guard::opt_slice;
use crate::planner_maintenance::write_buffer::{self, InsertCall, Prepared};
use crate::text_index::TextIndex;
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_bm25::wbuf_codec::{wbuf_fit_piece, wbuf_terms_pos_inlineable};
use sift_bm25::wbuf_read::{SIFT_WBUF_WIDE_WORDS, wbuf_stage_take};
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, OpenRel};
/* ---- Statement-level page staging ---- */
fn stage_info(page: &mut StagePageBuf) -> Result<(usize, *mut u8), SiftError> {
    let r = host::page_view(page.0.as_mut_ptr().cast());
    Ok((r.used as usize, r.data.cast()))
}
fn stage_clear(page: &mut StagePageBuf) -> Result<(), SiftError> {
    write_buffer::init_page(page.0.as_mut_ptr().cast(), STAGE_HDR as u64)?;
    Ok(())
}
fn flush_stage_slot(index: &TextIndex, s: &mut WbufStageSlot) -> Result<bool, SiftError> {
    let (used, pdata) = stage_info(&mut s.page)?;
    let total = used.saturating_sub(STAGE_HDR);
    if total == 0 {
        return Ok(false);
    }
    let q = write_buffer::quarantined(index)?;
    if q {
        stage_clear(&mut s.page)?;
        return Ok(false);
    }
    let mut hint = unsafe { *get_hint(index)? };
    let (mut buf, lane) = lock_open_tail(index, &mut hint)?;
    let mut crossed = false;
    let binfo = host::buffer_page(i64::from(buf));
    let broom = SIFT_PAGE_PAYLOAD.saturating_sub(binfo.used as usize);
    let recs_ptr = unsafe { pdata.add(STAGE_HDR) };
    let rslice = unsafe { opt_slice(recs_ptr, total) };
    let (take_bytes, take_docs, take_dl) = wbuf_stage_take(rslice, broom);
    let sh_bloom = unsafe { (*pdata.cast::<WbufPageHeader>()).bloom };
    let loc = unsafe { *crate::dispatch::io::pg_rel_locator(index.as_ptr()) };
    if take_bytes > 0 {
        let rem = total - take_bytes;
        let ed = host::edit_page(u64::from(hint.format), i64::from(buf))?;
        append_recs(
            ed.page,
            ed.data.cast(),
            ed.used as usize,
            hint.format,
            &rslice[..take_bytes],
            take_docs,
            take_dl,
            &sh_bloom,
        )?;
        write_buffer::end_edit(index, ed.edit)?;
        wbuf_open_add(&loc, hint.seg_gen, u64::from(take_docs), u64::from(take_dl))?;
        if rem > 0 {
            unsafe {
                ptr::copy(recs_ptr.add(take_bytes), recs_ptr, rem);
                let sh = &mut *pdata.cast::<WbufPageHeader>();
                sh.ndocs -= take_docs as u16;
                sh.sum_dl -= take_dl;
            }
            host::set_used(s.page.0.as_mut_ptr().cast(), (STAGE_HDR + rem) as u64);
        } else {
            stage_clear(&mut s.page)?;
        }
    }
    let (used2, pdata2) = stage_info(&mut s.page)?;
    let rem2 = used2.saturating_sub(STAGE_HDR);
    if rem2 > 0 {
        let sh = unsafe { &*pdata2.cast::<WbufPageHeader>() };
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
            let binfo2 = host::buffer_page(i64::from(buf));
            unsafe {
                compute_wide_bloom(binfo2.data.cast(), binfo2.used as usize, hint.format, &[], &mut f.wide);
            }
        }
        let lim = limit_pages(index)?;
        let lr = write_buffer::link_lane(
            index,
            (&raw mut f).cast(),
            hint.seg_gen,
            u64::from(hint.hdr),
            hdr_size(hint.format) as u64,
            u64::from(lim),
            i64::from(lane),
            i64::from(buf),
            true,
            crossed,
        )?;
        buf = lr.buffer as i32;
        crossed = lr.crossed;
        wbuf_open_add(&loc, hint.seg_gen, u64::from(f.ndocs), u64::from(f.sum_dl))?;
        stage_clear(&mut s.page)?;
    }
    let fin = hook_dispatch::release_block(i64::from(buf))?;
    hint.tail[lane as usize] = fin as u32;
    unsafe { *get_hint(index)? = hint };
    if crossed {
        write_buffer::after_seal(index, s.stmt_docs >= SELF_PROMOTE_MIN_DOCS)?;
    }
    Ok(crossed)
}
fn flush_slot_by_idx(idx: usize) -> Result<(), SiftError> {
    let slot = STAGES.with(|st| {
        let mut st = st.borrow_mut();
        if st.slots.get(idx).and_then(Option::as_ref).is_some_and(|s| s.relid != 0) {
            st.slots[idx].take()
        } else {
            None
        }
    });
    let Some(mut s) = slot else {
        return Ok(());
    };
    let result = flush_relation(&mut s);
    if result.is_ok() {
        s.relid = 0;
    }
    STAGES.with(|st| {
        let mut st = st.borrow_mut();
        if idx < st.slots.len() {
            st.slots[idx] = Some(s);
        }
    });
    result
}
fn flush_relation(s: &mut WbufStageSlot) -> Result<(), SiftError> {
    let Some(open) = OpenRel::existing(s.relid, LockMode::ROW_EXCLUSIVE)? else { return Ok(()) };
    if let Some(index) = TextIndex::of(&open)? {
        // SAFETY: the index is open.
        let now = unsafe { *crate::dispatch::io::pg_rel_locator(index.as_ptr()) };
        if now == s.locator {
            flush_stage_slot(index, s)?;
        }
    }
    open.keep_lock();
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
    STAGES.with(|st| st.borrow().slots.iter().any(|s| s.as_ref().is_some_and(|slot| slot.relid != 0)))
}
pub(crate) fn free_stages() {
    STAGES.with(|st| st.borrow_mut().slots.clear());
}
pub(crate) fn stage_subxact(is_abort: bool, is_commit: bool, mine: u32, parent: u32) {
    STAGES.with(|st| {
        for s in st.borrow_mut().slots.iter_mut().flatten() {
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
    index: &TextIndex,
    relid: u32,
    loc: CRelFileLocator,
    subid: u32,
    tid: [u16; 3],
    terms: &[SiftTermFreq<'_>],
    dl: u32,
    fdl: &[u16],
    use_pos: bool,
    stmt_docs: u32,
    deferred_seals: &mut u8,
) -> Result<bool, SiftError> {
    write_buffer::touch()?;
    let mut slot = {
        let found = STAGES.with(|st| {
            let mut st = st.borrow_mut();
            if let Some(pos) = st.slots.iter().position(|s| s.as_ref().is_some_and(|slot| slot.relid == relid)) {
                return Some((pos, false));
            }
            if let Some(pos) = st.slots.iter().position(|s| s.as_ref().is_none_or(|slot| slot.relid == 0)) {
                return Some((pos, true));
            }
            if st.slots.len() < STAGE_SLOTS {
                let pos = st.slots.len();
                st.slots.push(Some(WbufStageSlot {
                    relid: 0,
                    locator: loc,
                    subid,
                    stmt_docs: 0,
                    page: Box::new(StagePageBuf([0u8; BLCKSZ])),
                }));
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
                        st.slots[i]
                            .as_mut()
                            .and_then(|slot| stage_info(&mut slot.page).ok())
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
            st.slots[idx].take().unwrap_or_else(|| WbufStageSlot {
                relid: 0,
                locator: loc,
                subid,
                stmt_docs: 0,
                page: Box::new(StagePageBuf([0u8; BLCKSZ])),
            })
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
    let mut placed = false;
    let res = with_term_sizes(terms, |sizes| -> Result<(), SiftError> {
        let store_pos = use_pos && wbuf_terms_pos_inlineable(sizes, fdl.len(), STAGE_BYTES);
        for _attempt in 0..2 {
            let (used, pdata) = stage_info(&mut slot.1.page)?;
            let room = STAGE_BYTES.saturating_sub(used.saturating_sub(STAGE_HDR));
            let fit = wbuf_fit_piece(room, sizes, fdl.len(), store_pos);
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
    });
    STAGES.with(|st| {
        let mut st = st.borrow_mut();
        if slot.0 < st.slots.len() {
            st.slots[slot.0] = Some(slot.1);
        }
    });
    res?;
    if placed {
        return Ok(false);
    }
    wbuf_append(index, tid, terms, dl, fdl)
}
/// # Safety
/// `call` must hold the arguments of `aminsert`.
pub(super) unsafe fn aminsert(call: &InsertCall<'_>) -> Result<bool, SiftError> {
    // SAFETY: the caller passes the arguments of `aminsert`, and nothing else uses the state meanwhile.
    let (mut state, info) = match unsafe { write_buffer::insert_state(call) }? {
        Ok(state) => state,
        Err(skipped) => return Ok(skipped),
    };
    let state = state.get().ok_or_else(|| SiftError::invariant("the inserts have ended"))?;
    // SAFETY: as above.
    let row = match unsafe { write_buffer::prepare_insert(state, &info, call) }? {
        Prepared::Write(row) => row,
        Prepared::Answer(answer) => return Ok(answer),
    };
    let index = call.index;
    let (terms, dl, lengths) = (&*row.document.terms, row.document.length, row.lengths);
    let (unique, unique_key, stmt_docs, mut defer) = (row.unique, row.unique_key, row.stmt_docs, row.deferred_seals);
    // SAFETY: the caller holds the index open and passes the address of the row.
    let (tid, loc) = unsafe { (*call.tid.cast::<[u16; 3]>(), *crate::dispatch::io::pg_rel_locator(index.as_ptr())) };
    let crossed = if unique_key.is_some() || !row.stage {
        wbuf_append(index, tid, terms, dl, lengths)?
    } else {
        stage_append(index, row.relid, loc, row.subid, tid, terms, dl, lengths, row.positions, stmt_docs, &mut defer)?
    };
    // SAFETY: as above.
    unsafe { write_buffer::finish_insert(state, call, unique_key) }?;
    if crossed {
        write_buffer::after_seal(index, stmt_docs >= SELF_PROMOTE_MIN_DOCS)?;
        if stmt_docs < SELF_PROMOTE_MIN_DOCS && defer < SELF_PROMOTE_SEALED {
            defer += 1;
        }
    }
    if stmt_docs >= SELF_PROMOTE_MIN_DOCS {
        (0..core::mem::take(&mut defer)).try_for_each(|_| write_buffer::promote(index))?;
    }
    state.deferred_seals = defer;
    Ok(unique)
}
