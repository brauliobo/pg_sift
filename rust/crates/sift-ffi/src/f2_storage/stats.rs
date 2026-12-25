//! C-ABI FFI exports for `SEC_COL_STATS` (`src/col/f2/stats.h`),
//! replacing `src/col/f2/stats.c`.

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use crate::f2_storage::mstats::{
    SiftMStatsC, SiftMStatsNdv, sift_mstats_col_ndv, sift_mstats_ndv_estimate,
    sift_mstats_ndv_merge, sift_mstats_open,
};
use crate::f2_storage::{host_palloc, host_pfree};

pub const SIFT_COL_STATS_MAGIC: u32 = 0x4154_5343; // "CSTA"
pub const SIFT_COL_STATS_VERSION: u16 = 1;
pub const SIFT_COLSTATS_HAS_NULLS: u32 = 1;

pub const SIFT_COLSTAT_ALL_NULL: u16 = 1 << 0;
pub const SIFT_COLSTAT_NDV_EXACT: u16 = 1 << 1;

pub const SIFT_NDV_REGISTERS: usize = 1024;
const ENC_TRACK: usize = 16;

/// C-ABI mirror of `SiftColStatsHdr` in `src/col/f2/stats.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColStatsHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
    pub ngranules: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftPartColStat` in `src/col/f2/stats.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPartColStat {
    pub total_bytes: u64,
    pub est_ndv: u32,
    pub dominant_enc: u16,
    pub flags: u16,
    pub chunks: [u32; 5],
    pub pad: u32,
}

/// C-ABI mirror of `SiftColStats` in `src/col/f2/stats.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColStatsC {
    pub hdr: *const SiftColStatsHdr,
    pub recs: *const u8,
    pub nulls: *const u8,
}

/// C-ABI mirror of `SiftNdvSketch` in `src/col/f2/stats.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftNdvSketch {
    pub reg: [u8; SIFT_NDV_REGISTERS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct EncBytes {
    enc: u16,
    bytes: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct ColAcc {
    rows: u64,
    nulls: u64,
    bytes: u64,
    exact_ndv: u32,
    chunks: [u32; 5],
    exact: bool,
    enc: [EncBytes; ENC_TRACK],
    nenc: i32,
    ndv: SiftNdvSketch,
}

/// Host-context-allocated builder backing opaque `SiftColStatsBuilder`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftColStatsBuilder {
    ncols: u16,
    col: *mut ColAcc,
}

#[inline]
const fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline]
fn ndv_add_hash(s: &mut SiftNdvSketch, h: u64) {
    let idx = (h >> 54) as usize;
    let rank = (((h << 10) | (1u64 << 9)).leading_zeros() + 1) as u8;
    if rank > s.reg[idx] {
        s.reg[idx] = rank;
    }
}

fn ndv_estimate(s: &SiftNdvSketch) -> u64 {
    let m = SIFT_NDV_REGISTERS as f64;
    let mut sum = 0.0f64;
    let mut zeros = 0i32;
    for &r in &s.reg {
        // `ldexp(1.0, -r) == 2.0^(-r)`
        sum += f64::from_bits(((1023i64 - i64::from(r)) as u64) << 52);
        if r == 0 {
            zeros += 1;
        }
    }
    let mut e = (0.7213 / (1.0 + 1.079 / m)) * m * m / sum;
    if e <= 2.5 * m && zeros > 0 {
        e = m * (m / f64::from(zeros)).ln();
    }
    (e + 0.5) as u64
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_col_stats_size(ncols: u16, with_nulls: bool) -> u64 {
    let nc = u64::from(ncols);
    (core::mem::size_of::<SiftColStatsHdr>() as u64)
        + nc * (core::mem::size_of::<SiftPartColStat>() as u64)
        + if with_nulls { nc * 8 } else { 0 }
}

/// # Safety
/// `blob` must be readable for `len` bytes; `cs` must be valid writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats_open(
    blob: *const c_void,
    len: u64,
    ncols: u16,
    ngranules: u32,
    cs: *mut SiftColStatsC,
) -> *const c_char {
    if blob.is_null() || (len as usize) < core::mem::size_of::<SiftColStatsHdr>() {
        return c"the column statistics are shorter than their header".as_ptr();
    }
    // SAFETY: `blob` has at least `size_of::<SiftColStatsHdr>()` readable bytes.
    let hdr = unsafe { ptr::read_unaligned(blob.cast::<SiftColStatsHdr>()) };
    if hdr.magic != SIFT_COL_STATS_MAGIC || hdr.version != SIFT_COL_STATS_VERSION {
        return c"the column statistics have another magic or version".as_ptr();
    }
    if (hdr.flags & !SIFT_COLSTATS_HAS_NULLS) != 0 {
        return c"the column statistics have flags this build does not know".as_ptr();
    }
    if hdr.ncols != ncols || hdr.ngranules != ngranules {
        return c"the column statistics are of another schema or part than the one read".as_ptr();
    }
    let has_nulls = (hdr.flags & SIFT_COLSTATS_HAS_NULLS) != 0;
    if len != sift_col_stats_size(hdr.ncols, has_nulls) {
        return c"the column statistics are not the size their header says".as_ptr();
    }
    if !cs.is_null() {
        let base = blob.cast::<u8>();
        // SAFETY: `len` matches `sift_col_stats_size`, so pointers lie within `blob`.
        unsafe {
            let recs = base.add(core::mem::size_of::<SiftColStatsHdr>());
            let nulls = if has_nulls {
                recs.add(usize::from(ncols) * core::mem::size_of::<SiftPartColStat>())
            } else {
                ptr::null()
            };
            ptr::write(
                cs,
                SiftColStatsC {
                    hdr: blob.cast::<SiftColStatsHdr>(),
                    recs,
                    nulls,
                },
            );
        }
    }
    ptr::null()
}

