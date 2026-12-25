//! Live C-ABI cutover for `src/col/f1/wbuf/pending.c`.

use crate::guard::host_try;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::BLCKSZ;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::ffi_guard;
use crate::flip2_f1::batch::SiftColRowC;
use crate::r3_f1_ws_ffi::abi::r3_a_rel_oid;
use crate::r3_f1_ws_ffi::wbuf::core_wbuf::{
    encode_row_vec, sift_cwbuf_key_leaf, wbuf_flag_overflow_impl, wbuf_limit_pages,
    wbuf_new_format, wbuf_payload_key, wbuf_ref_to_arena_impl, wbuf_refresh_impl,
    wbuf_write_row_impl,
};
use crate::r3_f1_ws_ffi::wbuf::{
    SIFT_COL_FORMAT_WBUFKEY, SIFT_COLR_REF, SIFT_COLR_XMIN, SIFT_LANES, SiftCWbufHintC,
    SiftLaneIterC, SiftLanePageHeadC, SiftSegEntryC, WbufKeyC, page_data,
    r3_b_historic_snapshot_active, r3_b_lane_flag_sealed_try, r3_b_lane_iter_init_try,
    r3_b_lane_iter_next_try, r3_b_lane_rotate_try, r3_b_lane_seal_try, r3_b_pend_check_slots_try,
    r3_b_pend_page_room, r3_b_pend_write_batch_try, r3_b_rel_locator, r3_b_rel_schema_and_hint,
    r3_b_rel_set_hint, r3_b_rel_tablespace, r3_b_relid_by_filenumber_try, r3_b_reloid_exists_try,
    r3_b_seal_limit_try, recsize, wbuf_hs, wbuf_rec_flags, wbuf_room,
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
#[unsafe(no_mangle)]
pub extern "C" fn sift_cwbuf_discard(index: u32) {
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
/// `index`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_pending(
    index: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        for i in 0..PEND_SLOTS {
            let (oid, spc, relnum) = PEND.with(|cell| {
                let p = &cell.borrow().slots[i];
                (p.index, p.tablespace, p.loc.rel_number)
            });
            if oid == 0 {
                continue;
            }
            // SAFETY: checks historic snapshot flag.
            if unsafe { r3_b_historic_snapshot_active() } {
                // SAFETY: `index` and `out` are valid.
                unsafe {
                    *index = oid;
                    *out = true;
                }
                return Ok(());
            }
            let mut file_oid = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: maps relfilenumber to OID via `SIFT_HOST_TRY`.
                unsafe { r3_b_relid_by_filenumber_try(spc, relnum, &mut file_oid, eb) }
            })?;
            if file_oid != 0 {
                // SAFETY: `index` and `out` are valid.
                unsafe {
                    *index = file_oid;
                    *out = true;
                }
                return Ok(());
            }
            let mut exists = false;
            crate::guard::host_try(|eb| {
                // SAFETY: checks RELOID syscache via `SIFT_HOST_TRY`.
                unsafe { r3_b_reloid_exists_try(oid, &mut exists, eb) }
            })?;
            if exists {
                // SAFETY: `index` and `out` are valid.
                unsafe {
                    *index = oid;
                    *out = true;
                }
                return Ok(());
            }
            PEND.with(|cell| slot_clear(&mut cell.borrow_mut(), i));
        }
        // SAFETY: `out` is valid.
        unsafe { *out = false };
        Ok(())
    })
}

unsafe fn pend_find(index: *mut c_void) -> Result<Option<usize>, SiftError> {
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads `index->rd_locator`, relid, tablespace.
    let (oid, spc) = unsafe {
        r3_b_rel_locator(index, &mut loc);
        (r3_a_rel_oid(index), r3_b_rel_tablespace(index))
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
            let mut file_oid = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: maps relfilenumber via `SIFT_HOST_TRY`.
                unsafe { r3_b_relid_by_filenumber_try(slot_spc, slot_relnum, &mut file_oid, eb) }
            })?;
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
    index: *mut c_void,
    h: &SiftCWbufHintC,
    rows: &[u8],
    pos: usize,
    crossed: &mut bool,
) -> Result<PendRec, SiftError> {
    // SAFETY: `rows[pos..pos+PEND_HEAD]` holds `CItemPointerData` + `u32`.
    let (tid, stored_word) = unsafe {
        (
            ptr::read_unaligned(rows.as_ptr().add(pos) as *const CItemPointerData),
            ptr::read_unaligned(
                rows.as_ptr().add(pos + size_of::<CItemPointerData>()) as *const u32
            ),
        )
    };
    let mut flags = pend_flags(stored_word);
    let stored = (stored_word & !PEND_FLAGS) as usize;
    let mut len = stored;
    let pay_off = pos + PEND_HEAD;
    // SAFETY: puts REF payload to shared arena if flagged.
    *crossed |= unsafe {
        wbuf_ref_to_arena_impl(
            index,
            h.seg_gen,
            &tid,
            rows.as_ptr().add(pay_off),
            &mut len,
            &mut flags,
        )?
    };
    Ok(PendRec {
        tid,
        flags,
        stored,
        len,
        off: pay_off,
    })
}

