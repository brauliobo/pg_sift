//! Live C-ABI cutover for `src/col/f1/wbuf/pending.c`.

use crate::common::host_out;
use core::cell::RefCell;
use core::ffi::c_int;
use core::ptr;
use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_abi::pg::BLCKSZ;
use sift_pg_base::host_result;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::core::batch::SiftColRowC;
use crate::table::col::api::SiftColSchema;
use crate::wbuf::core_wbuf::{
    encode_row_vec, sift_cwbuf_key_leaf, wbuf_flag_overflow_impl, wbuf_limit_pages,
    wbuf_new_format, wbuf_payload_key, wbuf_ref_to_arena_impl, wbuf_refresh_impl,
    wbuf_write_row_impl,
};
use crate::wbuf::{
    SIFT_COL_FORMAT_WBUFKEY, SIFT_COLR_REF, SIFT_COLR_XMIN, SIFT_LANES, SiftCWbufHintC,
    SiftLaneIterC, SiftLanePageHeadC, SiftSegEntryC, WbufKeyC, lane_flag_sealed_try,
    lane_rotate_try, lane_seal_try, page_data, pend_check_slots_try, pend_page_room,
    pend_write_batch_try, recsize, rel_locator, rel_schema_and_hint, rel_set_hint, rel_tablespace,
    relid_by_filenumber_try, reloid_exists_try, seal_limit_try, wbuf_hs, wbuf_rec_flags, wbuf_room,
};

const PEND_SLOTS: usize = 8;
const PEND_HEAD: usize = size_of::<CItemPointerData>() + size_of::<u32>();
const PEND_XMIN: u32 = 0x8000_0000;
const PEND_REF: u32 = 0x4000_0000;
const PEND_FLAGS: u32 = PEND_XMIN | PEND_REF;

#[inline]
const fn pend_flags(stored: u32) -> u16 {
    (if (stored & PEND_XMIN) != 0 {
        SIFT_COLR_XMIN
    } else {
        0
    }) | (if (stored & PEND_REF) != 0 {
        SIFT_COLR_REF
    } else {
        0
    })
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
        Self {
            slots: core::array::from_fn(|_| PendIndex::default()),
            used: 0,
            enc: Vec::new(),
        }
    }
}

thread_local! {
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

/// Direct infallible C-ABI export of `sift_cwbuf_discard`.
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

/// C-ABI FFI entrypoint for `sift_cwbuf_pending`.
///
/// # Safety
/// `index`, `out` must be valid pointers.
pub unsafe fn sift_rs_cwbuf_pending(index: *mut u32, out: *mut bool) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        for i in 0..PEND_SLOTS {
            let (oid, spc, relnum) = PEND.with(|cell| {
                let p = &cell.borrow().slots[i];
                (p.index, p.tablespace, p.loc.rel_number)
            });
            if oid == 0 {
                continue;
            }
            if crate::leaf::write_buffer_hooks::HistoricSnapshotActive() {
                *index = oid;
                *out = true;

                return Ok(());
            }
            let file_oid = relid_by_filenumber_try(spc, relnum)?;
            if file_oid != 0 {
                *index = file_oid;
                *out = true;

                return Ok(());
            }
            let exists = reloid_exists_try(oid)?;
            if exists {
                *index = oid;
                *out = true;

                return Ok(());
            }
            PEND.with(|cell| slot_clear(&mut cell.borrow_mut(), i));
        }
        *out = false;
        Ok(())
    }
}

