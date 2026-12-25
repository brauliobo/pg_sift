//! Live C-ABI cutover for `src/col/f1/wbuf/wbuf.c`.

use crate::guard::host_try;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::col::SIFT_COLS_F4;
use sift_abi::col::SIFT_COLS_F8;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLTAG_JNULL;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::BLCKSZ;
use sift_abi::varint::put_varint;
use sift_abi::varint::zigzag;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::c_host::sift_host_stringinfo_append;
use crate::ffi_guard;
use crate::flip2_f1::batch::SiftColRowC;
use crate::r3_f1_ws_ffi::abi::col_ovf_bit;
use crate::r3_f1_ws_ffi::abi_src::SiftDirSnapshotC;
use crate::r3_f1_ws_ffi::wbuf::arena::wbuf_arena_put_impl;
use crate::r3_f1_ws_ffi::wbuf::batches::wbuf_note_written_impl;
use crate::r3_f1_ws_ffi::wbuf::{
    ARENA_FULL, ARENA_NOT_STORED, COLV_NULL, COLV_OVERFLOW, COLV_TAG_SHIFT, INVALID_XID,
    PageCursorC, SIFT_COL_FORMAT_KINDS, SIFT_COL_FORMAT_WBUFKEY, SIFT_COLR_CONT, SIFT_COLR_REF,
    SIFT_COLR_XMIN, SIFT_LANES, SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED, SIFT_WBUFPAGE_KEYS,
    SIFT_WBUFPAGE_KEYUNK, SIFT_WBUFPAGE_LEAF_MASK, SIFT_WBUFPAGE_LEAF_SHIFT, SiftCWbufHintC,
    SiftColPageHeadC, SiftColRecHeadC, SiftLanePageHeadC, StringInfoDataC, WbufKeyC,
    get_varint64_n, page_data, page_data_mut, page_get_used, page_set_used, r3_b_flag_overflow_try,
    r3_b_flag_ref_try, r3_b_invalidate_plans_try, r3_b_lane_lock_tail_try, r3_b_lane_refresh_try,
    r3_b_wbuf_key_leaf_pg, r3_b_write_buffer_limit_kb, r3_b_write_row_try, recsize, unzigzag,
    wbuf_hs, wbuf_rec_flags,
};

#[inline]
pub(crate) fn corrupt_index(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptIndex {
        msg: msg.into(),
        detail: String::new(),
    }
}

/// Direct infallible C-ABI export of `wbuf_limit_pages`.
///
/// # Safety
/// `index` must be a valid PostgreSQL `Relation`.
pub unsafe extern "C" fn wbuf_limit_pages(index: *mut c_void) -> u32 {
    // SAFETY: queries index options `write_buffer_limit`.
    let kb = unsafe { r3_b_write_buffer_limit_kb(index) };
    let pages = (kb * 1024) / (BLCKSZ as u64);
    pages.max((2 * SIFT_LANES) as u64) as u32
}

/// Direct infallible C-ABI export of `wbuf_cursor_init`.
///
/// # Safety
/// `c` must be a valid writable `PageCursor*`.
pub unsafe extern "C" fn wbuf_cursor_init(c: *mut PageCursorC, index: *mut c_void, hs: usize) {
    // SAFETY: `c` is valid writable memory.
    unsafe {
        *c = PageCursorC {
            index,
            page: ptr::null_mut(),
            hs,
            pos: 0,
            used: 0,
        };
    }
}

/// Direct infallible C-ABI export of `wbuf_cursor_set`.
///
/// # Safety
/// `c` and `page` must be valid pointers.
pub unsafe extern "C" fn wbuf_cursor_set(c: *mut PageCursorC, page: *mut u8) {
    // SAFETY: `c` and `page` are valid.
    unsafe {
        (*c).page = page;
        (*c).pos = 0;
        (*c).used = page_get_used(page) - (*c).hs;
    }
}