unsafe fn pend_flush_slot(index: *mut c_void, slot_idx: usize) -> Result<bool, SiftError> {
    let mut schema: *const SiftColSchema = ptr::null();
    // SAFETY: zero-init `SiftCWbufHintC`.
    let mut h: SiftCWbufHintC = unsafe { core::mem::zeroed() };
    crate::guard::host_try(|eb| {
        // SAFETY: reads schema and hint from `sift_col_rel(index)` via `SIFT_HOST_TRY`.
        unsafe { r3_b_rel_schema_and_hint(index, &mut schema, &mut h, eb) }
    })?;
    // SAFETY: queries key leaf.
    let keyleaf = unsafe { sift_cwbuf_key_leaf(index) };
    let (rows, ovf, jnull, has_ref) = PEND.with(|cell| {
        let mut st = cell.borrow_mut();
        let p = &mut st.slots[slot_idx];
        let data = core::mem::take(&mut p.buf);
        let res = (data, p.ovf, p.jnull, p.has_ref);
        slot_clear(&mut st, slot_idx);
        res
    });

    crate::guard::host_try(|eb| {
        // SAFETY: optional assert check of heap slots via `SIFT_HOST_TRY`.
        unsafe { r3_b_pend_check_slots_try(index, rows.as_ptr(), rows.len(), eb) }
    })?;
    // SAFETY: flags overflow/jnull bits on directory entry.
    unsafe { wbuf_flag_overflow_impl(index, &mut h, ovf, jnull)? };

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
                // SAFETY: refreshes active write buffer.
                unsafe { wbuf_refresh_impl(index, &*schema, &mut h)? };
            }
            // SAFETY: flags REFBUF if needed and locks lane tail buffer.
            if unsafe {
                super::core_wbuf::lock_lane_tail_ref(
                    index,
                    &mut h,
                    has_ref,
                    &mut lane,
                    &mut tailbuf,
                )?
            } {
                break;
            }
        }
        let first = match next_rec.take() {
            Some((ng, nr)) if ng == h.seg_gen => nr,
            _ => {
                // SAFETY: parses pending record at `cur`.
                unsafe { parse_pend_rec(index, &h, &rows, cur, &mut crossed)? }
            }
        };
        // SAFETY: queries remaining bytes on locked `tailbuf`.
        let mut room = unsafe { r3_b_pend_page_room(tailbuf) } & !3usize;
        let has_keys = h.format >= SIFT_COL_FORMAT_WBUFKEY;
        if recsize(first.len) > room {
            let mut key = WbufKeyC {
                leaf: -1,
                has: false,
                unknown: false,
                v: 0,
            };
            // SAFETY: extracts key from encoded payload.
            unsafe {
                wbuf_payload_key(
                    schema,
                    keyleaf,
                    first.flags,
                    rows.as_ptr().add(first.off).cast(),
                    first.stored,
                    &mut key,
                );
            }
            let key_ptr = if has_keys {
                &key as *const WbufKeyC
            } else {
                ptr::null()
            };
            let mut tail: u32 = 0;
            // SAFETY: writes spanning/overflowing record via `wbuf_write_row_impl`.
            crossed |= unsafe {
                wbuf_write_row_impl(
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
                )?
            };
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
                // SAFETY: `rec.off <= rows.len()`.
                let p = unsafe { rows.as_ptr().add(rec.off) };
                batch_pays.push(p);
                batch_lens.push(rec.len);
                let mut key = WbufKeyC {
                    leaf: -1,
                    has: false,
                    unknown: false,
                    v: 0,
                };
                if has_keys {
                    // SAFETY: extracts key from encoded payload.
                    unsafe {
                        wbuf_payload_key(schema, keyleaf, rec.flags, p.cast(), rec.stored, &mut key)
                    };
                }
                batch_keys.push(key);
            };
            push_rec(&first);
            room -= recsize(first.len);
            let mut end = cur + PEND_HEAD + first.stored;
            while end < total {
                // SAFETY: parses next pending record at `end`.
                let r = unsafe { parse_pend_rec(index, &h, &rows, end, &mut crossed)? };
                if recsize(r.len) > room {
                    next_rec = Some((h.seg_gen, r));
                    break;
                }
                push_rec(&r);
                room -= recsize(r.len);
                end += PEND_HEAD + r.stored;
            }
            let mut tail: u32 = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: writes batch to locked `tailbuf` as one generic WAL record via `SIFT_HOST_TRY`.
                unsafe {
                    r3_b_pend_write_batch_try(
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
                        &mut tail,
                        eb,
                    )
                }
            })?;
            h.tail[lane as usize] = tail;
            cur = end;
        }
    }
    // SAFETY: writes updated hint back to relcache entry.
    unsafe { r3_b_rel_set_hint(index, &h) };
    Ok(crossed)
}

