//! Live C-ABI cutover replacing `src/col/f2/del/delvec_delta.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::collections::HashMap;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::delvec_algo::{
    DvDecodeErr, dv_decode_delta_chunk_hdr, dv_decode_delta_chunk_rows, dv_decode_granule_rows,
    dv_decode_granule_xmax, dv_gran_merge_union,
};
use sift_host::SiftError;

use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::common::{
    corrupt_err, err_from_buf, raw_slice, raw_slice_mut, scope_alloc, scope_free, status_from_eb,
};
use crate::f2::storage::l0::delvec::{
    CChainStamp, CDv, CDvDeltaChunkHdr32, CDvGran, CDvGranuleEntry, CDvHeaderData, CDvOps,
    CDvXmaxEntry, SIFT_DV_ALL_DEAD, SIFT_DV_ARRAY16, SIFT_DV_BITMAP, SIFT_DV_BITMAP_BYTES,
    SIFT_DV_DELTA_MAX_MARKS, SIFT_DV_DELTA_SETTLED, SIFT_DV_FLAG_DELTA_TAIL, SIFT_DV_FLAG_RLE_XMAX,
    SIFT_DV_FLAG_SINGLE_XMAX, SIFT_DV_MAGIC, SIFT_DVG_KIND_MASK, SIFT_DVG_RLE_XMAX,
    SIFT_DVG_SINGLE_XMAX, SIFT_GRANULE_ROWS, SIFT_PAGE_PAYLOAD, dv_entries_off, dv_hdr_ver_ok,
    fxid_follows, fxid_is_valid, sift_r3_dv_ops_fxid, sift_r3_dv_read_page_lsn_try, xid_is_valid,
};
use crate::f2::storage::l0::delvec_wire::sift_dvd_check_stream;
use crate::f2::storage::l0::rowbuf::sift_r3_rb_alloc;

const ERR_BAD_FLAGS: &CStr =
    c"a granule of the deletion vector has flags that no form of the vector has";
const ERR_BAD_FORM: &CStr =
    c"a granule of the deletion vector keeps its deleters in a form the vector does not say it has";
const ERR_BAD_ORDER: &CStr = c"the deletion vector lists a granule out of order";
const ERR_TOO_MANY: &CStr = c"a granule of the deletion vector has too many dead rows";
const ERR_ALL_DEAD_CNT: &CStr = c"a granule is all dead with a count that is not its rows";
const ERR_BM_EXTRA: &CStr = c"the bitmap of a granule has extra or out of range dead rows";
const ERR_BM_COUNT: &CStr =
    c"the bitmap of a granule holds another count of dead rows than its entry";
const ERR_BAD_KIND: &CStr =
    c"a granule of the deletion vector has a kind or a payload that is not in the vector";
const ERR_BAD_ROW: &CStr = c"a granule lists a dead row out of order or out of range";
const ERR_PAL_OOB: &CStr = c"the palette of deleters of a granule lies outside the vector";
const ERR_PAL_SIZE: &CStr =
    c"the palette of deleters of a granule has a size that is not one or lies outside the vector";
const ERR_PAL_IDX: &CStr = c"a dead row names a deleter past the palette of its granule";
const ERR_XMAX_OOB: &CStr = c"the deleters of a granule lie outside the vector";
const ERR_TAIL_CUT: &CStr = c"a chunk of the delta tail is cut off";
const ERR_TAIL_PAD: &CStr = c"a chunk of the delta tail has non-zero padding";
const ERR_TAIL_BAD: &CStr =
    c"a chunk of the delta tail has no magic, no rows, a granule that is not in the part or flags that are not its";
const ERR_TAIL_SETTLED: &CStr =
    c"a chunk of the delta tail lies outside the vector or is settled and has a deleter";
const ERR_TAIL_ROW: &CStr = c"a chunk of the delta tail lists a row out of order or out of range";
pub(super) const ERR_PACKED_ROWS: &CStr =
    c"the packed deletion vector has invalid base granule row counts";

