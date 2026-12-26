//! Format 1 segment zones, leaf statistics, and zone-based unit pruning
//! (`seg/zone.c` + `seg/prune.c` cutover).

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SiftColDef,
};
use crate::am_table_ffi::f1_runs::SiftCRunC;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::f1::abi::bm::{
    DICTS_MAGIC, LST_MAGIC, LstHeaderC, LstLeafC, SIFT_COL_FORMAT_HEADS, SIFT_COL_FORMAT_KINDS,
    SIFT_COL_MAX_COLS, SIFT_COLK_GROUP, SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SIFT_SEC_DOCMAP,
    SIFT_SEG_LSTATS, ZONES_MAGIC, ZoneArraysC,
};
use crate::f1::common::align8;
use crate::f1::common::align8_u64;
use crate::f1::core::SIFT_COLZ_INLINE;
use crate::f1::core::SIFT_COLZ_JNULL;
use crate::f1::core::SIFT_COLZ_NOSUM;
use crate::f1::core::SIFT_COLZ_OVERFLOW;
use crate::f1::core::SiftCChunkC;
use crate::f1::core::SiftCUnitViewC;
use crate::f1::core::SiftCZoneC;
use crate::f1::core::unit_read::sift_cunit_parse_head;
use crate::f1::seg::gorder_sub::{cseg_gorder_has_impl, seg_gord_leaf_impl};
use crate::f1::seg::sets::{cseg_run_impl, cseg_run_kinds_impl, cseg_set_impl, seg_set_leaf_impl};
use crate::f1::seg::{
    LST_ANY_INL, LST_ANY_OVF, LST_HAS_JNULL, LST_HAS_OVF, LST_HAS_RANGE, LST_HAS_SUM, LST_NOKINDS,
    SIFT_COL_ZONE_SAMPLE, SIFT_CSET_HDR, SiftColLeafStatsC, SiftColSegmentC, head_cached,
    payload_bytes, seg_corrupt, seg_sec_ref, sift_r3_cseg_unit_fill, sift_r3_cseg_unit_head,
    sift_r3_cunit_chunk, sift_r3_seg_points_read, sift_r3_seg_read,
};
use crate::flip7_core_root::col_dictcache_api::{sift_cseg_zones_find, sift_cseg_zones_keep};

const SET_STATS_UNITS: u32 = 64;
const OVF_STATS_UNITS: u32 = 4;

use sift_abi::col::SIFT_COLD_ASTEXT;

#[inline]
fn col_def_has_kinds(def: &SiftColDef) -> bool {
    // SAFETY: `def.path` is null or a valid NUL-terminated C string.
    unsafe { crate::am_table_ffi::col_api::def_has_kinds(def) }
}

#[inline]
fn zone_block_size(def: &SiftColDef, nsb: u32) -> usize {
    let n = nsb as usize;
    align8(n * (3 * size_of::<u64>() + 3 * size_of::<u32>()))
        + if def.store == SIFT_COLS_STR {
            n * 4 * size_of::<u64>()
        } else {
            0
        }
}

#[inline]
fn lst_stride(nsb: u32) -> u32 {
    nsb.div_ceil(SIFT_COL_ZONE_SAMPLE).max(1)
}

/// Direct pure C-ABI export for `sift_lst_sampled`.
///
/// # Safety
/// `def` must be a valid `SiftColDef` pointer.
pub unsafe extern "C" fn sift_lst_sampled(def: *const SiftColDef) -> bool {
    // SAFETY: caller guarantees valid `def`.
    let d = unsafe { &*def };
    d.store == SIFT_COLS_INT && d.kind != SIFT_COLK_GROUP
}

/// Direct pure C-ABI export for `sift_lst_nsample`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_lst_nsample(nsb: u32) -> u32 {
    let st = lst_stride(nsb);
    nsb.div_ceil(st)
}

/// Direct pure C-ABI export for `sift_col_leaf_stats_init`.
///
/// # Safety
/// `acc` must be a valid writable `SiftColLeafStatsC` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_leaf_stats_init(acc: *mut SiftColLeafStatsC) {
    // SAFETY: caller guarantees valid `acc`.
    let a = unsafe { &mut *acc };
    *a = SiftColLeafStatsC {
        min: i64::MAX,
        max: i64::MIN,
        has_range: true,
        has_sum: true,
        ..Default::default()
    };
}

