//! Live C-ABI cutover replacing `src/col/f2/del/delvec.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::delvec_algo::dv_gran_merge_union;
use sift_host::SiftError;

use crate::f2_part_l0_ffi::delvec_l0_wire::sift_dvd_check_stream;
use crate::f2d_storage_ffi::abi::{CExtent, CPartDesc};
use crate::r3_f2_gp_ffi::delvec_ffi::dv_delta::{
    dvd_deserialize_impl, dvd_gran_union_impl, dvd_read_granule_impl, dvd_read_tail_impl,
};
use crate::r3_f2_gp_ffi::delvec_ffi::{
    CDv, CDvGran, CDvGranuleEntry, CDvHeaderData, CDvHorizon, CDvMark, CDvWalk, CDvXmaxEntry,
    CXidCacheBuf, CXidHorizonCacheBuf, DESC_DV_BLK_OFF, DESC_DV_GEN_OFF, DESC_DV_NBLOCKS_OFF,
    DESC_NGRANULES_OFF, DESC_PART_GEN_OFF, INVALID_BLOCK_NUMBER, SIFT_DV_ALL_DEAD, SIFT_DV_BITMAP,
    SIFT_DV_MAX_EXTENTS, SIFT_DVG_KIND_MASK, SIFT_FSM_MAX_EXTENT, SIFT_H_ABORTED,
    SIFT_PAGE_PAYLOAD, desc_u32_mut, desc_u64_mut, dv_entries_off, fxid_follows, fxid_is_valid,
    fxid_precedes, payload_bytes, sift_r3_dv_horizon_open_try, sift_r3_dv_horizon_status_try,
    sift_r3_dv_read_page_try, sift_r3_dv_vis_deleted_cached_try, sift_r3_dv_xid_fxid_at,
    xid_is_normal, xid_is_valid,
};
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current;
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_alloc;
use crate::r3_f2_gp_ffi::{
    corrupt_err, err_from_buf, invalid_err, raw_slice, raw_slice_mut, scope_alloc, scope_free,
    status_from_eb,
};

