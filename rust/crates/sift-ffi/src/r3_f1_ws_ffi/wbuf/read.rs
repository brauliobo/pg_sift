//! Live C-ABI cutover for `src/col/f1/wbuf/read.c`.

use crate::r3_f1_ws_ffi::wbuf::core_wbuf::corrupt_index;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLD_ASTEXT;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::col::SIFT_COLS_F4;
use sift_abi::col::SIFT_COLS_F8;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLTAG_MAX;
use sift_abi::col::SIFT_COLTAG_UNKNOWN;
use sift_abi::col::SIFT_COLTAG_UNSURE;
use sift_abi::pg::BLCKSZ;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::ffi_guard;
use crate::flip2_f1::batch::SiftColRowC;
use crate::r3_f1_ws_ffi::wbuf::core_wbuf::{wbuf_cursor_init, wbuf_cursor_set, wbuf_rec_at_impl};
use crate::r3_f1_ws_ffi::wbuf::pending::wbuf_flush_for_read_impl;
use crate::r3_f1_ws_ffi::wbuf::ref_fetch::wbuf_ref_values_impl;
use crate::r3_f1_ws_ffi::wbuf::{
    COLV_NULL, COLV_OVERFLOW, COLV_TAG_SHIFT, INVALID_XID, PageCursorC, RawRecC,
    SIFT_COL_FORMAT_KINDS, SIFT_COL_FORMAT_WBUFKEY, SIFT_COL_MAX_VALUE, SIFT_COLR_CONT,
    SIFT_COLR_DELETED, SIFT_COLR_REF, SIFT_COLR_XMIN, SIFT_LANES, SIFT_WBUFPAGE_SPANS,
    SiftCWbufKeysC, SiftCWbufReaderC, SiftColPageHeadC, SiftColRecHeadC, SiftLanePageHeadC,
    SiftSegEntryC, WbufLaneC, get_varint64_n, key_from_tid, page_data, r3_b_col_tag_valid,
    r3_b_def_has_kinds, r3_b_lane_iter_init_try, r3_b_lane_iter_next_try, unzigzag, wbuf_hs,
    wbuf_page_misses,
};
use crate::r3_f1_ws_ffi::{pg_alloc, pg_free, pg_realloc};

unsafe extern "C" fn keys_skip_cb(arg: *mut c_void, src: *mut u8) -> bool {
    // SAFETY: `arg` is a valid `SiftCWbufReaderC*`, `src` is a valid 8KB page.
    unsafe {
        let r = &mut *(arg as *mut SiftCWbufReaderC);
        let h = &*(page_data(src) as *const SiftColPageHeadC);
        let spans = (h.lane.flags & SIFT_WBUFPAGE_SPANS) != 0;
        let skip = !spans && !r.prev_spans && wbuf_page_misses(h, &*r.keys);
        r.prev_spans = spans;
        r.page_recs += u64::from(h.lane.nrecs);
        if !skip {
            r.read_recs += u64::from(h.lane.nrecs);
        }
        skip
    }
}

fn keys_arm(r: &mut SiftCWbufReaderC) {
    if r.keys.is_null() {
        return;
    }
    r.it.skip = Some(keys_skip_cb);
    r.it.skip_arg = (r as *mut SiftCWbufReaderC).cast();
}

pub(crate) unsafe fn wbuf_open_lazy_impl(
    index: *mut c_void,
    entry: &SiftSegEntryC,
    schema: *const SiftColSchema,
    mcxt: *mut HostMemCtx,
) -> Result<*mut SiftCWbufReaderC, SiftError> {
    // SAFETY: flushes pending rows of this backend first.
    unsafe { wbuf_flush_for_read_impl(index)? };
    // SAFETY: allocates reader and buffers in `mcxt`.
    let r =
        unsafe { pg_alloc(mcxt, size_of::<SiftCWbufReaderC>(), 8, true)? } as *mut SiftCWbufReaderC;
    // SAFETY: `r` was just allocated.
    let rref = unsafe { &mut *r };
    rref.entry = *entry;
    rref.hs = wbuf_hs(u16::from(entry.format));
    rref.schema = schema;
    rref.mcxt = mcxt;
    // SAFETY: allocates page copy and value arrays in `mcxt`.
    unsafe {
        rref.page = pg_alloc(mcxt, BLCKSZ, 8, false)? as *mut u8;
        wbuf_cursor_init(&mut rref.cur, index, rref.hs);
        rref.cur.page = rref.page;
        let ncols = ((*schema).ncols.max(1)) as usize;
        rref.val = pg_alloc(mcxt, ncols * size_of::<SiftColValueC>(), 8, true)?.cast();
        rref.elem = pg_alloc(mcxt, ncols * size_of::<*mut SiftColValueC>(), 8, true)?.cast();
    }
    rref.it.index = index;
    rref.it.entry = &rref.entry;
    rref.it.nextblk = INVALID_BLOCK_NUMBER;
    rref.it.head = [INVALID_BLOCK_NUMBER; SIFT_LANES];
    Ok(r)
}