#[inline]
fn kinds_exact_at(format: i32, def: &SiftColDef, nnull: u32, nvals: u32) -> bool {
    if format >= i32::from(SIFT_COL_FORMAT_KINDS) || !col_def_has_kinds(def) {
        return true;
    }
    nnull == 0 && !((def.flags & SIFT_COLD_ASTEXT) != 0 && nvals > 0)
}

pub(crate) unsafe fn sample_zone(z: &ZoneArraysC, u: u32) -> (i64, i64) {
    let idx = u as usize;
    // SAFETY: `idx < nsb`.
    unsafe {
        if (*z.flags.add(idx) & SIFT_COLZ_OVERFLOW) != 0 {
            (i64::MIN, i64::MAX)
        } else if *z.nnull.add(idx) >= *z.nvals.add(idx) {
            (i64::MAX, i64::MIN)
        } else {
            (*z.min.add(idx), *z.max.add(idx))
        }
    }
}

unsafe fn zone_stats(
    def: &SiftColDef,
    format: i32,
    nsb: u32,
    z: &ZoneArraysC,
    acc: &mut SiftColLeafStatsC,
) {
    for u in 0..(nsb as usize) {
        // SAFETY: `u < nsb`.
        let (nnull, nvals, flags, mn, mx, sm) = unsafe {
            (
                *z.nnull.add(u),
                *z.nvals.add(u),
                *z.flags.add(u),
                *z.min.add(u),
                *z.max.add(u),
                *z.sum.add(u),
            )
        };
        let any = nnull < nvals;
        acc.nunits += 1.0;
        acc.nvals += f64::from(nvals);
        acc.nnull += f64::from(nnull);
        acc.nokinds |= !kinds_exact_at(format, def, nnull, nvals);
        acc.has_jnull |= (flags & SIFT_COLZ_JNULL) != 0;
        if (flags & SIFT_COLZ_OVERFLOW) != 0 {
            acc.has_range = false;
            acc.has_sum = false;
            acc.has_ovf = true;
            acc.novf += 1.0;
        }
        if def.kind == SIFT_COLK_GROUP {
            acc.has_sum &= (flags & SIFT_COLZ_NOSUM) == 0;
        }
        if def.store == SIFT_COLS_INT && any {
            if mn < acc.min {
                acc.min = mn;
            }
            if mx > acc.max {
                acc.max = mx;
            }
            acc.span += (mx as f64) - (mn as f64) + 1.0;
            acc.nzone += 1.0;
        } else if def.store != SIFT_COLS_INT {
            acc.has_range = false;
        }
        if def.kind == SIFT_COLK_GROUP {
            acc.sum += sm as f64;
        }
    }
}

/// Direct pure C-ABI export for `sift_lst_leaf`.
///
/// # Safety
/// `def`, `z`, `out`, and optional `lo`/`hi` (for `sift_lst_nsample(nsb)` items) must be valid.
pub unsafe extern "C" fn sift_lst_leaf(
    def: *const SiftColDef,
    format: c_int,
    nsb: u32,
    z: *const ZoneArraysC,
    out: *mut LstLeafC,
    lo: *mut i64,
    hi: *mut i64,
) {
    let mut a = SiftColLeafStatsC::default();
    // SAFETY: initializes `a` and runs `zone_stats`.
    unsafe {
        sift_col_leaf_stats_init(&mut a);
        zone_stats(&*def, format, nsb, &*z, &mut a);
        let zr = &*z;
        let mut fl = 0u32;
        if a.has_range {
            fl |= LST_HAS_RANGE;
        }
        if a.has_sum {
            fl |= LST_HAS_SUM;
        }
        if a.has_ovf {
            fl |= LST_HAS_OVF;
        }
        if a.has_jnull {
            fl |= LST_HAS_JNULL;
        }
        if a.nokinds {
            fl |= LST_NOKINDS;
        }
        if zr.any_inl {
            fl |= LST_ANY_INL;
        }
        if zr.any_ovf {
            fl |= LST_ANY_OVF;
        }
        *out = LstLeafC {
            nvals: a.nvals,
            nnull: a.nnull,
            sum: a.sum,
            span: a.span,
            nzone: a.nzone,
            novf: a.novf,
            min: a.min,
            max: a.max,
            sample_off: 0,
            flags: fl,
            pad: 0,
        };
        if !lo.is_null() {
            let ns = sift_lst_nsample(nsb);
            let st = lst_stride(nsb);
            for k in 0..ns {
                let (l, h) = sample_zone(zr, k * st);
                *lo.add(k as usize) = l;
                *hi.add(k as usize) = h;
            }
        }
    }
}