#[derive(Copy, Clone)]
pub(super) struct Tup {
    pub(super) granule: u32,
    pub(super) row: u16,
    pub(super) x: CDvXmaxEntry,
    pub(super) seq: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct ImageGran {
    pub(super) granule_id: u32,
    pub(super) _pad: u32,
    pub(super) ent: *const CDvGranuleEntry,
    pub(super) patch: CDvGran,
}

/// C-ABI opaque `SiftDvImage` layout.
#[repr(C)]
#[derive(Debug)]
pub struct CDvImage {
    pub(super) bytes: *const c_char,
    pub(super) base_len: u32,
    pub(super) n: u32,
    pub(super) g: *mut ImageGran,
}

pub(super) fn alloc_huge(bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_rb_alloc` wraps `MemoryContextAllocExtended` in `SIFT_HOST_TRY`.
    let cx = unsafe { sift_r3_mcxt_current() };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let p = unsafe { sift_r3_rb_alloc(cx, bytes.max(1), zero, true, &mut eb) };
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}

pub(super) fn xmax_bounds(g: &CDvGran, next: u64) -> (u64, u64) {
    let mut lo = 0u64;
    let mut hi = 0u64;
    for r in 0..g.ndead as usize {
        // SAFETY: `g.xmax` has `g.ndead` elements.
        let xm = unsafe { (*g.xmax.add(r)).xmax };
        if xid_is_valid(xm) {
            // SAFETY: `sift_r3_dv_xid_fxid_at` is a pure C helper.
            let f = unsafe { sift_r3_dv_xid_fxid_at(next, xm) };
            if !fxid_is_valid(lo) || fxid_precedes(f, lo) {
                lo = f;
            }
            if !fxid_is_valid(hi) || fxid_follows(f, hi) {
                hi = f;
            }
        }
    }
    (lo, hi)
}

pub(super) fn merge_rows(
    g: &mut CDvGran,
    base: Option<&CDvGran>,
    m: &[Tup],
) -> Result<(), SiftError> {
    let bnd = base.map_or(0, |b| b.ndead.max(0) as usize);
    let cap = (bnd + m.len()).max(1);
    g.rows = scope_alloc(cap * 2, false)?.cast();
    g.xmax = scope_alloc(cap * core::mem::size_of::<CDvXmaxEntry>(), false)?.cast();
    // SAFETY: `base` (when Some) holds `bnd` entries; `g.rows` and `g.xmax` hold `cap` entries.
    let (br, bx_raw, out_r, out_x_raw) = unsafe {
        let (br, bx) = match base {
            Some(b) => (raw_slice(b.rows, bnd), raw_slice(b.xmax, bnd)),
            None => (&[][..], &[][..]),
        };
        (
            br,
            bx,
            raw_slice_mut(g.rows, cap),
            raw_slice_mut(g.xmax, cap),
        )
    };
    let bx: Vec<(u32, u32)> = bx_raw.iter().map(|e| (e.xmax, e.cmax)).collect();
    let mr: Vec<u16> = m.iter().map(|t| t.row).collect();
    let mx: Vec<(u32, u32)> = m.iter().map(|t| (t.x.xmax, t.x.cmax)).collect();
    let mut ox = vec![(0u32, 0u32); cap];
    let k = dv_gran_merge_union(br, &bx, &mr, &mx, out_r, &mut ox);
    for (dst, &(xmax, cmax)) in out_x_raw.iter_mut().take(k).zip(ox.iter()) {
        *dst = CDvXmaxEntry { xmax, cmax };
    }
    g.ndead = k as c_int;
    Ok(())
}

pub(super) fn marks_sorted(
    marks: *const CDvMark,
    n: c_int,
    ngranules: u32,
    granule_rows: *const u16,
) -> Result<Vec<Tup>, SiftError> {
    let count = n.max(0) as usize;
    // SAFETY: `marks` holds `count` entries; `granule_rows` holds `ngranules` entries.
    let (ms, grows) = unsafe {
        (
            raw_slice(marks, count),
            raw_slice(granule_rows, ngranules as usize),
        )
    };
    let mut v = Vec::with_capacity(ms.len());
    for (k, mk) in ms.iter().enumerate() {
        if (mk.granule as usize) >= grows.len() || mk.row >= grows[mk.granule as usize] {
            return Err(invalid_err(format!(
                "sift: row {} of granule {} is not in the part",
                mk.row, mk.granule
            )));
        }
        v.push(Tup {
            granule: mk.granule,
            row: mk.row,
            x: CDvXmaxEntry {
                xmax: mk.xmax,
                cmax: mk.cmax,
            },
            seq: k as c_int,
        });
    }
    v.sort_unstable_by(|a, b| {
        a.granule
            .cmp(&b.granule)
            .then_with(|| a.row.cmp(&b.row))
            .then_with(|| a.seq.cmp(&b.seq))
    });
    Ok(v)
}

pub(super) fn marks_run(t: &mut [Tup], i: &mut usize, gid: u32) -> (usize, usize) {
    let start = *i;
    let mut j = start;
    let mut m = 0usize;
    while j < t.len() && t[j].granule == gid {
        if j == start || t[j].row != t[j - 1].row {
            t[start + m] = t[j];
            m += 1;
        }
        j += 1;
    }
    *i = j;
    (start, m)
}

pub(super) fn dv_row_seen(
    g: &CDvGran,
    i: usize,
    snap: *mut c_void,
    xc: &mut CXidCacheBuf,
) -> Result<bool, SiftError> {
    if snap.is_null() || g.xmax.is_null() {
        return Ok(true);
    }
    // SAFETY: `g.xmax` has `g.ndead` elements.
    let x = unsafe { *g.xmax.add(i) };
    let mut out = false;
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_r3_dv_vis_deleted_cached_try` wraps `sift_vis_deleted_cached`.
        unsafe { sift_r3_dv_vis_deleted_cached_try(xc, x.xmax, x.cmax, &mut out, eb) }
    })?;
    Ok(out)
}