/// # Safety
/// `cs` must point to a valid opened `SiftColStatsC`; `0 <= c < ncols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats_get(cs: *const SiftColStatsC, c: i32) -> SiftPartColStat {
    if cs.is_null() || c < 0 {
        return SiftPartColStat::default();
    }
    // SAFETY: `cs.recs` holds `ncols` records.
    unsafe {
        let p = (*cs)
            .recs
            .add((c as usize) * core::mem::size_of::<SiftPartColStat>());
        ptr::read_unaligned(p.cast::<SiftPartColStat>())
    }
}

/// # Safety
/// `cs` must point to a valid opened `SiftColStatsC`; `0 <= c < ncols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats_nulls(cs: *const SiftColStatsC, c: i32) -> u64 {
    if cs.is_null() || c < 0 {
        return 0;
    }
    // SAFETY: `cs` is valid and `nulls` (when non-null) holds `ncols` u64s.
    unsafe {
        let nulls = (*cs).nulls;
        if nulls.is_null() {
            0
        } else {
            ptr::read_unaligned(nulls.add((c as usize) * 8).cast::<u64>())
        }
    }
}

/// # Safety
/// `s` must point to a valid `SiftNdvSketch`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ndv_add_i64(s: *mut SiftNdvSketch, v: i64) {
    if s.is_null() {
        return;
    }
    // SAFETY: `s` is valid writable `SiftNdvSketch`.
    ndv_add_hash(unsafe { &mut *s }, mix64(v as u64));
}

/// # Safety
/// `s` must be valid; `p` must be readable for `len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ndv_add_bytes(s: *mut SiftNdvSketch, p: *const c_void, len: u32) {
    if s.is_null() || (len > 0 && p.is_null()) {
        return;
    }
    let bytes = if len == 0 {
        &[][..]
    } else {
        // SAFETY: `p` is readable for `len` bytes.
        unsafe { slice::from_raw_parts(p.cast::<u8>(), len as usize) }
    };
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    // SAFETY: `s` is valid writable `SiftNdvSketch`.
    ndv_add_hash(unsafe { &mut *s }, mix64(h ^ u64::from(len)));
}

/// # Safety
/// Allocates `SiftColStatsBuilder` in `CurrentMemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats_begin(ncols: u16) -> *mut SiftColStatsBuilder {
    // SAFETY: allocates zeroed builder and column array in `CurrentMemoryContext`.
    unsafe {
        let b = host_palloc(core::mem::size_of::<SiftColStatsBuilder>(), true)
            .cast::<SiftColStatsBuilder>();
        if b.is_null() {
            return ptr::null_mut();
        }
        let count = usize::from(ncols).max(1);
        let col = host_palloc(count * core::mem::size_of::<ColAcc>(), true).cast::<ColAcc>();
        if col.is_null() {
            host_pfree(b.cast());
            return ptr::null_mut();
        }
        (*b).ncols = ncols;
        (*b).col = col;
        b
    }
}

