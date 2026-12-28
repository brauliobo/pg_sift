use crate::f2::storage::common::{host_palloc, host_pfree};
#[cfg(feature = "host-pg")]
use crate::f2::storage::meta::mstats::{
    SiftMStatsC, SiftMStatsNdv, sift_mstats_col_ndv, sift_mstats_ndv_estimate,
    sift_mstats_ndv_merge, sift_mstats_open,
};
use core::ffi::{c_char, c_void};
use core::{ptr, slice};
use sift_abi::col::{
    SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT,
    SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
    SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL, SIFT_COL_CMP_PREFIX,
    SIFT_COL_CMP_SUFFIX,
};
pub const SIFT_COL_STATS_MAGIC: u32 = 0x4154_5343; // "CSTA"
pub const SIFT_COL_STATS_VERSION: u16 = 1;
pub const SIFT_COLSTATS_HAS_NULLS: u32 = 1;
pub const SIFT_COLSTAT_ALL_NULL: u16 = 1 << 0;
pub const SIFT_COLSTAT_NDV_EXACT: u16 = 1 << 1;
pub const SIFT_NDV_REGISTERS: usize = 1024;
const ENC_TRACK: usize = 16;
/// C-ABI mirror of `SiftColStatsHdr` in `src/col/f2/portable.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColStatsHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
    pub ngranules: u32,
    pub flags: u32,
}
/// C-ABI mirror of `SiftPartColStat` in `src/col/f2/portable.h` (40 bytes).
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
/// C-ABI mirror of `SiftColStats` in `src/col/f2/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColStatsC {
    pub hdr: *const SiftColStatsHdr,
    pub recs: *const u8,
    pub nulls: *const u8,
}
sift_pg_base::from_zeros!(SiftColStatsC);
/// C-ABI mirror of `SiftNdvSketch` in `src/col/f2/portable.h`.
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
#[repr(C)]
#[derive(Debug)]
pub struct SiftColStatsBuilder {
    ncols: u16,
    col: *mut ColAcc,
}
use crate::f2::storage::meta::mstats::mix64;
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
    let (mut sum, mut zeros) = (0.0f64, 0i32);
    for &r in &s.reg {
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
pub extern "C" fn sift_col_stats_size(ncols: u16, with_nulls: bool) -> u64 {
    let nc = u64::from(ncols);
    (core::mem::size_of::<SiftColStatsHdr>() as u64)
        + nc * (core::mem::size_of::<SiftPartColStat>() as u64)
        + if with_nulls { nc * 8 } else { 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats_open(
    blob: *const c_void,
    len: u64,
    ncols: u16,
    ngranules: u32,
    cs: *mut SiftColStatsC,
) -> *const c_char {
    unsafe {
        if blob.is_null() || (len as usize) < core::mem::size_of::<SiftColStatsHdr>() {
            return c"the column statistics are shorter than their header".as_ptr();
        }
        let hdr = ptr::read_unaligned(blob.cast::<SiftColStatsHdr>());
        if hdr.magic != SIFT_COL_STATS_MAGIC || hdr.version != SIFT_COL_STATS_VERSION {
            return c"the column statistics have another magic or version".as_ptr();
        }
        if (hdr.flags & !SIFT_COLSTATS_HAS_NULLS) != 0 {
            return c"the column statistics have flags this build does not know".as_ptr();
        }
        if hdr.ncols != ncols || hdr.ngranules != ngranules {
            return c"the column statistics are of another schema or part than the one read"
                .as_ptr();
        }
        let has_nulls = (hdr.flags & SIFT_COLSTATS_HAS_NULLS) != 0;
        if len != sift_col_stats_size(hdr.ncols, has_nulls) {
            return c"the column statistics are not the size their header says".as_ptr();
        }
        if !cs.is_null() {
            let base = blob.cast::<u8>();
            {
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
}
pub unsafe fn sift_col_stats_get(cs: &SiftColStatsC, c: i32) -> SiftPartColStat {
    if c < 0 {
        return SiftPartColStat::default();
    }
    unsafe {
        let p = (*cs)
            .recs
            .add((c as usize) * core::mem::size_of::<SiftPartColStat>());
        ptr::read_unaligned(p.cast::<SiftPartColStat>())
    }
}
pub unsafe fn sift_col_stats_nulls(cs: &SiftColStatsC, c: i32) -> u64 {
    if c < 0 {
        return 0;
    }
    unsafe {
        let nulls = cs.nulls;
        if nulls.is_null() {
            0
        } else {
            ptr::read_unaligned(nulls.add((c as usize) * 8).cast::<u64>())
        }
    }
}
pub unsafe fn sift_ndv_add_i64(s: *mut SiftNdvSketch, v: i64) {
    if s.is_null() {
        return;
    }
    ndv_add_hash(unsafe { &mut *s }, mix64(v as u64));
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_ndv_add_bytes(s: *mut SiftNdvSketch, p: *const c_void, len: u32) {
    unsafe {
        if s.is_null() || (len > 0 && p.is_null()) {
            return;
        }
        let bytes = if len == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(p.cast::<u8>(), len as usize)
        };
        let mut h = 0xCBF2_9CE4_8422_2325u64;
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
        }
        ndv_add_hash(&mut *s, mix64(h ^ u64::from(len)));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats_begin(ncols: u16) -> *mut SiftColStatsBuilder {
    unsafe {
        let b = host_palloc(core::mem::size_of::<SiftColStatsBuilder>(), true)
            .cast::<SiftColStatsBuilder>();
        if b.is_null() {
            return ptr::null_mut();
        }
        let count = usize::from(ncols).max(1);
        let col = host_palloc(count * core::mem::size_of::<ColAcc>(), true).cast::<ColAcc>();
        if col.is_null() {
            host_pfree(b);
            return ptr::null_mut();
        }
        (*b).ncols = ncols;
        (*b).col = col;
        b
    }
}
pub unsafe fn sift_col_stats_ndv(b: *mut SiftColStatsBuilder, c: i32) -> *mut SiftNdvSketch {
    if b.is_null() || c < 0 {
        return ptr::null_mut();
    }
    unsafe { ptr::addr_of_mut!((*(*b).col.add(c as usize)).ndv) }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_col_stats_set_ndv_exact(b: *mut SiftColStatsBuilder, c: i32, ndv: u32) {
    if b.is_null() || c < 0 {
        return;
    }
    unsafe {
        let a = &mut *(*b).col.add(c as usize);
        a.exact = true;
        a.exact_ndv = ndv;
    }
}
fn enc_add(a: &mut ColAcc, enc: u16, bytes: u32) {
    let (n, mut light) = (a.nenc as usize, 0usize);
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
pub unsafe fn sift_col_stats_granule(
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
    let a = unsafe { &mut *(*b).col.add(c as usize) };
    a.rows += u64::from(nrows);
    a.nulls += u64::from(nnull);
    a.bytes += u64::from(chunk_bytes);
    if codec_class < 5 {
        a.chunks[usize::from(codec_class)] += 1;
    }
    enc_add(a, enc, chunk_bytes);
}
pub unsafe fn sift_col_stats_finish(
    b: *mut SiftColStatsBuilder,
    ngranules: u32,
    len: *mut u64,
) -> *mut c_void {
    unsafe {
        if b.is_null() {
            sift_pg_base::guard::write_opt(len, 0);
            return ptr::null_mut();
        }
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
            sift_pg_base::guard::write_opt(len, size);
        }
        host_pfree((*b).col);
        host_pfree(b);
        out.cast()
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_col_stats_merge_with_mstats(
    blobs: *const *const c_void,
    lens: *const u64,
    mblobs: *const *const c_void,
    mlens: *const u64,
    n: i32,
    len: &mut u64,
) -> *mut c_void {
    unsafe {
        if n <= 0 || blobs.is_null() || lens.is_null() {
            return ptr::null_mut();
        }
        let count = n as usize;
        let (b0, l0) = (*blobs, *lens);
        if b0.is_null() || (l0 as usize) < core::mem::size_of::<SiftColStatsHdr>() {
            return ptr::null_mut();
        }
        let first = ptr::read_unaligned(b0.cast::<SiftColStatsHdr>());
        let ncols = first.ncols;
        let nc = usize::from(ncols);
        let mut merged_ndv: Option<(Vec<SiftMStatsNdv>, Vec<bool>)> = None;
        if !mblobs.is_null() && !mlens.is_null() {
            let mut ms = vec![SiftMStatsC::zero(); count];
            let mut all_ms = true;
            for (i, slot) in ms.iter_mut().enumerate() {
                let (mb, ml) = (*mblobs.add(i), *mlens.add(i));
                if mb.is_null() || !sift_mstats_open(mb, ml, ncols, 0, slot).is_null() {
                    all_ms = false;
                    break;
                }
            }
            if all_ms {
                let mut mndv = vec![SiftMStatsNdv::default(); nc.max(1)];
                let mut has = vec![false; nc.max(1)];
                for msi in &ms {
                    for c in 0..nc {
                        let mut s = SiftMStatsNdv::default();
                        if sift_mstats_col_ndv(msi, c as i32, &mut s) {
                            sift_mstats_ndv_merge(&mut mndv[c], &s);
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
            let (bi, li) = (*blobs.add(i), *lens.add(i));
            if bi.is_null() || (li as usize) < core::mem::size_of::<SiftColStatsHdr>() {
                return ptr::null_mut();
            }
            let hdr = ptr::read_unaligned(bi.cast::<SiftColStatsHdr>());
            let mut cs = core::mem::MaybeUninit::<SiftColStatsC>::uninit();
            if !sift_col_stats_open(bi, li, ncols, hdr.ngranules, cs.as_mut_ptr()).is_null() {
                return ptr::null_mut();
            }
            let cs_ref = cs.assume_init();
            ng = ng.wrapping_add(hdr.ngranules);
            for c in 0..nc {
                let st = sift_col_stats_get(&cs_ref, c as i32);
                let nl = sift_col_stats_nulls(&cs_ref, c as i32);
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
                let est = sift_mstats_ndv_estimate(&mndv[c]);
                if est > 0 {
                    acc_recs[c].est_ndv = est
                        .max(u64::from(acc_recs[c].est_ndv))
                        .min(u64::from(u32::MAX)) as u32;
                }
            }
        }
        let size = sift_col_stats_size(ncols, true);
        let out = host_palloc(size as usize, true);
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
        *len = size;
        out.cast()
    }
}
#[inline]
fn clamp_pass(p: f64) -> f64 {
    p.clamp(0.001, 0.99)
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PredicateShape {
    Equality,
    Range,
    IsNull,
    NotNull,
    Substring,
    Other,
}
pub fn predicate_prior(op: i32) -> (PredicateShape, f64) {
    use PredicateShape::*;
    match op as u32 {
        SIFT_COL_CMP_EQ => (Equality, 0.1),
        SIFT_COL_CMP_IN => (Equality, 0.2),
        SIFT_COL_CMP_LT | SIFT_COL_CMP_LE | SIFT_COL_CMP_GT | SIFT_COL_CMP_GE => (Range, 0.5),
        SIFT_COL_CMP_PREFIX => (Range, 0.2),
        SIFT_COL_CMP_ISNULL => (IsNull, 0.5),
        SIFT_COL_CMP_NOTNULL => (NotNull, 0.5),
        SIFT_COL_CMP_CONTAINS | SIFT_COL_CMP_ICONTAINS | SIFT_COL_CMP_SUFFIX => (Substring, 0.2),
        SIFT_COL_CMP_NE | SIFT_COL_CMP_NOTIN => (Other, 0.9),
        _ => (Other, 0.5),
    }
}
pub fn sift_col_stats_pass_prior(
    s: &SiftPartColStat,
    nrows: u64,
    nnull: u64,
    shape: PredicateShape,
    nvals: i32,
) -> f64 {
    let null_frac = if nrows > 0 {
        (nnull as f64) / (nrows as f64)
    } else {
        0.0
    };
    let ndv = f64::from(s.est_ndv).max(1.0);
    if (s.flags & SIFT_COLSTAT_ALL_NULL) != 0 {
        return if shape == PredicateShape::IsNull {
            0.99
        } else {
            0.001
        };
    }
    match shape {
        PredicateShape::Equality => clamp_pass(f64::from(nvals.max(1)) / ndv * (1.0 - null_frac)),
        PredicateShape::Range => clamp_pass((1.0 / 3.0) * (1.0 - null_frac)),
        PredicateShape::IsNull => clamp_pass(null_frac),
        PredicateShape::NotNull => clamp_pass(1.0 - null_frac),
        PredicateShape::Substring => clamp_pass(0.1 * (1.0 - null_frac)),
        PredicateShape::Other => 0.5,
    }
}
pub fn sift_col_stats_bytes_per_row(s: &SiftPartColStat, nrows: u64) -> f64 {
    if nrows == 0 {
        return 0.0;
    }
    (s.total_bytes as f64) / (nrows as f64)
}