pub(crate) fn read_stream_impl(
    rel: *mut c_void,
    desc: *const CPartDesc,
    len_out: &mut u32,
) -> Result<*mut c_char, SiftError> {
    // SAFETY: `desc` points to a valid `SiftPartDesc`.
    let dv_blk = unsafe { *desc_u32_mut(desc.cast_mut(), DESC_DV_BLK_OFF) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dv_nblocks = unsafe { *desc_u32_mut(desc.cast_mut(), DESC_DV_NBLOCKS_OFF) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dv_gen = unsafe { *desc_u64_mut(desc.cast_mut(), DESC_DV_GEN_OFF) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let d_ngran = unsafe { *desc_u32_mut(desc.cast_mut(), DESC_NGRANULES_OFF) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let part_gen = unsafe { *desc_u64_mut(desc.cast_mut(), DESC_PART_GEN_OFF) };

    let mut page0 = [0u8; SIFT_PAGE_PAYLOAD];
    let mut used = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_r3_dv_read_page_try` wraps PG page read + `sift_page_expect`.
        unsafe { sift_r3_dv_read_page_try(rel, dv_blk, dv_gen, page0.as_mut_ptr(), &mut used, eb) }
    })?;
    let hsz = core::mem::size_of::<CDvHeaderData>();
    if (used as usize) < hsz {
        return Err(corrupt_err(format!(
            "The deletion vector at block {dv_blk} is shorter than its header."
        )));
    }
    let mut h = CDvHeaderData::default();
    // SAFETY: `page0` has at least `hsz` bytes.
    unsafe { ptr::copy_nonoverlapping(page0.as_ptr(), (&mut h as *mut CDvHeaderData).cast(), hsz) };
    if d_ngran != 0 && h.ngranules != d_ngran {
        return Err(corrupt_err(format!(
            "The deletion vector at block {dv_blk} covers {} granules, its part has {d_ngran}.",
            h.ngranules
        )));
    }
    *len_out = h.stream_len;
    let slen = h.stream_len as u64;
    let nextents = h.nextents;
    let ngranules = h.ngranules;
    if nextents > 1 {
        let esz = core::mem::size_of::<CExtent>();
        if (nextents as usize) > SIFT_DV_MAX_EXTENTS
            || (used as u64) < (hsz as u64) + (nextents as u64) * (esz as u64)
        {
            return Err(corrupt_err(format!(
                "The deletion vector at block {dv_blk} has an invalid extent count {nextents}."
            )));
        }
        let mut exts = vec![
            CExtent {
                start: 0,
                nblocks: 0
            };
            nextents as usize
        ];
        // SAFETY: `used` checked above.
        unsafe {
            ptr::copy_nonoverlapping(
                page0.as_ptr().add(hsz),
                exts.as_mut_ptr().cast::<u8>(),
                (nextents as usize) * esz,
            );
        }
        let data_blocks: u64 = exts.iter().map(|e| e.nblocks as u64).sum();
        if (slen as usize) < hsz
            || data_blocks + 1 != dv_nblocks as u64
            || slen > payload_bytes(data_blocks)
        {
            return Err(corrupt_err(format!(
                "The deletion vector at block {dv_blk} claims {} bytes in {dv_nblocks} blocks.",
                h.stream_len
            )));
        }
        let bytes = alloc_huge(slen as usize, false)?.cast::<u8>();
        let mut from = 0u64;
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
        for ext in &exts {
            if from >= slen {
                break;
            }
            for p in 0..ext.nblocks {
                if from >= slen {
                    break;
                }
                let blk = (ext.start as u64 + p as u64) as u32;
                let mut u = 0u32;
                let mut eb2 = SiftErrBuf::zeroed();
                // SAFETY: `sift_r3_dv_read_page_try` wraps PG page read + check.
                let st2 = unsafe {
                    sift_r3_dv_read_page_try(
                        rel,
                        blk,
                        dv_gen,
                        page_buf.as_mut_ptr(),
                        &mut u,
                        &mut eb2,
                    )
                };
                if st2 != SiftStatus::Ok {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { scope_free(bytes.cast()) };
                    return Err(err_from_buf(st2, &eb2));
                }
                let take = (slen - from).min(SIFT_PAGE_PAYLOAD as u64) as usize;
                // SAFETY: `from + take <= slen`.
                unsafe {
                    ptr::copy_nonoverlapping(page_buf.as_ptr(), bytes.add(from as usize), take)
                };
                from += SIFT_PAGE_PAYLOAD as u64;
            }
        }
        let mut sh = CDvHeaderData::default();
        // SAFETY: `slen >= hsz`.
        unsafe { ptr::copy_nonoverlapping(bytes, (&mut sh as *mut CDvHeaderData).cast(), hsz) };
        if sh.ngranules != ngranules {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(bytes.cast()) };
            return Err(corrupt_err(format!(
                "The deletion vector at block {dv_blk} covers {} granules in its stream, {ngranules} in its header.",
                sh.ngranules
            )));
        }
        return Ok(bytes.cast());
    }
    if (slen as usize) < hsz || slen > payload_bytes(dv_nblocks as u64) {
        return Err(corrupt_err(format!(
            "The deletion vector at block {dv_blk} claims {} bytes in {dv_nblocks} blocks.",
            h.stream_len
        )));
    }
    let _ = part_gen;
    let bytes = alloc_huge(slen as usize, false)?.cast::<u8>();
    let mut from = 0u64;
    let mut p = 0u64;
    let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
    while from < slen {
        let src = if p == 0 {
            page0.as_ptr()
        } else {
            let blk = (dv_blk as u64 + p) as u32;
            let mut u = 0u32;
            let mut eb2 = SiftErrBuf::zeroed();
            // SAFETY: `sift_r3_dv_read_page_try` wraps PG page read + check.
            let st2 = unsafe {
                sift_r3_dv_read_page_try(rel, blk, dv_gen, page_buf.as_mut_ptr(), &mut u, &mut eb2)
            };
            if st2 != SiftStatus::Ok {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { scope_free(bytes.cast()) };
                return Err(err_from_buf(st2, &eb2));
            }
            page_buf.as_ptr()
        };
        let take = (slen - from).min(SIFT_PAGE_PAYLOAD as u64) as usize;
        // SAFETY: `from + take <= slen`.
        unsafe { ptr::copy_nonoverlapping(src, bytes.add(from as usize), take) };
        from += SIFT_PAGE_PAYLOAD as u64;
        p += 1;
    }
    Ok(bytes.cast())
}

pub(super) fn gran_unabort(
    g: &mut CDvGran,
    hc: &mut CXidHorizonCacheBuf,
) -> Result<bool, SiftError> {
    let mut k = 0usize;
    for r in 0..g.ndead as usize {
        // SAFETY: `g.xmax` has `g.ndead` elements.
        let xm = unsafe { (*g.xmax.add(r)).xmax };
        if xid_is_normal(xm) {
            let mut st_out = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: `sift_r3_dv_horizon_status_try` wraps `sift_xid_horizon_status`.
                unsafe { sift_r3_dv_horizon_status_try(hc, xm, &mut st_out, eb) }
            })?;
            if st_out == SIFT_H_ABORTED {
                continue;
            }
        }
        // SAFETY: `k <= r < g.ndead`.
        unsafe {
            *g.rows.add(k) = *g.rows.add(r);
            *g.xmax.add(k) = *g.xmax.add(r);
        }
        k += 1;
    }
    if k == g.ndead as usize {
        return Ok(false);
    }
    g.ndead = k as c_int;
    let (_, hi) = xmax_bounds(g, hc.next_fxid());
    g.xid_max = hi;
    Ok(true)
}

pub(crate) fn dv_walk_begin_impl(
    w: &mut CDvWalk,
    rel: *mut c_void,
    desc: *const CPartDesc,
    granule_rows: *const u16,
) -> Result<(), SiftError> {
    // SAFETY: `desc` points to a valid `SiftPartDesc`.
    let part_gen = unsafe { *desc_u64_mut(desc.cast_mut(), DESC_PART_GEN_OFF) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dv_gen = unsafe { *desc_u64_mut(desc.cast_mut(), DESC_DV_GEN_OFF) };
    let tail = scope_alloc(core::mem::size_of::<CDv>(), true)?.cast::<CDv>();
    *w = CDvWalk {
        rel,
        desc,
        granule_rows,
        bytes: ptr::null(),
        len: 0,
        base_len: 0,
        e: 0,
        t: 0,
        tail,
        ent: ptr::null(),
        patched: false,
        _pad: [0; 7],
    };
    let mut slen = 0u32;
    let bytes = read_stream_impl(rel, desc, &mut slen)?;
    w.bytes = bytes;
    w.len = slen;
    // SAFETY: `tail` was allocated above.
    unsafe { (*tail).gran = scope_alloc(core::mem::size_of::<CDvGran>(), true)?.cast() };
    // SAFETY: `sift_dvd_check_stream` validates stream bounds and CRC.
    let mut why =
        unsafe { sift_dvd_check_stream(w.bytes, w.len, part_gen, dv_gen, &mut w.base_len) };
    if why.is_null() && w.base_len < w.len {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut hz = unsafe { core::mem::zeroed::<CDvHorizon>() };
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_dv_horizon_open_try(&mut hz, eb) }
        })?;
        // SAFETY: `w.bytes` has at least `CDvHeaderData` bytes.
        let ngranules = unsafe { (*w.bytes.cast::<CDvHeaderData>()).ngranules };
        why = dvd_read_tail_impl(
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *w.tail },
            w.bytes,
            w.base_len,
            w.len,
            granule_rows,
            ngranules,
            &hz.ops,
        )?;
    }
    if !why.is_null() {
        // SAFETY: `why` is a valid static C string.
        let msg = unsafe { CStr::from_ptr(why) }.to_string_lossy();
        return Err(corrupt_err(format!(
            "The deletion vector {dv_gen} is damaged: {msg}."
        )));
    }
    Ok(())
}

pub(crate) fn dv_walk_next_impl(w: &mut CDvWalk, g: &mut CDvGran) -> Result<bool, SiftError> {
    // SAFETY: `w.bytes` and `w.tail` are valid from `dv_walk_begin_impl`.
    let h = unsafe { &*w.bytes.cast::<CDvHeaderData>() };
    let ent_off = dv_entries_off(w.bytes.cast::<u8>()) as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ent = unsafe { w.bytes.add(ent_off).cast::<CDvGranuleEntry>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let tail = unsafe { &*w.tail };
    let e = w.e;
    let t = w.t;
    if e == h.ndirty_granules && t == tail.ndirty {
        return Ok(false);
    }
    let gid = if e == h.ndirty_granules {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { (*tail.gran.add(t as usize)).granule_id }
    } else if t == tail.ndirty {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { (*ent.add(e as usize)).granule_id }
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let eg = unsafe { (*ent.add(e as usize)).granule_id };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let tg = unsafe { (*tail.gran.add(t as usize)).granule_id };
        eg.min(tg)
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dv_gen = unsafe { *desc_u64_mut(w.desc.cast_mut(), DESC_DV_GEN_OFF) };
    if gid >= h.ngranules {
        return Err(corrupt_err(format!(
            "The deletion vector {dv_gen} names granule {gid} of {}.",
            h.ngranules
        )));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    w.ent = if e < h.ndirty_granules && unsafe { (*ent.add(e as usize)).granule_id } == gid {
        w.e += 1;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { ent.add(e as usize) }
    } else {
        ptr::null()
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    w.patched = t < tail.ndirty && unsafe { (*tail.gran.add(t as usize)).granule_id } == gid;
    *g = CDvGran {
        granule_id: gid,
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        granule_rows: unsafe { *w.granule_rows.add(gid as usize) },
        _pad0: 0,
        ndead: 0,
        _pad1: 0,
        rows: scope_alloc(1, false)?.cast(),
        xmax: scope_alloc(1, false)?.cast(),
        xid_max: 0,
    };
    let mut why: *const c_char = ptr::null();
    if !w.ent.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(g.rows.cast()) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(g.xmax.cast()) };
        let prev = if w.ent > ent {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { w.ent.sub(1) }
        } else {
            ptr::null()
        };
        why = dvd_read_granule_impl(
            g,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*w.ent },
            prev,
            h,
            w.bytes,
            w.base_len,
            w.granule_rows,
        )?;
    }
    if !why.is_null() {
        // SAFETY: caller guarantees a valid NUL-terminated C string pointer.
        let msg = unsafe { CStr::from_ptr(why) }.to_string_lossy();
        return Err(corrupt_err(format!(
            "The deletion vector {dv_gen} is damaged: {msg}."
        )));
    }
    if w.patched {
        let ti = w.t as usize;
        w.t += 1;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        dvd_gran_union_impl(g, unsafe { &*tail.gran.add(ti) })?;
    }
    Ok(true)
}

pub(crate) fn dv_extents_impl(
    rel: *mut c_void,
    d: *const CPartDesc,
    out: *mut *mut CExtent,
) -> Result<c_int, SiftError> {
    // SAFETY: `d` points to a valid `SiftPartDesc`.
    let dv_blk = unsafe { *desc_u32_mut(d.cast_mut(), DESC_DV_BLK_OFF) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dv_nblocks = unsafe { *desc_u32_mut(d.cast_mut(), DESC_DV_NBLOCKS_OFF) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dv_gen = unsafe { *desc_u64_mut(d.cast_mut(), DESC_DV_GEN_OFF) };
    if dv_blk == INVALID_BLOCK_NUMBER {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = ptr::null_mut() };
        return Ok(0);
    }
    if dv_nblocks > SIFT_FSM_MAX_EXTENT {
        let mut page = [0u8; SIFT_PAGE_PAYLOAD];
        let mut used = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_r3_dv_read_page_try` reads and checks page header.
            unsafe {
                sift_r3_dv_read_page_try(rel, dv_blk, dv_gen, page.as_mut_ptr(), &mut used, eb)
            }
        })?;
        let hsz = core::mem::size_of::<CDvHeaderData>();
        let esz = core::mem::size_of::<CExtent>();
        if (used as usize) >= hsz {
            let mut h = CDvHeaderData::default();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(page.as_ptr(), (&mut h as *mut CDvHeaderData).cast(), hsz)
            };
            if h.nextents > 1
                && (h.nextents as usize) <= SIFT_DV_MAX_EXTENTS
                && (used as u64) >= (hsz as u64) + (h.nextents as u64) * (esz as u64)
            {
                let next = h.nextents as usize;
                let exts = scope_alloc((next + 1) * esz, false)?.cast::<CExtent>();
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *exts = CExtent {
                        start: dv_blk,
                        nblocks: 1,
                    };
                    ptr::copy_nonoverlapping(
                        page.as_ptr().add(hsz),
                        exts.add(1).cast::<u8>(),
                        next * esz,
                    );
                    *out = exts;
                }
                return Ok((next + 1) as c_int);
            }
        }
    }
    let exts = scope_alloc(core::mem::size_of::<CExtent>(), false)?.cast::<CExtent>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *exts = CExtent {
            start: dv_blk,
            nblocks: dv_nblocks,
        };
        *out = exts;
    }
    Ok(1)
}