#[inline]
fn err_cstr(e: DvDecodeErr) -> *const c_char {
    match e {
        DvDecodeErr::AllDeadCnt => ERR_ALL_DEAD_CNT.as_ptr(),
        DvDecodeErr::BmExtra => ERR_BM_EXTRA.as_ptr(),
        DvDecodeErr::BmCount => ERR_BM_COUNT.as_ptr(),
        DvDecodeErr::BadKind => ERR_BAD_KIND.as_ptr(),
        DvDecodeErr::BadRow => ERR_BAD_ROW.as_ptr(),
        DvDecodeErr::PalOob => ERR_PAL_OOB.as_ptr(),
        DvDecodeErr::PalSize => ERR_PAL_SIZE.as_ptr(),
        DvDecodeErr::PalIdx => ERR_PAL_IDX.as_ptr(),
        DvDecodeErr::XmaxOob => ERR_XMAX_OOB.as_ptr(),
        DvDecodeErr::TailCut => ERR_TAIL_CUT.as_ptr(),
        DvDecodeErr::TailPad => ERR_TAIL_PAD.as_ptr(),
        DvDecodeErr::TailBad => ERR_TAIL_BAD.as_ptr(),
        DvDecodeErr::TailRow => ERR_TAIL_ROW.as_ptr(),
    }
}

#[derive(Copy, Clone)]
struct DeltaRow {
    row: u16,
    seq: u32,
    x: CDvXmaxEntry,
}

struct DeltaBucket {
    gid: u32,
    grows: u16,
    rows: Vec<DeltaRow>,
    xid_max: u64,
}

pub(crate) fn dvd_gran_union_impl(g: &mut CDvGran, t: &CDvGran) -> Result<(), SiftError> {
    let ga = g.ndead.max(0) as usize;
    let ta = t.ndead.max(0) as usize;
    let cap = (ga + ta).max(1);
    let nr = scope_alloc(cap * 2, false)?.cast::<u16>();
    let nx = scope_alloc(cap * core::mem::size_of::<CDvXmaxEntry>(), false)?.cast::<CDvXmaxEntry>();
    // SAFETY: `g` and `t` hold `ga` and `ta` entries; `nr` and `nx` hold `cap` entries.
    let (gr, gx_raw, tr, tx_raw, out_r, out_x_raw) = unsafe {
        (
            raw_slice(g.rows, ga),
            raw_slice(g.xmax, ga),
            raw_slice(t.rows, ta),
            raw_slice(t.xmax, ta),
            raw_slice_mut(nr, cap),
            raw_slice_mut(nx, cap),
        )
    };
    let gx: Vec<(u32, u32)> = gx_raw.iter().map(|e| (e.xmax, e.cmax)).collect();
    let tx: Vec<(u32, u32)> = tx_raw.iter().map(|e| (e.xmax, e.cmax)).collect();
    let mut ox = vec![(0u32, 0u32); cap];
    let k = dv_gran_merge_union(gr, &gx, tr, &tx, out_r, &mut ox);
    for (dst, &(xmax, cmax)) in out_x_raw.iter_mut().take(k).zip(ox.iter()) {
        *dst = CDvXmaxEntry { xmax, cmax };
    }
    // SAFETY: frees old `g.rows` and `g.xmax` allocated by `scope_alloc`.
    unsafe {
        scope_free(g.rows.cast());
        scope_free(g.xmax.cast());
    }
    g.rows = nr;
    g.xmax = nx;
    g.ndead = k as c_int;
    if fxid_is_valid(t.xid_max) && (!fxid_is_valid(g.xid_max) || fxid_follows(t.xid_max, g.xid_max))
    {
        g.xid_max = t.xid_max;
    }
    Ok(())
}