pub(crate) unsafe fn wbuf_load_heads_impl(r: &mut SiftCWbufReaderC) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: initializes lane iterator via `SIFT_HOST_TRY`.
        unsafe { r3_b_lane_iter_init_try(&mut r.it, r.cur.index, &r.entry, eb) }
    })?;
    keys_arm(r);
    Ok(())
}

pub(crate) unsafe fn wbuf_open_impl(
    index: *mut c_void,
    entry: &SiftSegEntryC,
    schema: *const SiftColSchema,
    mcxt: *mut HostMemCtx,
) -> Result<*mut SiftCWbufReaderC, SiftError> {
    // SAFETY: opens lazy reader and loads lane heads.
    let r = unsafe { wbuf_open_lazy_impl(index, entry, schema, mcxt)? };
    // SAFETY: `r` is non-null.
    unsafe { wbuf_load_heads_impl(&mut *r)? };
    Ok(r)
}

/// C-ABI FFI entrypoint for `sift_cwbuf_open`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_open(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    mcxt: *mut HostMemCtx,
    out: *mut *mut SiftCWbufReaderC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let r = unsafe { wbuf_open_impl(index, &*entry, schema, mcxt)? };
        // SAFETY: `out` is valid.
        unsafe { *out = r };
        Ok(())
    })
}

/// Direct infallible C-ABI export of `sift_cwbuf_close`.
///
/// # Safety
/// `r` must be a valid `SiftCWbufReader*` previously returned by `sift_cwbuf_open`/`wbuf_open_lazy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_close(r: *mut SiftCWbufReaderC) {
    // SAFETY: frees all PG allocations owned by `r`.
    unsafe {
        let rr = &*r;
        pg_free(rr.joined.cast());
        pg_free(rr.evals.cast());
        pg_free(rr.ref_rows.cast());
        pg_free(rr.refpay.data.cast());
        pg_free(rr.val.cast());
        pg_free(rr.elem.cast());
        pg_free(rr.page.cast());
        pg_free(r.cast());
    }
}

/// Direct infallible C-ABI export of `wbuf_reader_keys`.
///
/// # Safety
/// `r` must be valid; `keys` may be null.
pub unsafe extern "C" fn wbuf_reader_keys(r: *mut SiftCWbufReaderC, keys: *const SiftCWbufKeysC) {
    // SAFETY: `r` is valid.
    let rr = unsafe { &mut *r };
    if u16::from(rr.entry.format) < SIFT_COL_FORMAT_WBUFKEY {
        return;
    }
    rr.keys = keys;
    keys_arm(rr);
}

pub(crate) unsafe fn wbuf_keys_plan_impl(r: &mut SiftCWbufReaderC) -> Result<(), SiftError> {
    for l in 0..SIFT_LANES {
        let head = r.it.head[l];
        if head == INVALID_BLOCK_NUMBER {
            continue;
        }
        r.it.lane = SIFT_LANES as c_int;
        r.it.nextblk = head;
        r.prev_spans = false;
        loop {
            let mut has = false;
            crate::guard::host_try(|eb| {
                // SAFETY: steps lane iterator via `SIFT_HOST_TRY`.
                unsafe { r3_b_lane_iter_next_try(&mut r.it, r.page, r.hs, &mut has, eb) }
            })?;
            if !has {
                break;
            }
        }
    }
    Ok(())
}