pub(crate) unsafe fn cwbuf_flush_impl(index: *mut c_void) -> Result<bool, SiftError> {
    // SAFETY: finds slot for `index`.
    if let Some(slot) = unsafe { pend_find(index)? } {
        // SAFETY: flushes slot to lanes.
        return unsafe { pend_flush_slot(index, slot) };
    }
    Ok(false)
}

pub(crate) unsafe fn wbuf_flush_for_read_impl(index: *mut c_void) -> Result<(), SiftError> {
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_flush(
    index: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `index` is valid.
        let crossed = unsafe { cwbuf_flush_impl(index)? };
        // SAFETY: `out` is valid.
        unsafe { *out = crossed };
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_pend`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_cwbuf_pend(
    index: *mut c_void,
    h: *mut SiftCWbufHintC,
    schema: *const SiftColSchema,
    row: *const SiftColRowC,
    xmin: u32,
    is_ref: bool,
    crossed: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `crossed` is valid.
        unsafe { *crossed = false };
        let flags = wbuf_rec_flags(xmin, is_ref);
        // SAFETY: computes empty page room for `index`.
        let empty = wbuf_room(wbuf_hs(unsafe { wbuf_new_format(index) }));

        let (ovf, jnull, len, too_big) = PEND.with(|cell| {
            let mut st = cell.borrow_mut();
            st.enc.clear();
            if (flags & SIFT_COLR_XMIN) != 0 {
                st.enc.extend_from_slice(&xmin.to_ne_bytes());
            }
            // SAFETY: `schema` and `row` are valid.
            let (ovf, jnull) = unsafe { encode_row_vec(&mut st.enc, &*schema, &*row) };
            let len = st.enc.len();
            let big = recsize(len) > empty;
            if big && st.enc.capacity() > empty * 4 {
                st.enc = Vec::new();
            }
            (ovf, jnull, len, big)
        });
        if too_big {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: searches for existing pending slot.
        let slot_idx = match unsafe { pend_find(index)? } {
            Some(i) => i,
            None => {
                let mut loc = CRelFileLocator::default();
                // SAFETY: reads `index` relid, tablespace, locator.
                let (oid, spc) = unsafe {
                    r3_b_rel_locator(index, &mut loc);
                    (r3_a_rel_oid(index), r3_b_rel_tablespace(index))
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
                    // SAFETY: `out` is valid.
                    unsafe { *out = false };
                    return Ok(());
                };
                i
            }
        };
        // SAFETY: `h` and `schema` are valid.
        let href = unsafe { &mut *h };
        if href.seg_gen == 0 {
            // SAFETY: refreshes active write buffer.
            unsafe { wbuf_refresh_impl(index, &*schema, href)? };
        }
        // SAFETY: flags overflow/jnull bits.
        unsafe { wbuf_flag_overflow_impl(index, href, ovf, jnull)? };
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
        // SAFETY: `row` is valid.
        let tid = unsafe { (*row).tid };
        let need_flush = PEND.with(|cell| {
            let mut st = cell.borrow_mut();
            let enc_ptr = st.enc.as_ptr();
            let enc_len = st.enc.len();
            let p = &mut st.slots[slot_idx];
            p.buf.reserve(PEND_HEAD + enc_len);
            // SAFETY: `tid` is `Copy` 6-byte struct.
            let tid_bytes = unsafe {
                core::slice::from_raw_parts(
                    (&tid as *const CItemPointerData).cast::<u8>(),
                    size_of::<CItemPointerData>(),
                )
            };
            p.buf.extend_from_slice(tid_bytes);
            p.buf.extend_from_slice(&stored.to_ne_bytes());
            // SAFETY: `enc_ptr` and `p.buf` are disjoint Vecs.
            let enc_slice = unsafe { core::slice::from_raw_parts(enc_ptr, enc_len) };
            p.buf.extend_from_slice(enc_slice);
            p.ovf |= ovf;
            p.jnull |= jnull;
            p.has_ref |= (flags & SIFT_COLR_REF) != 0;
            p.buf.len() >= empty
        });
        if need_flush {
            // SAFETY: writes hint before flushing, then refreshes caller's hint.
            unsafe { r3_b_rel_set_hint(index, href) };
            // SAFETY: flushes slot to lanes.
            let c = unsafe { pend_flush_slot(index, slot_idx)? };
            // SAFETY: `crossed` is valid.
            unsafe { *crossed = c };
            let mut dummy_schema: *const SiftColSchema = ptr::null();
            crate::guard::host_try(|eb| {
                // SAFETY: reads updated hint back into caller's `*h`.
                unsafe { r3_b_rel_schema_and_hint(index, &mut dummy_schema, href, eb) }
            })?;
        }
        // SAFETY: `out` is valid.
        unsafe { *out = true };
        Ok(())
    })
}

pub(crate) unsafe fn wbuf_count_rows_impl(
    index: *mut c_void,
    entry: &SiftSegEntryC,
    first_only: bool,
) -> Result<u64, SiftError> {
    // SAFETY: zero-init `SiftLaneIterC`.
    let mut it: SiftLaneIterC = unsafe { core::mem::zeroed() };
    let mut page = vec![0u8; BLCKSZ];
    let hs = wbuf_hs(u16::from(entry.format));
    crate::guard::host_try(|eb| {
        // SAFETY: initializes lane iterator via `SIFT_HOST_TRY`.
        unsafe { r3_b_lane_iter_init_try(&mut it, index, entry, eb) }
    })?;
    let mut n: u64 = 0;
    while !first_only || n == 0 {
        let mut has = false;
        // SAFETY: steps lane iterator via `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            r3_b_lane_iter_next_try(&mut it, page.as_mut_ptr(), hs, &mut has, eb)
        })?;
        if !has {
            break;
        }
        // SAFETY: reads `SiftLanePageHead.nrecs`.
        n += u64::from(unsafe { (*(page_data(page.as_ptr()) as *const SiftLanePageHeadC)).nrecs });
    }
    Ok(n)
}

