use crate::abi::src::SiftDirSnapshotC;
use crate::abi::ws::col_ovf_bit;
use crate::c::sift_host_stringinfo_append;
use crate::common::host_out;
use crate::core::batch::SiftColRowC;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use crate::wbuf::arena::wbuf_arena_put_impl;
use crate::wbuf::batches::wbuf_note_written_impl;
use crate::wbuf::{
    ARENA_FULL, ARENA_NOT_STORED, COLV_NULL, COLV_OVERFLOW, COLV_TAG_SHIFT, INVALID_XID,
    PageCursorC, SIFT_COL_FORMAT_KINDS, SIFT_COL_FORMAT_WBUFKEY, SIFT_COLR_CONT, SIFT_COLR_REF,
    SIFT_COLR_XMIN, SIFT_LANES, SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED, SIFT_WBUFPAGE_KEYS,
    SIFT_WBUFPAGE_KEYUNK, SIFT_WBUFPAGE_LEAF_MASK, SIFT_WBUFPAGE_LEAF_SHIFT, SiftCWbufHintC,
    SiftColPageHeadC, SiftColRecHeadC, SiftLanePageHeadC, StringInfoDataC, WbufKeyC,
    WriteRowTryArgs, flag_overflow_try, flag_ref_try, get_varint64_n, invalidate_plans_try,
    lane_lock_tail_try, lane_refresh_try, page_data, page_data_mut, page_get_used, page_set_used,
    recsize, unzigzag, wbuf_hs, wbuf_key_leaf_pg, wbuf_rec_flags, write_row_try,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLTAG_JNULL,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::BLCKSZ;
use sift_abi::varint::{put_varint, zigzag};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
#[inline]
pub(crate) fn corrupt_index(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(msg)
}
pub unsafe fn wbuf_limit_pages(index: *mut HostRel) -> u32 {
    let kb = unsafe { crate::leaf::pg::write_buffer_limit(index.cast()) };
    let pages = (kb * 1024) / (BLCKSZ as u64);
    pages.max((2 * SIFT_LANES) as u64) as u32
}
pub unsafe fn wbuf_cursor_init(c: *mut PageCursorC, index: *mut HostRel, hs: usize) {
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
pub unsafe fn wbuf_cursor_set(c: *mut PageCursorC, page: *mut u8) {
    unsafe {
        (*c).page = page;
        (*c).pos = 0;
        (*c).used = page_get_used(page) - (*c).hs;
    }
}
pub(crate) fn wbuf_rec_at_impl(
    c: &PageCursorC,
    size: &mut usize,
) -> Result<*const SiftColRecHeadC, SiftError> {
    unsafe {
        if c.pos + size_of::<SiftColRecHeadC>() > c.used {
            return Err(corrupt_index(format!(
                "A record header at byte {} overruns the {} used bytes of a write buffer page.",
                c.pos, c.used
            )));
        }
        let h = { page_data(c.page).add(c.hs + c.pos) as *const SiftColRecHeadC };
        let rlen = (*h).len as usize;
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
pub(crate) fn encode_row_vec(
    out: &mut Vec<u8>,
    schema: &SiftColSchema,
    row: &SiftColRowC,
) -> (u32, u32) {
    unsafe {
        let (mut ovf, mut jnull, ncols) = (0u32, 0u32, schema.ncols as usize);
        for id in 0..ncols {
            let (def, val) = (&*schema.cols.add(id), &*row.val.add(id));
            if def.parent < 0 {
                put_value(out, def, val);
                if val.overflow {
                    ovf |= col_ovf_bit(id as i32);
                }
                if value_jnull(val) {
                    jnull |= col_ovf_bit(id as i32);
                }
            }
        }
        for (id, def) in sift_pg_base::guard::opt_slice(schema.cols, ncols)
            .iter()
            .enumerate()
        {
            if def.parent >= 0 {
                let pv = &*row.val.add(def.parent as usize);
                let n = if pv.isnull { 0usize } else { pv.v };
                if n > 0 {
                    let elems = *row.elem.add(id);
                    for ev in sift_pg_base::guard::opt_slice(elems, n) {
                        put_value(out, def, ev);
                        if ev.overflow {
                            ovf |= col_ovf_bit(id as i32);
                        }
                        if value_jnull(ev) {
                            jnull |= col_ovf_bit(id as i32);
                        }
                    }
                }
            }
        }
        (ovf, jnull)
    }
}
pub unsafe fn sift_rs_wbuf_encode_row(
    buf: *mut StringInfoDataC,
    schema: &SiftColSchema,
    row: &SiftColRowC,
    jnull: &mut u32,
    out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let mut tmp = Vec::<u8>::with_capacity(128);
        let (ovf, jn) = encode_row_vec(&mut tmp, schema, row);
        sift_pg_base::host_result!(sift_host_stringinfo_append(
            buf.cast(),
            tmp.as_ptr(),
            tmp.len()
        ))?;
        *jnull = jn;
        *out = ovf;
        Ok(())
    }
}
pub(crate) unsafe fn wbuf_ref_to_arena_impl(
    index: *mut HostRel,
    seg_gen: u64,
    tid: &CItemPointerData,
    payload: *const u8,
    len: &mut usize,
    flags: &mut u16,
) -> Result<bool, SiftError> {
    unsafe {
        if (*flags & SIFT_COLR_REF) == 0 {
            return Ok(false);
        }
        let xmin = ptr::read_unaligned(payload as *const u32);
        let limit = (wbuf_limit_pages(index) as usize) * BLCKSZ;
        let put = wbuf_arena_put_impl(
            index,
            seg_gen,
            tid,
            xmin,
            payload.add(size_of::<u32>()),
            *len - size_of::<u32>(),
            limit,
        )?;
        if put == ARENA_NOT_STORED {
            *flags &= !SIFT_COLR_REF;
        } else {
            *len = size_of::<u32>();
        }
        Ok(put == ARENA_FULL)
    }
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
pub unsafe extern "C" fn wbuf_put_piece(
    page: *mut u8,
    tid: *const CItemPointerData,
    flags: u16,
    payload: *const c_char,
    len: usize,
    key: *const WbufKeyC,
) {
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
unsafe fn wbuf_mask(dir: *const c_void, bits: impl Fn(&crate::wbuf::SiftSegEntryC) -> u32) -> u32 {
    unsafe {
        let dir = &*dir.cast::<SiftDirSnapshotC>();
        let entries = sift_pg_base::guard::opt_slice(dir.segs_ptr(), dir.nsegs.max(0) as usize);
        entries
            .iter()
            .filter(|e| matches!(e.kind, SIFT_SEG_WBUF_OPEN | SIFT_SEG_WBUF_SEALED))
            .fold(0, |mask, e| mask | bits(e))
    }
}
pub unsafe fn sift_cwbuf_overflow(dir: *const c_void) -> u32 {
    unsafe { wbuf_mask(dir, |e| e.reserved) }
}
pub unsafe fn sift_cwbuf_jnull(dir: *const c_void) -> u32 {
    unsafe { wbuf_mask(dir, |e| e.sum_dl as u32) }
}
pub unsafe fn sift_rs_cwbuf_invalidate_plans(heapoid: u32, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::guard::run_host_try(err, |eb| invalidate_plans_try(heapoid, eb)) }
}
pub(crate) unsafe fn wbuf_flag_overflow_impl(
    index: *mut HostRel,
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
    unsafe {
        host_result!(flag_overflow_try(
            index,
            h.seg_gen,
            mask,
            jmask,
            &mut h.ovf_known,
            &mut h.jnull_known
        ))
    }?;
    Ok(())
}
pub(crate) unsafe fn wbuf_flag_ref_impl(
    index: *mut HostRel,
    h: &mut SiftCWbufHintC,
) -> Result<(), SiftError> {
    if h.ref_gen == h.seg_gen {
        return Ok(());
    }
    unsafe { host_result!(flag_ref_try(index, h.seg_gen)) }?;
    h.ref_gen = h.seg_gen;
    Ok(())
}
pub unsafe fn sift_cwbuf_key_leaf(index: *mut HostRel) -> c_int {
    unsafe { wbuf_key_leaf_pg(index) }
}
pub unsafe fn wbuf_new_format(index: *mut HostRel) -> u16 {
    if unsafe { sift_cwbuf_key_leaf(index) } >= 0 {
        SIFT_COL_FORMAT_WBUFKEY as u16
    } else {
        SIFT_COL_FORMAT_KINDS
    }
}
pub(crate) unsafe fn wbuf_refresh_impl(
    index: *mut HostRel,
    schema: &SiftColSchema,
    h: &mut SiftCWbufHintC,
) -> Result<(), SiftError> {
    unsafe {
        let format = wbuf_new_format(index);
        sift_pg_base::host_result!(lane_refresh_try(
            index,
            schema.hash,
            wbuf_hs(format),
            format,
            h
        ))?;
        wbuf_note_written_impl(index, h.seg_gen);
        Ok(())
    }
}
unsafe fn skip_value(def: &SiftColDef, p: *const u8) -> *const u8 {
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
pub unsafe fn wbuf_payload_key(
    schema: *const SiftColSchema,
    leaf: c_int,
    flags: u16,
    payload: *const c_char,
    _len: usize,
    k: &mut WbufKeyC,
) {
    unsafe {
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
        let mut p = (payload as *const u8).add(if (flags & SIFT_COLR_XMIN) != 0 {
            size_of::<u32>()
        } else {
            0
        });
        let cols = (*schema).cols;
        for def in sift_pg_base::guard::opt_slice(cols, leaf as usize) {
            if def.parent < 0 {
                p = skip_value(def, p);
            }
        }
        let flag = *p;
        if (flag & COLV_NULL) != 0 {
            k.unknown = (flag & COLV_OVERFLOW) != 0;
            return;
        }
        if let Some((_, x)) = get_varint64_n(p.add(1), p.add(11)) {
            k.has = true;
            k.v = unzigzag(x);
        }
    }
}
pub(crate) struct WbufWriteRowImplArgs<'a0, 'a1, 'a2> {
    pub(crate) index: *mut HostRel,
    pub(crate) h: &'a0 SiftCWbufHintC,
    pub(crate) lane: c_int,
    pub(crate) cur_buf: c_int,
    pub(crate) tid: &'a1 CItemPointerData,
    pub(crate) flags: u16,
    pub(crate) payload: *const u8,
    pub(crate) len: usize,
    pub(crate) key: *const WbufKeyC,
    pub(crate) tail_out: &'a2 mut u32,
}
pub(crate) unsafe fn wbuf_write_row_impl(
    WbufWriteRowImplArgs {
        index,
        h,
        lane,
        cur_buf,
        tid,
        flags,
        payload,
        len,
        key,
        tail_out,
    }: WbufWriteRowImplArgs<'_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let limit = wbuf_limit_pages(index);
        host_out(false, |output, err| {
            write_row_try(WriteRowTryArgs {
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
                crossed_out: output,
                err,
            })
        })
    }
}
pub(super) unsafe fn lock_lane_tail_ref(
    index: *mut HostRel,
    href: &mut SiftCWbufHintC,
    has_ref: bool,
    lane: &mut c_int,
    tailbuf: &mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        if has_ref {
            wbuf_flag_ref_impl(index, href)?;
        }
        sift_pg_base::host_result!(lane_lock_tail_try(
            index,
            href.seg_gen,
            href.tail.as_ptr(),
            lane,
            tailbuf
        ))?;
        if *tailbuf != 0 {
            return Ok(true);
        }
        href.seg_gen = 0;
        Ok(false)
    }
}
pub unsafe fn sift_rs_cwbuf_append(
    index: *mut HostRel,
    h: *mut SiftCWbufHintC,
    schema: *const SiftColSchema,
    row: *const SiftColRowC,
    xmin: u32,
    is_ref: bool,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut flags = wbuf_rec_flags(xmin, is_ref);
        let mut buf = Vec::<u8>::with_capacity(128);
        if xmin != INVALID_XID {
            buf.extend_from_slice(&xmin.to_ne_bytes());
        }
        let (ovf, jnull) = encode_row_vec(&mut buf, &*schema, &*row);
        let mut len = buf.len();
        let mut key = WbufKeyC {
            leaf: -1,
            has: false,
            unknown: false,
            v: 0,
        };
        let kleaf = sift_cwbuf_key_leaf(index);
        wbuf_payload_key(schema, kleaf, flags, buf.as_ptr().cast(), len, &mut key);
        let href = &mut *h;
        let mut lane: c_int = 0;
        let mut tailbuf: c_int = 0;
        loop {
            if href.seg_gen == 0 {
                wbuf_refresh_impl(index, &*schema, href)?;
            }
            wbuf_flag_overflow_impl(index, href, ovf, jnull)?;
            if lock_lane_tail_ref(
                index,
                href,
                (flags & SIFT_COLR_REF) != 0,
                &mut lane,
                &mut tailbuf,
            )? {
                break;
            }
        }
        let tid = (*row).tid;
        let mut crossed = wbuf_ref_to_arena_impl(
            index,
            href.seg_gen,
            &tid,
            buf.as_ptr(),
            &mut len,
            &mut flags,
        )?;
        let key_ptr = if href.format >= SIFT_COL_FORMAT_WBUFKEY as u16 {
            &key as *const WbufKeyC
        } else {
            ptr::null()
        };
        let mut tail = 0u32;
        crossed |= wbuf_write_row_impl(WbufWriteRowImplArgs {
            index,
            h: href,
            lane,
            cur_buf: tailbuf,
            tid: &tid,
            flags,
            payload: buf.as_ptr(),
            len,
            key: key_ptr,
            tail_out: &mut tail,
        })?;
        href.tail[lane as usize] = tail;
        *out = crossed;
        Ok(())
    }
}