unsafe fn zone_words(cx: *mut HostMemCtx, z: &mut ZoneArraysC, nsb: u32) {
    let nw = (nsb as usize).div_ceil(64);
    // SAFETY: allocates word summary arrays in `cx`.
    let (wmin, wmax, wbad) = unsafe {
        let wm: *mut i64 = host_alloc(cx, 2 * nw * size_of::<i64>(), 8, false).cast();
        let wx = wm.add(nw);
        let wb: *mut u64 = host_alloc(cx, nw.div_ceil(64) * size_of::<u64>(), 8, true).cast();
        (wm, wx, wb)
    };
    for w in 0..nw {
        let mut mn = i64::MAX;
        let mut mx = i64::MIN;
        let end = (nsb as usize).min((w + 1) * 64);
        for u in (w * 64)..end {
            // SAFETY: `u < nsb`.
            unsafe {
                let zv_min = *z.min.add(u);
                let zv_max = *z.max.add(u);
                if zv_min < mn {
                    mn = zv_min;
                }
                if zv_max > mx {
                    mx = zv_max;
                }
                if (*z.flags.add(u) & (SIFT_COLZ_OVERFLOW | SIFT_COLZ_INLINE)) != 0 {
                    *wbad.add(w / 64) |= 1u64 << (w % 64);
                }
            }
        }
        // SAFETY: `w < nw`.
        unsafe {
            *wmin.add(w) = mn;
            *wmax.add(w) = mx;
        }
    }
    z.wmin = wmin;
    z.wmax = wmax;
    z.wbad = wbad;
}