fn gran_new(b: &DeltaBucket) -> Result<CDvGran, SiftError> {
    let n = b.rows.len();
    let rows = scope_alloc(n.max(1) * 2, false)?.cast::<u16>();
    let xmax =
        scope_alloc(n.max(1) * core::mem::size_of::<CDvXmaxEntry>(), false)?.cast::<CDvXmaxEntry>();
    // SAFETY: `rows` and `xmax` hold `n` writable entries.
    let (r_s, x_s) = unsafe { (raw_slice_mut(rows, n), raw_slice_mut(xmax, n)) };
    for (i, dr) in b.rows.iter().enumerate() {
        r_s[i] = dr.row;
        x_s[i] = dr.x;
    }
    Ok(CDvGran {
        granule_id: b.gid,
        granule_rows: b.grows,
        _pad0: 0,
        ndead: n as c_int,
        _pad1: 0,
        rows,
        xmax,
        xid_max: b.xid_max,
    })
}

fn decode_granule(
    g: &mut CDvGran,
    e: &CDvGranuleEntry,
    prev: *const CDvGranuleEntry,
    h: &CDvHeaderData,
    bytes: *const c_char,
    end: u32,
    granule_rows: *const u16,
) -> Result<*const c_char, SiftError> {
    let kind = e.kind & SIFT_DVG_KIND_MASK;
    let single = (e.kind & SIFT_DVG_SINGLE_XMAX) != 0;
    let rle = (e.kind & SIFT_DVG_RLE_XMAX) != 0;
    if (e.kind & !(SIFT_DVG_KIND_MASK | SIFT_DVG_SINGLE_XMAX | SIFT_DVG_RLE_XMAX)) != 0
        || (single && rle)
    {
        return Ok(ERR_BAD_FLAGS.as_ptr());
    }
    if (single && ((h.flags & SIFT_DV_FLAG_SINGLE_XMAX) == 0 || e.xmax_off == 0))
        || (rle && ((h.flags & SIFT_DV_FLAG_RLE_XMAX) == 0 || e.xmax_off == 0))
    {
        return Ok(ERR_BAD_FORM.as_ptr());
    }
    // SAFETY: `prev` is null-checked via `as_ref`.
    let prev_ref = unsafe { prev.as_ref() };
    if e.granule_id >= h.ngranules
        || prev_ref.is_some_and(|p| e.granule_id <= p.granule_id)
        || e.ndead == 0
    {
        return Ok(ERR_BAD_ORDER.as_ptr());
    }
    g.granule_id = e.granule_id;
    // SAFETY: `granule_rows` holds `h.ngranules` entries.
    let nr = unsafe { *granule_rows.add(e.granule_id as usize) } as u32;
    if nr > (SIFT_GRANULE_ROWS as u32) || (e.ndead as u32) > nr {
        return Ok(ERR_TOO_MANY.as_ptr());
    }
    let nd = e.ndead as usize;
    g.granule_rows = nr as u16;
    g.ndead = e.ndead as c_int;
    g.xid_max = e.xid_max;
    g.rows = scope_alloc(nd * 2, false)?.cast();
    g.xmax = scope_alloc(nd * core::mem::size_of::<CDvXmaxEntry>(), true)?.cast();

    // SAFETY: `bytes` holds `end` readable bytes; `g.rows` and `g.xmax` hold `nd` entries.
    let (buf, out_r, out_x_raw) = unsafe {
        (
            raw_slice(bytes.cast::<u8>(), end as usize),
            raw_slice_mut(g.rows, nd),
            raw_slice_mut(g.xmax, nd),
        )
    };
    if let Err(err) = dv_decode_granule_rows(buf, kind as u8, e.payload_off, nd, nr, out_r) {
        return Ok(err_cstr(err));
    }
    if e.xmax_off == 0 {
        return Ok(ptr::null());
    }
    let mut ox = vec![(0u32, 0u32); nd];
    if let Err(err) = dv_decode_granule_xmax(buf, e.xmax_off, single, rle, nd, &mut ox) {
        return Ok(err_cstr(err));
    }
    for (dst, &(xmax, cmax)) in out_x_raw.iter_mut().zip(ox.iter()) {
        *dst = CDvXmaxEntry { xmax, cmax };
    }
    Ok(ptr::null())
}

