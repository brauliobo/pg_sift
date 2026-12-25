//! Live C-ABI FFI exports replacing pure builder/serializer/lookup logic in
//! `src/col/f2/preagg/cond_stream_io.c`, backed by `sift-f2-preagg`.

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
}
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_preagg::spec::{date_month, trunc_stride, trunc_value};
use sift_f2_preagg::wire::{DimKind, PreaggMeasure, SIFT_PM_IS_NUM64, SIFT_PREAGG_MAX_DIMS};

use crate::c_host::sift_host_alloc;
use crate::f2_derived_compact_ffi::preagg_types::{
    SiftPreaggCubeDesc, SiftPreaggGroupHdr, SiftPreaggMeasure,
};
use crate::f2_derived_compact_ffi::{host_alloc_bytes, host_free_ptr};

use super::preagg_cond::{
    SiftPreaggCondPred, sift_preagg_cond_eval_batch, sift_preagg_cond_pred_equal,
};
use super::preagg_distinct::SiftDictEnc;
use super::preagg_plan::{
    SIFT_CELL_STR, SIFT_PDIM_MONTH, SIFT_PDIM_NULLFLAG, SIFT_PMEAS_F4, SIFT_PMEAS_F8,
    SIFT_PMEAS_INT64, SIFT_PMEAS_NUM64, SiftColIn, SiftPreaggPlan, fmix64,
};

const SIFT_PAG_COND_MAGIC: u32 = 0x5343_4150; // "PACS"
const SIFT_PAG_COND_VERSION: u16 = 1;
const SIFT_PREAGG_COND_MAX_STREAMS: usize = 16;
const SIFT_PREAGG_COND_COUNT_STAR: u16 = 0xFFFF;
const MAX_ALLOC_SIZE: usize = 0x3fff_ffff;

/// C-ABI mirror of `SiftPreaggCondStreamDesc` (344 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggCondStreamDesc {
    pub pred: SiftPreaggCondPred,
    pub meas_leaf: u16,
    pub meas_kind: u8,
    pub pad: [u8; 5],
}

const _: () = assert!(size_of::<SiftPreaggCondStreamDesc>() == 344);

/// C-ABI mirror of `SiftPreaggCondSecHdr` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCondSecHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub nstreams: u16,
    pub pad0: u16,
    pub ngranules: u32,
    pub nentries: u32,
    pub flags: u32,
}

const _: () = assert!(size_of::<SiftPreaggCondSecHdr>() == 24);

/// C-ABI mirror of `SiftPreaggCondEntry` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCondEntry {
    pub cube_idx: u16,
    pub stream_idx: u16,
    pub granule: u32,
    pub cell_idx: u32,
    pub pad: u32,
    pub row_count: u64,
    pub meas: SiftPreaggMeasure,
}

const _: () = assert!(size_of::<SiftPreaggCondEntry>() == 72);

/// C-ABI mirror of `SiftPreaggCondPart` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggCondPart {
    pub hdr: SiftPreaggCondSecHdr,
    pub streams: *mut SiftPreaggCondStreamDesc,
    pub entries: *mut SiftPreaggCondEntry,
}

const _: () = assert!(size_of::<SiftPreaggCondPart>() == 40);

/// Builder handle allocated in host memory context (matches C opaque `SiftPreaggCondBuild`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftPreaggCondBuild {
    cx: *mut HostMemCtx,
    ncubes: u16,
    nstreams: u16,
    ngranules: u32,
    streams: [SiftPreaggCondStreamDesc; SIFT_PREAGG_COND_MAX_STREAMS],
    entries: *mut SiftPreaggCondEntry,
    nentries: u32,
    cap: u32,
}

#[inline]
const fn fold64(h: u64, v: u64) -> u64 {
    fmix64(h ^ v.wrapping_add(0x9e37_79b9_7f4a_7c15))
}

#[inline]
fn cell_key_hash(nullmask: u16, keys: &[i64], ndims: usize) -> u64 {
    let mut h = fmix64(u64::from(nullmask).wrapping_add(0x517C_C1B7_2722_0A95));
    for &k in &keys[..ndims] {
        h = fold64(h, k as u64);
    }
    fmix64(h)
}

