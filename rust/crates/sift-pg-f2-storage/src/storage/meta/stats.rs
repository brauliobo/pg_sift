#[cfg(feature = "host-pg")]
use crate::f2::storage::meta::mstats::{
    SiftMStatsNdv, mstats_open, sift_mstats_col_ndv, sift_mstats_ndv_estimate, sift_mstats_ndv_merge,
};
use crate::host::HostBytes;
use crate::storage::common::host_pfree;
use core::ffi::CStr;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::bytes::{u16_at, u32_at};
use sift_abi::col::{
    SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_IN,
    SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL,
    SIFT_COL_CMP_PREFIX, SIFT_COL_CMP_SUFFIX,
};
pub use sift_f2_part::meta_stats_abi_types::{
    PredicateShape, SIFT_COL_STATS_MAGIC, SIFT_COL_STATS_VERSION, SIFT_COLSTAT_ALL_NULL, SIFT_COLSTAT_NDV_EXACT,
    SIFT_COLSTATS_HAS_NULLS, SIFT_NDV_REGISTERS, SiftColStatsHdr, SiftNdvSketch, SiftPartColStat,
};
use sift_pg_base::pg::mem::alloc_typed;
const ENC_TRACK: usize = 16;
/// C-ABI mirror of `SiftColStats` in `src/col/f2/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColStatsC {
    hdr: *const SiftColStatsHdr,
    recs: *const u8,
    nulls: *const u8,
}
sift_pg_base::from_zeros!(SiftColStatsC);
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
    crate::f2::storage::meta::mstats::hll_estimate(&s.reg)
}
pub extern "C" fn sift_col_stats_size(ncols: u16, with_nulls: bool) -> u64 {
    let nc = u64::from(ncols);
    (core::mem::size_of::<SiftColStatsHdr>() as u64)
        + nc * (core::mem::size_of::<SiftPartColStat>() as u64)
        + if with_nulls { nc * 8 } else { 0 }
}
fn decode_col_stats_hdr(bytes: &[u8]) -> Option<SiftColStatsHdr> {
    if bytes.len() < size_of::<SiftColStatsHdr>() {
        return None;
    }
    Some(SiftColStatsHdr {
        magic: u32_at(bytes, offset_of!(SiftColStatsHdr, magic)),
        version: u16_at(bytes, offset_of!(SiftColStatsHdr, version)),
        ncols: u16_at(bytes, offset_of!(SiftColStatsHdr, ncols)),
        ngranules: u32_at(bytes, offset_of!(SiftColStatsHdr, ngranules)),
        flags: u32_at(bytes, offset_of!(SiftColStatsHdr, flags)),
    })
}
#[inline]
fn put_bytes(dst: &mut [u8], off: usize, src: &[u8]) {
    dst[off..off + src.len()].copy_from_slice(src);
}
fn encode_col_stats_hdr(buf: &mut [u8], hdr: &SiftColStatsHdr) {
    put_bytes(buf, offset_of!(SiftColStatsHdr, magic), &hdr.magic.to_ne_bytes());
    put_bytes(buf, offset_of!(SiftColStatsHdr, version), &hdr.version.to_ne_bytes());
    put_bytes(buf, offset_of!(SiftColStatsHdr, ncols), &hdr.ncols.to_ne_bytes());
    put_bytes(buf, offset_of!(SiftColStatsHdr, ngranules), &hdr.ngranules.to_ne_bytes());
    put_bytes(buf, offset_of!(SiftColStatsHdr, flags), &hdr.flags.to_ne_bytes());
}
fn encode_col_stat(buf: &mut [u8], c: usize, ncols: usize, st: &SiftPartColStat, null_count: Option<u64>) {
    let recs_off = size_of::<SiftColStatsHdr>();
    let rec_sz = size_of::<SiftPartColStat>();
    let dst = &mut buf[recs_off + c * rec_sz..recs_off + (c + 1) * rec_sz];
    put_bytes(dst, offset_of!(SiftPartColStat, total_bytes), &st.total_bytes.to_ne_bytes());
    put_bytes(dst, offset_of!(SiftPartColStat, est_ndv), &st.est_ndv.to_ne_bytes());
    put_bytes(dst, offset_of!(SiftPartColStat, dominant_enc), &st.dominant_enc.to_ne_bytes());
    put_bytes(dst, offset_of!(SiftPartColStat, flags), &st.flags.to_ne_bytes());
    let chunks_off = offset_of!(SiftPartColStat, chunks);
    for (k, &ch) in st.chunks.iter().enumerate() {
        put_bytes(dst, chunks_off + k * 4, &ch.to_ne_bytes());
    }
    put_bytes(dst, offset_of!(SiftPartColStat, pad), &st.pad.to_ne_bytes());
    if let Some(nl) = null_count {
        let nulls_off = recs_off + ncols * rec_sz;
        put_bytes(buf, nulls_off + c * 8, &nl.to_ne_bytes());
    }
}
pub fn sift_col_stats_open(bytes: &[u8], ncols: u16, ngranules: u32) -> Result<SiftColStatsC, &'static CStr> {
    let Some(hdr) = decode_col_stats_hdr(bytes) else {
        return Err(c"the column statistics are shorter than their header");
    };
    if hdr.magic != SIFT_COL_STATS_MAGIC || hdr.version != SIFT_COL_STATS_VERSION {
        return Err(c"the column statistics have another magic or version");
    }
    if (hdr.flags & !SIFT_COLSTATS_HAS_NULLS) != 0 {
        return Err(c"the column statistics have flags this build does not know");
    }
    if hdr.ncols != ncols || hdr.ngranules != ngranules {
        return Err(c"the column statistics are of another schema or part than the one read");
    }
    let has_nulls = (hdr.flags & SIFT_COLSTATS_HAS_NULLS) != 0;
    if bytes.len() as u64 != sift_col_stats_size(hdr.ncols, has_nulls) {
        return Err(c"the column statistics are not the size their header says");
    }
    let recs_off = core::mem::size_of::<SiftColStatsHdr>();
    let nulls = if has_nulls {
        bytes[recs_off + usize::from(ncols) * core::mem::size_of::<SiftPartColStat>()..].as_ptr()
    } else {
        ptr::null()
    };
    Ok(SiftColStatsC { hdr: bytes.as_ptr().cast(), recs: bytes[recs_off..].as_ptr(), nulls })
}
pub fn sift_col_stats_get(cs: &SiftColStatsC, c: i32) -> SiftPartColStat {
    if c < 0 {
        return SiftPartColStat::default();
    }
    unsafe {
        let p = (*cs).recs.add((c as usize) * core::mem::size_of::<SiftPartColStat>());
        ptr::read_unaligned(p.cast::<SiftPartColStat>())
    }
}
pub fn sift_col_stats_nulls(cs: &SiftColStatsC, c: i32) -> u64 {
    if c < 0 {
        return 0;
    }
    unsafe {
        let nulls = cs.nulls;
        if nulls.is_null() { 0 } else { ptr::read_unaligned(nulls.add((c as usize) * 8).cast::<u64>()) }
    }
}
pub fn sift_ndv_add_i64(s: Option<&mut SiftNdvSketch>, v: i64) {
    if let Some(s) = s {
        ndv_add_hash(s, mix64(v as u64));
    }
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_ndv_add_bytes(s: Option<&mut SiftNdvSketch>, bytes: &[u8]) {
    let Some(s) = s else { return };
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    ndv_add_hash(s, mix64(h ^ bytes.len() as u64));
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_stats_begin(ncols: u16) -> *mut SiftColStatsBuilder {
    unsafe {
        let b = crate::storage::common::or_raise(alloc_typed::<SiftColStatsBuilder>(1, true));
        let count = usize::from(ncols).max(1);
        let col = match alloc_typed::<ColAcc>(count, true) {
            Ok(col) => col,
            Err(e) => {
                host_pfree(b);
                crate::storage::common::raise_sift_err(e)
            }
        };
        (*b).ncols = ncols;
        (*b).col = col;
        b
    }
}
fn accumulator(b: Option<&mut SiftColStatsBuilder>, c: i32) -> Option<&mut ColAcc> {
    let b = b?;
    unsafe { sift_pg_base::guard::opt_slice_mut(b.col, usize::from(b.ncols)) }.get_mut(c as usize)
}
pub fn sift_col_stats_ndv(b: Option<&mut SiftColStatsBuilder>, c: i32) -> Option<&mut SiftNdvSketch> {
    Some(&mut accumulator(b, c)?.ndv)
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_col_stats_set_ndv_exact(b: Option<&mut SiftColStatsBuilder>, c: i32, ndv: u32) {
    if let Some(a) = accumulator(b, c) {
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
        a.enc[n] = EncBytes { enc, bytes: u64::from(bytes) };
        a.nenc += 1;
    } else {
        a.enc[light] = EncBytes { enc, bytes: a.enc[light].bytes + u64::from(bytes) };
    }
}
pub fn sift_col_stats_granule(
    b: Option<&mut SiftColStatsBuilder>,
    c: i32,
    nrows: u32,
    nnull: u32,
    chunk_bytes: u32,
    enc: u16,
    codec_class: u8,
) {
    let Some(a) = accumulator(b, c) else { return };
    a.rows += u64::from(nrows);
    a.nulls += u64::from(nnull);
    a.bytes += u64::from(chunk_bytes);
    if codec_class < 5 {
        a.chunks[usize::from(codec_class)] += 1;
    }
    enc_add(a, enc, chunk_bytes);
}
pub fn sift_col_stats_finish(b: sift_pg_base::pg::PgBox<'_, SiftColStatsBuilder>, ngranules: u32) -> Option<HostBytes> {
    let ncols = b.ncols;
    // SAFETY: `b.col` holds `ncols` initialized `ColAcc` entries allocated by `sift_col_stats_begin`.
    unsafe {
        let cols = if ncols == 0 { &[][..] } else { sift_pg_base::guard::opt_slice(b.col, usize::from(ncols)) };
        let has_nulls = cols.iter().any(|a| a.nulls > 0);
        let hdr = SiftColStatsHdr {
            magic: SIFT_COL_STATS_MAGIC,
            version: SIFT_COL_STATS_VERSION,
            ncols,
            ngranules,
            flags: if has_nulls { SIFT_COLSTATS_HAS_NULLS } else { 0 },
        };
        let size = sift_col_stats_size(ncols, has_nulls);
        let mut bytes = crate::storage::common::or_raise(HostBytes::zeroed(size as usize));
        encode_col_stats_hdr(&mut bytes, &hdr);
        for (c, a) in cols.iter().enumerate() {
            let nonnull = a.rows - a.nulls;
            let ndv = if a.exact { u64::from(a.exact_ndv) } else { ndv_estimate(&a.ndv) };
            let mut best = 0usize;
            for i in 1..(a.nenc as usize) {
                if a.enc[i].bytes > a.enc[best].bytes {
                    best = i;
                }
            }
            let dominant_enc = if a.nenc > 0 { a.enc[best].enc } else { 0 };
            let est_ndv = ndv.max(if nonnull > 0 { 1 } else { 0 }).min(nonnull.min(u64::from(u32::MAX))) as u32;
            let flags = (if a.rows > 0 && a.nulls == a.rows { SIFT_COLSTAT_ALL_NULL } else { 0 })
                | if a.exact { SIFT_COLSTAT_NDV_EXACT } else { 0 };
            let st = SiftPartColStat { total_bytes: a.bytes, est_ndv, dominant_enc, flags, chunks: a.chunks, pad: 0 };
            encode_col_stat(&mut bytes, c, cols.len(), &st, has_nulls.then_some(a.nulls));
        }
        host_pfree(b.col);
        Some(bytes)
    }
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_col_stats_merge_with_mstats(blobs: &[&[u8]], mblobs: &[&[u8]]) -> Option<HostBytes> {
    let count = blobs.len();
    let first = decode_col_stats_hdr(blobs.first()?)?;
    let ncols = first.ncols;
    let nc = usize::from(ncols);
    let mut merged_ndv: Option<(Vec<SiftMStatsNdv>, Vec<bool>)> = None;
    if mblobs.len() == count {
        let mut ms = Vec::with_capacity(count);
        let mut all_ms = true;
        for mb in mblobs {
            if let Ok(slot) = mstats_open(mb, ncols, 0) {
                ms.push(slot);
            } else {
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
    for (i, blob) in blobs.iter().enumerate() {
        let hdr = decode_col_stats_hdr(blob)?;
        let cs_ref = sift_col_stats_open(blob, ncols, hdr.ngranules).ok()?;
        ng = ng.wrapping_add(hdr.ngranules);
        for c in 0..nc {
            let st = sift_col_stats_get(&cs_ref, c as i32);
            let nl = sift_col_stats_nulls(&cs_ref, c as i32);
            let acc = &mut acc_recs[c];
            if i == 0 || st.total_bytes > acc.total_bytes {
                acc.dominant_enc = st.dominant_enc;
            }
            acc.flags =
                if i == 0 { st.flags & SIFT_COLSTAT_ALL_NULL } else { acc.flags & st.flags & SIFT_COLSTAT_ALL_NULL };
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
                acc_recs[c].est_ndv = est.max(u64::from(acc_recs[c].est_ndv)).min(u64::from(u32::MAX)) as u32;
            }
        }
    }
    let size = sift_col_stats_size(ncols, true);
    let mut bytes = crate::storage::common::or_raise(HostBytes::zeroed(size as usize));
    let out_hdr = SiftColStatsHdr {
        magic: SIFT_COL_STATS_MAGIC,
        version: SIFT_COL_STATS_VERSION,
        ncols,
        ngranules: ng,
        flags: SIFT_COLSTATS_HAS_NULLS,
    };
    encode_col_stats_hdr(&mut bytes, &out_hdr);
    for c in 0..nc {
        encode_col_stat(&mut bytes, c, nc, &acc_recs[c], Some(acc_nulls[c]));
    }
    Some(bytes)
}
#[inline]
fn clamp_pass(p: f64) -> f64 {
    p.clamp(0.001, 0.99)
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
    let null_frac = if nrows > 0 { (nnull as f64) / (nrows as f64) } else { 0.0 };
    let ndv = f64::from(s.est_ndv).max(1.0);
    if (s.flags & SIFT_COLSTAT_ALL_NULL) != 0 {
        return if shape == PredicateShape::IsNull { 0.99 } else { 0.001 };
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