pub(crate) fn dvd_read_granule_impl(
    g: &mut CDvGran,
    e: &CDvGranuleEntry,
    prev: *const CDvGranuleEntry,
    h: &CDvHeaderData,
    bytes: *const c_char,
    end: u32,
    granule_rows: *const u16,
) -> Result<*const c_char, SiftError> {
    // SAFETY: C-ABI POD struct is valid when zero-initialized.
    *g = unsafe { core::mem::zeroed() };
    let why = decode_granule(g, e, prev, h, bytes, end, granule_rows)?;
    if !why.is_null() && !g.rows.is_null() {
        // SAFETY: frees partially decoded `rows` and `xmax` on validation error.
        unsafe {
            scope_free(g.rows.cast());
            scope_free(g.xmax.cast());
        }
    }
    Ok(why)
}

pub(super) fn decode_chunk_hdr(
    p: *const c_char,
    avail: u32,
    out: &mut CDvDeltaChunkHdr32,
    hdr_bytes: &mut usize,
    need: &mut u32,
) -> *const c_char {
    // SAFETY: `p` holds `avail` readable bytes.
    let buf = unsafe { raw_slice(p.cast::<u8>(), avail as usize) };
    match dv_decode_delta_chunk_hdr(buf) {
        Ok(parsed) => {
            *out = CDvDeltaChunkHdr32 {
                magic: parsed.magic,
                nmarks: parsed.nmarks,
                granule_id: parsed.granule_id,
                chunk_flags: parsed.chunk_flags,
                pad: 0,
                xmax: parsed.xmax,
                cmax: parsed.cmax,
            };
            *hdr_bytes = parsed.hdr_bytes;
            *need = parsed.total_bytes;
            ptr::null()
        }
        Err(e) => err_cstr(e),
    }
}