#[inline]
fn cmp_cond_entry(a: &SiftPreaggCondEntry, b: &SiftPreaggCondEntry) -> Ordering {
    (a.cube_idx, a.granule, a.cell_idx, a.stream_idx).cmp(&(
        b.cube_idx,
        b.granule,
        b.cell_idx,
        b.stream_idx,
    ))
}

unsafe fn row_dim_key(c: &SiftColIn, kind: u8, r: usize) -> Option<i64> {
    if kind == SIFT_PDIM_NULLFLAG {
        // SAFETY: `r` lies within `c.isnull` when non-null.
        let nonnull = c.isnull.is_null() || !unsafe { *c.isnull.add(r) };
        return Some(i64::from(nonnull));
    }
    // SAFETY: `r` lies within `c.isnull` when non-null.
    if !c.isnull.is_null() && unsafe { *c.isnull.add(r) } {
        return None;
    }
    if kind == SIFT_PDIM_MONTH {
        // SAFETY: `r` lies within `c.i`.
        let day = unsafe { *c.i.add(r) } as i32;
        return Some(i64::from(date_month(day)));
    }
    let raw = if c.kind == SIFT_CELL_STR {
        // SAFETY: `r` lies within `c.dcode`.
        i64::from(unsafe { *c.dcode.add(r) })
    } else {
        // SAFETY: `r` lies within `c.i`.
        unsafe { *c.i.add(r) }
    };
    if let Some(dk) = DimKind::from_u8(kind)
        && trunc_stride(dk) != 0
    {
        return trunc_value(dk, raw);
    }
    Some(raw)
}

unsafe fn cond_entry_add_row(
    e: &mut SiftPreaggCondEntry,
    sd: &SiftPreaggCondStreamDesc,
    cols: *const SiftColIn,
    row: usize,
) {
    e.row_count += 1;
    if sd.meas_leaf == SIFT_PREAGG_COND_COUNT_STAR {
        return;
    }
    // SAFETY: `sd.meas_leaf` is a valid leaf index in `cols`.
    let mc = unsafe { &*cols.add(usize::from(sd.meas_leaf)) };
    // SAFETY: `row` lies within `mc.isnull` when non-null.
    if !mc.isnull.is_null() && unsafe { *mc.isnull.add(row) } {
        return;
    }
    let mut pm = PreaggMeasure::from(e.meas);
    if sd.meas_kind == SIFT_PMEAS_INT64 || sd.meas_kind == SIFT_PMEAS_NUM64 {
        if sd.meas_kind == SIFT_PMEAS_NUM64 {
            pm.flags |= SIFT_PM_IS_NUM64;
            pm.scale_or_special = u32::from(mc.scale);
        }
        // SAFETY: `row` lies within `mc.i`.
        let v = unsafe { *mc.i.add(row) };
        pm.add_i64(v);
    } else if sd.meas_kind == SIFT_PMEAS_F4 || sd.meas_kind == SIFT_PMEAS_F8 {
        // SAFETY: `row` lies within `mc.f`.
        let v = unsafe { *mc.f.add(row) };
        pm.add_f8(v, true);
    }
    e.meas = SiftPreaggMeasure::from(pm);
}

fn cond_entry_merge(
    dst: &mut SiftPreaggCondEntry,
    src: &SiftPreaggCondEntry,
    sd: &SiftPreaggCondStreamDesc,
) {
    dst.row_count += src.row_count;
    if sd.meas_leaf == SIFT_PREAGG_COND_COUNT_STAR || src.meas.count_nonnull == 0 {
        return;
    }
    if dst.meas.count_nonnull == 0 {
        dst.meas = src.meas;
        return;
    }
    let mut dm = PreaggMeasure::from(dst.meas);
    let sm = PreaggMeasure::from(src.meas);
    let _ = dm.merge(&sm);
    dst.meas = SiftPreaggMeasure::from(dm);
}