/// # Safety
/// `b` must be valid and `0 <= c < b.ncols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats_ndv(
    b: *mut SiftColStatsBuilder,
    c: i32,
) -> *mut SiftNdvSketch {
    if b.is_null() || c < 0 {
        return ptr::null_mut();
    }
    // SAFETY: `c < b.ncols` and `b.col` holds `ncols` entries.
    unsafe { ptr::addr_of_mut!((*(*b).col.add(c as usize)).ndv) }
}

/// # Safety
/// `b` must be valid and `0 <= c < b.ncols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats_set_ndv_exact(
    b: *mut SiftColStatsBuilder,
    c: i32,
    ndv: u32,
) {
    if b.is_null() || c < 0 {
        return;
    }
    // SAFETY: `c < b.ncols`.
    unsafe {
        let a = &mut *(*b).col.add(c as usize);
        a.exact = true;
        a.exact_ndv = ndv;
    }
}

fn enc_add(a: &mut ColAcc, enc: u16, bytes: u32) {
    let n = a.nenc as usize;
    let mut light = 0usize;
    for i in 0..n {
        if a.enc[i].enc == enc {
            a.enc[i].bytes += u64::from(bytes);
            return;
        }
        if a.enc[i].bytes < a.enc[light].bytes {
            light = i;
        }
    }
    if n < ENC_TRACK {
        a.enc[n] = EncBytes {
            enc,
            bytes: u64::from(bytes),
        };
        a.nenc += 1;
    } else {
        a.enc[light] = EncBytes {
            enc,
            bytes: a.enc[light].bytes + u64::from(bytes),
        };
    }
}

/// # Safety
/// `b` must be valid and `0 <= c < b.ncols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats_granule(
    b: *mut SiftColStatsBuilder,
    c: i32,
    nrows: u32,
    nnull: u32,
    chunk_bytes: u32,
    enc: u16,
    codec_class: u8,
) {
    if b.is_null() || c < 0 {
        return;
    }
    // SAFETY: `c < b.ncols`.
    let a = unsafe { &mut *(*b).col.add(c as usize) };
    a.rows += u64::from(nrows);
    a.nulls += u64::from(nnull);
    a.bytes += u64::from(chunk_bytes);
    if codec_class < 5 {
        a.chunks[usize::from(codec_class)] += 1;
    }
    enc_add(a, enc, chunk_bytes);
}

/// # Safety
/// `b` must be a valid builder (consumed and freed); `len` must be valid writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats_finish(
    b: *mut SiftColStatsBuilder,
    ngranules: u32,
    len: *mut u64,
) -> *mut c_void {
    if b.is_null() {
        if !len.is_null() {
            // SAFETY: `len` is valid writable u64.
            unsafe { *len = 0 };
        }
        return ptr::null_mut();
    }
    // SAFETY: `b` and `b.col` are valid and owned by this call.
    unsafe {
        let ncols = (*b).ncols;
        let cols = if ncols == 0 {
            &[][..]
        } else {
            slice::from_raw_parts((*b).col, usize::from(ncols))
        };
        let has_nulls = cols.iter().any(|a| a.nulls > 0);
        let hdr = SiftColStatsHdr {
            magic: SIFT_COL_STATS_MAGIC,
            version: SIFT_COL_STATS_VERSION,
            ncols,
            ngranules,
            flags: if has_nulls {
                SIFT_COLSTATS_HAS_NULLS
            } else {
                0
            },
        };
        let size = sift_col_stats_size(ncols, has_nulls);
        let out = host_palloc(size as usize, true);
        if !out.is_null() {
            ptr::write_unaligned(out.cast::<SiftColStatsHdr>(), hdr);
            let recs = out.add(core::mem::size_of::<SiftColStatsHdr>());
            let nulls = recs.add(usize::from(ncols) * core::mem::size_of::<SiftPartColStat>());
            for (c, a) in cols.iter().enumerate() {
                let nonnull = a.rows - a.nulls;
                let ndv = if a.exact {
                    u64::from(a.exact_ndv)
                } else {
                    ndv_estimate(&a.ndv)
                };
                let mut best = 0usize;
                for i in 1..(a.nenc as usize) {
                    if a.enc[i].bytes > a.enc[best].bytes {
                        best = i;
                    }
                }
                let dominant_enc = if a.nenc > 0 { a.enc[best].enc } else { 0 };
                let est_ndv = ndv
                    .max(if nonnull > 0 { 1 } else { 0 })
                    .min(nonnull.min(u64::from(u32::MAX))) as u32;
                let flags = (if a.rows > 0 && a.nulls == a.rows {
                    SIFT_COLSTAT_ALL_NULL
                } else {
                    0
                }) | if a.exact { SIFT_COLSTAT_NDV_EXACT } else { 0 };
                let st = SiftPartColStat {
                    total_bytes: a.bytes,
                    est_ndv,
                    dominant_enc,
                    flags,
                    chunks: a.chunks,
                    pad: 0,
                };
                ptr::write_unaligned(
                    recs.add(c * core::mem::size_of::<SiftPartColStat>())
                        .cast::<SiftPartColStat>(),
                    st,
                );
                if has_nulls {
                    ptr::write_unaligned(nulls.add(c * 8).cast::<u64>(), a.nulls);
                }
            }
            if !len.is_null() {
                *len = size;
            }
        }
        host_pfree((*b).col.cast());
        host_pfree(b.cast());
        out.cast()
    }
}