unsafe fn advance_page(r: &mut SiftCWbufReaderC) -> Result<bool, SiftError> {
    let mut has = false;
    crate::guard::host_try(|eb| {
        // SAFETY: advances lane iterator via `SIFT_HOST_TRY`.
        unsafe { r3_b_lane_iter_next_try(&mut r.it, r.page, r.hs, &mut has, eb) }
    })?;
    if !has {
        return Ok(false);
    }
    // SAFETY: `r.cur` and `r.page` are valid.
    unsafe { wbuf_cursor_set(&mut r.cur, r.page) };
    // SAFETY: `r.page` holds a valid `SiftLanePageHead`.
    let pflags = unsafe { (*(page_data(r.page) as *const SiftLanePageHeadC)).flags };
    r.pflags = pflags;
    if r.it.skipped {
        r.cur.used = 0;
        return Ok(true);
    }
    r.refready = false;
    if let Some(cb) = r.pagefn {
        // SAFETY: invokes internal Rust callback (never PG longjmp).
        unsafe { cb(r.pagearg, r.it.blk, r.page, r.cur.used) };
    }
    Ok(true)
}

pub(crate) unsafe fn wbuf_page_dead_list_impl(
    index: *mut c_void,
    hs: usize,
    page: *mut u8,
    from: usize,
    upto: usize,
    pos: *mut u32,
    key: *mut u64,
    cap: u32,
) -> Result<u32, SiftError> {
    let mut c = PageCursorC {
        index,
        page: ptr::null_mut(),
        hs,
        pos: 0,
        used: 0,
    };
    // SAFETY: initializes cursor over `page`.
    unsafe { wbuf_cursor_set(&mut c, page) };
    c.pos = from;
    let mut n = 0u32;
    while c.pos < c.used && c.pos < upto {
        let mut sz = 0usize;
        // SAFETY: validates record at `c.pos`.
        let h = unsafe { &*wbuf_rec_at_impl(&c, &mut sz)? };
        if (h.flags & SIFT_COLR_DELETED) != 0 {
            if n < cap {
                // SAFETY: `pos` and `key` hold `cap` entries.
                unsafe {
                    *pos.add(n as usize) = c.pos as u32;
                    *key.add(n as usize) = key_from_tid(h.tid);
                }
            }
            n += 1;
        }
        c.pos += sz;
    }
    Ok(n)
}

unsafe fn join_append(
    r: &mut SiftCWbufReaderC,
    payload: *const u8,
    len: usize,
) -> Result<(), SiftError> {
    if r.joinedlen + len > r.joinedcap {
        let new_cap = (2 * r.joinedcap).max(r.joinedlen + len);
        r.joinedcap = new_cap;
        // SAFETY: allocates or regrows `r.joined` in `r.mcxt`.
        r.joined = if r.joined.is_null() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `pg_alloc`.
            unsafe { pg_alloc(r.mcxt, new_cap, 8, false)? as *mut u8 }
        } else {
            // SAFETY: `r.joined` is a valid PG allocation.
            unsafe { pg_realloc(r.joined.cast(), new_cap)? as *mut u8 }
        };
    }
    if len > 0 {
        // SAFETY: `r.joined` has capacity >= `r.joinedlen + len`.
        unsafe { ptr::copy_nonoverlapping(payload, r.joined.add(r.joinedlen), len) };
    }
    r.joinedlen += len;
    Ok(())
}

unsafe fn join_pieces(r: &mut SiftCWbufReaderC) -> Result<bool, SiftError> {
    while r.cur.pos >= r.cur.used && (r.pflags & SIFT_WBUFPAGE_SPANS) != 0 {
        if r.it.nextblk == INVALID_BLOCK_NUMBER {
            return Err(corrupt_index(format!(
                "A page of write buffer {} spans past the end of its lane.",
                r.entry.seg_gen
            )));
        }
        // SAFETY: advances to continuation page.
        let _ = unsafe { advance_page(r)? };
        if r.cur.pos >= r.cur.used {
            return Ok(false);
        }
        let mut sz = 0usize;
        // SAFETY: validates continuation record header.
        let h = unsafe { &*wbuf_rec_at_impl(&r.cur, &mut sz)? };
        if (h.flags & SIFT_COLR_CONT) == 0 {
            return Ok(false);
        }
        r.cur.pos += sz;
        // SAFETY: `h + 1` holds `h.len` payload bytes.
        let pay = unsafe { (h as *const SiftColRecHeadC).add(1) as *const u8 };
        // SAFETY: appends piece bytes.
        unsafe { join_append(r, pay, h.len as usize)? };
    }
    Ok(true)
}