pub(crate) fn dvd_read_tail_impl(
    dv: &mut CDv,
    bytes: *const c_char,
    from: u32,
    len: u32,
    granule_rows: *const u16,
    ngranules: u32,
    ops: &CDvOps,
) -> Result<*const c_char, SiftError> {
    let mut buckets: HashMap<u32, DeltaBucket> = HashMap::new();
    let mut seq = 0u32;
    let mut pos = from;
    let mut why: *const c_char = ptr::null();
    while pos < len && why.is_null() {
        let mut c = CDvDeltaChunkHdr32::default();
        let mut need = 0u32;
        let mut hdr_bytes = 0usize;
        why = decode_chunk_hdr(
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { bytes.add(pos as usize) },
            len - pos,
            &mut c,
            &mut hdr_bytes,
            &mut need,
        );
        if why.is_null()
            && (c.nmarks == 0
                || (c.nmarks as usize) > SIFT_DV_DELTA_MAX_MARKS
                || c.granule_id >= ngranules
                || (c.chunk_flags & !SIFT_DV_DELTA_SETTLED) != 0)
        {
            why = ERR_TAIL_BAD.as_ptr();
        }
        if why.is_null()
            && (need > len - pos
                || ((c.chunk_flags & SIFT_DV_DELTA_SETTLED) != 0 && (c.xmax != 0 || c.cmax != 0)))
        {
            why = ERR_TAIL_SETTLED.as_ptr();
        }
        if why.is_null() {
            // SAFETY: `granule_rows` holds `ngranules` entries; `bytes` holds `len` bytes.
            let (grows, row_bytes) = unsafe {
                (
                    *granule_rows.add(c.granule_id as usize),
                    raw_slice(
                        bytes.add(pos as usize + hdr_bytes).cast::<u8>(),
                        (len - pos) as usize - hdr_bytes,
                    ),
                )
            };
            let rows = match dv_decode_delta_chunk_rows(row_bytes, c.nmarks as usize, grows) {
                Ok(r) => r,
                Err(e) => {
                    why = err_cstr(e);
                    Vec::new()
                }
            };
            if why.is_null() {
                let x = CDvXmaxEntry {
                    xmax: c.xmax,
                    cmax: c.cmax,
                };
                let fx = if xid_is_valid(x.xmax) {
                    let mut out_fx = 0u64;
                    let mut eb = SiftErrBuf::zeroed();
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    let st = unsafe { sift_r3_dv_ops_fxid(ops, x.xmax, &mut out_fx, &mut eb) };
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &eb));
                    }
                    out_fx
                } else {
                    0
                };
                let b = buckets.entry(c.granule_id).or_insert_with(|| DeltaBucket {
                    gid: c.granule_id,
                    grows,
                    rows: Vec::with_capacity(16),
                    xid_max: 0,
                });
                for &row in &rows {
                    b.rows.push(DeltaRow { row, seq, x });
                }
                seq += 1;
                if fxid_is_valid(fx) && (!fxid_is_valid(b.xid_max) || fxid_follows(fx, b.xid_max)) {
                    b.xid_max = fx;
                }
            }
            pos += need;
        }
    }
    if why.is_null() && !buckets.is_empty() {
        let mut blist: Vec<DeltaBucket> = buckets.into_values().collect();
        blist.sort_unstable_by_key(|b| b.gid);
        for b in &mut blist {
            b.rows
                .sort_unstable_by(|x, y| x.row.cmp(&y.row).then_with(|| x.seq.cmp(&y.seq)));
            b.rows.dedup_by_key(|r| r.row);
        }
        let out_cap = (dv.ndirty as usize + blist.len()).max(1);
        let out = scope_alloc(out_cap * core::mem::size_of::<CDvGran>(), false)?.cast::<CDvGran>();
        let mut a = 0usize;
        let mut k = 0usize;
        let dnd = dv.ndirty as usize;
        for b in &blist {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            while a < dnd && unsafe { (*dv.gran.add(a)).granule_id } < b.gid {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out.add(k) = *dv.gran.add(a) };
                a += 1;
                k += 1;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if a < dnd && unsafe { (*dv.gran.add(a)).granule_id } == b.gid {
                let t = gran_new(b)?;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                dvd_gran_union_impl(unsafe { &mut *dv.gran.add(a) }, &t)?;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { scope_free(t.rows.cast()) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { scope_free(t.xmax.cast()) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out.add(k) = *dv.gran.add(a) };
                a += 1;
                k += 1;
            } else {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out.add(k) = gran_new(b)? };
                k += 1;
            }
        }
        while a < dnd {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out.add(k) = *dv.gran.add(a) };
            a += 1;
            k += 1;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(dv.gran.cast()) };
        dv.gran = out;
        dv.ndirty = k as c_int;
    }
    Ok(why)
}

pub(crate) fn dvd_deserialize_impl(
    bytes: *const c_char,
    len: u32,
    part_gen: u64,
    dv_gen: u64,
    granule_rows: *const u16,
    ops: &CDvOps,
    why: &mut *const c_char,
) -> Result<*mut CDv, SiftError> {
    let mut base_len = 0u32;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    *why = unsafe { sift_dvd_check_stream(bytes, len, part_gen, dv_gen, &mut base_len) };
    if !(*why).is_null() {
        return Ok(ptr::null_mut());
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let h = unsafe { &*bytes.cast::<CDvHeaderData>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ent = unsafe {
        bytes
            .add(dv_entries_off(bytes.cast()) as usize)
            .cast::<CDvGranuleEntry>()
    };
    let dv = scope_alloc(core::mem::size_of::<CDv>(), true)?.cast::<CDv>();
    let gcap = h.ndirty_granules.max(1) as usize;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let cx = unsafe { sift_r3_mcxt_current() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let gran = unsafe {
        sift_r3_rb_alloc(
            cx,
            gcap * core::mem::size_of::<CDvGran>(),
            true,
            true,
            &mut eb,
        )
    };
    if gran.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(dv.cast()) };
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        (*dv).part_gen = part_gen;
        (*dv).dv_gen = dv_gen;
        (*dv).ngranules = h.ngranules;
        (*dv).stream_flags = h.flags;
        (*dv).stream_xid_max = h.xid_max;
        (*dv).gran = gran.cast();
    }
    for i in 0..h.ndirty_granules as usize {
        if !(*why).is_null() {
            break;
        }
        let prev = if i > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { ent.add(i - 1) }
        } else {
            ptr::null()
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dst = unsafe { &mut *(*dv).gran.add((*dv).ndirty as usize) };
        *why = dvd_read_granule_impl(
            dst,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*ent.add(i) },
            prev,
            h,
            bytes,
            base_len,
            granule_rows,
        )?;
        if (*why).is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (*dv).ndirty += 1 };
        }
    }
    if (*why).is_null() && base_len < len {
        *why = dvd_read_tail_impl(
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *dv },
            bytes,
            base_len,
            len,
            granule_rows,
            h.ngranules,
            ops,
        )?;
    }
    if !(*why).is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        for i in 0..unsafe { (*dv).ndirty as usize } {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let g = unsafe { &*(*dv).gran.add(i) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(g.rows.cast()) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(g.xmax.cast()) };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free((*dv).gran.cast()) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(dv.cast()) };
        return Ok(ptr::null_mut());
    }
    Ok(dv)
}