pub(crate) unsafe fn wbuf_rec_at_impl(
    c: &PageCursorC,
    size: &mut usize,
) -> Result<*const SiftColRecHeadC, SiftError> {
    if c.pos + size_of::<SiftColRecHeadC>() > c.used {
        return Err(corrupt_index(format!(
            "A record header at byte {} overruns the {} used bytes of a write buffer page.",
            c.pos, c.used
        )));
    }
    // SAFETY: `c.page` is a valid 8KB page copy and `c.pos + 12 <= c.used`.
    let h = unsafe { page_data(c.page).add(c.hs + c.pos) as *const SiftColRecHeadC };
    // SAFETY: `h` is aligned (4-byte aligned record offsets) and in bounds.
    let rlen = unsafe { (*h).len as usize };
    let sz = recsize(rlen);
    *size = sz;
    if c.pos + sz > c.used {
        return Err(corrupt_index(format!(
            "A record of {sz} bytes at byte {} overruns the {} used bytes of a write buffer page.",
            c.pos, c.used
        )));
    }
    Ok(h)
}

fn put_value(out: &mut Vec<u8>, def: &SiftColDef, v: &SiftColValueC) {
    let flag = (if v.isnull || v.overflow { COLV_NULL } else { 0 })
        | (if v.overflow { COLV_OVERFLOW } else { 0 })
        | (v.tag << COLV_TAG_SHIFT);
    out.push(flag);
    if (flag & COLV_NULL) != 0 {
        return;
    }
    if def.kind == SIFT_COLK_GROUP {
        put_varint(out, v.v as u64);
        return;
    }
    match def.store {
        SIFT_COLS_INT => put_varint(out, zigzag(v.v as i64)),
        SIFT_COLS_F4 => {
            let f = f64::from_bits(v.v as u64) as f32;
            out.extend_from_slice(&f.to_ne_bytes());
        }
        SIFT_COLS_F8 => {
            let f = f64::from_bits(v.v as u64);
            out.extend_from_slice(&f.to_ne_bytes());
        }
        SIFT_COLS_STR => {
            put_varint(out, u64::from(v.len));
            if v.len > 0 {
                // SAFETY: `v.v` points to `v.len` valid bytes.
                let s = unsafe { core::slice::from_raw_parts(v.v as *const u8, v.len as usize) };
                out.extend_from_slice(s);
            }
        }
        _ => {}
    }
}

#[inline]
const fn value_jnull(v: &SiftColValueC) -> bool {
    v.isnull && !v.overflow && v.tag == SIFT_COLTAG_JNULL
}

pub(crate) unsafe fn encode_row_vec(
    out: &mut Vec<u8>,
    schema: &SiftColSchema,
    row: &SiftColRowC,
) -> (u32, u32) {
    let mut ovf: u32 = 0;
    let mut jnull: u32 = 0;
    let ncols = schema.ncols as usize;
    for id in 0..ncols {
        // SAFETY: `schema.cols[id]` and `row.val[id]` are valid.
        let (def, val) = unsafe { (&*schema.cols.add(id), &*row.val.add(id)) };
        if def.parent < 0 {
            put_value(out, def, val);
            if val.overflow {
                ovf |= col_ovf_bit(id as c_int);
            }
            if value_jnull(val) {
                jnull |= col_ovf_bit(id as c_int);
            }
        }
    }
    for id in 0..ncols {
        // SAFETY: `schema.cols[id]` is valid.
        let def = unsafe { &*schema.cols.add(id) };
        if def.parent >= 0 {
            // SAFETY: `def.parent` indexes `row.val`.
            let pv = unsafe { &*row.val.add(def.parent as usize) };
            let n = if pv.isnull { 0usize } else { pv.v };
            if n > 0 {
                // SAFETY: `row.elem[id]` holds `n` `SiftColValueC` entries.
                let elems = unsafe { *row.elem.add(id) };
                for j in 0..n {
                    // SAFETY: `j < n`.
                    let ev = unsafe { &*elems.add(j) };
                    put_value(out, def, ev);
                    if ev.overflow {
                        ovf |= col_ovf_bit(id as c_int);
                    }
                    if value_jnull(ev) {
                        jnull |= col_ovf_bit(id as c_int);
                    }
                }
            }
        }
    }
    (ovf, jnull)
}