pub(crate) unsafe fn zone_arrays_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<*const ZoneArraysC, SiftError> {
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
    let pv = unsafe { &*s.priv_ptr };
    let c = col as usize;
    // SAFETY: `pv.zones` covers `ncols`.
    let zslot = unsafe { pv.zones.add(c) };
    // SAFETY: checks cache if not yet loaded.
    if unsafe { (*zslot).is_null() } && head_cached() {
        // SAFETY: `sift_cseg_zones_find` is a Rust FFI helper.
        unsafe { *zslot = sift_cseg_zones_find(seg.cast(), col).cast() };
    }
    // SAFETY: reads zone arrays if still null.
    if unsafe { (*zslot).is_null() } {
        // SAFETY: `s.schema` and `s.hdr` are valid.
        let ncols = unsafe { (*s.schema).ncols as usize };
        // SAFETY: `s.schema` is valid and non-null per caller contract.
        let def = unsafe { &*(*s.schema).cols.add(c) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_sec_ref`.
        let sec = unsafe { seg_sec_ref(s, SIFT_SEC_DICTIDX) };
        let sz = zone_block_size(def, s.nsb);

        // SAFETY: creates child MemoryContext under `s.mcxt`.
        let cx = unsafe { super::sets::create_small_mcxt(s.mcxt, c"sift cache segment zones")? };
        // SAFETY: reads ZONES header and per-leaf offset table.
        let tab = unsafe { read_leaf_offset_table(seg, sec.off, ncols, ZONES_MAGIC, "ZONES")? };
        let off = tab[c];
        if !off.is_multiple_of(8) || off + (sz as u64) > sec.len {
            return Err(seg_corrupt(format!(
                "The zones of leaf {col} ({off}, {sz} bytes) lie outside the section."
            )));
        }
        // SAFETY: allocates `ZoneArraysC` and raw block in `cx`.
        let z: *mut ZoneArraysC =
            unsafe { host_alloc(cx, size_of::<ZoneArraysC>(), 8, true) }.cast();
        // SAFETY: allocates raw zone block in `cx`.
        let blk: *mut u8 = unsafe { host_alloc(cx, sz.max(1), 8, false) }.cast();
        crate::guard::host_try(|eb| {
            // SAFETY: reads `sz` bytes into `blk`.
            unsafe { sift_r3_seg_read(seg, sec.off + off, sz, blk.cast(), eb) }
        })?;

        let nsb = s.nsb as usize;
        // SAFETY: populates pointers into `blk`.
        unsafe {
            let zr = &mut *z;
            let mn = blk.cast::<i64>();
            let mx = mn.add(nsb);
            let sum = mx.add(nsb);
            let nnull = sum.add(nsb).cast::<u32>();
            let nvals = nnull.add(nsb);
            let flags = nvals.add(nsb);
            zr.min = mn;
            zr.max = mx;
            zr.sum = sum;
            zr.nnull = nnull;
            zr.nvals = nvals;
            zr.flags = flags;
            if def.store == SIFT_COLS_STR {
                let set_off = align8(nsb * (3 * size_of::<u64>() + 3 * size_of::<u32>()));
                zr.set = blk.add(set_off).cast();
            }
            for u in 0..nsb {
                let f = *flags.add(u);
                zr.any_ovf |= (f & SIFT_COLZ_OVERFLOW) != 0;
                zr.any_inl |= (f & SIFT_COLZ_INLINE) != 0;
            }
            if def.store != SIFT_COLS_STR && s.nsb > 64 {
                zone_words(cx, zr, s.nsb);
            }
            *zslot = z;
            if head_cached() {
                sift_cseg_zones_keep(seg.cast(), col, cx, z.cast());
            }
        }
    }
    // SAFETY: `zslot` is now populated.
    Ok(unsafe { *zslot })
}

/// FFI entrypoint for `sift_cseg_zone`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_zone(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    out: *mut SiftCZoneC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads zone arrays.
        let z = unsafe { &*zone_arrays_impl(seg, col)? };
        // SAFETY: `seg.schema` and `col` are valid.
        let def = unsafe { &*(*(*seg).schema).cols.add(col as usize) };
        let idx = u as usize;
        // SAFETY: `idx < nsb` and `out` is valid.
        unsafe {
            let o = &mut *out;
            *o = SiftCZoneC::default();
            o.min = *z.min.add(idx);
            o.max = *z.max.add(idx);
            let sv = *z.sum.add(idx);
            if def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8 {
                o.sum_f = f64::from_bits(sv as u64);
            } else {
                o.sum_i = sv;
            }
            o.nnull = *z.nnull.add(idx);
            o.nvals = *z.nvals.add(idx);
            o.flags = *z.flags.add(idx);
            if !z.set.is_null() {
                o.set = *z.set.add(idx);
            }
        }
        Ok(())
    })
}

unsafe fn read_leaf_offset_table(
    seg: *mut SiftColSegmentC,
    sec_off: u64,
    ncols: usize,
    magic: u32,
    label: &str,
) -> Result<[u64; SIFT_COL_MAX_COLS], SiftError> {
    let mut hdr = [0u32; 2];
    crate::guard::host_try(|eb| {
        // SAFETY: reads 8-byte section header.
        unsafe { sift_r3_seg_read(seg, sec_off, 8, hdr.as_mut_ptr().cast(), eb) }
    })?;
    if hdr[0] != magic || hdr[1] != (ncols as u32) {
        return Err(seg_corrupt(format!(
            "{label} section starts with 0x{:08x}, {} leaves.",
            hdr[0], hdr[1]
        )));
    }
    let mut tab = [0u64; SIFT_COL_MAX_COLS];
    crate::guard::host_try(|eb| {
        // SAFETY: reads `ncols` offsets.
        unsafe { sift_r3_seg_read(seg, sec_off + 8, ncols * 8, tab.as_mut_ptr().cast(), eb) }
    })?;
    Ok(tab)
}

unsafe fn dict_count(seg: *mut SiftColSegmentC, col: c_int) -> Result<u32, SiftError> {
    // SAFETY: `seg` and `seg.hdr` are valid.
    let s = unsafe { &*seg };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_sec_ref`.
    let sec = unsafe { seg_sec_ref(s, SIFT_SEC_DICT) };
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*s.schema).ncols as usize };
    // SAFETY: reads DICTS header and offset table.
    let tab = unsafe { read_leaf_offset_table(seg, sec.off, ncols, DICTS_MAGIC, "DICTS")? };
    let off = tab[col as usize];
    if off == 0 || off + 8 > sec.len {
        return Err(seg_corrupt(format!("Leaf {col} has no dictionary.")));
    }
    let mut n = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: reads dictionary entry count `n`.
        unsafe { sift_r3_seg_read(seg, sec.off + off + 4, 4, (&mut n as *mut u32).cast(), eb) }
    })?;
    Ok(n)
}