fn bare_span_rows(g: u32, grow: u32, nrows: u64) -> u16 {
    let at = (g as u64) * (grow as u64);
    if grow == 0 || grow > (SIFT_GRANULE_ROWS as u32) || at >= nrows {
        0
    } else {
        (grow as u64).min(nrows - at) as u16
    }
}

fn bare_need(bytes: *const c_char, len: u32, e: &CDvGranuleEntry) -> u32 {
    let kind = e.kind & SIFT_DVG_KIND_MASK;
    if e.ndead == 0 || (e.ndead as u32) > (SIFT_GRANULE_ROWS as u32) {
        return 0;
    }
    if kind == SIFT_DV_ALL_DEAD {
        return e.ndead as u32;
    }
    if kind == SIFT_DV_ARRAY16 && (e.payload_off as u64) + (e.ndead as u64) * 2 <= len as u64 {
        let mut row = 0u16;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(
                bytes
                    .add(e.payload_off as usize + ((e.ndead as usize) - 1) * 2)
                    .cast::<u8>(),
                (&mut row as *mut u16).cast::<u8>(),
                2,
            );
        }
        return (row as u32) + 1;
    }
    if kind == SIFT_DV_BITMAP
        && (e.payload_off as u64) + (SIFT_DV_BITMAP_BYTES as u64) <= len as u64
    {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let bm = unsafe { bytes.add(e.payload_off as usize).cast::<u8>() };
        let mut need = 0u32;
        for i in 0..SIFT_DV_BITMAP_BYTES {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let b = unsafe { *bm.add(i) };
            if b != 0 {
                need = (i as u32) * 8 + (8 - b.leading_zeros());
            }
        }
        return need;
    }
    0
}

fn bare_fit(bytes: *const c_char, len: u32, grows: &[u16]) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let h = unsafe { &*bytes.cast::<CDvHeaderData>() };
    let ent_off = dv_entries_off(bytes.cast()) as u64;
    if h.ndirty_granules > h.ngranules
        || ent_off > len as u64
        || ent_off + (h.ndirty_granules as u64) * (core::mem::size_of::<CDvGranuleEntry>() as u64)
            > len as u64
    {
        return false;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ent = unsafe { bytes.add(ent_off as usize).cast::<CDvGranuleEntry>() };
    for i in 0..h.ndirty_granules as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let e = unsafe { &*ent.add(i) };
        let id = e.granule_id;
        let kind = e.kind & SIFT_DVG_KIND_MASK;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let need = if id < h.ngranules && (i == 0 || id > unsafe { (*ent.add(i - 1)).granule_id }) {
            bare_need(bytes, len, e)
        } else {
            0
        };
        if need == 0 {
            continue;
        }
        if need > grows[id as usize] as u32
            || (kind == SIFT_DV_ALL_DEAD && need != grows[id as usize] as u32)
        {
            return false;
        }
    }
    true
}