unsafe fn pend_find(index: *mut HostRel) -> Result<Option<usize>, SiftError> {
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads `index->rd_locator`, relid, tablespace.
    let (oid, spc) = unsafe {
        rel_locator(index.cast(), &mut loc);
        (
            crate::col::pg_prim::sift_cpg_rel_oid(index),
            rel_tablespace(index.cast()),
        )
    };
    let direct = PEND.with(|cell| {
        let st = cell.borrow();
        (0..PEND_SLOTS).find(|&i| st.slots[i].index != 0 && st.slots[i].loc == loc)
    });
    if direct.is_some() {
        return Ok(direct);
    }
    for i in 0..PEND_SLOTS {
        let (slot_oid, slot_spc, slot_relnum) = PEND.with(|cell| {
            let p = &cell.borrow().slots[i];
            (p.index, p.tablespace, p.loc.rel_number)
        });
        if slot_oid == oid {
            let file_oid = relid_by_filenumber_try(slot_spc, slot_relnum)?;
            if file_oid == 0 {
                PEND.with(|cell| {
                    let mut st = cell.borrow_mut();
                    st.slots[i].tablespace = spc;
                    st.slots[i].loc = loc;
                });
                return Ok(Some(i));
            }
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

unsafe fn parse_pend_rec(
    index: *mut HostRel,
    h: &SiftCWbufHintC,
    rows: &[u8],
    pos: usize,
    crossed: &mut bool,
) -> Result<PendRec, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (tid, stored_word) = (
            ptr::read_unaligned(rows.as_ptr().add(pos) as *const CItemPointerData),
            ptr::read_unaligned(
                rows.as_ptr().add(pos + size_of::<CItemPointerData>()) as *const u32
            ),
        );
        let mut flags = pend_flags(stored_word);
        let stored = (stored_word & !PEND_FLAGS) as usize;
        let mut len = stored;
        let pay_off = pos + PEND_HEAD;
        *crossed |= wbuf_ref_to_arena_impl(
            index,
            h.seg_gen,
            &tid,
            rows.as_ptr().add(pay_off),
            &mut len,
            &mut flags,
        )?;
        Ok(PendRec {
            tid,
            flags,
            stored,
            len,
            off: pay_off,
        })
    }
}

unsafe fn pend_flush_slot(index: *mut HostRel, slot_idx: usize) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut schema = ptr::null();
        let mut h: SiftCWbufHintC = host_out(core::mem::zeroed(), |output, eb| {
            rel_schema_and_hint(index, &mut schema, output, eb)
        })?;
        let keyleaf = sift_cwbuf_key_leaf(index);
        let (rows, ovf, jnull, has_ref) = PEND.with(|cell| {
            let mut st = cell.borrow_mut();
            let p = &mut st.slots[slot_idx];
            let data = core::mem::take(&mut p.buf);
            let res = (data, p.ovf, p.jnull, p.has_ref);
            slot_clear(&mut st, slot_idx);
            res
        });

        pend_check_slots_try(index, rows.as_ptr(), rows.len())?;
        wbuf_flag_overflow_impl(index, &mut h, ovf, jnull)?;

        let mut cur = 0usize;
        let total = rows.len();
        let mut crossed = false;
        let mut next_rec: Option<(u64, PendRec)> = None;

        let mut batch_tids = Vec::<CItemPointerData>::new();
        let mut batch_flags = Vec::<u16>::new();
        let mut batch_pays = Vec::<*const u8>::new();
        let mut batch_lens = Vec::<usize>::new();
        let mut batch_keys = Vec::<WbufKeyC>::new();

        while cur < total {
            let mut lane: c_int = 0;
            let mut tailbuf: c_int = 0;
            loop {
                if h.seg_gen == 0 {
                    wbuf_refresh_impl(index, &*schema, &mut h)?;
                }
                if super::core_wbuf::lock_lane_tail_ref(
                    index,
                    &mut h,
                    has_ref,
                    &mut lane,
                    &mut tailbuf,
                )? {
                    break;
                }
            }
            let first = match next_rec.take() {
                Some((ng, nr)) if ng == h.seg_gen => nr,
                _ => parse_pend_rec(index, &h, &rows, cur, &mut crossed)?,
            };
            let mut room = pend_page_room(tailbuf) & !3usize;
            let has_keys = h.format >= SIFT_COL_FORMAT_WBUFKEY as u16;
            if recsize(first.len) > room {
                let mut key = WbufKeyC {
                    leaf: -1,
                    has: false,
                    unknown: false,
                    v: 0,
                };

                wbuf_payload_key(
                    schema,
                    keyleaf,
                    first.flags,
                    rows.as_ptr().add(first.off).cast(),
                    first.stored,
                    &mut key,
                );

                let key_ptr = if has_keys {
                    &key as *const WbufKeyC
                } else {
                    ptr::null()
                };
                let mut tail: u32 = 0;
                crossed |= wbuf_write_row_impl(
                    index,
                    &h,
                    lane,
                    tailbuf,
                    &first.tid,
                    first.flags,
                    rows.as_ptr().add(first.off),
                    first.len,
                    key_ptr,
                    &mut tail,
                )?;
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
                    let p = rows.as_ptr().add(rec.off);
                    batch_pays.push(p);
                    batch_lens.push(rec.len);
                    let mut key = WbufKeyC {
                        leaf: -1,
                        has: false,
                        unknown: false,
                        v: 0,
                    };
                    if has_keys {
                        wbuf_payload_key(
                            schema,
                            keyleaf,
                            rec.flags,
                            p.cast(),
                            rec.stored,
                            &mut key,
                        );
                    }
                    batch_keys.push(key);
                };
                push_rec(&first);
                room -= recsize(first.len);
                let mut end = cur + PEND_HEAD + first.stored;
                while end < total {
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
                    index,
                    tailbuf,
                    wbuf_hs(h.format),
                    batch_tids.as_ptr(),
                    batch_flags.as_ptr(),
                    batch_pays.as_ptr(),
                    batch_lens.as_ptr(),
                    batch_keys.as_ptr(),
                    has_keys,
                    batch_tids.len() as c_int,
                )?;
                h.tail[lane as usize] = tail;
                cur = end;
            }
        }
        rel_set_hint(index, &h);
        Ok(crossed)
    }
}