/// C-ABI FFI entrypoint for `wbuf_encode_row`.
///
/// # Safety
/// `buf`, `schema`, `row`, `jnull`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_wbuf_encode_row(
    buf: *mut StringInfoDataC,
    schema: *const SiftColSchema,
    row: *const SiftColRowC,
    jnull: *mut u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut tmp = Vec::<u8>::with_capacity(128);
        // SAFETY: `schema` and `row` are valid.
        let (ovf, jn) = unsafe { encode_row_vec(&mut tmp, &*schema, &*row) };
        crate::guard::host_try(|eb| {
            // SAFETY: appends encoded bytes to PG `StringInfo`.
            unsafe { sift_host_stringinfo_append(buf.cast(), tmp.as_ptr(), tmp.len(), eb) }
        })?;
        // SAFETY: `jnull` and `out` are valid.
        unsafe {
            *jnull = jn;
            *out = ovf;
        }
        Ok(())
    })
}

pub(crate) unsafe fn wbuf_ref_to_arena_impl(
    index: *mut c_void,
    seg_gen: u64,
    tid: &CItemPointerData,
    payload: *const u8,
    len: &mut usize,
    flags: &mut u16,
) -> Result<bool, SiftError> {
    if (*flags & SIFT_COLR_REF) == 0 {
        return Ok(false);
    }
    // SAFETY: `payload` begins with a 4-byte `TransactionId` when `SIFT_COLR_REF` is set.
    let xmin = unsafe { ptr::read_unaligned(payload as *const u32) };
    // SAFETY: `index` is valid.
    let limit = (unsafe { wbuf_limit_pages(index) } as usize) * BLCKSZ;
    // SAFETY: `payload + 4` holds `*len - 4` bytes.
    let put = unsafe {
        wbuf_arena_put_impl(
            index,
            seg_gen,
            tid,
            xmin,
            payload.add(size_of::<u32>()),
            *len - size_of::<u32>(),
            limit,
        )?
    };
    if put == ARENA_NOT_STORED {
        *flags &= !SIFT_COLR_REF;
    } else {
        *len = size_of::<u32>();
    }
    Ok(put == ARENA_FULL)
}

fn page_note_key(h: &mut SiftColPageHeadC, key: &WbufKeyC) {
    let leaf: u16 = if h.lane.nrecs == 0 {
        (key.leaf + 1) as u16
    } else {
        (h.lane.flags & SIFT_WBUFPAGE_LEAF_MASK) >> SIFT_WBUFPAGE_LEAF_SHIFT
    };
    if i32::from(leaf) != key.leaf + 1 || key.unknown {
        h.lane.flags |= SIFT_WBUFPAGE_KEYUNK;
    }
    if h.lane.nrecs == 0 {
        h.lane.flags |= leaf << SIFT_WBUFPAGE_LEAF_SHIFT;
    }
    if !key.has {
        return;
    }
    if (h.lane.flags & SIFT_WBUFPAGE_KEYS) == 0 {
        h.kmin = key.v;
        h.kmax = key.v;
        h.lane.flags |= SIFT_WBUFPAGE_KEYS;
    } else {
        h.kmin = h.kmin.min(key.v);
        h.kmax = h.kmax.max(key.v);
    }
}

/// Direct infallible C-ABI export of `wbuf_put_piece`.
///
/// # Safety
/// `page`, `tid`, and `payload` must be valid; `key` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wbuf_put_piece(
    page: *mut u8,
    tid: *const CItemPointerData,
    flags: u16,
    payload: *const c_char,
    len: usize,
    key: *const WbufKeyC,
) {
    // SAFETY: `page` is a valid 8KB PG page.
    unsafe {
        let used = page_get_used(page);
        let size = recsize(len);
        let data = page_data_mut(page);
        if !key.is_null() {
            page_note_key(&mut *(data as *mut SiftColPageHeadC), &*key);
        }
        let h = data.add(used) as *mut SiftColRecHeadC;
        (*h).tid = *tid;
        (*h).flags = flags;
        (*h).len = len as u32;
        let dst = h.add(1) as *mut u8;
        if len > 0 {
            ptr::copy_nonoverlapping(payload as *const u8, dst, len);
        }
        let pad = size - size_of::<SiftColRecHeadC>() - len;
        if pad > 0 {
            ptr::write_bytes(dst.add(len), 0, pad);
        }
        if (flags & SIFT_COLR_CONT) == 0 {
            (*(data as *mut SiftLanePageHeadC)).nrecs += 1;
        }
        page_set_used(page, used + size);
    }
}

