//! Live C-ABI cutover for `src/col/f1/wbuf/read.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COLD_ASTEXT, SIFT_COLK_GROUP, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLTAG_MAX, SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_UNSURE,
};
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};

use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;

use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::{pg_free, pg_realloc};
use crate::core::batch::SiftColRowC;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use crate::wbuf::core_wbuf::{wbuf_cursor_init, wbuf_cursor_set, wbuf_rec_at_impl};
use crate::wbuf::pending::wbuf_flush_for_read_impl;
use crate::wbuf::ref_fetch::wbuf_ref_values_impl;
use crate::wbuf::{
    COLV_NULL, COLV_OVERFLOW, COLV_TAG_SHIFT, INVALID_XID, PageCursorC, RawRecC,
    SIFT_COL_FORMAT_KINDS, SIFT_COL_FORMAT_WBUFKEY, SIFT_COL_MAX_VALUE, SIFT_COLR_CONT,
    SIFT_COLR_DELETED, SIFT_COLR_REF, SIFT_COLR_XMIN, SIFT_LANES, SIFT_WBUFPAGE_SPANS,
    SiftCWbufKeysC, SiftCWbufReaderC, SiftColPageHeadC, SiftColRecHeadC, SiftLanePageHeadC,
    SiftSegEntryC, WbufLaneC, col_tag_valid, def_has_kinds, get_varint64_n, key_from_tid,
    page_data, unzigzag, wbuf_hs, wbuf_page_misses,
};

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
    r.it.skip_arg = core::ptr::from_mut(r).cast();
}

pub(crate) unsafe fn wbuf_open_lazy_impl(
    index: *mut HostRel,
    entry: &SiftSegEntryC,
    schema: *const SiftColSchema,
    mcxt: *mut HostMemCtx,
) -> Result<*mut SiftCWbufReaderC, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        wbuf_flush_for_read_impl(index)?;
        let r = pg_alloc(mcxt, size_of::<SiftCWbufReaderC>(), 8, true)? as *mut SiftCWbufReaderC;
        let rref = &mut *r;
        rref.entry = *entry;
        rref.hs = wbuf_hs(u16::from(entry.format));
        rref.schema = schema;
        rref.mcxt = mcxt;

        rref.page = pg_alloc(mcxt, BLCKSZ, 8, false)? as *mut u8;
        wbuf_cursor_init(&mut rref.cur, index, rref.hs);
        rref.cur.page = rref.page;
        let ncols = ((*schema).ncols.max(1)) as usize;
        rref.val = pg_alloc(mcxt, ncols * size_of::<SiftColValueC>(), 8, true)?.cast();
        rref.elem = pg_alloc(mcxt, ncols * size_of::<*mut SiftColValueC>(), 8, true)?.cast();

        rref.it.index = index;
        rref.it.entry = &rref.entry;
        rref.it.nextblk = INVALID_BLOCK_NUMBER;
        rref.it.head = [INVALID_BLOCK_NUMBER; SIFT_LANES];
        Ok(r)
    }
}

pub(crate) fn wbuf_load_heads_impl(r: &mut SiftCWbufReaderC) -> Result<(), SiftError> {
    {
        // SAFETY: initializes lane iterator via `SIFT_HOST_TRY`.
        unsafe {
            crate::tomb::journal::sift_rs_f1_lane_iter_init(
                (&raw mut r.it).cast(),
                r.cur.index,
                (&raw const r.entry).cast(),
            )
        }
    }?;
    keys_arm(r);
    Ok(())
}