pub(crate) unsafe fn cseg_kinds_exact_impl(seg: *mut SiftColSegmentC) -> Result<bool, SiftError> {
    // SAFETY: `seg` and `seg.schema` are valid.
    let s = unsafe { &*seg };
    if s.entry.format >= SIFT_COL_FORMAT_KINDS {
        return Ok(true);
    }
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*s.schema).ncols as usize };
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        let def = unsafe { &*(*s.schema).cols.add(c) };
        if !col_def_has_kinds(def) {
            continue;
        }
        // SAFETY: loads zone arrays for leaf `c`.
        let z = unsafe { &*zone_arrays_impl(seg, c as c_int)? };
        for u in 0..(s.nsb as usize) {
            // SAFETY: `u < s.nsb`.
            let (nn, nv) = unsafe { (*z.nnull.add(u), *z.nvals.add(u)) };
            if !kinds_exact_at(i32::from(s.entry.format), def, nn, nv) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// FFI entrypoint for `sift_cseg_kinds_exact`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_kinds_exact(
    seg: *mut SiftColSegmentC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let ok = unsafe { cseg_kinds_exact_impl(seg) }?;
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

unsafe fn sample_overflow(
    seg: *mut SiftColSegmentC,
    col: c_int,
    z: &ZoneArraysC,
    acc: &mut SiftColLeafStatsC,
) -> Result<(), SiftError> {
    // SAFETY: `seg` is valid.
    let s = unsafe { &*seg };
    let mut flagged = 0u32;
    for u in 0..(s.nsb as usize) {
        // SAFETY: `u < s.nsb`.
        if (unsafe { *z.flags.add(u) } & SIFT_COLZ_OVERFLOW) != 0 {
            flagged += 1;
        }
    }
    let stride = (flagged / OVF_STATS_UNITS).max(1);
    let mut k = 0u32;
    for u in 0..s.nsb {
        // SAFETY: `u < s.nsb`.
        if (unsafe { *z.flags.add(u as usize) } & SIFT_COLZ_OVERFLOW) == 0 {
            continue;
        }
        let cur = k;
        k += 1;
        if !cur.is_multiple_of(stride) {
            continue;
        }
        let mut len = 0u32;
        let mut avail = 0u32;
        let mut rec = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: reads unit head.
            unsafe { sift_r3_cseg_unit_head(seg, u, &mut len, &mut avail, &mut rec, eb) }
        })?;
        // SAFETY: zero-init `SiftCUnitViewC`.
        let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
        // SAFETY: parses unit head.
        if !unsafe { sift_cunit_parse_head(rec, avail, len, s.schema, &mut v) } {
            continue;
        }
        // SAFETY: `v.chunk_len` covers `ncols`.
        let clen = unsafe { *v.chunk_len.add(col as usize) };
        if clen == 0 {
            continue;
        }
        // SAFETY: `v.chunk_off` covers `ncols`.
        let coff = unsafe { *v.chunk_off.add(col as usize) };
        crate::guard::host_try(|eb| {
            // SAFETY: fills chunk bytes.
            unsafe { sift_r3_cseg_unit_fill(seg, u, coff, clen, eb) }
        })?;
        // SAFETY: zero-init `SiftCChunkC`.
        let mut ch: SiftCChunkC = unsafe { core::mem::zeroed() };
        let mut ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: parses chunk.
            unsafe { sift_r3_cunit_chunk(&v, col, &mut ch, &mut ok, eb) }
        })?;
        if !ok {
            continue;
        }
        acc.ovf_vals += f64::from(ch.n);
        if !ch.ovf.is_null() {
            let nw = (ch.n as usize).div_ceil(64);
            for i in 0..nw {
                // SAFETY: `i < nw`.
                let mut w = unsafe { *ch.ovf.add(i) };
                if i == (ch.n as usize) / 64 && !ch.n.is_multiple_of(64) {
                    w &= (1u64 << (ch.n % 64)) - 1;
                }
                acc.ovf_slots += f64::from(w.count_ones());
            }
        }
    }
    Ok(())
}

