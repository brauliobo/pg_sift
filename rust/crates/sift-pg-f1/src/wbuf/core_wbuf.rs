use crate::abi::src::SiftDirSnapshotC;
use crate::abi::ws::col_ovf_bit;
use crate::common::host_out;
use crate::core::batch::SiftColRowC;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use crate::wbuf::arena::wbuf_arena_put_impl;
use crate::wbuf::batches::wbuf_note_written_impl;
use crate::wbuf::{
    ARENA_FULL, ARENA_NOT_STORED, COLV_NULL, COLV_OVERFLOW, COLV_TAG_SHIFT, INVALID_XID, SIFT_COL_FORMAT_KINDS,
    SIFT_COL_FORMAT_WBUFKEY, SIFT_COLR_CONT, SIFT_COLR_REF, SIFT_COLR_XMIN, SIFT_LANES, SIFT_PAGE_DATA_OFFSET,
    SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED, SIFT_WBUFPAGE_KEYS, SIFT_WBUFPAGE_KEYUNK, SIFT_WBUFPAGE_LEAF_MASK,
    SIFT_WBUFPAGE_LEAF_SHIFT, SiftCWbufHintC, SiftColPageHeadC, SiftColRecHeadC, SiftLanePageHeadC, StringInfoDataC,
    WbufKeyC, flag_overflow_try, flag_ref_try, get_varint_slice, invalidate_plans_try, lane_lock_tail_try,
    lane_refresh_try, recsize, unzigzag, wbuf_hs, wbuf_key_leaf_pg, wbuf_rec_flags, write_row_try,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::{SIFT_COLK_GROUP, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLTAG_JNULL};
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::BLCKSZ;
use sift_abi::varint::{put_varint, zigzag};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_page::page::{page_set_used, page_used};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::string_info;
#[inline]
pub(crate) fn corrupt_index(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(msg)
}
pub(crate) fn wbuf_limit_pages(index: &HostRel) -> u32 {
    let kb = unsafe { crate::leaf::pg::write_buffer_limit(index.as_ptr().cast()) };
    ((kb * 1024) / (BLCKSZ as u64)).max((2 * SIFT_LANES) as u64) as u32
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
        SIFT_COLS_F4 => out.extend_from_slice(&(f64::from_bits(v.v as u64) as f32).to_ne_bytes()),
        SIFT_COLS_F8 => out.extend_from_slice(&f64::from_bits(v.v as u64).to_ne_bytes()),
        SIFT_COLS_STR => {
            put_varint(out, u64::from(v.len));
            if v.len > 0 {
                out.extend_from_slice(unsafe { crate::guard::opt_slice(v.v as *const u8, v.len as usize) });
            }
        }
        _ => {}
    }
}
#[inline]
const fn value_jnull(v: &SiftColValueC) -> bool {
    v.isnull && !v.overflow && v.tag == SIFT_COLTAG_JNULL
}
pub(crate) fn encode_row_vec(out: &mut Vec<u8>, schema: &SiftColSchema, row: &SiftColRowC) -> (u32, u32) {
    unsafe {
        let (mut ovf, mut jnull) = (0u32, 0u32);
        let cols = schema.cols();
        for (id, def) in cols.iter().enumerate() {
            if def.parent < 0 {
                let val = &*row.val.add(id);
                put_value(out, def, val);
                if val.overflow {
                    ovf |= col_ovf_bit(id as i32);
                }
                if value_jnull(val) {
                    jnull |= col_ovf_bit(id as i32);
                }
            }
        }
        for (id, def) in cols.iter().enumerate() {
            if def.parent >= 0 {
                let pv = &*row.val.add(def.parent as usize);
                let n = if pv.isnull { 0usize } else { pv.v };
                if n > 0 {
                    for ev in opt_slice(*row.elem.add(id), n) {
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
    let mut tmp = Vec::<u8>::with_capacity(128);
    let (ovf, jn) = encode_row_vec(&mut tmp, schema, row);
    unsafe { string_info::append(buf.cast(), &tmp)? };
    *jnull = jn;
    *out = ovf;
    Ok(())
}
pub(crate) fn wbuf_ref_to_arena_impl(
    index: &HostRel,
    seg_gen: u64,
    tid: &CItemPointerData,
    payload: &[u8],
    len: &mut usize,
    flags: &mut u16,
) -> Result<bool, SiftError> {
    if (*flags & SIFT_COLR_REF) == 0 {
        return Ok(false);
    }
    let xmin = u32::from_ne_bytes(payload[..4].try_into().unwrap_or([0; 4]));
    let limit = (wbuf_limit_pages(index) as usize) * BLCKSZ;
    let put = wbuf_arena_put_impl(index, seg_gen, tid, xmin, Some(&payload[4..*len]), limit)?;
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
pub unsafe extern "C" fn wbuf_put_piece(
    page: *mut u8,
    tid: *const CItemPointerData,
    flags: u16,
    payload: *const c_char,
    len: usize,
    key: *const WbufKeyC,
) {
    unsafe {
        let used = page_used(&*page.cast::<[u8; BLCKSZ]>());
        let size = recsize(len);
        let data = page.add(SIFT_PAGE_DATA_OFFSET);
        if let Some(k) = key.as_ref() {
            page_note_key(&mut *(data as *mut SiftColPageHeadC), k);
        }
        let h = data.add(used) as *mut SiftColRecHeadC;
        *h = SiftColRecHeadC { tid: *tid, flags, len: len as u32 };
        let dst = h.add(1) as *mut u8;
        if len > 0 {
            sift_pg_base::guard::copy_opt(payload.cast::<u8>(), dst, len);
        }
        let pad = size - size_of::<SiftColRecHeadC>() - len;
        if pad > 0 {
            sift_pg_base::zero::zero_slice(dst.add(len), pad);
        }
        if (flags & SIFT_COLR_CONT) == 0 {
            (*(data as *mut SiftLanePageHeadC)).nrecs += 1;
        }
        page_set_used(&mut *page.cast::<[u8; BLCKSZ]>(), used + size);
    }
}
fn wbuf_mask(dir: &SiftDirSnapshotC, bits: impl Fn(&crate::wbuf::SiftSegEntryC) -> u32) -> u32 {
    let entries = unsafe { opt_slice(dir.segs_ptr(), dir.nsegs.max(0) as usize) };
    entries
        .iter()
        .filter(|e| matches!(e.kind, SIFT_SEG_WBUF_OPEN | SIFT_SEG_WBUF_SEALED))
        .fold(0, |mask, e| mask | bits(e))
}
pub unsafe fn sift_cwbuf_overflow(dir: *const c_void) -> u32 {
    unsafe { dir.cast::<SiftDirSnapshotC>().as_ref() }.map_or(0, |d| wbuf_mask(d, |e| e.reserved))
}
pub unsafe fn sift_cwbuf_jnull(dir: *const c_void) -> u32 {
    unsafe { dir.cast::<SiftDirSnapshotC>().as_ref() }.map_or(0, |d| wbuf_mask(d, |e| e.sum_dl as u32))
}
pub unsafe fn sift_rs_cwbuf_invalidate_plans(heapoid: u32, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || invalidate_plans_try(heapoid)) }
}
pub(crate) fn wbuf_flag_overflow_impl(
    index: &HostRel,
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
    unsafe { flag_overflow_try(index.as_ptr(), h.seg_gen, mask, jmask, &mut h.ovf_known, &mut h.jnull_known) }?;
    Ok(())
}
pub(crate) fn wbuf_flag_ref_impl(index: &HostRel, h: &mut SiftCWbufHintC) -> Result<(), SiftError> {
    if h.ref_gen == h.seg_gen {
        return Ok(());
    }
    unsafe { flag_ref_try(index.as_ptr(), h.seg_gen)? };
    h.ref_gen = h.seg_gen;
    Ok(())
}
pub(crate) fn wbuf_key_leaf_ref(index: &HostRel) -> c_int {
    unsafe { wbuf_key_leaf_pg(index.as_ptr()) }
}
pub unsafe fn sift_cwbuf_key_leaf(index: *mut HostRel) -> c_int {
    unsafe { wbuf_key_leaf_pg(index) }
}
pub(crate) fn wbuf_new_format(index: &HostRel) -> u16 {
    if wbuf_key_leaf_ref(index) >= 0 { SIFT_COL_FORMAT_WBUFKEY as u16 } else { SIFT_COL_FORMAT_KINDS }
}
pub(crate) fn wbuf_refresh_impl(
    index: &HostRel,
    schema: &SiftColSchema,
    h: &mut SiftCWbufHintC,
) -> Result<(), SiftError> {
    let format = wbuf_new_format(index);
    unsafe { sift_pg_base::host_result!(lane_refresh_try(index.as_ptr(), schema.hash, wbuf_hs(format), format, h))? };
    wbuf_note_written_impl(index, h.seg_gen);
    Ok(())
}
fn skip_value<'a>(def: &SiftColDef, p: &'a [u8]) -> &'a [u8] {
    let Some((&flag, cur)) = p.split_first() else {
        return p;
    };
    if (flag & COLV_NULL) != 0 {
        return cur;
    }
    if def.kind == SIFT_COLK_GROUP || def.store == SIFT_COLS_INT {
        return get_varint_slice(cur).map_or(cur, |(next, _)| next);
    }
    match def.store {
        SIFT_COLS_F4 => cur.get(size_of::<f32>()..).unwrap_or(&[]),
        SIFT_COLS_F8 => cur.get(size_of::<f64>()..).unwrap_or(&[]),
        SIFT_COLS_STR => {
            let (next, slen) = get_varint_slice(cur).unwrap_or((cur, 0));
            next.get((slen as usize)..).unwrap_or(&[])
        }
        _ => cur,
    }
}
pub(crate) fn wbuf_payload_key(schema: &SiftColSchema, leaf: c_int, flags: u16, payload: &[u8]) -> WbufKeyC {
    let mut k = WbufKeyC { leaf, has: false, unknown: false, v: 0 };
    if leaf < 0 {
        k.unknown = true;
        return k;
    }
    let skip_xmin = if (flags & SIFT_COLR_XMIN) != 0 { size_of::<u32>() } else { 0 };
    let mut p = payload.get(skip_xmin..).unwrap_or(&[]);
    let cols = &schema.cols()[..(leaf.max(0) as usize).min(schema.ncols())];
    for def in cols {
        if def.parent < 0 {
            p = skip_value(def, p);
        }
    }
    let Some((&flag, rest)) = p.split_first() else {
        return k;
    };
    if (flag & COLV_NULL) != 0 {
        k.unknown = (flag & COLV_OVERFLOW) != 0;
        return k;
    }
    if let Some((_, x)) = get_varint_slice(rest) {
        k.has = true;
        k.v = unzigzag(x);
    }
    k
}
pub(crate) struct RowWriteSpec<'a> {
    pub(crate) lane: c_int,
    pub(crate) cur_buf: c_int,
    pub(crate) tid: CItemPointerData,
    pub(crate) flags: u16,
    pub(crate) payload: &'a [u8],
    pub(crate) key: Option<&'a WbufKeyC>,
}
pub(crate) fn wbuf_write_row_impl(
    index: &HostRel,
    h: &SiftCWbufHintC,
    spec: &RowWriteSpec<'_>,
) -> Result<(bool, u32), SiftError> {
    let limit = wbuf_limit_pages(index);
    let mut tail = 0u32;
    let key_ptr = spec.key.map_or(ptr::null(), ptr::from_ref);
    let crossed = host_out(false, |output, err| unsafe {
        write_row_try(
            index.as_ptr(),
            h,
            spec.lane,
            spec.cur_buf,
            &spec.tid,
            spec.flags,
            spec.payload.as_ptr(),
            spec.payload.len(),
            key_ptr,
            limit,
            &mut tail,
            output,
            err,
        )
    })?;
    Ok((crossed, tail))
}
pub(super) fn lock_lane_tail_ref(
    index: &HostRel,
    href: &mut SiftCWbufHintC,
    has_ref: bool,
) -> Result<Option<(c_int, c_int)>, SiftError> {
    if has_ref {
        wbuf_flag_ref_impl(index, href)?;
    }
    let (l, b) = unsafe { lane_lock_tail_try(index.as_ptr(), href.seg_gen, href.tail.as_ptr())? };
    if b != 0 {
        return Ok(Some((l, b)));
    }
    href.seg_gen = 0;
    Ok(None)
}
fn cwbuf_append_ref(
    index: &HostRel,
    href: &mut SiftCWbufHintC,
    schema: &SiftColSchema,
    row: &SiftColRowC,
    xmin: u32,
    is_ref: bool,
) -> Result<bool, SiftError> {
    let mut flags = wbuf_rec_flags(xmin, is_ref);
    let mut buf = Vec::<u8>::with_capacity(128);
    if xmin != INVALID_XID {
        buf.extend_from_slice(&xmin.to_ne_bytes());
    }
    let (ovf, jnull) = encode_row_vec(&mut buf, schema, row);
    let mut len = buf.len();
    let kleaf = wbuf_key_leaf_ref(index);
    let key = wbuf_payload_key(schema, kleaf, flags, &buf);
    let (lane, tailbuf) = loop {
        if href.seg_gen == 0 {
            wbuf_refresh_impl(index, schema, href)?;
        }
        wbuf_flag_overflow_impl(index, href, ovf, jnull)?;
        if let Some(got) = lock_lane_tail_ref(index, href, (flags & SIFT_COLR_REF) != 0)? {
            break got;
        }
    };
    let tid = row.tid;
    let mut crossed = wbuf_ref_to_arena_impl(index, href.seg_gen, &tid, &buf, &mut len, &mut flags)?;
    let (wcrossed, tail) = wbuf_write_row_impl(
        index,
        href,
        &RowWriteSpec {
            lane,
            cur_buf: tailbuf,
            tid,
            flags,
            payload: &buf[..len],
            key: (href.format >= SIFT_COL_FORMAT_WBUFKEY as u16).then_some(&key),
        },
    )?;
    crossed |= wcrossed;
    href.tail[lane as usize] = tail;
    Ok(crossed)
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
    let (idx, href, sref, rref, out_ref) = unsafe {
        (
            index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?,
            h.as_mut().ok_or_else(|| SiftError::invalid("null hint"))?,
            schema.as_ref().ok_or_else(|| SiftError::invalid("null schema"))?,
            row.as_ref().ok_or_else(|| SiftError::invalid("null row"))?,
            out.as_mut().ok_or_else(|| SiftError::invalid("null out"))?,
        )
    };
    *out_ref = cwbuf_append_ref(idx, href, sref, rref, xmin, is_ref)?;
    Ok(())
}