unsafe fn next_rec(r: &mut SiftCWbufReaderC, rec: &mut RawRecC) -> Result<bool, SiftError> {
    loop {
        if r.cur.pos >= r.cur.used {
            // SAFETY: advances to next page.
            if !unsafe { advance_page(r)? } {
                return Ok(false);
            }
            continue;
        }
        let pos = r.cur.pos;
        let mut sz = 0usize;
        // SAFETY: validates record header at `r.cur.pos`.
        let h = unsafe { &*wbuf_rec_at_impl(&r.cur, &mut sz)? };
        if (h.flags & SIFT_COLR_CONT) != 0 {
            return Err(corrupt_index(format!(
                "A continuation record of segment {} has no first piece.",
                r.entry.seg_gen
            )));
        }
        r.cur.pos += sz;
        rec.tid = h.tid;
        rec.deleted = (h.flags & SIFT_COLR_DELETED) != 0;
        // SAFETY: `h + 1` holds `h.len` bytes.
        rec.payload = unsafe { (h as *const SiftColRecHeadC).add(1) as *const u8 };
        rec.len = h.len as usize;
        rec.xmin = INVALID_XID;
        if (h.flags & SIFT_COLR_XMIN) != 0 {
            if rec.len < size_of::<u32>() {
                return Err(corrupt_index(format!(
                    "A record of segment {} has an xmin flag and {} payload bytes.",
                    r.entry.seg_gen, rec.len
                )));
            }
            // SAFETY: `rec.len >= 4`.
            unsafe {
                rec.xmin = ptr::read_unaligned(rec.payload as *const u32);
                rec.payload = rec.payload.add(size_of::<u32>());
                rec.len -= size_of::<u32>();
            }
        }
        if (h.flags & SIFT_COLR_REF) != 0 {
            // SAFETY: fetches REF record payload via arena/heap.
            if rec.deleted || !unsafe { wbuf_ref_values_impl(r, pos, rec)? } {
                continue;
            }
            return Ok(true);
        }
        if r.cur.pos < r.cur.used || (r.pflags & SIFT_WBUFPAGE_SPANS) == 0 {
            return Ok(true);
        }
        r.joinedlen = 0;
        // SAFETY: joins continuation pieces.
        unsafe { join_append(r, rec.payload, rec.len)? };
        // SAFETY: reads remaining pieces of spanning row.
        if unsafe { join_pieces(r)? } {
            rec.payload = r.joined;
            rec.len = r.joinedlen;
            return Ok(true);
        }
        r.torn = true;
    }
}