/// Direct infallible C-ABI export of `sift_cwbuf_overflow`.
///
/// # Safety
/// `dir` must be a valid `SiftDirSnapshot*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_overflow(dir: *const c_void) -> u32 {
    // SAFETY: `dir` points to a valid `SiftDirSnapshot`.
    unsafe {
        let dir = &*(dir as *const SiftDirSnapshotC);
        let segs = dir.segs_ptr();
        let mut mask = 0u32;
        for i in 0..(dir.nsegs.max(0) as usize) {
            let e = &*segs.add(i);
            if e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED {
                mask |= e.reserved;
            }
        }
        mask
    }
}

/// Direct infallible C-ABI export of `sift_cwbuf_jnull`.
///
/// # Safety
/// `dir` must be a valid `SiftDirSnapshot*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_jnull(dir: *const c_void) -> u32 {
    // SAFETY: `dir` points to a valid `SiftDirSnapshot`.
    unsafe {
        let dir = &*(dir as *const SiftDirSnapshotC);
        let segs = dir.segs_ptr();
        let mut mask = 0u32;
        for i in 0..(dir.nsegs.max(0) as usize) {
            let e = &*segs.add(i);
            if e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED {
                mask |= e.sum_dl as u32;
            }
        }
        mask
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_invalidate_plans`.
///
/// # Safety
/// `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_invalidate_plans(
    heapoid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invalidates relcache via `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| r3_b_invalidate_plans_try(heapoid, eb)) }
}

pub(crate) unsafe fn wbuf_flag_overflow_impl(
    index: *mut c_void,
    h: &mut SiftCWbufHintC,
    mask: u32,
    jmask: u32,
) -> Result<(), SiftError> {
    if h.ovf_gen != h.seg_gen {
        h.ovf_known = 0;
        h.jnull_known = 0;
    }
    h.ovf_gen = h.seg_gen;
    if (mask & !h.ovf_known) == 0 && (jmask & !h.jnull_known) == 0 {
        return Ok(());
    }
    crate::guard::host_try(|eb| {
        // SAFETY: updates directory entry and invalidates plans if needed via `SIFT_HOST_TRY`.
        unsafe {
            r3_b_flag_overflow_try(
                index,
                h.seg_gen,
                mask,
                jmask,
                &mut h.ovf_known,
                &mut h.jnull_known,
                eb,
            )
        }
    })?;
    Ok(())
}

pub(crate) unsafe fn wbuf_flag_ref_impl(
    index: *mut c_void,
    h: &mut SiftCWbufHintC,
) -> Result<(), SiftError> {
    if h.ref_gen == h.seg_gen {
        return Ok(());
    }
    crate::guard::host_try(|eb| {
        // SAFETY: updates directory entry format via `SIFT_HOST_TRY`.
        unsafe { r3_b_flag_ref_try(index, h.seg_gen, eb) }
    })?;
    h.ref_gen = h.seg_gen;
    Ok(())
}

/// Direct C-ABI export of `sift_cwbuf_key_leaf`.
///
/// # Safety
/// `index` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_key_leaf(index: *mut c_void) -> c_int {
    // SAFETY: queries `sift_col_rel` and GUC `sift_col_wbuf_key_range`.
    unsafe { r3_b_wbuf_key_leaf_pg(index) }
}

/// Direct C-ABI export of `wbuf_new_format`.
///
/// # Safety
/// `index` must be a valid PostgreSQL `Relation`.
pub unsafe extern "C" fn wbuf_new_format(index: *mut c_void) -> u16 {
    // SAFETY: `index` is valid.
    if unsafe { sift_cwbuf_key_leaf(index) } >= 0 {
        SIFT_COL_FORMAT_WBUFKEY
    } else {
        SIFT_COL_FORMAT_KINDS
    }
}

pub(crate) unsafe fn wbuf_refresh_impl(
    index: *mut c_void,
    schema: &SiftColSchema,
    h: &mut SiftCWbufHintC,
) -> Result<(), SiftError> {
    // SAFETY: `index` is valid.
    let format = unsafe { wbuf_new_format(index) };
    // SAFETY: refreshes active lane via `SIFT_HOST_TRY`.
    host_try(|eb| unsafe {
        r3_b_lane_refresh_try(index, schema.hash, wbuf_hs(format), format, h, eb)
    })?;
    // SAFETY: records buffer written by this backend.
    unsafe { wbuf_note_written_impl(index, h.seg_gen) };
    Ok(())
}

unsafe fn skip_value(def: &SiftColDef, p: *const u8) -> *const u8 {
    // SAFETY: `p` points inside a valid encoded row payload.
    unsafe {
        let flag = *p;
        let cur = p.add(1);
        if (flag & COLV_NULL) != 0 {
            return cur;
        }
        if def.kind == SIFT_COLK_GROUP || def.store == SIFT_COLS_INT {
            return get_varint64_n(cur, cur.add(10)).map_or(cur, |(next, _)| next);
        }
        match def.store {
            SIFT_COLS_F4 => cur.add(size_of::<f32>()),
            SIFT_COLS_F8 => cur.add(size_of::<f64>()),
            SIFT_COLS_STR => {
                let (next, slen) = get_varint64_n(cur, cur.add(10)).unwrap_or((cur, 0));
                next.add(slen as usize)
            }
            _ => cur,
        }
    }
}

/// Direct infallible C-ABI export of `wbuf_payload_key`.
///
/// # Safety
/// `schema`, `payload`, and `key` must be valid pointers.
pub unsafe extern "C" fn wbuf_payload_key(
    schema: *const SiftColSchema,
    leaf: c_int,
    flags: u16,
    payload: *const c_char,
    _len: usize,
    key: *mut WbufKeyC,
) {
    // SAFETY: `key` is valid writable memory.
    let k = unsafe { &mut *key };
    *k = WbufKeyC {
        leaf,
        has: false,
        unknown: false,
        v: 0,
    };
    if leaf < 0 {
        k.unknown = true;
        return;
    }
    // SAFETY: `payload` is valid; skips 4-byte xmin prefix when flagged.
    let mut p = unsafe {
        (payload as *const u8).add(if (flags & SIFT_COLR_XMIN) != 0 {
            size_of::<u32>()
        } else {
            0
        })
    };
    // SAFETY: `schema` is valid and `leaf < schema.ncols`.
    let cols = unsafe { (*schema).cols };
    for id in 0..(leaf as usize) {
        // SAFETY: `id < leaf < schema.ncols`.
        let def = unsafe { &*cols.add(id) };
        if def.parent < 0 {
            // SAFETY: `p` stays within encoded row payload.
            p = unsafe { skip_value(def, p) };
        }
    }
    // SAFETY: `p` points to flag byte of `leaf`.
    let flag = unsafe { *p };
    if (flag & COLV_NULL) != 0 {
        k.unknown = (flag & COLV_OVERFLOW) != 0;
        return;
    }
    // SAFETY: `p + 1` holds zigzag varint for integer key leaf.
    if let Some((_, x)) = unsafe { get_varint64_n(p.add(1), p.add(11)) } {
        k.has = true;
        k.v = unzigzag(x);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn wbuf_write_row_impl(
    index: *mut c_void,
    h: &SiftCWbufHintC,
    lane: c_int,
    cur_buf: c_int,
    tid: &CItemPointerData,
    flags: u16,
    payload: *const u8,
    len: usize,
    key: *const WbufKeyC,
    tail_out: &mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: `index` is valid.
    let limit = unsafe { wbuf_limit_pages(index) };
    let mut crossed = false;
    crate::guard::host_try(|eb| {
        // SAFETY: writes row pieces and unlocks buffer via `SIFT_HOST_TRY`.
        unsafe {
            r3_b_write_row_try(
                index,
                h,
                lane,
                cur_buf,
                tid,
                flags,
                payload,
                len,
                key,
                limit,
                tail_out,
                &mut crossed,
                eb,
            )
        }
    })?;
    Ok(crossed)
}

pub(super) unsafe fn lock_lane_tail_ref(
    index: *mut c_void,
    href: &mut SiftCWbufHintC,
    has_ref: bool,
    lane: &mut c_int,
    tailbuf: &mut c_int,
) -> Result<bool, SiftError> {
    if has_ref {
        // SAFETY: flags REFBUF format on directory entry.
        unsafe { wbuf_flag_ref_impl(index, href)? };
    }
    crate::guard::host_try(|eb| {
        // SAFETY: locks lane tail buffer via `SIFT_HOST_TRY`.
        unsafe {
            r3_b_lane_lock_tail_try(index, href.seg_gen, href.tail.as_ptr(), lane, tailbuf, eb)
        }
    })?;
    if *tailbuf != 0 {
        return Ok(true);
    }
    href.seg_gen = 0;
    Ok(false)
}

/// C-ABI FFI entrypoint for `sift_cwbuf_append`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_cwbuf_append(
    index: *mut c_void,
    h: *mut SiftCWbufHintC,
    schema: *const SiftColSchema,
    row: *const SiftColRowC,
    xmin: u32,
    is_ref: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut flags = wbuf_rec_flags(xmin, is_ref);
        let mut buf = Vec::<u8>::with_capacity(128);
        if xmin != INVALID_XID {
            buf.extend_from_slice(&xmin.to_ne_bytes());
        }
        // SAFETY: `schema` and `row` are valid.
        let (ovf, jnull) = unsafe { encode_row_vec(&mut buf, &*schema, &*row) };
        let mut len = buf.len();
        let mut key = WbufKeyC {
            leaf: -1,
            has: false,
            unknown: false,
            v: 0,
        };
        // SAFETY: `index` and `schema` are valid.
        let kleaf = unsafe { sift_cwbuf_key_leaf(index) };
        // SAFETY: `buf` holds the encoded payload.
        unsafe { wbuf_payload_key(schema, kleaf, flags, buf.as_ptr().cast(), len, &mut key) };
        // SAFETY: `h` is valid.
        let href = unsafe { &mut *h };
        let mut lane: c_int = 0;
        let mut tailbuf: c_int = 0;
        loop {
            if href.seg_gen == 0 {
                // SAFETY: refreshes active write buffer.
                unsafe { wbuf_refresh_impl(index, &*schema, href)? };
            }
            // SAFETY: flags overflow/jnull bits on directory entry.
            unsafe { wbuf_flag_overflow_impl(index, href, ovf, jnull)? };
            // SAFETY: flags REFBUF if needed and locks lane tail buffer.
            if unsafe {
                lock_lane_tail_ref(
                    index,
                    href,
                    (flags & SIFT_COLR_REF) != 0,
                    &mut lane,
                    &mut tailbuf,
                )?
            } {
                break;
            }
        }
        // SAFETY: `row` is valid.
        let tid = unsafe { (*row).tid };
        // SAFETY: puts REF payload to shared arena if applicable.
        let mut crossed = unsafe {
            wbuf_ref_to_arena_impl(
                index,
                href.seg_gen,
                &tid,
                buf.as_ptr(),
                &mut len,
                &mut flags,
            )?
        };
        let key_ptr = if href.format >= SIFT_COL_FORMAT_WBUFKEY {
            &key as *const WbufKeyC
        } else {
            ptr::null()
        };
        let mut tail: u32 = 0;
        // SAFETY: writes row pieces to lane tail.
        crossed |= unsafe {
            wbuf_write_row_impl(
                index,
                href,
                lane,
                tailbuf,
                &tid,
                flags,
                buf.as_ptr(),
                len,
                key_ptr,
                &mut tail,
            )?
        };
        href.tail[lane as usize] = tail;
        // SAFETY: `out` is valid.
        unsafe { *out = crossed };
        Ok(())
    })
}