/// # Safety
/// `blobs` and `lens` must hold `n` valid entries; `mblobs`/`mlens` may be null or hold `n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats_merge_with_mstats(
    blobs: *const *const c_void,
    lens: *const u64,
    mblobs: *const *const c_void,
    mlens: *const u64,
    n: i32,
    len: *mut u64,
) -> *mut c_void {
    if n <= 0 || blobs.is_null() || lens.is_null() {
        return ptr::null_mut();
    }
    let count = n as usize;
    // SAFETY: `blobs[0]` and `lens[0]` exist since `n > 0`.
    let (b0, l0) = unsafe { (*blobs, *lens) };
    if b0.is_null() || (l0 as usize) < core::mem::size_of::<SiftColStatsHdr>() {
        return ptr::null_mut();
    }
    // SAFETY: `b0` has at least `size_of::<SiftColStatsHdr>()` bytes.
    let first = unsafe { ptr::read_unaligned(b0.cast::<SiftColStatsHdr>()) };
    let ncols = first.ncols;
    let nc = usize::from(ncols);

    let mut merged_ndv: Option<(Vec<SiftMStatsNdv>, Vec<bool>)> = None;
    if !mblobs.is_null() && !mlens.is_null() {
        let mut ms = vec![SiftMStatsC::zeroed(); count];
        let mut all_ms = true;
        for (i, slot) in ms.iter_mut().enumerate() {
            // SAFETY: `mblobs` and `mlens` hold `count` entries.
            let (mb, ml) = unsafe { (*mblobs.add(i), *mlens.add(i)) };
            // SAFETY: `sift_mstats_open` validates `mb` for `ml` bytes.
            if mb.is_null() || !unsafe { sift_mstats_open(mb, ml, ncols, 0, slot) }.is_null() {
                all_ms = false;
                break;
            }
        }
        if all_ms {
            let mut mndv = vec![SiftMStatsNdv::zeroed(); nc.max(1)];
            let mut has = vec![false; nc.max(1)];
            for msi in &ms {
                for c in 0..nc {
                    let mut s = SiftMStatsNdv::zeroed();
                    // SAFETY: `msi` passed `sift_mstats_open`.
                    if unsafe { sift_mstats_col_ndv(msi, c as i32, &mut s) } {
                        // SAFETY: valid `SiftMStatsNdv` references.
                        unsafe { sift_mstats_ndv_merge(&mut mndv[c], &s) };
                        has[c] = true;
                    }
                }
            }
            merged_ndv = Some((mndv, has));
        }
    }

    let mut acc_recs = vec![SiftPartColStat::default(); nc];
    let mut acc_nulls = vec![0u64; nc];
    let mut ng = 0u32;

    for i in 0..count {
        // SAFETY: `blobs` and `lens` hold `count` entries.
        let (bi, li) = unsafe { (*blobs.add(i), *lens.add(i)) };
        if bi.is_null() || (li as usize) < core::mem::size_of::<SiftColStatsHdr>() {
            return ptr::null_mut();
        }
        // SAFETY: `bi` has at least header bytes.
        let hdr = unsafe { ptr::read_unaligned(bi.cast::<SiftColStatsHdr>()) };
        let mut cs = core::mem::MaybeUninit::<SiftColStatsC>::uninit();
        // SAFETY: opens `bi` and validates length and schema.
        if !unsafe { sift_col_stats_open(bi, li, ncols, hdr.ngranules, cs.as_mut_ptr()) }.is_null()
        {
            return ptr::null_mut();
        }
        // SAFETY: `sift_col_stats_open` returned null (success).
        let cs_ref = unsafe { cs.assume_init() };
        ng = ng.wrapping_add(hdr.ngranules);
        for c in 0..nc {
            // SAFETY: `cs_ref` is valid and `c < ncols`.
            let st = unsafe { sift_col_stats_get(&cs_ref, c as i32) };
            // SAFETY: `cs_ref` is valid and `c < ncols`.
            let nl = unsafe { sift_col_stats_nulls(&cs_ref, c as i32) };
            let acc = &mut acc_recs[c];
            if i == 0 || st.total_bytes > acc.total_bytes {
                acc.dominant_enc = st.dominant_enc;
            }
            acc.flags = if i == 0 {
                st.flags & SIFT_COLSTAT_ALL_NULL
            } else {
                acc.flags & st.flags & SIFT_COLSTAT_ALL_NULL
            };
            acc.total_bytes += st.total_bytes;
            acc.est_ndv = acc.est_ndv.max(st.est_ndv);
            for k in 0..5 {
                acc.chunks[k] += st.chunks[k];
            }
            acc_nulls[c] += nl;
        }
    }

    if let Some((mndv, has)) = merged_ndv {
        for c in 0..nc {
            if !has[c] {
                continue;
            }
            // SAFETY: `mndv[c]` is valid.
            let est = unsafe { sift_mstats_ndv_estimate(&mndv[c]) };
            if est > 0 {
                acc_recs[c].est_ndv = est
                    .max(u64::from(acc_recs[c].est_ndv))
                    .min(u64::from(u32::MAX)) as u32;
            }
        }
    }

    let size = sift_col_stats_size(ncols, true);
    // SAFETY: allocates output buffer in `CurrentMemoryContext`.
    let out = unsafe { host_palloc(size as usize, true) };
    if out.is_null() {
        return ptr::null_mut();
    }
    let out_hdr = SiftColStatsHdr {
        magic: SIFT_COL_STATS_MAGIC,
        version: SIFT_COL_STATS_VERSION,
        ncols,
        ngranules: ng,
        flags: SIFT_COLSTATS_HAS_NULLS,
    };
    // SAFETY: `out` has `size` writable bytes.
    unsafe {
        ptr::write_unaligned(out.cast::<SiftColStatsHdr>(), out_hdr);
        let recs = out.add(core::mem::size_of::<SiftColStatsHdr>());
        let nulls = recs.add(nc * core::mem::size_of::<SiftPartColStat>());
        for c in 0..nc {
            ptr::write_unaligned(
                recs.add(c * core::mem::size_of::<SiftPartColStat>())
                    .cast::<SiftPartColStat>(),
                acc_recs[c],
            );
            ptr::write_unaligned(nulls.add(c * 8).cast::<u64>(), acc_nulls[c]);
        }
        if !len.is_null() {
            *len = size;
        }
    }
    out.cast()
}

