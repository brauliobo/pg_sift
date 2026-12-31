use crate::core::batch::SiftColRowC;
use crate::lane::ops::{sift_lane_next, sift_lane_open};
use crate::store::types::CSiftSegEntry;
use crate::table::col::api::SiftColSchema;
use crate::wbuf::core_wbuf::{
    RowWriteSpec, encode_row_vec, lock_lane_tail_ref, wbuf_flag_overflow_impl, wbuf_key_leaf_ref, wbuf_limit_pages,
    wbuf_new_format, wbuf_payload_key, wbuf_ref_to_arena_impl, wbuf_refresh_impl, wbuf_write_row_impl,
};
use crate::wbuf::{
    SIFT_COL_FORMAT_WBUFKEY, SIFT_COLR_REF, SIFT_COLR_XMIN, SIFT_LANES, SiftCWbufHintC, SiftSegEntryC, WbufKeyC,
    lane_flag_sealed_try, lane_page_head, lane_rotate_try, lane_seal_try, pend_check_slots_try, pend_page_room,
    pend_write_batch_try, recsize, rel_locator, rel_schema_and_hint, rel_set_hint, rel_tablespace,
    relid_by_filenumber_try, reloid_exists_try, seal_limit_try, wbuf_hs, wbuf_rec_flags, wbuf_room,
};
use core::cell::RefCell;
use core::ptr;
use sift_abi::bytes::PageBytes;
use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
const PEND_SLOTS: usize = 8;
const PEND_HEAD: usize = size_of::<CItemPointerData>() + size_of::<u32>();
const PEND_XMIN: u32 = 0x8000_0000;
const PEND_REF: u32 = 0x4000_0000;
const PEND_FLAGS: u32 = PEND_XMIN | PEND_REF;
#[inline]
const fn pend_flags(stored: u32) -> u16 {
    (if (stored & PEND_XMIN) != 0 { SIFT_COLR_XMIN } else { 0 })
        | (if (stored & PEND_REF) != 0 { SIFT_COLR_REF } else { 0 })
}
#[derive(Default)]
struct PendIndex {
    index: u32,
    tablespace: u32,
    loc: CRelFileLocator,
    ovf: u32,
    jnull: u32,
    has_ref: bool,
    buf: Vec<u8>,
}
struct PendState {
    slots: [PendIndex; PEND_SLOTS],
    used: usize,
    enc: Vec<u8>,
}
impl Default for PendState {
    fn default() -> Self {
        Self { slots: core::array::from_fn(|_| PendIndex::default()), used: 0, enc: Vec::new() }
    }
}
sift_pg_base::pg_backend_local! {
    static PEND: RefCell<PendState> = RefCell::new(PendState::default());
}
fn slot_clear(st: &mut PendState, idx: usize) {
    let p = &mut st.slots[idx];
    if p.index != 0 {
        p.index = 0;
        p.ovf = 0;
        p.jnull = 0;
        p.has_ref = false;
        p.buf.clear();
        st.used -= 1;
    }
}
pub fn sift_cwbuf_discard(index: u32) {
    PEND.with(|cell| {
        let mut st = cell.borrow_mut();
        for i in 0..PEND_SLOTS {
            if st.slots[i].index != 0 && (index == 0 || st.slots[i].index == index) {
                slot_clear(&mut st, i);
            }
        }
    });
}
fn slot_meta(i: usize) -> (u32, u32, u32) {
    PEND.with(|cell| {
        let p = &cell.borrow().slots[i];
        (p.index, p.tablespace, p.loc.rel_number)
    })
}
fn cwbuf_pending_impl() -> Result<Option<u32>, SiftError> {
    for i in 0..PEND_SLOTS {
        let (oid, spc, relnum) = slot_meta(i);
        if oid == 0 {
            continue;
        }
        if unsafe { crate::leaf::write_buffer_hooks::HistoricSnapshotActive() } {
            return Ok(Some(oid));
        }
        let file_oid = relid_by_filenumber_try(spc, relnum)?;
        if file_oid != 0 {
            return Ok(Some(file_oid));
        }
        if reloid_exists_try(oid)? {
            return Ok(Some(oid));
        }
        PEND.with(|cell| slot_clear(&mut cell.borrow_mut(), i));
    }
    Ok(None)
}
pub unsafe fn sift_rs_cwbuf_pending(index: *mut u32, out: *mut bool) -> Result<(), SiftError> {
    let got = cwbuf_pending_impl()?;
    unsafe {
        if let Some(oid) = got {
            sift_pg_base::guard::write_opt(index, oid);
            sift_pg_base::guard::write_opt(out, true);
        } else {
            sift_pg_base::guard::write_opt(out, false);
        }
    }
    Ok(())
}
fn rel_loc_oid_spc(index: &HostRel) -> (CRelFileLocator, u32, u32) {
    let mut loc = CRelFileLocator::default();
    let (oid, spc) = unsafe {
        rel_locator(index.as_ptr().cast(), &mut loc);
        (crate::col::pg_prim::sift_cpg_rel_oid(index.as_ptr()), rel_tablespace(index.as_ptr().cast()))
    };
    (loc, oid, spc)
}
fn pend_find(index: &HostRel) -> Result<Option<usize>, SiftError> {
    let (loc, oid, spc) = rel_loc_oid_spc(index);
    let direct = PEND.with(|cell| {
        let st = cell.borrow();
        (0..PEND_SLOTS).find(|&i| st.slots[i].index != 0 && st.slots[i].loc == loc)
    });
    if direct.is_some() {
        return Ok(direct);
    }
    for i in 0..PEND_SLOTS {
        let (slot_oid, slot_spc, slot_relnum) = slot_meta(i);
        if slot_oid == oid && relid_by_filenumber_try(slot_spc, slot_relnum)? == 0 {
            PEND.with(|cell| {
                let mut st = cell.borrow_mut();
                st.slots[i].tablespace = spc;
                st.slots[i].loc = loc;
            });
            return Ok(Some(i));
        }
    }
    Ok(None)
}
#[derive(Copy, Clone)]
struct PendRec {
    tid: CItemPointerData,
    flags: u16,
    stored: usize,
    len: usize,
    off: usize,
}
fn parse_pend_rec(
    index: &HostRel,
    h: &SiftCWbufHintC,
    rows: &[u8],
    pos: usize,
    crossed: &mut bool,
) -> Result<PendRec, SiftError> {
    let tid = unsafe { ptr::read_unaligned(rows[pos..].as_ptr().cast::<CItemPointerData>()) };
    let stored_word =
        u32::from_ne_bytes(rows[pos + size_of::<CItemPointerData>()..pos + PEND_HEAD].try_into().unwrap_or([0; 4]));
    let mut flags = pend_flags(stored_word);
    let stored = (stored_word & !PEND_FLAGS) as usize;
    let (mut len, pay_off) = (stored, pos + PEND_HEAD);
    *crossed |= wbuf_ref_to_arena_impl(index, h.seg_gen, &tid, &rows[pay_off..pay_off + stored], &mut len, &mut flags)?;
    Ok(PendRec { tid, flags, stored, len, off: pay_off })
}
fn pend_flush_slot(index: &HostRel, slot_idx: usize) -> Result<bool, SiftError> {
    unsafe {
        let mut h: SiftCWbufHintC = FromZeros::new_zeroed();
        let schema = &*rel_schema_and_hint(index.as_ptr(), &mut h)?;
        let keyleaf = wbuf_key_leaf_ref(index);
        let (rows, ovf, jnull, has_ref) = PEND.with(|cell| {
            let mut st = cell.borrow_mut();
            let p = &mut st.slots[slot_idx];
            let res = (core::mem::take(&mut p.buf), p.ovf, p.jnull, p.has_ref);
            slot_clear(&mut st, slot_idx);
            res
        });
        pend_check_slots_try(index.as_ptr(), rows.as_ptr(), rows.len())?;
        wbuf_flag_overflow_impl(index, &mut h, ovf, jnull)?;
        let (mut cur, total, mut crossed) = (0usize, rows.len(), false);
        let mut next_rec: Option<(u64, PendRec)> = None;
        let (mut batch_tids, mut batch_flags, mut batch_pays, mut batch_lens, mut batch_keys) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        loop {
            if cur >= total {
                break;
            }
            let (lane, tailbuf) = loop {
                if h.seg_gen == 0 {
                    wbuf_refresh_impl(index, schema, &mut h)?;
                }
                if let Some(got) = lock_lane_tail_ref(index, &mut h, has_ref)? {
                    break got;
                }
            };
            let first = match next_rec.take() {
                Some((ng, nr)) if ng == h.seg_gen => nr,
                _ => parse_pend_rec(index, &h, &rows, cur, &mut crossed)?,
            };
            let mut room = pend_page_room(tailbuf) & !3usize;
            let has_keys = h.format >= SIFT_COL_FORMAT_WBUFKEY as u16;
            if recsize(first.len) > room {
                let key = wbuf_payload_key(schema, keyleaf, first.flags, &rows[first.off..first.off + first.stored]);
                let (wc, tail) = wbuf_write_row_impl(
                    index,
                    &h,
                    &RowWriteSpec {
                        lane,
                        cur_buf: tailbuf,
                        tid: first.tid,
                        flags: first.flags,
                        payload: &rows[first.off..first.off + first.len],
                        key: has_keys.then_some(&key),
                    },
                )?;
                crossed |= wc;
                h.tail[lane as usize] = tail;
                cur += PEND_HEAD + first.stored;
            } else {
                batch_tids.clear();
                batch_flags.clear();
                batch_pays.clear();
                batch_lens.clear();
                batch_keys.clear();
                let mut push_rec = |rec: &PendRec| {
                    batch_tids.push(rec.tid);
                    batch_flags.push(rec.flags);
                    batch_pays.push(rows[rec.off..].as_ptr());
                    batch_lens.push(rec.len);
                    let key = if has_keys {
                        wbuf_payload_key(schema, keyleaf, rec.flags, &rows[rec.off..rec.off + rec.stored])
                    } else {
                        WbufKeyC { leaf: -1, has: false, unknown: false, v: 0 }
                    };
                    batch_keys.push(key);
                };
                push_rec(&first);
                room -= recsize(first.len);
                let mut end = cur + PEND_HEAD + first.stored;
                loop {
                    if end >= total {
                        break;
                    }
                    let r = parse_pend_rec(index, &h, &rows, end, &mut crossed)?;
                    if recsize(r.len) > room {
                        next_rec = Some((h.seg_gen, r));
                        break;
                    }
                    push_rec(&r);
                    room -= recsize(r.len);
                    end += PEND_HEAD + r.stored;
                }
                let tail = pend_write_batch_try(
                    index.as_ptr(),
                    tailbuf,
                    wbuf_hs(h.format),
                    batch_tids.as_ptr(),
                    batch_flags.as_ptr(),
                    batch_pays.as_ptr(),
                    batch_lens.as_ptr(),
                    batch_keys.as_ptr(),
                    has_keys,
                    batch_tids.len() as i32,
                )?;
                h.tail[lane as usize] = tail;
                cur = end;
            }
        }
        rel_set_hint(index.as_ptr(), &h);
        Ok(crossed)
    }
}
pub(crate) fn cwbuf_flush_impl(index: &HostRel) -> Result<bool, SiftError> {
    if let Some(slot) = pend_find(index)? {
        return pend_flush_slot(index, slot);
    }
    Ok(false)
}
pub(crate) fn wbuf_flush_for_read_impl(index: &HostRel) -> Result<(), SiftError> {
    if PEND.with(|cell| cell.borrow().used > 0) {
        let _ = cwbuf_flush_impl(index)?;
    }
    Ok(())
}
pub unsafe fn sift_rs_cwbuf_flush(index: *mut HostRel, out: *mut bool) -> Result<(), SiftError> {
    unsafe {
        let idx = index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?;
        sift_pg_base::guard::write_opt(out, cwbuf_flush_impl(idx)?);
        Ok(())
    }
}
fn cwbuf_pend_ref(
    index: &HostRel,
    href: &mut SiftCWbufHintC,
    schema: &SiftColSchema,
    row: &SiftColRowC,
    xmin: u32,
    is_ref: bool,
) -> Result<(bool, bool), SiftError> {
    let flags = wbuf_rec_flags(xmin, is_ref);
    let empty = wbuf_room(wbuf_hs(wbuf_new_format(index)));
    let (ovf, jnull, len, too_big) = PEND.with(|cell| {
        let mut st = cell.borrow_mut();
        st.enc.clear();
        if (flags & SIFT_COLR_XMIN) != 0 {
            st.enc.extend_from_slice(&xmin.to_ne_bytes());
        }
        let (ovf, jnull) = encode_row_vec(&mut st.enc, schema, row);
        let len = st.enc.len();
        let big = recsize(len) > empty;
        if big && st.enc.capacity() > empty * 4 {
            st.enc = Vec::new();
        }
        (ovf, jnull, len, big)
    });
    if too_big {
        return Ok((false, false));
    }
    let slot_idx = match pend_find(index)? {
        Some(i) => i,
        None => {
            let (loc, oid, spc) = rel_loc_oid_spc(index);
            let alloc = PEND.with(|cell| {
                let mut st = cell.borrow_mut();
                if st.used == PEND_SLOTS {
                    return None;
                }
                let i = (0..PEND_SLOTS).find(|&i| st.slots[i].index == 0)?;
                st.slots[i].index = oid;
                st.slots[i].tablespace = spc;
                st.slots[i].loc = loc;
                st.used += 1;
                Some(i)
            });
            let Some(i) = alloc else {
                return Ok((false, false));
            };
            i
        }
    };
    if href.seg_gen == 0 {
        wbuf_refresh_impl(index, schema, href)?;
    }
    wbuf_flag_overflow_impl(index, href, ovf, jnull)?;
    let stored = (len as u32)
        | (if (flags & SIFT_COLR_XMIN) != 0 { PEND_XMIN } else { 0 })
        | (if (flags & SIFT_COLR_REF) != 0 { PEND_REF } else { 0 });
    let tid = row.tid;
    let need_flush = PEND.with(|cell| {
        let st = &mut *cell.borrow_mut();
        let (slots, enc) = (&mut st.slots, &st.enc);
        let p = &mut slots[slot_idx];
        p.buf.reserve(PEND_HEAD + enc.len());
        let tid_bytes =
            unsafe { crate::guard::opt_slice((&raw const tid).cast::<u8>(), size_of::<CItemPointerData>()) };
        p.buf.extend_from_slice(tid_bytes);
        p.buf.extend_from_slice(&stored.to_ne_bytes());
        p.buf.extend_from_slice(enc);
        p.ovf |= ovf;
        p.jnull |= jnull;
        p.has_ref |= (flags & SIFT_COLR_REF) != 0;
        p.buf.len() >= empty
    });
    let mut crossed = false;
    if need_flush {
        unsafe {
            rel_set_hint(index.as_ptr(), href);
            crossed = pend_flush_slot(index, slot_idx)?;
            let _ = rel_schema_and_hint(index.as_ptr(), href)?;
        }
    }
    Ok((true, crossed))
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_cwbuf_pend(
    index: *mut HostRel,
    h: *mut SiftCWbufHintC,
    schema: *const SiftColSchema,
    row: *const SiftColRowC,
    xmin: u32,
    is_ref: bool,
    crossed: *mut bool,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (idx, href, sref, rref) = (
            index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?,
            h.as_mut().ok_or_else(|| SiftError::invalid("null hint"))?,
            schema.as_ref().ok_or_else(|| SiftError::invalid("null schema"))?,
            row.as_ref().ok_or_else(|| SiftError::invalid("null row"))?,
        );
        let (pended, did_cross) = cwbuf_pend_ref(idx, href, sref, rref, xmin, is_ref)?;
        sift_pg_base::guard::write_opt(crossed, did_cross);
        sift_pg_base::guard::write_opt(out, pended);
        Ok(())
    }
}
pub(crate) fn wbuf_count_rows_impl(index: &HostRel, entry: &SiftSegEntryC, first_only: bool) -> Result<u64, SiftError> {
    let hs = wbuf_hs(u16::from(entry.format));
    unsafe {
        let cs = &*ptr::from_ref(entry).cast::<CSiftSegEntry>();
        let mut lanes = sift_lane_open(index.as_ptr(), cs)?;
        let mut page: PageBytes = [0; BLCKSZ];
        let mut n = 0u64;
        while !first_only || n == 0 {
            if sift_lane_next(index.as_ptr(), cs.generation, &mut lanes, &mut page, hs, None)?.is_none() {
                break;
            }
            n += u64::from(lane_page_head(&page).nrecs);
        }
        Ok(n)
    }
}
pub unsafe fn sift_rs_wbuf_count_rows(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    first_only: bool,
    out: &mut u64,
) -> Result<(), SiftError> {
    *out = wbuf_count_rows_impl(unsafe { &*index }, unsafe { &*entry }, first_only)?;
    Ok(())
}
fn prepare_wbuf_op(index: &HostRel) -> Result<(u16, usize), SiftError> {
    let format = wbuf_new_format(index);
    wbuf_flush_for_read_impl(index)?;
    Ok((format, wbuf_hs(format)))
}
pub unsafe fn sift_rs_cwbuf_seal(index: *mut HostRel, force: bool, out: *mut u64) -> Result<(), SiftError> {
    unsafe {
        let idx = &*index;
        let (format, hs) = prepare_wbuf_op(idx)?;
        let limit = seal_limit_try(index, wbuf_limit_pages(idx))?;
        sift_pg_base::guard::write_opt(out, lane_seal_try(index, force, hs, format, limit, false)?);
        Ok(())
    }
}
pub unsafe fn sift_rs_cwbuf_rotate(index: *mut HostRel, out: *mut u64) -> Result<(), SiftError> {
    unsafe {
        let (format, hs) = prepare_wbuf_op(&*index)?;
        sift_pg_base::guard::write_opt(out, lane_rotate_try(index, hs, format)?);
        Ok(())
    }
}
pub unsafe fn sift_rs_cwbuf_seal_vacuum(index: *mut HostRel, out: *mut u64) -> Result<(), SiftError> {
    unsafe {
        let idx = &*index;
        let (format, hs) = prepare_wbuf_op(idx)?;
        let lim = (wbuf_limit_pages(idx) / 4).max((2 * SIFT_LANES) as u32);
        let mut seg_gen = lane_seal_try(index, false, hs, format, lim, false)?;
        if seg_gen == 0 {
            seg_gen = lane_seal_try(index, true, hs, format, 0, true)?;
        }
        sift_pg_base::guard::write_opt(out, seg_gen);
        Ok(())
    }
}
pub unsafe fn sift_rs_cwbuf_flag_sealed(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || lane_flag_sealed_try(index, entry)) }
}