pub(crate) unsafe fn lst_block(seg: *mut SiftColSegmentC) -> Result<*const u8, SiftError> {
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
    let pv = unsafe { &mut *s.priv_ptr };
    if !pv.lst_read {
        pv.lst_read = true;
        if (s.entry.flags & SIFT_SEG_LSTATS) != 0 {
            // SAFETY: `s.hdr` is valid.
            let d = unsafe { seg_sec_ref(s, SIFT_SEC_DOCMAP) };
            let at = align8_u64(d.off + d.len);
            let size = payload_bytes(s.sr.npages);
            if at + (size_of::<LstHeaderC>() as u64) > size {
                return Err(seg_corrupt(format!(
                    "The directory entry says the segment has leaf statistics, the stream ends at {size}."
                )));
            }
            // SAFETY: reads `LstHeaderC`.
            let h: LstHeaderC = unsafe { super::sets::seg_read_struct(seg, at)? };
            // SAFETY: `s.schema` is valid.
            let ncols = unsafe { (*s.schema).ncols as u32 };
            if h.magic != LST_MAGIC
                || h.ncols != ncols
                || h.nsb != s.nsb
                || h.nsample != sift_lst_nsample(s.nsb)
                || h.len
                    < (size_of::<LstHeaderC>() as u64)
                        + u64::from(h.ncols) * (size_of::<LstLeafC>() as u64)
                || at + h.len > size
            {
                return Err(seg_corrupt(format!(
                    "The leaf statistics (0x{:08x}, {} leaves, {} units, {} bytes) do not fit the segment.",
                    h.magic, h.ncols, h.nsb, h.len
                )));
            }
            // SAFETY: allocates `blk` in `s.mcxt` and reads block.
            let blk: *mut u8 = unsafe { host_alloc(s.mcxt, h.len as usize, 8, false) }.cast();
            crate::guard::host_try(|eb| {
                // SAFETY: reads `h.len` bytes into `blk`.
                unsafe { sift_r3_seg_read(seg, at, h.len as usize, blk.cast(), eb) }
            })?;
            pv.lst = blk;
        }
    }
    Ok(pv.lst)
}

#[inline]
unsafe fn lst_leaf_ref<'a>(blk: *const u8, col: usize) -> &'a LstLeafC {
    // SAFETY: `blk` starts with `LstHeaderC` followed by `ncols` `LstLeafC`s.
    unsafe { &*blk.add(size_of::<LstHeaderC>()).cast::<LstLeafC>().add(col) }
}

pub(crate) unsafe fn lst_sample(blk: *const u8, col: usize) -> *const i64 {
    // SAFETY: `blk` starts with `LstHeaderC`.
    let h = unsafe { &*blk.cast::<LstHeaderC>() };
    // SAFETY: `col < ncols`.
    let off = unsafe { lst_leaf_ref(blk, col).sample_off };
    if off == 0
        || !off.is_multiple_of(8)
        || off + 2 * u64::from(h.nsample) * (size_of::<i64>() as u64) > h.len
    {
        return ptr::null();
    }
    // SAFETY: `off` is within `blk[..h.len]` and 8-aligned.
    unsafe { blk.add(off as usize).cast::<i64>() }
}