pub(crate) unsafe fn wbuf_get_value_impl(
    r: &SiftCWbufReaderC,
    def: &SiftColDef,
    p: *const u8,
    end: *const u8,
    v: &mut SiftColValueC,
) -> Result<*const u8, SiftError> {
    if p >= end {
        return Err(corrupt_index(format!(
            "A record of write buffer {} ends inside a value.",
            r.entry.seg_gen
        )));
    }
    // SAFETY: `p < end`.
    let flag = unsafe { *p };
    // SAFETY: `p < end`.
    let mut cur = unsafe { p.add(1) };
    // SAFETY: zero-init `SiftColValueC`.
    *v = unsafe { core::mem::zeroed() };
    v.isnull = (flag & (COLV_NULL | COLV_OVERFLOW)) != 0;
    v.overflow = (flag & COLV_OVERFLOW) != 0;
    v.tag = flag >> COLV_TAG_SHIFT;
    // SAFETY: pure tag check.
    if v.tag > SIFT_COLTAG_MAX || !unsafe { r3_b_col_tag_valid(v) } {
        return Err(corrupt_index(format!(
            "A record of write buffer {} has the flag byte 0x{flag:02x}.",
            r.entry.seg_gen
        )));
    }
    // SAFETY: pure leaf check.
    if u16::from(r.entry.format) < SIFT_COL_FORMAT_KINDS
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `r3_b_def_has_kinds`.
        && unsafe { r3_b_def_has_kinds(def) }
        && v.tag == SIFT_COLTAG_UNKNOWN
        && !v.overflow
        && (v.isnull || (def.flags & SIFT_COLD_ASTEXT) != 0)
    {
        v.tag = SIFT_COLTAG_UNSURE;
    }
    if v.isnull {
        return Ok(cur);
    }
    if def.kind == SIFT_COLK_GROUP {
        // SAFETY: `cur <= end`.
        let Some((next, x)) = (unsafe { get_varint64_n(cur, end) }) else {
            return Err(corrupt_index(format!(
                "A record of write buffer {} ends inside a varint.",
                r.entry.seg_gen
            )));
        };
        v.v = x as usize;
        return Ok(next);
    }
    match def.store {
        SIFT_COLS_INT => {
            // SAFETY: `cur <= end`.
            let Some((next, x)) = (unsafe { get_varint64_n(cur, end) }) else {
                return Err(corrupt_index(format!(
                    "A record of write buffer {} ends inside a varint.",
                    r.entry.seg_gen
                )));
            };
            v.v = unzigzag(x) as usize;
            cur = next;
        }
        SIFT_COLS_F4 | SIFT_COLS_F8 => {
            let need = if def.store == SIFT_COLS_F4 {
                size_of::<f32>()
            } else {
                size_of::<f64>()
            };
            if (end as usize) - (cur as usize) < need {
                return Err(corrupt_index(format!(
                    "A record of write buffer {} ends inside a value.",
                    r.entry.seg_gen
                )));
            }
            // SAFETY: remaining bytes cover `need`.
            unsafe {
                let f = if def.store == SIFT_COLS_F4 {
                    f64::from(ptr::read_unaligned(cur as *const f32))
                } else {
                    ptr::read_unaligned(cur as *const f64)
                };
                v.v = f.to_bits() as usize;
                cur = cur.add(need);
            }
        }
        SIFT_COLS_STR => {
            // SAFETY: `cur <= end`.
            let Some((next, x)) = (unsafe { get_varint64_n(cur, end) }) else {
                return Err(corrupt_index(format!(
                    "A record of write buffer {} ends inside a varint.",
                    r.entry.seg_gen
                )));
            };
            if x > SIFT_COL_MAX_VALUE {
                return Err(corrupt_index(format!(
                    "A record of write buffer {} holds a string of {x} bytes.",
                    r.entry.seg_gen
                )));
            }
            let slen = x as usize;
            let rem = (end as usize) - (next as usize);
            if rem < slen {
                return Err(corrupt_index(format!(
                    "A record of write buffer {} ends inside a value.",
                    r.entry.seg_gen
                )));
            }
            v.len = x as u32;
            v.v = next as usize;
            // SAFETY: `rem >= slen`.
            cur = unsafe { next.add(slen) };
        }
        _ => {}
    }
    Ok(cur)
}

pub(crate) unsafe fn wbuf_decode_row_impl(
    r: &mut SiftCWbufReaderC,
    rec: &RawRecC,
    row: &mut SiftColRowC,
) -> Result<(), SiftError> {
    // SAFETY: `r.schema` is valid.
    let s = unsafe { &*r.schema };
    let ncols = s.ncols as usize;
    let mut p = rec.payload;
    // SAFETY: `rec.payload` is valid for `rec.len` bytes.
    let end = unsafe { rec.payload.add(rec.len) };

    for id in 0..ncols {
        // SAFETY: `r.elem`, `s.cols`, `r.val` have `ncols` entries.
        unsafe {
            *r.elem.add(id) = ptr::null_mut();
            let def = &*s.cols.add(id);
            if def.parent < 0 {
                p = wbuf_get_value_impl(r, def, p, end, &mut *r.val.add(id))?;
            }
        }
    }
    let rem = (end as usize) - (p as usize);
    let mut total: u64 = 0;
    for id in 0..ncols {
        // SAFETY: `s.cols[id]` is valid.
        let def = unsafe { &*s.cols.add(id) };
        if def.parent >= 0 {
            // SAFETY: `def.parent` indexes `r.val`.
            let pv = unsafe { &*r.val.add(def.parent as usize) };
            let n = if pv.isnull { 0u64 } else { pv.v as u64 };
            if n > rem as u64 {
                return Err(corrupt_index(format!(
                    "A record of write buffer {} counts {n} elements in {rem} bytes.",
                    r.entry.seg_gen
                )));
            }
            total += n;
        }
    }
    if total > rem as u64 {
        return Err(corrupt_index(format!(
            "A record of write buffer {} counts {total} elements in {rem} bytes.",
            r.entry.seg_gen
        )));
    }
    let need = (total as usize).max(1);
    if need > r.evalcap {
        let new_cap = (2 * r.evalcap).max(need.max(16));
        r.evalcap = new_cap;
        let bytes = new_cap * size_of::<SiftColValueC>();
        // SAFETY: allocates or regrows `r.evals` in `r.mcxt`.
        r.evals = if r.evals.is_null() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `pg_alloc`.
            unsafe { pg_alloc(r.mcxt, bytes, 8, false)? }.cast()
        } else {
            // SAFETY: `r.evals` is a valid PG allocation.
            unsafe { pg_realloc(r.evals.cast(), bytes)? }.cast()
        };
    }
    let mut off = 0usize;
    for id in 0..ncols {
        // SAFETY: `s.cols[id]` is valid.
        let def = unsafe { &*s.cols.add(id) };
        if def.parent >= 0 {
            // SAFETY: `def.parent` indexes `r.val`.
            let pv = unsafe { &*r.val.add(def.parent as usize) };
            let n = if pv.isnull { 0usize } else { pv.v };
            // SAFETY: `r.elem[id]` and `r.evals[off..off+n]` are valid.
            unsafe {
                *r.elem.add(id) = r.evals.add(off);
                for j in 0..n {
                    p = wbuf_get_value_impl(r, def, p, end, &mut *r.evals.add(off + j))?;
                }
            }
            off += n;
        }
    }
    if p != end {
        return Err(corrupt_index(format!(
            "A record of write buffer {} has {} bytes past its last value.",
            r.entry.seg_gen,
            (end as usize) - (p as usize)
        )));
    }
    row.tid = rec.tid;
    row.ncols = s.ncols;
    row.val = r.val;
    row.elem = r.elem;
    Ok(())
}