pub(crate) unsafe fn wbuf_open_impl(
    index: *mut HostRel,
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
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_rs_cwbuf_open(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    mcxt: *mut HostMemCtx,
    out: *mut *mut SiftCWbufReaderC,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    let r = unsafe { wbuf_open_impl(index, &*entry, schema, mcxt)? };
    // SAFETY: `out` is valid.
    unsafe { *out = r };
    Ok(())
}

/// Direct infallible C-ABI export of `sift_cwbuf_close`.
///
/// # Safety
/// `r` must be a valid `SiftCWbufReader*` previously returned by `sift_cwbuf_open`/`wbuf_open_lazy`.
pub unsafe fn sift_cwbuf_close(r: *mut SiftCWbufReaderC) {
    // SAFETY: frees all PG allocations owned by `r`.
    unsafe {
        let rr = &*r;
        pg_free(rr.joined);
        pg_free(rr.evals);
        pg_free(rr.ref_rows);
        pg_free(rr.refpay.data);
        pg_free(rr.val);
        pg_free(rr.elem);
        pg_free(rr.page);
        pg_free(r);
    }
}

/// Direct infallible C-ABI export of `wbuf_reader_keys`.
///
/// # Safety
/// `r` must be valid; `keys` may be null.
pub unsafe extern "C" fn wbuf_reader_keys(r: *mut SiftCWbufReaderC, keys: *const SiftCWbufKeysC) {
    // SAFETY: `r` is valid.
    let rr = unsafe { &mut *r };
    if u16::from(rr.entry.format) < SIFT_COL_FORMAT_WBUFKEY as u16 {
        return;
    }
    rr.keys = keys;
    keys_arm(rr);
}

pub(crate) fn wbuf_keys_plan_impl(r: &mut SiftCWbufReaderC) -> Result<(), SiftError> {
    for l in 0..SIFT_LANES {
        let head = r.it.head[l];
        if head == INVALID_BLOCK_NUMBER {
            continue;
        }
        r.it.lane = SIFT_LANES as c_int;
        r.it.nextblk = head;
        r.prev_spans = false;
        while next_lane_page(r)? {}
    }
    Ok(())
}

fn next_lane_page(r: &mut SiftCWbufReaderC) -> Result<bool, SiftError> {
    // SAFETY: advances lane iterator via `SIFT_HOST_TRY`.
    sift_pg_base::guard::result_out(false, |output| unsafe {
        crate::tomb::journal::sift_rs_f1_lane_iter_next(
            (&raw mut r.it).cast(),
            r.page,
            r.hs,
            output,
        )
    })
}

fn advance_page(r: &mut SiftCWbufReaderC) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !next_lane_page(r)? {
            return Ok(false);
        }
        wbuf_cursor_set(&mut r.cur, r.page);
        let pflags = (*(page_data(r.page) as *const SiftLanePageHeadC)).flags;
        r.pflags = pflags;
        if r.it.skipped {
            r.cur.used = 0;
            return Ok(true);
        }
        r.refready = false;
        if let Some(cb) = r.pagefn {
            cb(r.pagearg, r.it.blk, r.page, r.cur.used);
        }
        Ok(true)
    }
}

pub(crate) unsafe fn wbuf_page_dead_list_impl(
    index: *mut HostRel,
    hs: usize,
    page: *mut u8,
    from: usize,
    upto: usize,
    pos: *mut u32,
    key: *mut u64,
    cap: u32,
) -> Result<u32, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut c = PageCursorC {
            index,
            page: ptr::null_mut(),
            hs,
            pos: 0,
            used: 0,
        };
        wbuf_cursor_set(&mut c, page);
        c.pos = from;
        let mut n = 0u32;
        while c.pos < c.used && c.pos < upto {
            let mut sz = 0usize;
            let h = &*wbuf_rec_at_impl(&c, &mut sz)?;
            if (h.flags & SIFT_COLR_DELETED) != 0 {
                if n < cap {
                    *pos.add(n as usize) = c.pos as u32;
                    *key.add(n as usize) = key_from_tid(h.tid);
                }
                n += 1;
            }
            c.pos += sz;
        }
        Ok(n)
    }
}

unsafe fn join_append(
    r: &mut SiftCWbufReaderC,
    payload: *const u8,
    len: usize,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if r.joinedlen + len > r.joinedcap {
            let new_cap = (2 * r.joinedcap).max(r.joinedlen + len);
            r.joinedcap = new_cap;
            r.joined = if r.joined.is_null() {
                pg_alloc(r.mcxt, new_cap, 8, false)? as *mut u8
            } else {
                pg_realloc(r.joined.cast(), new_cap)? as *mut u8
            };
        }
        if len > 0 {
            ptr::copy_nonoverlapping(payload, r.joined.add(r.joinedlen), len);
        }
        r.joinedlen += len;
        Ok(())
    }
}

impl SiftCWbufReaderC {
    fn damage(&self, detail: String) -> SiftError {
        let name = crate::store::store::rel_name(self.it.index);
        crate::common::corrupt_index_err(format!("sift index \"{name}\" is corrupted"), detail)
    }
}

fn join_pieces(r: &mut SiftCWbufReaderC) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        while r.cur.pos >= r.cur.used && (r.pflags & SIFT_WBUFPAGE_SPANS) != 0 {
            if r.it.nextblk == INVALID_BLOCK_NUMBER {
                return Err(r.damage(format!(
                    "A page of write buffer {} spans past the end of its lane.",
                    r.entry.r#gen
                )));
            }
            let _ = advance_page(r)?;
            if r.cur.pos >= r.cur.used {
                return Ok(false);
            }
            let mut sz = 0usize;
            let h = &*wbuf_rec_at_impl(&r.cur, &mut sz)?;
            if (h.flags & SIFT_COLR_CONT) == 0 {
                return Ok(false);
            }
            r.cur.pos += sz;
            let pay = { (h as *const SiftColRecHeadC).add(1) as *const u8 };
            join_append(r, pay, h.len as usize)?;
        }
        Ok(true)
    }
}

