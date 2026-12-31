use crate::f2::storage::abi::base::{
    CColPred, CColValue, CSecDirEntry, PG_MAX_ALLOC_SIZE, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_AUTO,
    SIFT_CHINT_UUID, pg_alloc, pg_free, sift_f2_undecided, sift_f2d_part_read_sec_bytes_try, sift_f2d_part_section,
};
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftRows};
use crate::f2::storage::common::{corrupt_err, oom_err};
use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_IN, SIFT_COLD_ASTEXT, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_TEXT, SIFT_COLT_UUID,
};
use sift_f2_part::point_dir::{
    SIFT_PCOL_UNIQUE, SIFT_POINT_LOAD, SIFT_POINT_MAGIC, SIFT_POINT_MAX_COLS, SIFT_POINT_MAX_COMP, SIFT_POINT_MAX_PCT,
    SIFT_POINT_MAX_VALUES, SIFT_POINT_MIN_ROWS, SIFT_POINT_NO_LEAF, SIFT_POINT_ROW_BITS, SIFT_POINT_VERSION,
    point_bucket, point_column_buckets, point_hash_bytes, point_hash_combine, point_hash_i64,
};
use sift_pg_base::pg::frame::global as pg_global;
const POINT_POOL: usize = 6;
use crate::f2::consts::{SEC_POINT, SIFT_POINT_SAMPLE};
use crate::f2::storage::abi::consts::{SIFT_PK_INT64, SIFT_PK_TEXT, SIFT_PK_UUID16, SIFT_POINT_ROWS_MAX};
const SIFT_PK_COMPOSITE: u8 = 4;
pub use crate::f2::storage::build::stream::{CPointCol, CPointHdr};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPointDir {
    pub sec: CSecDirEntry,
    pub hdr: CPointHdr,
    pub cols: [CPointCol; SIFT_POINT_MAX_COLS],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPointCands {
    pub n: u32,
    pub _pad0: u32,
    pub rref: *mut u32,
    pub pred: *const CColPred,
    pub vals: *mut CColValue,
    pub nvals: c_int,
    pub pred_idx: c_int,
    pub is_str: bool,
    pub _pad1: [u8; 7],
}
use crate::f2::storage::abi::granule::CStrCell;
const _: () = assert!(core::mem::size_of::<CPointHdr>() == 8);
const _: () = assert!(core::mem::size_of::<CPointCol>() == 32);
const _: () = assert!(core::mem::size_of::<CPointDir>() == 288);
const _: () = assert!(core::mem::size_of::<CPointCands>() == 48);
const _: () = assert!(core::mem::size_of::<CStrCell>() == 16);
#[derive(Copy, Clone, Default)]
struct PointKey {
    nleaves: usize,
    leaf: [usize; SIFT_POINT_MAX_COMP],
    distinct: usize,
}
use crate::f2::storage::build::hooks::{sift_f2d_str_cmp, sift_f2d_strinfo_len};
use crate::f2::storage::build::metadata_hooks::{
    sift_f2d_col_def_is_wide, sift_f2d_col_def_net_lane, sift_f2d_granule_point_ints_try,
    sift_f2d_granule_point_strs_try, sift_f2d_limit_point_cols, sift_f2d_limit_point_comp,
};
use sift_pg_base::string_info;
enum PointColData<'a> {
    Int(&'a [i64]),
    Str(Vec<&'a [u8]>),
    Other,
}
struct PointColView<'a> {
    nulls: &'a [bool],
    data: PointColData<'a>,
    kind: i32,
    hint: u8,
    eligible: bool,
}
struct PointRowsView<'a> {
    nrows: usize,
    cols: Vec<PointColView<'a>>,
}
impl<'a> PointRowsView<'a> {
    unsafe fn from_rows(rr: &CSiftRows) -> Self {
        unsafe {
            let (nrows, ncols) = (rr.nrows as usize, rr.ncols as usize);
            let sort0 = (rr.nsort != 0 && !rr.sort_cols.is_null()).then(|| usize::from(*rr.sort_cols));
            let cols = sift_pg_base::guard::opt_slice(rr.cols, ncols)
                .iter()
                .enumerate()
                .map(|(col, c)| {
                    let col1 = (col as i32) + 1;
                    let kind_ok = (c.kind == SIFT_CELL_INT as i32 && c.hint == SIFT_CHINT_AUTO)
                        || (c.kind == SIFT_CELL_STR as i32
                            && matches!(c.hint, SIFT_CHINT_AUTO | SIFT_CHINT_UUID)
                            && !c.s.is_null()
                            && !c.slen.is_null());
                    let eligible = kind_ok
                        && col1 != rr.time_col
                        && col1 != rr.time_cols[0]
                        && col1 != rr.time_cols[1]
                        && sort0 != Some(col)
                        && !c.key_leaf
                        && c.group1 == 0
                        && c.eoff.is_null()
                        && c.promo.is_null()
                        && !c.astext
                        && (c.tag.is_null() || !sift_pg_base::guard::opt_slice(c.tag, nrows).iter().any(|&t| t != 0));
                    let nulls = if !eligible || c.isnull.is_null() {
                        &[]
                    } else {
                        sift_pg_base::guard::opt_slice(c.isnull, nrows)
                    };
                    let data = if !eligible {
                        PointColData::Other
                    } else if c.kind == SIFT_CELL_INT as i32 {
                        PointColData::Int(sift_pg_base::guard::opt_slice(c.i, nrows))
                    } else {
                        let ptrs = sift_pg_base::guard::opt_slice(c.s, nrows);
                        let lens = sift_pg_base::guard::opt_slice(c.slen, nrows);
                        PointColData::Str(
                            ptrs.iter()
                                .zip(lens)
                                .map(|(&p, &l)| {
                                    if l == 0 || p.is_null() {
                                        &[][..]
                                    } else {
                                        sift_pg_base::guard::opt_slice(p.cast(), l as usize)
                                    }
                                })
                                .collect(),
                        )
                    };
                    PointColView { nulls, data, kind: c.kind, hint: c.hint, eligible }
                })
                .collect();
            Self { nrows, cols }
        }
    }
    fn row_hash(&self, k: &PointKey, row: usize) -> Option<u64> {
        let mut h = 0u64;
        for i in 0..k.nleaves {
            let c = &self.cols[k.leaf[i]];
            if c.nulls.get(row).copied().unwrap_or(false) {
                return None;
            }
            let x = match &c.data {
                PointColData::Int(vals) => point_hash_i64(vals[row]),
                PointColData::Str(strs) => point_hash_bytes(strs[row]),
                PointColData::Other => return None,
            };
            h = if i == 0 { x } else { point_hash_combine(h, x) };
        }
        Some(h)
    }
    fn sample_distinct(&self, k: &PointKey) -> (usize, usize) {
        let mut hashes = Vec::with_capacity(SIFT_POINT_SAMPLE);
        for i in 0..SIFT_POINT_SAMPLE {
            let r = ((i as u64) * (self.nrows as u64) / (SIFT_POINT_SAMPLE as u64)) as usize;
            if let Some(h) = self.row_hash(k, r) {
                hashes.push(h);
            }
        }
        let seen = hashes.len();
        hashes.sort_unstable();
        hashes.dedup();
        (hashes.len(), seen)
    }
    fn key_nnz(&self, k: &PointKey) -> usize {
        (0..self.nrows)
            .filter(|&r| {
                k.leaf[..k.nleaves].iter().all(|&leaf| !self.cols[leaf].nulls.get(r).copied().unwrap_or(false))
            })
            .count()
    }
}
pub fn sift_point_col_bytes(nnz: u32) -> u64 {
    let nb = 1u64 << point_column_buckets(nnz);
    (core::mem::size_of::<CPointCol>() as u64) + (nb + 1) * 4 + u64::from(nnz) * 4 + 16
}
fn pad8_strinfo(out: &mut crate::f2::storage::abi::granule::CStringInfoData) -> Result<(), sift_host::SiftError> {
    unsafe {
        let len = sift_f2d_strinfo_len(ptr::from_mut(out).cast());
        string_info::append(ptr::from_mut(out).cast(), &[0; 8][..(8 - (len & 7) as usize) & 7])
    }
}
fn append_bytes_strinfo(
    out: &mut crate::f2::storage::abi::granule::CStringInfoData,
    data: &[u8],
) -> Result<(), sift_host::SiftError> {
    // SAFETY: the reference is to an initialized buffer.
    unsafe { string_info::append(ptr::from_mut(out).cast(), data) }
}
pub unsafe fn sift_point_col_put(p_0: *const u64, p_1: *const u32, p_2: u32, p_3: *mut c_void, p_4: *mut CPointCol) {
    unsafe {
        let n = p_2 as usize;
        let hslice = if n == 0 { &[] } else { sift_pg_base::guard::opt_slice(p_0, n) };
        let rslice = if n == 0 { &[] } else { sift_pg_base::guard::opt_slice(p_1, n) };
        pg_global::result(|| sift_rs_point_col_put(hslice, rslice, &mut *p_3.cast(), &mut *p_4));
    }
}
pub fn sift_rs_point_col_put(
    hashes: &[u64],
    refs: &[u32],
    out: &mut crate::f2::storage::abi::granule::CStringInfoData,
    col: &mut CPointCol,
) -> Result<(), sift_host::SiftError> {
    let n = hashes.len() as u32;
    let log2_buckets = point_column_buckets(n);
    let (start, out_ref, _b_h, unique) = sift_f2_part::point_dir::scatter_point_buckets(hashes, refs, log2_buckets);
    pad8_strinfo(out)?;
    let off_buckets = unsafe { sift_f2d_strinfo_len(ptr::from_mut(out).cast()) } as u32;
    let sbytes = unsafe { sift_pg_base::guard::opt_slice(start.as_ptr().cast::<u8>(), start.len() * 4) };
    append_bytes_strinfo(out, sbytes)?;
    pad8_strinfo(out)?;
    let off_entries = unsafe { sift_f2d_strinfo_len(ptr::from_mut(out).cast()) } as u32;
    let rbytes = unsafe { sift_pg_base::guard::opt_slice(out_ref.as_ptr().cast::<u8>(), out_ref.len() * 4) };
    append_bytes_strinfo(out, rbytes)?;
    col.off_buckets = off_buckets;
    col.off_entries = off_entries;
    col.log2_buckets = log2_buckets;
    col.nentries = n;
    col.flags = if unique { SIFT_PCOL_UNIQUE } else { 0 };
    let _ = SIFT_POINT_LOAD;
    Ok(())
}
pub fn sift_point_dir_fits(spent: u64, cost: u64, part_bytes: u64, out_len: c_int) -> bool {
    let max_sec = (PG_MAX_ALLOC_SIZE - 1024) as u64;
    let pct_cap = if part_bytes <= u64::MAX / SIFT_POINT_MAX_PCT {
        (part_bytes * SIFT_POINT_MAX_PCT) / 100
    } else {
        (part_bytes / 100) * SIFT_POINT_MAX_PCT
    };
    let budget = max_sec.min(pct_cap);
    out_len >= 0
        && cost <= budget
        && spent.saturating_add(cost) <= budget
        && (out_len as u64).saturating_add(spent).saturating_add(cost) <= max_sec
}
pub unsafe fn sift_rs_point_dir_build(
    rows: *const c_void,
    gstart: *const c_int,
    ng: c_int,
    part_bytes: u64,
    out: *mut c_void,
    built_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *built_out = false;
        let rr = &*rows.cast::<CSiftRows>();
        let (nrows, ncols) = (rr.nrows, rr.ncols as usize);
        if nrows < (SIFT_POINT_MIN_ROWS as i32) || ng <= 0 || (ng as u64) > (1u64 << (32 - SIFT_POINT_ROW_BITS)) {
            return Ok(());
        }
        let view = PointRowsView::from_rows(rr);
        let cap = 4 * SIFT_POINT_MAX_COLS;
        let mut keys: Vec<PointKey> = Vec::with_capacity(cap);
        let mut weak: Vec<(usize, usize)> = Vec::new();
        for c in 0..ncols {
            if !view.cols[c].eligible {
                continue;
            }
            let mut k = PointKey { nleaves: 1, leaf: [c, 0, 0, 0], distinct: 0 };
            let (dist, seen) = view.sample_distinct(&k);
            k.distinct = dist;
            if seen >= SIFT_POINT_SAMPLE / 2 && dist >= seen / 4 {
                if keys.len() < cap {
                    keys.push(k);
                }
            } else if seen >= SIFT_POINT_SAMPLE / 2 && dist >= 2 {
                weak.push((c, dist));
            }
        }
        sift_host::sort::sort_by_key(&mut weak[..], |b| core::cmp::Reverse(b.1));
        weak.truncate(POINT_POOL);
        let max_comp = sift_f2d_limit_point_comp().max(0) as usize;
        let mut taken: Vec<u32> = Vec::new();
        for size in 2..=max_comp.min(SIFT_POINT_MAX_COMP) {
            for mask in 1u32..(1u32 << weak.len()) {
                if mask.count_ones() as usize != size {
                    continue;
                }
                let mut covered = false;
                for &t in &taken {
                    if (t & mask) == t {
                        covered = true;
                        break;
                    }
                }
                if covered || keys.len() >= cap {
                    continue;
                }
                let mut k = PointKey::default();
                for (i, &(col, _)) in weak.iter().enumerate() {
                    if (mask & (1u32 << i)) != 0 {
                        k.leaf[k.nleaves] = col;
                        k.nleaves += 1;
                    }
                }
                let (dist, seen) = view.sample_distinct(&k);
                k.distinct = dist;
                if seen >= SIFT_POINT_SAMPLE / 2 && dist >= seen / 4 {
                    keys.push(k);
                    taken.push(mask);
                }
            }
        }
        sift_host::sort::sort_by(&mut keys[..], &mut |a, b| {
            b.distinct.cmp(&a.distinct).then_with(|| a.nleaves.cmp(&b.nleaves))
        });
        let max_cols = sift_f2d_limit_point_cols().max(0) as usize;
        let mut kept = Vec::with_capacity(SIFT_POINT_MAX_COLS);
        let mut nnz = Vec::with_capacity(SIFT_POINT_MAX_COLS);
        let mut spent = core::mem::size_of::<CPointHdr>() as u64;
        let init_len = sift_f2d_strinfo_len(out.cast());
        for k in &keys {
            if kept.len() >= max_cols.min(SIFT_POINT_MAX_COLS) {
                break;
            }
            let n = view.key_nnz(k);
            let cost = sift_point_col_bytes(n as u32);
            if sift_point_dir_fits(spent, cost, part_bytes, init_len) {
                nnz.push(n);
                kept.push(*k);
                spent += cost;
            }
        }
        if kept.is_empty() {
            return Ok(());
        }
        let hdr = CPointHdr { magic: SIFT_POINT_MAGIC, version: SIFT_POINT_VERSION, ncols: kept.len() as u16 };
        let hdr_bytes =
            sift_pg_base::guard::opt_slice(ptr::from_ref(&hdr).cast::<u8>(), core::mem::size_of::<CPointHdr>());
        append_bytes_strinfo(&mut *out.cast(), hdr_bytes)?;
        let cols_bytes = kept.len() * core::mem::size_of::<CPointCol>();
        string_info::append(out.cast(), &vec![0; cols_bytes])?;
        let gs = sift_pg_base::guard::opt_slice(gstart, (ng.max(0) as usize) + 1);
        let mut cols = [CPointCol::default(); SIFT_POINT_MAX_COLS];
        for (idx, (k, &n)) in kept.iter().zip(nnz.iter()).enumerate() {
            let c0 = &view.cols[k.leaf[0]];
            cols[idx].key_kind = if k.nleaves > 1 {
                SIFT_PK_COMPOSITE
            } else if c0.kind == (SIFT_CELL_INT as i32) {
                SIFT_PK_INT64
            } else if c0.hint == SIFT_CHINT_UUID {
                SIFT_PK_UUID16
            } else {
                SIFT_PK_TEXT
            };
            cols[idx].nleaves = k.nleaves as u8;
            for i in 0..SIFT_POINT_MAX_COMP {
                cols[idx].leaves[i] = if i < k.nleaves { k.leaf[i] as u16 } else { SIFT_POINT_NO_LEAF };
            }
            let mut raw_h = Vec::with_capacity(n);
            let mut raw_r = Vec::with_capacity(n);
            for g in 0..(ng as usize) {
                for r in gs[g]..gs[g + 1] {
                    if let Some(h) = view.row_hash(k, r as usize) {
                        raw_h.push(h);
                        raw_r.push(((g as u32) << SIFT_POINT_ROW_BITS) | ((r - gs[g]) as u32));
                    }
                }
            }
            sift_rs_point_col_put(&raw_h, &raw_r, &mut *out.cast(), &mut cols[idx])?;
        }
        let base = (*out.cast::<*mut u8>()).add((init_len as usize) + 8);
        sift_pg_base::guard::copy_opt(cols.as_ptr().cast::<u8>(), base, cols_bytes);
        *built_out = true;
        Ok(())
    }
}
pub mod candidates;
pub use candidates::*;