pub(crate) unsafe fn cwbuf_flush_impl(index: *mut HostRel) -> Result<bool, SiftError> {
    // SAFETY: finds slot for `index`.
    if let Some(slot) = unsafe { pend_find(index)? } {
        // SAFETY: flushes slot to lanes.
        return unsafe { pend_flush_slot(index, slot) };
    }
    Ok(false)
}

pub(crate) unsafe fn wbuf_flush_for_read_impl(index: *mut HostRel) -> Result<(), SiftError> {
    let any = PEND.with(|cell| cell.borrow().used > 0);
    if any {
        // SAFETY: flushes pending rows for `index` if present.
        let _ = unsafe { cwbuf_flush_impl(index)? };
    }
    Ok(())
}

/// C-ABI FFI entrypoint for `sift_cwbuf_flush`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_cwbuf_flush(index: *mut HostRel, out: *mut bool) -> Result<(), SiftError> {
    // SAFETY: `index` is valid.
    let crossed = unsafe { cwbuf_flush_impl(index)? };
    // SAFETY: `out` is valid.
    unsafe { *out = crossed };
    Ok(())
}

/// C-ABI FFI entrypoint for `sift_cwbuf_pend`.
///
/// # Safety
/// Caller must pass valid pointers.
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *crossed = false;
        let flags = wbuf_rec_flags(xmin, is_ref);
        let empty = wbuf_room(wbuf_hs(wbuf_new_format(index)));

        let (ovf, jnull, len, too_big) = PEND.with(|cell| {
            let mut st = cell.borrow_mut();
            st.enc.clear();
            if (flags & SIFT_COLR_XMIN) != 0 {
                st.enc.extend_from_slice(&xmin.to_ne_bytes());
            }
            let (ovf, jnull) = encode_row_vec(&mut st.enc, &*schema, &*row);
            let len = st.enc.len();
            let big = recsize(len) > empty;
            if big && st.enc.capacity() > empty * 4 {
                st.enc = Vec::new();
            }
            (ovf, jnull, len, big)
        });
        if too_big {
            *out = false;
            return Ok(());
        }
        let slot_idx = match pend_find(index)? {
            Some(i) => i,
            None => {
                let mut loc = CRelFileLocator::default();
                let (oid, spc) = {
                    rel_locator(index.cast(), &mut loc);
                    (
                        crate::col::pg_prim::sift_cpg_rel_oid(index),
                        rel_tablespace(index.cast()),
                    )
                };
                let alloc = PEND.with(|cell| {
                    let mut st = cell.borrow_mut();
                    if st.used == PEND_SLOTS {
                        return None;
                    }
                    for i in 0..PEND_SLOTS {
                        if st.slots[i].index == 0 {
                            st.slots[i].index = oid;
                            st.slots[i].tablespace = spc;
                            st.slots[i].loc = loc;
                            st.used += 1;
                            return Some(i);
                        }
                    }
                    None
                });
                let Some(i) = alloc else {
                    *out = false;
                    return Ok(());
                };
                i
            }
        };
        let href = &mut *h;
        if href.seg_gen == 0 {
            wbuf_refresh_impl(index, &*schema, href)?;
        }
        wbuf_flag_overflow_impl(index, href, ovf, jnull)?;
        let stored: u32 = (len as u32)
            | (if (flags & SIFT_COLR_XMIN) != 0 {
                PEND_XMIN
            } else {
                0
            })
            | (if (flags & SIFT_COLR_REF) != 0 {
                PEND_REF
            } else {
                0
            });
        let tid = (*row).tid;
        let need_flush = PEND.with(|cell| {
            let mut st = cell.borrow_mut();
            let enc_ptr = st.enc.as_ptr();
            let enc_len = st.enc.len();
            let p = &mut st.slots[slot_idx];
            p.buf.reserve(PEND_HEAD + enc_len);
            let tid_bytes = core::slice::from_raw_parts(
                (&raw const tid).cast::<u8>(),
                size_of::<CItemPointerData>(),
            );
            p.buf.extend_from_slice(tid_bytes);
            p.buf.extend_from_slice(&stored.to_ne_bytes());
            let enc_slice = core::slice::from_raw_parts(enc_ptr, enc_len);
            p.buf.extend_from_slice(enc_slice);
            p.ovf |= ovf;
            p.jnull |= jnull;
            p.has_ref |= (flags & SIFT_COLR_REF) != 0;
            p.buf.len() >= empty
        });
        if need_flush {
            rel_set_hint(index, href);
            let c = pend_flush_slot(index, slot_idx)?;
            *crossed = c;
            let _ = host_out(ptr::null(), |output, eb| {
                rel_schema_and_hint(index, output, href, eb)
            })?;
        }
        *out = true;
        Ok(())
    }
}