pub(crate) fn dv_read_stream_impl(
    rel: *mut c_void,
    desc: *const CPartDesc,
    granule_rows: *const u16,
    stream_len: *mut u32,
) -> Result<*mut CDv, SiftError> {
    let mut len = 0u32;
    let bytes = read_stream_impl(rel, desc, &mut len)?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *stream_len = len };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let part_gen = unsafe { *desc_u64_mut(desc.cast_mut(), DESC_PART_GEN_OFF) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dv_gen = unsafe { *desc_u64_mut(desc.cast_mut(), DESC_DV_GEN_OFF) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut hz = unsafe { core::mem::zeroed::<CDvHorizon>() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let st = unsafe { sift_r3_dv_horizon_open_try(&mut hz, &mut eb) };
    if st != SiftStatus::Ok {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(bytes.cast()) };
        return Err(err_from_buf(st, &eb));
    }
    let mut why: *const c_char = ptr::null();
    let res = dvd_deserialize_impl(
        bytes,
        len,
        part_gen,
        dv_gen,
        granule_rows,
        &hz.ops,
        &mut why,
    );
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { scope_free(bytes.cast()) };
    let dv = res?;
    if dv.is_null() {
        let msg = if why.is_null() {
            "unknown"
        } else {
            // SAFETY: caller guarantees a valid NUL-terminated C string pointer.
            unsafe { CStr::from_ptr(why) }.to_str().unwrap_or("damaged")
        };
        return Err(corrupt_err(format!(
            "The deletion vector {dv_gen} is damaged: {msg}."
        )));
    }
    Ok(dv)
}

pub(super) fn raw_dead(e: &CDvGranuleEntry, bytes: *const c_char, row: u16) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let p = unsafe { bytes.add(e.payload_off as usize).cast::<u8>() };
    match e.kind & SIFT_DVG_KIND_MASK {
        SIFT_DV_ALL_DEAD => true,
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        SIFT_DV_BITMAP => ((unsafe { *p.add((row >> 3) as usize) } >> (row & 7)) & 1) != 0,
        _ => {
            let mut lo: c_int = 0;
            let mut hi: c_int = e.ndead as c_int - 1;
            while lo <= hi {
                let mid = (lo + hi) / 2;
                let mut r = 0u16;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    ptr::copy_nonoverlapping(
                        p.add((mid as usize) * 2),
                        (&mut r as *mut u16).cast(),
                        2,
                    )
                };
                if r == row {
                    return true;
                }
                if r < row {
                    lo = mid + 1;
                } else {
                    hi = mid - 1;
                }
            }
            false
        }
    }
}