#[inline]
fn clamp_pass(p: f64) -> f64 {
    p.clamp(0.001, 0.99)
}

/// # Safety
/// `st` must point to a valid `SiftPartColStat`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats_pass_prior(
    st: *const SiftPartColStat,
    nrows: u64,
    nnull: u64,
    shape: i32,
    nvals: i32,
) -> f64 {
    if st.is_null() {
        return 0.5;
    }
    // SAFETY: caller guarantees valid `st`.
    let s = unsafe { &*st };
    let null_frac = if nrows > 0 {
        (nnull as f64) / (nrows as f64)
    } else {
        0.0
    };
    let ndv = f64::from(s.est_ndv).max(1.0);
    if (s.flags & SIFT_COLSTAT_ALL_NULL) != 0 {
        return if shape == 2 { 0.99 } else { 0.001 };
    }
    match shape {
        0 => clamp_pass(f64::from(nvals.max(1)) / ndv * (1.0 - null_frac)),
        1 => clamp_pass((1.0 / 3.0) * (1.0 - null_frac)),
        2 => clamp_pass(null_frac),
        3 => clamp_pass(1.0 - null_frac),
        4 => clamp_pass(0.1 * (1.0 - null_frac)),
        _ => 0.5,
    }
}

/// # Safety
/// `st` must point to a valid `SiftPartColStat`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats_bytes_per_row(
    st: *const SiftPartColStat,
    nrows: u64,
) -> f64 {
    if st.is_null() || nrows == 0 {
        return 0.0;
    }
    // SAFETY: caller guarantees valid `st`.
    let s = unsafe { &*st };
    (s.total_bytes as f64) / (nrows as f64)
}