pub(crate) unsafe fn cwbuf_next_impl(
    r: &mut SiftCWbufReaderC,
    row: &mut SiftColRowC,
    deleted: &mut bool,
) -> Result<bool, SiftError> {
    // SAFETY: zero-init `RawRecC`.
    let mut rec: RawRecC = unsafe { core::mem::zeroed() };
    // SAFETY: reads next record.
    if !unsafe { next_rec(r, &mut rec)? } {
        return Ok(false);
    }
    // SAFETY: decodes record into `row`.
    unsafe { wbuf_decode_row_impl(r, &rec, row)? };
    *deleted = rec.deleted;
    Ok(true)
}

/// C-ABI FFI entrypoint for `sift_cwbuf_next`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_next(
    r: *mut SiftCWbufReaderC,
    row: *mut SiftColRowC,
    deleted: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let got = unsafe { cwbuf_next_impl(&mut *r, &mut *row, &mut *deleted)? };
        // SAFETY: `out` is valid.
        unsafe { *out = got };
        Ok(())
    })
}

pub(crate) unsafe fn wbuf_read_lane_impl<F>(
    r: &mut SiftCWbufReaderC,
    head: u32,
    l: &mut WbufLaneC,
    mut on_rec: F,
) -> Result<(), SiftError>
where
    F: FnMut(&mut SiftCWbufReaderC, &RawRecC) -> Result<(), SiftError>,
{
    let startblk = if l.blk != INVALID_BLOCK_NUMBER {
        l.blk
    } else {
        head
    };
    let startpos = if l.blk != INVALID_BLOCK_NUMBER {
        l.pos
    } else {
        0
    };
    let wblk;
    let wpos;
    let mut first = true;

    r.it.lane = SIFT_LANES as c_int;
    r.it.nextblk = startblk;
    r.prev_spans = false;

    loop {
        if first || r.cur.pos >= r.cur.used {
            // SAFETY: advances to next page.
            if !unsafe { advance_page(r)? } {
                wblk = r.it.blk;
                wpos = r.cur.pos;
                break;
            }
            if first {
                r.cur.pos = startpos;
            }
            first = false;
            continue;
        }
        let rowblk = r.it.blk;
        let rowpos = r.cur.pos;
        r.torn = false;
        // SAFETY: zero-init `RawRecC`.
        let mut rec: RawRecC = unsafe { core::mem::zeroed() };
        // SAFETY: reads next record.
        if !unsafe { next_rec(r, &mut rec)? } {
            if r.torn {
                wblk = rowblk;
                wpos = rowpos;
            } else {
                wblk = r.it.blk;
                wpos = r.cur.pos;
            }
            break;
        }
        if !rec.deleted {
            on_rec(r, &rec)?;
        }
    }
    l.blk = wblk;
    l.pos = wpos;
    Ok(())
}