/// FFI entrypoint for `sift_cseg_verify_lst`.
///
/// # Safety
/// `seg` and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_verify_lst(
    seg: *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads leaf statistics block.
        let blk = unsafe { lst_block(seg) }?;
        if blk.is_null() {
            return Ok(());
        }
        // SAFETY: `seg.schema` and `blk` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `s.schema` is valid and non-null per caller contract.
        let ncols = unsafe { (*s.schema).ncols as usize };
        // SAFETY: `blk.cast` is valid and within bounds per caller contract.
        let ns = unsafe { (*blk.cast::<LstHeaderC>()).nsample as usize };
        for c in 0..ncols {
            // SAFETY: `c < ncols`.
            let def = unsafe { (*s.schema).cols.add(c) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `lst_leaf_ref`.
            let have = unsafe { lst_leaf_ref(blk, c) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `lst_sample`.
            let smp = unsafe { lst_sample(blk, c) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_lst_sampled`.
            let sampled = unsafe { sift_lst_sampled(def) };
            if sampled != (have.sample_off != 0) || (have.sample_off != 0 && smp.is_null()) {
                let kind = if have.sample_off != 0 { "a" } else { "no" };
                return Err(seg_corrupt(format!(
                    "The leaf statistics of leaf {c} have {kind} sample."
                )));
            }
            let mut buf = if smp.is_null() {
                Vec::new()
            } else {
                vec![0i64; 2 * ns]
            };
            let lo = if buf.is_empty() {
                ptr::null_mut()
            } else {
                buf.as_mut_ptr()
            };
            let hi = if buf.is_empty() {
                ptr::null_mut()
            } else {
                // SAFETY: `buf` has `2 * ns` elements.
                unsafe { lo.add(ns) }
            };
            // SAFETY: loads zone arrays for leaf `c`.
            let za = unsafe { zone_arrays_impl(seg, c as c_int)? };
            let mut want = LstLeafC::default();
            // SAFETY: recomputes leaf stats.
            unsafe { sift_lst_leaf(def, i32::from(s.entry.format), s.nsb, za, &mut want, lo, hi) };
            want.sample_off = have.sample_off;
            // SAFETY: compares exact bytes of `LstLeafC` and samples.
            let same_leaf = unsafe {
                core::slice::from_raw_parts(
                    (&want as *const LstLeafC).cast::<u8>(),
                    size_of::<LstLeafC>(),
                ) == core::slice::from_raw_parts(
                    (have as *const LstLeafC).cast::<u8>(),
                    size_of::<LstLeafC>(),
                )
            };
            let same_smp = buf.is_empty()
                // SAFETY: `smp` has `2 * ns` elements.
                || unsafe { core::slice::from_raw_parts(smp, 2 * ns) } == buf.as_slice();
            if !same_leaf || !same_smp {
                return Err(seg_corrupt(format!(
                    "The leaf statistics of leaf {c} differ from the zones of its units."
                )));
            }
        }
        Ok(())
    })
}

pub(crate) unsafe fn cseg_leaf_stats_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    acc: &mut SiftColLeafStatsC,
) -> Result<(), SiftError> {
    // SAFETY: `seg` and `seg.schema` are valid.
    let s = unsafe { &*seg };
    let c = col as usize;
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let def = unsafe { &*(*s.schema).cols.add(c) };
    // SAFETY: loads optional `LstHeader` block.
    let blk = unsafe { lst_block(seg) }?;
    let l = if blk.is_null() {
        None
    } else {
        // SAFETY: `c < ncols`.
        Some(unsafe { lst_leaf_ref(blk, c) })
    };
    let inl = if let Some(l) = l.filter(|l| (l.flags & LST_ANY_OVF) == 0) {
        acc.nunits += f64::from(s.nsb);
        acc.nvals += l.nvals;
        acc.nnull += l.nnull;
        acc.nokinds |= (l.flags & LST_NOKINDS) != 0;
        acc.has_jnull |= (l.flags & LST_HAS_JNULL) != 0;
        acc.has_range &= (l.flags & LST_HAS_RANGE) != 0;
        acc.has_sum &= (l.flags & LST_HAS_SUM) != 0;
        acc.has_ovf |= (l.flags & LST_HAS_OVF) != 0;
        acc.novf += l.novf;
        if l.min < acc.min {
            acc.min = l.min;
        }
        if l.max > acc.max {
            acc.max = l.max;
        }
        acc.span += l.span;
        acc.nzone += l.nzone;
        acc.sum += l.sum;
        (l.flags & LST_ANY_INL) != 0
    } else {
        // SAFETY: loads zone arrays and samples overflow if flagged.
        let z = unsafe { &*zone_arrays_impl(seg, col)? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `zone_stats`.
        unsafe { zone_stats(def, i32::from(s.entry.format), s.nsb, z, acc) };
        if z.any_ovf {
            // SAFETY: samples overflow chunks.
            unsafe { sample_overflow(seg, col, z, acc) }?;
        }
        z.any_inl
    };
    if def.store == SIFT_COLS_STR {
        acc.inl |= inl;
        // SAFETY: reads dictionary entry count.
        let dn = unsafe { dict_count(seg, col) }?;
        if dn > acc.dict_n {
            acc.dict_n = dn;
        }
    }
    let mut pl = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: reads point directory records.
        unsafe { sift_r3_seg_points_read(seg, &mut pl, eb) }
    })?;
    if !pl.is_null() {
        // SAFETY: `c < ncols`.
        let p = unsafe { &*pl.add(c) };
        if p.nslots != 0 {
            acc.point_units += f64::from(s.nsb);
            if p.tids {
                acc.point_tid_units += f64::from(s.nsb);
            }
            acc.point_keys += f64::from(p.nkeys);
            acc.point_rows += f64::from(p.count);
        }
    }
    // SAFETY: checks sorted runs for head stats.
    if s.entry.format >= SIFT_COL_FORMAT_HEADS && unsafe { cseg_run_kinds_impl(seg, col)? } != 0 {
        let stride = (s.nsb / SET_STATS_UNITS).max(1);
        let mut seen = 0u32;
        let mut with = 0u32;
        let mut u = 0u32;
        while u < s.nsb {
            let mut r = SiftCRunC {
                kind: 0,
                width: 0,
                n: 0,
                nvals: 0,
                nnull: 0,
                heads: 0,
            };
            let mut at = 0u64;
            // SAFETY: checks unit `u` run.
            if unsafe { cseg_run_impl(seg, col, u, &mut r, &mut at)? } && r.heads > 0 {
                with += 1;
            }
            seen += 1;
            u += stride;
        }
        acc.head_units += f64::from(s.nsb) * f64::from(with) / f64::from(seen.max(1));
    }
    // SAFETY: checks global order presence and block stats.
    if !unsafe { cseg_gorder_has_impl(seg, col)? } {
        acc.gord_free_rows += s.entry.ndocs as f64;
    }
    // SAFETY: `s.schema` is valid.
    let ncols = unsafe { (*s.schema).ncols };
    for k in 0..2 {
        // SAFETY: opens global order leaf header if present.
        if let Some(g) = unsafe { seg_gord_leaf_impl(seg, col + k * ncols)? } {
            // SAFETY: `g` is valid.
            let gr = unsafe { &*g };
            if gr.hdr.vtotal != 0 {
                acc.gord_ends_rows += f64::from(gr.hdr.vtotal);
                acc.gord_ends_bytes += gr.bytes as f64;
            } else {
                acc.gord_rows += f64::from(gr.hdr.entries);
                acc.gord_bytes += gr.bytes as f64;
                acc.gord_chunks += f64::from(gr.hdr.chunks);
                if gr.hdr.quant != 0 {
                    acc.gord_compact_blocks += 1.0;
                }
            }
            if gr.hdr.strperm {
                acc.gord_perm += 1.0;
            }
            if gr.hdr.strbytes != 0 {
                acc.gord_coll = if acc.gord_coll != 0 && acc.gord_coll != gr.hdr.collid {
                    u32::MAX
                } else {
                    gr.hdr.collid
                };
            }
            if gr.hdr.gcol >= 0 {
                acc.gord_grp_rows += f64::from(gr.hdr.entries);
                acc.gord_gcol = gr.hdr.gcol;
            }
        }
    }
    // SAFETY: checks small-set summary stats.
    if unsafe { seg_set_leaf_impl(seg, col)? }.is_some() {
        let stride = (s.nsb / SET_STATS_UNITS).max(1);
        let mut u = 0u32;
        while u < s.nsb {
            let mut blen = 0u32;
            // SAFETY: reads small-set blob.
            let blob = unsafe { cseg_set_impl(seg, col, u, &mut blen)? };
            acc.set_sampled += 1.0;
            if !blob.is_null() && blen >= SIFT_CSET_HDR {
                let mut n = 0u32;
                // SAFETY: `blob` has at least `SIFT_CSET_HDR` (16) bytes.
                unsafe {
                    ptr::copy_nonoverlapping(blob.add(4), (&mut n as *mut u32).cast::<u8>(), 4);
                }
                acc.set_units += 1.0;
                acc.set_keys += f64::from(n);
            }
            u += stride;
        }
    } else {
        acc.set_sampled += f64::from(s.nsb.min(SET_STATS_UNITS));
    }
    Ok(())
}

/// FFI entrypoint for `sift_cseg_leaf_stats`.
///
/// # Safety
/// `seg`, `acc`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_leaf_stats(
    seg: *mut SiftColSegmentC,
    col: c_int,
    acc: *mut SiftColLeafStatsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `acc` are valid.
        unsafe { cseg_leaf_stats_impl(seg, col, &mut *acc) }
    })
}