pub(super) fn bare_rows(
    bytes: *const c_char,
    len: u32,
    grow: u32,
    nrows: u64,
    grows: &mut [u16],
) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let h = unsafe { &*bytes.cast::<CDvHeaderData>() };
    let ng = h.ngranules as usize;
    let mut sum = 0u64;
    let mut ok_stride = true;
    for (g, grow_slot) in grows.iter_mut().enumerate().take(ng) {
        let r = bare_span_rows(g as u32, grow, nrows);
        *grow_slot = r;
        if r == 0 {
            ok_stride = false;
            break;
        }
        sum += r as u64;
    }
    if ok_stride && sum == nrows && bare_fit(bytes, len, grows) {
        return true;
    }
    let ent_off = dv_entries_off(bytes.cast()) as u64;
    if !(1..=(SIFT_GRANULE_ROWS as u32)).contains(&grow)
        || nrows < h.ngranules as u64
        || nrows > (h.ngranules as u64) * (grow as u64)
        || h.ndirty_granules > h.ngranules
        || ent_off > len as u64
        || ent_off + (h.ndirty_granules as u64) * (core::mem::size_of::<CDvGranuleEntry>() as u64)
            > len as u64
    {
        return false;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ent = unsafe { bytes.add(ent_off as usize).cast::<CDvGranuleEntry>() };
    let mut room = vec![1u8; ng];
    grows.fill(1);
    let mut sum = h.ngranules as u64;
    for i in 0..h.ndirty_granules as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let e = unsafe { &*ent.add(i) };
        let id = e.granule_id;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let need = if id < h.ngranules && (i == 0 || id > unsafe { (*ent.add(i - 1)).granule_id }) {
            bare_need(bytes, len, e)
        } else {
            0
        };
        if need == 0 || need > grow {
            return false;
        }
        if (e.kind & SIFT_DVG_KIND_MASK) == SIFT_DV_ALL_DEAD {
            room[id as usize] = 0;
        }
        if need > grows[id as usize] as u32 {
            sum += (need - grows[id as usize] as u32) as u64;
            grows[id as usize] = need as u16;
        }
        if sum > nrows {
            return false;
        }
    }
    for g in 0..ng {
        if sum >= nrows {
            break;
        }
        if room[g] != 0 {
            let add = (nrows - sum).min((grow - grows[g] as u32) as u64) as u16;
            grows[g] += add;
            sum += add as u64;
        }
    }
    sum == nrows
}

pub(super) fn dv_head_page(
    rel: *mut c_void,
    blk: u32,
    gen_id: u64,
    page: &mut [u8; SIFT_PAGE_PAYLOAD],
    lsn_out: &mut u64,
) -> Result<CDvHeaderData, SiftError> {
    let mut used = 0u32;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let st = unsafe {
        sift_r3_dv_read_page_lsn_try(
            rel,
            blk,
            gen_id,
            page.as_mut_ptr(),
            &mut used,
            lsn_out,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut h = CDvHeaderData::default();
    let hsz = core::mem::size_of::<CDvHeaderData>();
    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
    unsafe { ptr::copy_nonoverlapping(page.as_ptr(), (&mut h as *mut CDvHeaderData).cast(), hsz) };
    if h.magic != SIFT_DV_MAGIC
        || !dv_hdr_ver_ok(&h)
        || ((h.flags & SIFT_DV_FLAG_DELTA_TAIL) != 0
            && ((h.pad as usize) < hsz || h.pad > h.stream_len || (h.pad & 3) != 0))
    {
        return Err(corrupt_err(format!(
            "Block {blk}: the deletion vector has the wrong magic or a tail outside its stream."
        )));
    }
    Ok(h)
}

pub(crate) fn dv_stamp_impl(rel: *mut c_void, dv_blk: u32) -> Result<CChainStamp, SiftError> {
    let mut page = [0u8; SIFT_PAGE_PAYLOAD];
    let mut lsn = 0u64;
    let h = dv_head_page(rel, dv_blk, 0, &mut page, &mut lsn)?;
    Ok(CChainStamp {
        lsn,
        count: h.ndead_total,
        pages: h.stream_len,
        _pad: 0,
        max_xid: h.xid_max,
    })
}