pub(crate) unsafe fn wbuf_count_rows_impl(
    index: *mut HostRel,
    entry: &SiftSegEntryC,
    first_only: bool,
) -> Result<u64, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut it: SiftLaneIterC = core::mem::zeroed();
        let mut page = vec![0u8; BLCKSZ];
        let hs = wbuf_hs(u16::from(entry.format));
        {
            crate::tomb::journal::sift_rs_f1_lane_iter_init(
                (&raw mut it).cast(),
                index,
                core::ptr::from_ref(entry).cast(),
            )
        }?;
        let mut n: u64 = 0;
        while !first_only || n == 0 {
            let has = sift_pg_base::guard::result_out(false, |output| {
                crate::tomb::journal::sift_rs_f1_lane_iter_next(
                    (&raw mut it).cast(),
                    page.as_mut_ptr(),
                    hs,
                    output,
                )
            })?;
            if !has {
                break;
            }
            n += u64::from((*(page_data(page.as_ptr()) as *const SiftLanePageHeadC)).nrecs);
        }
        Ok(n)
    }
}

/// C-ABI FFI entrypoint for `wbuf_count_rows`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_wbuf_count_rows(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    first_only: bool,
    out: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    let n = unsafe { wbuf_count_rows_impl(index, &*entry, first_only)? };
    // SAFETY: `out` is valid.
    unsafe { *out = n };
    Ok(())
}

/// C-ABI FFI entrypoint for `sift_cwbuf_seal`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_cwbuf_seal(
    index: *mut HostRel,
    force: bool,
    out: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let format = wbuf_new_format(index);
        wbuf_flush_for_read_impl(index)?;
        let limit_pages = wbuf_limit_pages(index);
        let limit = host_out(limit_pages, |output, eb| {
            seal_limit_try(index, limit_pages, output, eb)
        })?;

        sift_pg_base::host_result!(lane_seal_try(
            index,
            force,
            wbuf_hs(format),
            format,
            limit,
            false,
            out
        ))?;
        Ok(())
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_rotate`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_cwbuf_rotate(index: *mut HostRel, out: *mut u64) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let format = wbuf_new_format(index);
        wbuf_flush_for_read_impl(index)?;
        host_result!(lane_rotate_try(index, wbuf_hs(format), format, out))?;
        Ok(())
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_seal_vacuum`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_cwbuf_seal_vacuum(
    index: *mut HostRel,
    out: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let format = wbuf_new_format(index);
        wbuf_flush_for_read_impl(index)?;
        let lim = (wbuf_limit_pages(index) / 4).max((2 * SIFT_LANES) as u32);
        let mut seg_gen: u64 = host_out(0, |output, err| {
            lane_seal_try(
                index,
                false,
                wbuf_hs(format),
                format,
                lim,
                false,
                output,
                err,
            )
        })?;
        if seg_gen == 0 {
            host_result!(lane_seal_try(
                index,
                true,
                wbuf_hs(format),
                format,
                0,
                true,
                &mut seg_gen
            ))?;
        }
        *out = seg_gen;
        Ok(())
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_flag_sealed`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_cwbuf_flag_sealed(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: flags lane sealed via `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| lane_flag_sealed_try(index, entry, eb)) }
}