fn next_rec(r: &mut SiftCWbufReaderC, rec: &mut RawRecC) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        loop {
            if r.cur.pos >= r.cur.used {
                if !advance_page(r)? {
                    return Ok(false);
                }
                continue;
            }
            let pos = r.cur.pos;
            let mut sz = 0usize;
            let h = &*wbuf_rec_at_impl(&r.cur, &mut sz)?;
            if (h.flags & SIFT_COLR_CONT) != 0 {
                return Err(r.damage(format!(
                    "A continuation record of segment {} has no first piece.",
                    r.entry.r#gen
                )));
            }
            r.cur.pos += sz;
            rec.tid = h.tid;
            rec.deleted = (h.flags & SIFT_COLR_DELETED) != 0;
            rec.payload = (h as *const SiftColRecHeadC).add(1) as *const u8;
            rec.len = h.len as usize;
            rec.xmin = INVALID_XID;
            if (h.flags & SIFT_COLR_XMIN) != 0 {
                if rec.len < size_of::<u32>() {
                    return Err(r.damage(format!(
                        "A record of segment {} has an xmin flag and {} payload bytes.",
                        r.entry.r#gen, rec.len
                    )));
                }

                rec.xmin = ptr::read_unaligned(rec.payload as *const u32);
                rec.payload = rec.payload.add(size_of::<u32>());
                rec.len -= size_of::<u32>();
            }
            if (h.flags & SIFT_COLR_REF) != 0 {
                if rec.deleted || !wbuf_ref_values_impl(r, pos, rec)? {
                    continue;
                }
                return Ok(true);
            }
            if r.cur.pos < r.cur.used || (r.pflags & SIFT_WBUFPAGE_SPANS) == 0 {
                return Ok(true);
            }
            r.joinedlen = 0;
            join_append(r, rec.payload, rec.len)?;
            if join_pieces(r)? {
                rec.payload = r.joined;
                rec.len = r.joinedlen;
                return Ok(true);
            }
            r.torn = true;
        }
    }
}