unsafe fn cond_build_push(cb: &mut SiftPreaggCondBuild, e: SiftPreaggCondEntry) {
    if cb.nentries == cb.cap {
        let max_cap = (MAX_ALLOC_SIZE / size_of::<SiftPreaggCondEntry>()) as u32;
        let next_cap = if cb.cap == 0 {
            64
        } else {
            cb.cap.saturating_mul(2).min(max_cap)
        };
        let bytes = (next_cap as usize) * size_of::<SiftPreaggCondEntry>();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_host_alloc` allocates in `cb.cx` without longjmp.
        let dst = unsafe { sift_host_alloc(cb.cx, ptr::null_mut(), bytes, 0, false, &mut eb) }
            .cast::<SiftPreaggCondEntry>();
        if dst.is_null() {
            return;
        }
        if !cb.entries.is_null() && cb.nentries > 0 {
            // SAFETY: copying existing entries and freeing old buffer.
            unsafe {
                ptr::copy_nonoverlapping(cb.entries, dst, cb.nentries as usize);
                host_free_ptr(cb.entries.cast::<c_void>());
            }
        }
        cb.entries = dst;
        cb.cap = next_cap;
    }
    // SAFETY: `cb.nentries < cb.cap`.
    unsafe { *cb.entries.add(cb.nentries as usize) = e };
    cb.nentries += 1;
}

/// Allocates and initializes a sparse conditional stream builder in the current memory context.
///
/// # Safety
/// `plan` must be valid; `streams` must hold `nstreams` entries when `nstreams > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cond_build_begin(
    plan: *const SiftPreaggPlan,
    streams: *const SiftPreaggCondStreamDesc,
    nstreams: c_int,
    ngranules: u32,
) -> *mut SiftPreaggCondBuild {
    // SAFETY: allocates zeroed `SiftPreaggCondBuild` in current PG memory context.
    let cb = unsafe { host_alloc_bytes(size_of::<SiftPreaggCondBuild>(), true) }
        .cast::<SiftPreaggCondBuild>();
    if cb.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `cb` and `plan` are valid.
    let b = unsafe { &mut *cb };
    // SAFETY: `plan` is valid.
    b.ncubes = unsafe { (*plan).ncubes } as u16;
    b.nstreams = nstreams.max(0) as u16;
    b.ngranules = ngranules;
    // `cx = null` tells `sift_host_alloc` to use `CurrentMemoryContext` (which matches outer cx when `begin`/`finish` run).
    // Note: `cond_build_push` may be called while `gran_cx` is active, so `sift_preagg_cond_build_from_sec` sets `cb->cx` or we capture it via `sift_f2c_current_mem_ctx`!

    // SAFETY: pure getter returning PG `CurrentMemoryContext`.
    b.cx = unsafe { sift_f2c_current_mem_ctx() };
    let ns = (nstreams.max(0) as usize).min(SIFT_PREAGG_COND_MAX_STREAMS);
    if ns > 0 && !streams.is_null() {
        // SAFETY: `streams` holds `ns` readable entries.
        let src = unsafe { slice::from_raw_parts(streams, ns) };
        b.streams[..ns].copy_from_slice(src);
    }
    cb
}

/// Evaluates all conditional streams across one granule and appends non-empty cell entries to `cb`.
///
/// # Safety
/// All array pointers must satisfy the C `sift_preagg_cond_build_add_granule` contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_preagg_cond_build_add_granule(
    cb: *mut SiftPreaggCondBuild,
    g: u32,
    cubes: *const SiftPreaggCubeDesc,
    ncubes: c_int,
    cols: *const SiftColIn,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    gran_cells: *const *const c_void,
    gran_ncells: *const u32,
) {
    if cb.is_null() || nrows <= 0 {
        return;
    }
    // SAFETY: `cb` is valid and mutable.
    let b = unsafe { &mut *cb };
    let ns = usize::from(b.nstreams);
    if ns == 0 {
        return;
    }
    let nu = nrows as usize;
    let nwords = nu.div_ceil(64);
    let mut stream_bits = vec![0u64; ns * nwords];
    let mut any_bits = vec![0u64; nwords];
    for s in 0..ns {
        let sb = &mut stream_bits[s * nwords..(s + 1) * nwords];
        // SAFETY: valid pointers.
        unsafe {
            sift_preagg_cond_eval_batch(
                &b.streams[s].pred,
                cols,
                dicts,
                nrows,
                selected,
                sb.as_mut_ptr(),
            );
        }
        for (a, &v) in any_bits.iter_mut().zip(sb.iter()) {
            *a |= v;
        }
    }
    let mut match_rows = Vec::new();
    for (wi, &w) in any_bits.iter().enumerate() {
        let mut cur = w;
        while cur != 0 {
            let bit = cur.trailing_zeros() as usize;
            let r = (wi << 6) + bit;
            if r < nu {
                match_rows.push(r);
            }
            cur &= cur - 1;
        }
    }
    if match_rows.is_empty() {
        return;
    }

    let nc_total = ncubes.max(0) as usize;
    for k in 0..nc_total {
        // SAFETY: `k < ncubes`.
        let cd = unsafe { &*cubes.add(k) };
        // SAFETY: `k < ncubes`.
        let nc = unsafe { *gran_ncells.add(k) } as usize;
        // SAFETY: `k < ncubes`.
        let gcells = unsafe { *gran_cells.add(k) };
        if nc == 0 || gcells.is_null() {
            continue;
        }
        let csize = cd.cell_size() as usize;
        let ndims = usize::from(cd.ndims);
        let ht_cap = (nc * 2).next_power_of_two().max(16);
        let ht_mask = ht_cap - 1;
        let mut ht = vec![u32::MAX; ht_cap];
        for c in 0..nc {
            // SAFETY: `c < nc` lies within `gcells`.
            let grp = unsafe {
                &*gcells
                    .cast::<u8>()
                    .add(c * csize)
                    .cast::<SiftPreaggGroupHdr>()
            };
            let mut slot = (cell_key_hash(grp.dim_null_mask, &grp.keys, ndims) as usize) & ht_mask;
            while ht[slot] != u32::MAX {
                slot = (slot + 1) & ht_mask;
            }
            ht[slot] = c as u32;
        }
        let mut acc = vec![SiftPreaggCondEntry::default(); nc * ns];
        for &r in &match_rows {
            let mut nullmask = 0u16;
            let mut keys = [0i64; SIFT_PREAGG_MAX_DIMS];
            for (d, kslot) in keys.iter_mut().enumerate().take(ndims) {
                // SAFETY: `cd.dim_leaf[d]` is a valid leaf index in `cols`.
                let col = unsafe { &*cols.add(usize::from(cd.dim_leaf[d])) };
                // SAFETY: `r < nrows`.
                if let Some(v) = unsafe { row_dim_key(col, cd.dim_kind[d], r) } {
                    *kslot = v;
                } else {
                    nullmask |= 1u16 << d;
                }
            }
            let mut slot = (cell_key_hash(nullmask, &keys, ndims) as usize) & ht_mask;
            let mut cell_idx = None;
            while ht[slot] != u32::MAX {
                let cand = ht[slot] as usize;
                // SAFETY: `cand < nc` lies within `gcells`.
                let grp = unsafe {
                    &*gcells
                        .cast::<u8>()
                        .add(cand * csize)
                        .cast::<SiftPreaggGroupHdr>()
                };
                if grp.dim_null_mask == nullmask && grp.keys[..ndims] == keys[..ndims] {
                    cell_idx = Some(cand);
                    break;
                }
                slot = (slot + 1) & ht_mask;
            }
            let Some(ci) = cell_idx else {
                continue;
            };
            let wi = r >> 6;
            let mask = 1u64 << (r & 63);
            for s in 0..ns {
                if (stream_bits[s * nwords + wi] & mask) != 0 {
                    // SAFETY: valid pointers.
                    unsafe {
                        cond_entry_add_row(&mut acc[ci * ns + s], &b.streams[s], cols, r);
                    }
                }
            }
        }
        for c in 0..nc {
            for s in 0..ns {
                let mut e = acc[c * ns + s];
                if e.row_count > 0 {
                    e.cube_idx = k as u16;
                    e.stream_idx = s as u16;
                    e.granule = g;
                    e.cell_idx = c as u32;
                    // SAFETY: `b` is valid.
                    unsafe { cond_build_push(b, e) };
                }
            }
        }
    }
}

/// Finalizes, sorts/merges duplicate entries, and serializes `SEC_PREAGG_COND_STREAMS`.
///
/// # Safety
/// `cb` null or valid; `len_out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cond_build_finish(
    cb: *mut SiftPreaggCondBuild,
    len_out: *mut u64,
) -> *mut c_void {
    // SAFETY: `len_out` is writable.
    unsafe { *len_out = 0 };
    if cb.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `cb` is valid and mutable.
    let b = unsafe { &mut *cb };
    if b.nstreams == 0 {
        return ptr::null_mut();
    }
    if b.nentries > 1 && !b.entries.is_null() {
        // SAFETY: `b.entries` holds `b.nentries` entries.
        let es = unsafe { slice::from_raw_parts_mut(b.entries, b.nentries as usize) };
        es.sort_by(cmp_cond_entry);
        let mut out_n = 0usize;
        for i in 0..es.len() {
            if out_n > 0 && cmp_cond_entry(&es[out_n - 1], &es[i]) == Ordering::Equal {
                let sidx = usize::from(es[i].stream_idx);
                let src = es[i];
                cond_entry_merge(&mut es[out_n - 1], &src, &b.streams[sidx]);
            } else {
                es[out_n] = es[i];
                out_n += 1;
            }
        }
        b.nentries = out_n as u32;
    }
    let hdr = SiftPreaggCondSecHdr {
        magic: SIFT_PAG_COND_MAGIC,
        version: SIFT_PAG_COND_VERSION,
        ncubes: b.ncubes,
        nstreams: b.nstreams,
        pad0: 0,
        ngranules: b.ngranules,
        nentries: b.nentries,
        flags: 0,
    };
    let sbytes = usize::from(b.nstreams) * size_of::<SiftPreaggCondStreamDesc>();
    let ebytes = (b.nentries as usize) * size_of::<SiftPreaggCondEntry>();
    let total = size_of::<SiftPreaggCondSecHdr>() + sbytes + ebytes;
    // SAFETY: active PG memory context.
    let buf = unsafe { host_alloc_bytes(total, false) };
    if buf.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `buf` holds `total` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(
            (&raw const hdr).cast::<u8>(),
            buf,
            size_of::<SiftPreaggCondSecHdr>(),
        );
        let mut off = size_of::<SiftPreaggCondSecHdr>();
        ptr::copy_nonoverlapping(b.streams.as_ptr().cast::<u8>(), buf.add(off), sbytes);
        off += sbytes;
        if ebytes > 0 && !b.entries.is_null() {
            ptr::copy_nonoverlapping(b.entries.cast::<u8>(), buf.add(off), ebytes);
        }
        *len_out = total as u64;
    }
    buf.cast::<c_void>()
}