/// C-ABI FFI entrypoint for `wbuf_count_rows`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_wbuf_count_rows(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    first_only: bool,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let n = unsafe { wbuf_count_rows_impl(index, &*entry, first_only)? };
        // SAFETY: `out` is valid.
        unsafe { *out = n };
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_seal`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_seal(
    index: *mut c_void,
    force: bool,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `index` is valid.
        let format = unsafe { wbuf_new_format(index) };
        // SAFETY: flushes pending rows.
        unsafe { wbuf_flush_for_read_impl(index)? };
        // SAFETY: `index` is valid.
        let limit_pages = unsafe { wbuf_limit_pages(index) };
        let mut limit = limit_pages;
        crate::guard::host_try(|eb| {
            // SAFETY: checks arena fullness via `SIFT_HOST_TRY`.
            unsafe { r3_b_seal_limit_try(index, limit_pages, &mut limit, eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: seals lane via `SIFT_HOST_TRY`.
            unsafe {
                r3_b_lane_seal_try(index, force, wbuf_hs(format), format, limit, false, out, eb)
            }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_rotate`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_rotate(
    index: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `index` is valid.
        let format = unsafe { wbuf_new_format(index) };
        // SAFETY: flushes pending rows.
        unsafe { wbuf_flush_for_read_impl(index)? };
        crate::guard::host_try(|eb| {
            // SAFETY: rotates lane via `SIFT_HOST_TRY`.
            unsafe { r3_b_lane_rotate_try(index, wbuf_hs(format), format, out, eb) }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_seal_vacuum`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_seal_vacuum(
    index: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `index` is valid.
        let format = unsafe { wbuf_new_format(index) };
        // SAFETY: flushes pending rows.
        unsafe { wbuf_flush_for_read_impl(index)? };
        // SAFETY: `index` is valid.
        let lim = (unsafe { wbuf_limit_pages(index) } / 4).max((2 * SIFT_LANES) as u32);
        let mut seg_gen: u64 = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: seals lane by page threshold via `SIFT_HOST_TRY`.
            unsafe {
                r3_b_lane_seal_try(
                    index,
                    false,
                    wbuf_hs(format),
                    format,
                    lim,
                    false,
                    &mut seg_gen,
                    eb,
                )
            }
        })?;
        if seg_gen == 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: seals lane by quarter-unit row threshold via `SIFT_HOST_TRY`.
                unsafe {
                    r3_b_lane_seal_try(
                        index,
                        true,
                        wbuf_hs(format),
                        format,
                        0,
                        true,
                        &mut seg_gen,
                        eb,
                    )
                }
            })?;
        }
        // SAFETY: `out` is valid.
        unsafe { *out = seg_gen };
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_flag_sealed`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_flag_sealed(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: flags lane sealed via `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| r3_b_lane_flag_sealed_try(index, entry, eb)) }
}
