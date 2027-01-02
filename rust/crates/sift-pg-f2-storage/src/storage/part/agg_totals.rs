use crate::f2::storage::abi::base::{
    CColIn, SEC_AGG_TOTALS, SIFT_CELL_INT, SIFT_CHINT_AUTO, SIFT_CHINT_NUM64, sift_f2d_alloc_huge,
    sift_f2d_part_read_sec_try,
};
#[cfg(feature = "testing")]
use crate::f2::storage::root::stor::sift_f2d_phase_visit;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_f2_part::agg_totals::{
    AggTotalsCol, AggTotalsHdr, GranSum, SIFT_AGG_TOTALS_MAGIC, SIFT_AGG_TOTALS_VERSION, SIFT_AGGTOT_F_HAS_EXC,
    SIFT_AGGTOT_F_HAS_MINMAX, SIFT_AGGTOT_F_OVERFLOW, i128_add_checked,
};
use sift_f2_wire::page::crc32c;
use sift_pg_base::pg::McxtOps as _;
#[cfg(feature = "testing")]
#[inline]
pub(crate) fn f2d_phase_visit(which: c_int) {
    sift_f2d_phase_visit(which);
}
#[cfg(not(feature = "testing"))]
#[inline]
fn f2d_phase_visit(_which: c_int) {}
struct TotalsBuildCol {
    leaf: u16,
    kind: u8,
    flags: u8,
    scale: i32,
    nn: u64,
    sum_lo: u64,
    sum_hi: i64,
    min: i64,
    max: i64,
    sums: Vec<GranSum>,
}
#[derive(Debug)]
pub struct CAggTotalsBuilder {
    cols: Vec<TotalsBuildCol>,
}
fn granule_sum(sums: &mut Vec<GranSum>, index: usize) -> &mut GranSum {
    if index >= sums.len() {
        sums.resize(index + 1, GranSum { lo: 0, hi: 0 });
    }
    &mut sums[index]
}
impl core::fmt::Debug for TotalsBuildCol {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TotalsBuildCol").field("leaf", &self.leaf).finish()
    }
}
const ERR_TOTALS_HEADER: &core::ffi::CStr = c"SEC_AGG_TOTALS header or column directory is invalid";
const ERR_LEAF: &core::ffi::CStr = c"SEC_AGG_TOTALS column leaf out of range";
const ERR_CRC: &core::ffi::CStr = c"SEC_AGG_TOTALS column sums CRC mismatch";
const ERR_SUM: &core::ffi::CStr = c"SEC_AGG_TOTALS part sum does not match granule sums";
#[inline]
fn col_eligible(c: &CColIn) -> bool {
    c.kind == (SIFT_CELL_INT as i32)
        && c.group1 == 0
        && !c.astext
        && (c.hint == SIFT_CHINT_AUTO || c.hint == SIFT_CHINT_NUM64)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_agg_totals_begin(
    nc: c_int,
    cols: *const CColIn,
    ng_hint: u32,
) -> *mut CAggTotalsBuilder {
    unsafe {
        f2d_phase_visit(2);
        if nc <= 0 || cols.is_null() {
            return ptr::null_mut();
        }
        let cslice = sift_pg_base::guard::opt_slice(cols, nc.max(0) as usize);
        let init_len = if ng_hint > 0 { ng_hint.max(16) as usize } else { 0 };
        let built: Vec<TotalsBuildCol> = cslice
            .iter()
            .enumerate()
            .filter(|(_, col)| col_eligible(col))
            .map(|(c, col)| {
                let is_num64 = col.hint == SIFT_CHINT_NUM64;
                TotalsBuildCol {
                    leaf: c as u16,
                    kind: if is_num64 { 2 } else { 1 },
                    flags: 0,
                    scale: if is_num64 { i32::from(col.scale) } else { 0 },
                    nn: 0,
                    sum_lo: 0,
                    sum_hi: 0,
                    min: i64::MAX,
                    max: i64::MIN,
                    sums: vec![GranSum { lo: 0, hi: 0 }; init_len],
                }
            })
            .collect();
        if built.is_empty() {
            return ptr::null_mut();
        }
        if init_len > 0 {
            f2d_phase_visit(1);
        }
        let Ok(owned) = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()).own(CAggTotalsBuilder { cols: built })
        else {
            return ptr::null_mut();
        };
        owned.into_mut().map_or(ptr::null_mut(), ptr::from_mut)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_agg_totals_add_granule(
    b: *mut CAggTotalsBuilder,
    g: u32,
    cnt: c_int,
    nc: c_int,
    gcols: *const CColIn,
) {
    unsafe {
        f2d_phase_visit(5);
        if b.is_null() || gcols.is_null() || nc <= 0 || cnt < 0 {
            return;
        }
        f2d_phase_visit(1);
        let (br, cslice) = (&mut *b, sift_pg_base::guard::opt_slice(gcols, nc.max(0) as usize));
        let nrows = cnt as usize;
        let gu = g as usize;
        for tc in &mut br.cols {
            let sum = granule_sum(&mut tc.sums, gu);
            let Some(col) = cslice.get(usize::from(tc.leaf)) else {
                continue;
            };
            f2d_phase_visit(3);
            let has_exc = !col.tag.is_null() && sift_pg_base::guard::opt_slice(col.tag, nrows).iter().any(|&t| t != 0);
            if has_exc {
                *sum = GranSum { lo: 0, hi: 0 };
                tc.flags |= SIFT_AGGTOT_F_HAS_EXC;
                continue;
            }
            f2d_phase_visit(4);
            let vals = if nrows == 0 { &[] } else { sift_pg_base::guard::opt_slice(col.i, nrows) };
            let nulls = (!col.isnull.is_null() && nrows > 0).then(|| sift_pg_base::guard::opt_slice(col.isnull, nrows));
            let (mut total, mut gnn, mut gmin, mut gmax) = (0i128, 0u64, i64::MAX, i64::MIN);
            for (r, &v) in vals.iter().enumerate() {
                if nulls.is_some_and(|ns| ns.get(r).copied().unwrap_or(false)) {
                    continue;
                }
                total += i128::from(v);
                gnn += 1;
                gmin = gmin.min(v);
                gmax = gmax.max(v);
            }
            let gs = GranSum { lo: total as u64, hi: (total >> 64) as i64 };
            *sum = gs;
            tc.nn += gnn;
            if !i128_add_checked(&mut tc.sum_lo, &mut tc.sum_hi, gs.lo, gs.hi) {
                tc.flags |= SIFT_AGGTOT_F_OVERFLOW;
            }
            if gnn > 0 {
                if (tc.flags & SIFT_AGGTOT_F_HAS_MINMAX) == 0 {
                    tc.min = gmin;
                    tc.max = gmax;
                    tc.flags |= SIFT_AGGTOT_F_HAS_MINMAX;
                } else {
                    tc.min = tc.min.min(gmin);
                    tc.max = tc.max.max(gmax);
                }
            }
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_agg_totals_finish(
    b: *mut CAggTotalsBuilder,
    ngranules: u32,
    len_out: *mut u64,
) -> *mut c_void {
    unsafe {
        f2d_phase_visit(6);
        sift_pg_base::guard::write_opt(len_out, 0);
        if b.is_null() || ngranules == 0 {
            return ptr::null_mut();
        }
        let br = &*b;
        if br.cols.is_empty() {
            return ptr::null_mut();
        }
        let nc = br.cols.len() as u64;
        let col_bytes = u64::from(ngranules) * (core::mem::size_of::<GranSum>() as u64);
        let hdr_bytes =
            (core::mem::size_of::<AggTotalsHdr>() as u64) + nc * (core::mem::size_of::<AggTotalsCol>() as u64);
        let total_bytes = hdr_bytes + nc * col_bytes;
        let buf = crate::storage::common::or_raise(sift_f2d_alloc_huge(None, total_bytes as usize, false));
        let buf_p = buf.into_raw().cast::<u8>();
        let buf_sl = crate::f2::storage::common::raw_slice_mut(buf_p, total_bytes as usize);
        let hdr = AggTotalsHdr {
            magic: SIFT_AGG_TOTALS_MAGIC,
            version: SIFT_AGG_TOTALS_VERSION,
            ncols: br.cols.len() as u16,
            ngranules,
            flags: 0,
        };
        ptr::write_unaligned(buf_sl.as_mut_ptr().cast::<AggTotalsHdr>(), hdr);
        let hdr_sz = core::mem::size_of::<AggTotalsHdr>();
        let col_sz = core::mem::size_of::<AggTotalsCol>();
        for (k, tc) in br.cols.iter().enumerate() {
            let off = hdr_bytes + (k as u64) * col_bytes;
            let dst = &mut buf_sl[off as usize..off as usize + col_bytes as usize];
            let copy_n = tc.sums.len().min(ngranules as usize) * core::mem::size_of::<GranSum>();
            sift_pg_base::guard::copy_opt(tc.sums.as_ptr().cast::<u8>(), dst.as_mut_ptr(), copy_n);
            dst[copy_n..].fill(0);
            let crc = crc32c(dst);
            let has_mm = (tc.flags & SIFT_AGGTOT_F_HAS_MINMAX) != 0;
            let col = AggTotalsCol {
                leaf: tc.leaf,
                kind: tc.kind,
                flags: tc.flags,
                scale: tc.scale,
                sums_off: off,
                nn: tc.nn,
                sum_lo: tc.sum_lo,
                sum_hi: tc.sum_hi,
                min: if has_mm { tc.min } else { 0 },
                max: if has_mm { tc.max } else { 0 },
                sums_crc: crc,
                reserved: 0,
            };
            ptr::write_unaligned(buf_sl[hdr_sz + k * col_sz..].as_mut_ptr().cast::<AggTotalsCol>(), col);
        }
        sift_pg_base::guard::write_opt(len_out, total_bytes);
        buf_p.cast()
    }
}
use crate::f2::storage::abi::plain::Plain;
// SAFETY: the three repr(C) wire records contain only integers and have no padding.
unsafe impl Plain for AggTotalsHdr {}
unsafe impl Plain for AggTotalsCol {}
unsafe impl Plain for GranSum {}
pub fn sift_agg_totals_validate<'a>(sec: &'a [u8], ngranules: u32) -> Option<(&'a AggTotalsHdr, &'a [AggTotalsCol])> {
    f2d_phase_visit(7);
    let hdr_sz = core::mem::size_of::<AggTotalsHdr>();
    let len = sec.len() as u64;
    let hdr = crate::storage::abi::plain::records_opt::<AggTotalsHdr>(sec.get(..hdr_sz)?)?.first()?;
    if hdr.magic != SIFT_AGG_TOTALS_MAGIC
        || hdr.version != SIFT_AGG_TOTALS_VERSION
        || hdr.ngranules != ngranules
        || hdr.flags != 0
    {
        return None;
    }
    let hdr_bytes = (hdr_sz as u64) + u64::from(hdr.ncols) * (core::mem::size_of::<AggTotalsCol>() as u64);
    let cols = crate::storage::abi::plain::records_opt::<AggTotalsCol>(sec.get(hdr_sz..hdr_bytes as usize)?)?;
    let col_bytes = u64::from(ngranules) * (core::mem::size_of::<GranSum>() as u64);
    for (k, c) in cols.iter().enumerate() {
        if k > 0 && c.leaf <= cols[k - 1].leaf {
            return None;
        }
        if c.kind != 1 && c.kind != 2 {
            return None;
        }
        if c.sums_off < hdr_bytes || c.sums_off > len || len - c.sums_off < col_bytes || (c.sums_off & 7) != 0 {
            return None;
        }
    }
    Some((hdr, cols))
}
pub fn sift_agg_totals_col_sums<'a>(sec: &'a [u8], hdr: &AggTotalsHdr, col: &AggTotalsCol) -> Option<&'a [GranSum]> {
    let col_bytes = (hdr.ngranules as usize).checked_mul(core::mem::size_of::<GranSum>())?;
    let off = col.sums_off as usize;
    let bytes = sec.get(off..off.checked_add(col_bytes)?)?;
    if crc32c(bytes) != col.sums_crc {
        return None;
    }
    crate::storage::abi::plain::records_opt::<GranSum>(bytes)
}
/// What is wrong with the totals section, if anything is.
pub fn sift_agg_totals_check(bytes: &[u8], ngranules: u32, part_ncols: u16) -> Option<&'static core::ffi::CStr> {
    f2d_phase_visit(8);
    let Some((h, cslice)) = sift_agg_totals_validate(bytes, ngranules) else {
        return Some(ERR_TOTALS_HEADER);
    };
    for c in cslice {
        if c.leaf >= part_ncols {
            return Some(ERR_LEAF);
        }
        let Some(sums) = sift_agg_totals_col_sums(bytes, h, c) else {
            return Some(ERR_CRC);
        };
        if (c.flags & (SIFT_AGGTOT_F_HAS_EXC | SIFT_AGGTOT_F_OVERFLOW)) != 0 {
            continue;
        }
        let mut lo = 0u64;
        let mut hi = 0i64;
        let mut over = false;
        for s in sums {
            if !i128_add_checked(&mut lo, &mut hi, s.lo, s.hi) {
                over = true;
            }
        }
        if over || lo != c.sum_lo || hi != c.sum_hi {
            return Some(ERR_SUM);
        }
    }
    None
}
pub fn sift_agg_totals_find<'a>(cols: &'a [AggTotalsCol], leaf: u16) -> Option<&'a AggTotalsCol> {
    f2d_phase_visit(9);
    cols.binary_search_by_key(&leaf, |c| c.leaf).ok().map(|idx| &cols[idx])
}
/// The totals section of the join of `sources`; `None` when they cannot share one.
pub fn sift_rs_part_agg_totals_join<'a>(
    rel: &'a HostRel,
    sources: &[sift_pg_col::host::types::OpenPart<'_>],
    total_ng: u32,
) -> Result<Option<sift_pg_base::pg::PgSlice<'a, u8>>, sift_host::SiftError> {
    unsafe {
        f2d_phase_visit(10);
        if sources.is_empty() || total_ng == 0 {
            return Ok(None);
        }
        let np = sources.len();
        let mut secs = Vec::with_capacity(np);
        for &part in sources {
            let reader = sift_pg_col::host::types::PartReader { rel, part };
            let Some(bytes) = sift_f2d_part_read_sec_try(reader, SEC_AGG_TOTALS)? else { return Ok(None) };
            secs.push(bytes);
        }
        let mut hdrs: Vec<&AggTotalsHdr> = Vec::with_capacity(np);
        let mut cols_arr: Vec<&[AggTotalsCol]> = Vec::with_capacity(np);
        for (i, (&p, bytes)) in sources.iter().zip(&secs).enumerate() {
            let ng = crate::f2::storage::abi::PartViewRef::from(p).ngranules();
            let Some((h, c)) = sift_agg_totals_validate(bytes, ng) else { return Ok(None) };
            if i > 0 {
                if h.ncols != hdrs[0].ncols {
                    return Ok(None);
                }
                for (ci, c0) in c.iter().zip(cols_arr[0].iter()) {
                    if ci.leaf != c0.leaf || ci.kind != c0.kind || ci.scale != c0.scale {
                        return Ok(None);
                    }
                }
            }
            hdrs.push(h);
            cols_arr.push(c);
        }
        let ncols = hdrs[0].ncols;
        if ncols == 0 {
            return Ok(None);
        }
        let hdr_bytes = (core::mem::size_of::<AggTotalsHdr>() as u64)
            + u64::from(ncols) * (core::mem::size_of::<AggTotalsCol>() as u64);
        let col_bytes = u64::from(total_ng) * (core::mem::size_of::<GranSum>() as u64);
        let total_bytes = hdr_bytes + u64::from(ncols) * col_bytes;
        let out = sift_f2d_alloc_huge(None, total_bytes as usize, false)?.into_raw().cast::<u8>();
        let out_sl = crate::f2::storage::common::raw_slice_mut(out, total_bytes as usize);
        let ohdr = AggTotalsHdr {
            magic: SIFT_AGG_TOTALS_MAGIC,
            version: SIFT_AGG_TOTALS_VERSION,
            ncols,
            ngranules: total_ng,
            flags: 0,
        };
        ptr::write_unaligned(out_sl.as_mut_ptr().cast::<AggTotalsHdr>(), ohdr);
        let hdr_sz = core::mem::size_of::<AggTotalsHdr>();
        let col_sz = core::mem::size_of::<AggTotalsCol>();
        let gsum_sz = core::mem::size_of::<GranSum>();
        for k in 0..usize::from(ncols) {
            let c0k = &cols_arr[0][k];
            let off = hdr_bytes + (k as u64) * col_bytes;
            let dst = &mut out_sl[off as usize..off as usize + col_bytes as usize];
            let mut acc = AggTotalsCol {
                leaf: c0k.leaf,
                kind: c0k.kind,
                flags: 0,
                scale: c0k.scale,
                sums_off: off,
                nn: 0,
                sum_lo: 0,
                sum_hi: 0,
                min: i64::MAX,
                max: i64::MIN,
                sums_crc: 0,
                reserved: 0,
            };
            let mut goff = 0usize;
            for i in 0..np {
                let sc = &cols_arr[i][k];
                let Some(ss) = sift_agg_totals_col_sums(&secs[i], hdrs[i], sc) else {
                    return Ok(None);
                };
                let nbytes = ss.len() * gsum_sz;
                sift_pg_base::guard::copy_opt(ss.as_ptr().cast::<u8>(), dst[goff * gsum_sz..].as_mut_ptr(), nbytes);
                goff += ss.len();
                acc.flags |= sc.flags & (SIFT_AGGTOT_F_HAS_EXC | SIFT_AGGTOT_F_OVERFLOW);
                acc.nn += sc.nn;
                if !i128_add_checked(&mut acc.sum_lo, &mut acc.sum_hi, sc.sum_lo, sc.sum_hi) {
                    acc.flags |= SIFT_AGGTOT_F_OVERFLOW;
                }
                if (sc.flags & SIFT_AGGTOT_F_HAS_MINMAX) != 0 {
                    if (acc.flags & SIFT_AGGTOT_F_HAS_MINMAX) == 0 {
                        acc.min = sc.min;
                        acc.max = sc.max;
                        acc.flags |= SIFT_AGGTOT_F_HAS_MINMAX;
                    } else {
                        acc.min = acc.min.min(sc.min);
                        acc.max = acc.max.max(sc.max);
                    }
                }
            }
            if (acc.flags & SIFT_AGGTOT_F_HAS_MINMAX) == 0 {
                acc.min = 0;
                acc.max = 0;
            }
            acc.sums_crc = crc32c(dst);
            ptr::write_unaligned(out_sl[hdr_sz + k * col_sz..].as_mut_ptr().cast::<AggTotalsCol>(), acc);
        }
        let bytes = ptr::slice_from_raw_parts_mut(out, total_bytes as usize);
        Ok(sift_pg_base::pg::PgBox::from_raw(bytes))
    }
}