/// Finds the stream index matching `(pred, meas_leaf, is_count_star)`, or -1 if absent.
///
/// # Safety
/// `streams` must hold `nstreams` entries; `pred` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cond_find_stream(
    streams: *const SiftPreaggCondStreamDesc,
    nstreams: c_int,
    pred: *const SiftPreaggCondPred,
    meas_leaf: c_int,
    is_count_star: bool,
) -> c_int {
    let want_leaf = if is_count_star {
        SIFT_PREAGG_COND_COUNT_STAR
    } else {
        meas_leaf as u16
    };
    let ns = nstreams.max(0) as usize;
    if ns == 0 || streams.is_null() || pred.is_null() {
        return -1;
    }
    // SAFETY: `streams` holds `ns` readable entries.
    let sslice = unsafe { slice::from_raw_parts(streams, ns) };
    for (s, sd) in sslice.iter().enumerate() {
        // SAFETY: `&sd.pred` and `pred` are valid.
        if sd.meas_leaf == want_leaf && unsafe { sift_preagg_cond_pred_equal(&sd.pred, pred) } {
            return s as c_int;
        }
    }
    -1
}

/// Binary-searches `cp->entries` for `(cube_idx, granule, cell_idx, stream_idx)`.
///
/// # Safety
/// `cp` may be null or a valid `SiftPreaggCondPart`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cond_lookup(
    cp: *const SiftPreaggCondPart,
    cube_idx: u16,
    granule: u32,
    cell_idx: u32,
    stream_idx: u16,
) -> *const SiftPreaggCondEntry {
    // SAFETY: `cp` is null or valid.
    let Some(part) = (unsafe { cp.as_ref() }) else {
        return ptr::null();
    };
    if part.hdr.nentries == 0 || part.entries.is_null() {
        return ptr::null();
    }
    let key = SiftPreaggCondEntry {
        cube_idx,
        stream_idx,
        granule,
        cell_idx,
        ..SiftPreaggCondEntry::default()
    };
    // SAFETY: `part.entries` holds `part.hdr.nentries` sorted entries.
    let entries = unsafe { slice::from_raw_parts(part.entries, part.hdr.nentries as usize) };
    match entries.binary_search_by(|e| cmp_cond_entry(e, &key)) {
        // SAFETY: `idx < entries.len()`.
        Ok(idx) => unsafe { part.entries.add(idx) },
        Err(_) => ptr::null(),
    }
}