pub(crate) unsafe fn wbuf_get_value_impl(
    r: &SiftCWbufReaderC,
    def: &SiftColDef,
    p: *const u8,
    end: *const u8,
    v: &mut SiftColValueC,
) -> Result<*const u8, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if p >= end {
            return Err(r.damage(format!(
                "A record of write buffer {} ends inside a value.",
                r.entry.r#gen
            )));
        }
        let flag = *p;
        let mut cur = p.add(1);
        *v = core::mem::zeroed();
        v.isnull = (flag & (COLV_NULL | COLV_OVERFLOW)) != 0;
        v.overflow = (flag & COLV_OVERFLOW) != 0;
        v.tag = flag >> COLV_TAG_SHIFT;
        if v.tag > SIFT_COLTAG_MAX || !col_tag_valid(v) {
            return Err(r.damage(format!(
                "A record of write buffer {} has the flag byte 0x{flag:02x}.",
                r.entry.r#gen
            )));
        }
        if u16::from(r.entry.format) < SIFT_COL_FORMAT_KINDS
            && def_has_kinds(def)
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
            let Some((next, x)) = get_varint64_n(cur, end) else {
                return Err(r.damage(format!(
                    "A record of write buffer {} ends inside a varint.",
                    r.entry.r#gen
                )));
            };
            v.v = x as usize;
            return Ok(next);
        }
        match def.store {
            SIFT_COLS_INT => {
                let Some((next, x)) = get_varint64_n(cur, end) else {
                    return Err(r.damage(format!(
                        "A record of write buffer {} ends inside a varint.",
                        r.entry.r#gen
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
                    return Err(r.damage(format!(
                        "A record of write buffer {} ends inside a value.",
                        r.entry.r#gen
                    )));
                }

                let f = if def.store == SIFT_COLS_F4 {
                    f64::from(ptr::read_unaligned(cur as *const f32))
                } else {
                    ptr::read_unaligned(cur as *const f64)
                };
                v.v = f.to_bits() as usize;
                cur = cur.add(need);
            }
            SIFT_COLS_STR => {
                let Some((next, x)) = get_varint64_n(cur, end) else {
                    return Err(r.damage(format!(
                        "A record of write buffer {} ends inside a varint.",
                        r.entry.r#gen
                    )));
                };
                if x > SIFT_COL_MAX_VALUE {
                    return Err(r.damage(format!(
                        "A record of write buffer {} holds a string of {x} bytes.",
                        r.entry.r#gen
                    )));
                }
                let slen = x as usize;
                let rem = (end as usize) - (next as usize);
                if rem < slen {
                    return Err(r.damage(format!(
                        "A record of write buffer {} ends inside a value.",
                        r.entry.r#gen
                    )));
                }
                v.len = x as u32;
                v.v = next as usize;
                cur = next.add(slen);
            }
            _ => {}
        }
        Ok(cur)
    }
}

pub(crate) fn wbuf_decode_row_impl(
    r: &mut SiftCWbufReaderC,
    rec: &RawRecC,
    row: &mut SiftColRowC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*r.schema;
        let ncols = s.ncols as usize;
        let mut p = rec.payload;
        let end = rec.payload.add(rec.len);

        for id in 0..ncols {
            {
                *r.elem.add(id) = ptr::null_mut();
                let def = &*s.cols.add(id);
                if def.parent < 0 {
                    p = wbuf_get_value_impl(r, def, p, end, &mut *r.val.add(id))?;
                }
            }
        }
        let rem = (end as usize) - (p as usize);
        let mut total: u64 = 0;
        for def in sift_pg_base::guard::opt_slice(s.cols, ncols) {
            if def.parent >= 0 {
                let pv = &*r.val.add(def.parent as usize);
                let n = if pv.isnull { 0u64 } else { pv.v as u64 };
                if n > rem as u64 {
                    return Err(r.damage(format!(
                        "A record of write buffer {} counts {n} elements in {rem} bytes.",
                        r.entry.r#gen
                    )));
                }
                total += n;
            }
        }
        if total > rem as u64 {
            return Err(r.damage(format!(
                "A record of write buffer {} counts {total} elements in {rem} bytes.",
                r.entry.r#gen
            )));
        }
        let need = (total as usize).max(1);
        if need > r.evalcap {
            let new_cap = (2 * r.evalcap).max(need.max(16));
            r.evalcap = new_cap;
            let bytes = new_cap * size_of::<SiftColValueC>();
            r.evals = if r.evals.is_null() {
                pg_alloc(r.mcxt, bytes, 8, false)?.cast()
            } else {
                pg_realloc(r.evals.cast(), bytes)?.cast()
            };
        }
        let mut off = 0usize;
        for (id, def) in sift_pg_base::guard::opt_slice(s.cols, ncols)
            .iter()
            .enumerate()
        {
            if def.parent >= 0 {
                let pv = &*r.val.add(def.parent as usize);
                let n = if pv.isnull { 0usize } else { pv.v };

                *r.elem.add(id) = r.evals.add(off);
                for j in 0..n {
                    p = wbuf_get_value_impl(r, def, p, end, &mut *r.evals.add(off + j))?;
                }

                off += n;
            }
        }
        if p != end {
            return Err(r.damage(format!(
                "A record of write buffer {} has {} bytes past its last value.",
                r.entry.r#gen,
                (end as usize) - (p as usize)
            )));
        }
        row.tid = rec.tid;
        row.ncols = s.ncols;
        row.val = r.val;
        row.elem = r.elem;
        Ok(())
    }
}

pub(crate) fn cwbuf_next_impl(
    r: &mut SiftCWbufReaderC,
    row: &mut SiftColRowC,
    deleted: &mut bool,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut rec: RawRecC = core::mem::zeroed();
        if !next_rec(r, &mut rec)? {
            return Ok(false);
        }
        wbuf_decode_row_impl(r, &rec, row)?;
        *deleted = rec.deleted;
        Ok(true)
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_next`.
///
/// # Safety
/// Caller must pass valid pointers.
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_rs_cwbuf_next(
    r: *mut SiftCWbufReaderC,
    row: *mut SiftColRowC,
    deleted: *mut bool,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    let got = unsafe { cwbuf_next_impl(&mut *r, &mut *row, &mut *deleted)? };
    // SAFETY: `out` is valid.
    unsafe { *out = got };
    Ok(())
}

pub(crate) fn wbuf_read_lane_impl<F>(
    r: &mut SiftCWbufReaderC,
    head: u32,
    l: &mut WbufLaneC,
    mut on_rec: F,
) -> Result<(), SiftError>
where
    F: FnMut(&mut SiftCWbufReaderC, &RawRecC) -> Result<(), SiftError>,
{
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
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
                if !advance_page(r)? {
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
            let mut rec: RawRecC = core::mem::zeroed();
            if !next_rec(r, &mut rec)? {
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
}
