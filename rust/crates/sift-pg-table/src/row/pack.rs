use crate::host_helpers::{si_append, si_reset};
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::align::align8;
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::{Host, SiftError};
use sift_pg_base::abi::consts::MAX_ALLOC_SIZE;
use sift_pg_base::c::{CAbiHost, sift_host_colz_available, sift_host_colz_bound};
use sift_shred::hash::crc32c;
use sift_table_f2::row::{
    SIFT_ROW_PACK_EXT_SENTINEL, SIFT_ROW_PACK_INLINE_MAX, SIFT_ROW_PACK_MAGIC, SIFT_ROW_PACK_ROWS,
    SIFT_ROW_PACK_SAMPLE_BLOCKS, SIFT_ROW_PACK_SHARE_PERCENT, SIFT_ROW_PACK_VER,
    SIFT_RPACK_CODEC_LZ4, SIFT_RPACK_CODEC_RAW, SIFT_RPACK_FLAG_HAS_WIDE, SIFT_RPACK_FLAG_NONE,
};
pub const RPACK_NO_VALUE: u32 = u32::MAX;
pub static BLOCKS_READ: AtomicU64 = AtomicU64::new(0);
pub static ROWS_READ: AtomicU64 = AtomicU64::new(0);
pub static EXTERNAL_CELLS: AtomicU64 = AtomicU64::new(0);
static SHARE_PERCENT: AtomicI32 = AtomicI32::new(SIFT_ROW_PACK_SHARE_PERCENT as i32);
pub use sift_table_f2::row_pack_abi_types::{
    SiftRowPackBlkC, SiftRowPackBlockEntryC, SiftRowPackBlockEntryV2C, SiftRowPackCellC,
    SiftRowPackColC, SiftRowPackHdrC,
};
/// C-ABI mirror of `SiftRowPackRow` in `src/table/f2/row/pack.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRowPackRowC {
    pub ncols: u16,
    pub len: u32,
    pub cols: *const SiftRowPackColC,
    pub row: *const u8,
    pub off: *mut u32,
}
/// C-ABI mirror of `SiftStrCell` in `src/col/granule/granule.h`.
pub use sift_pg_base::abi::sift_types::CSiftStrCell as SiftStrCellC;
/// C-ABI mirror of `SiftF2Cell` in `src/col/f2/part/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftF2CellC {
    pub isnull: bool,
    pub tag: u8,
    pub i: i64,
    pub f: f64,
    pub s: SiftStrCellC,
}
pub use sift_pg_col::host::types::{SiftColInC, SiftDictEncC, SiftRowsHeadC};
#[inline]
pub const fn null_bytes(ncols: usize) -> usize {
    ncols.div_ceil(8)
}
#[inline]
pub fn column_valid(c: &SiftRowPackColC) -> bool {
    match u32::from(c.kind) {
        SIFT_CELL_INT => matches!(c.width, 1 | 2 | 4 | 8),
        SIFT_CELL_F8 => c.width == 8,
        SIFT_CELL_STR => c.width == 0,
        _ => false,
    }
}
#[inline]
pub fn raw_len_max(ncols: usize, nrows: u32) -> u64 {
    let row = 8u64
        + null_bytes(ncols) as u64
        + 2
        + (ncols as u64) * (2 + SIFT_ROW_PACK_INLINE_MAX as u64);
    (u64::from(nrows) + 1) * 4 + u64::from(nrows) * row
}
#[inline]
fn block_entry_bytes(e: &SiftRowPackBlockEntryC) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&e.off_qwords.to_le_bytes());
    b[4..8].copy_from_slice(&e.comp_len.to_le_bytes());
    b[8..12].copy_from_slice(&e.raw_len.to_le_bytes());
    b[12..14].copy_from_slice(&e.nrows.to_le_bytes());
    b[14..16].copy_from_slice(&e.codec_flags.to_le_bytes());
    b
}
#[inline]
pub fn block_crc(e: &SiftRowPackBlockEntryC, payload: &[u8]) -> u32 {
    let hdr = block_entry_bytes(e);
    let mut all = Vec::with_capacity(16 + payload.len());
    all.extend_from_slice(&hdr);
    all.extend_from_slice(payload);
    crc32c(&all)
}
#[inline]
fn col_is_null(col: &SiftColInC, r: usize) -> bool {
    unsafe {
        if col.isnull.is_null() {
            return false;
        }
        let isn = *col.isnull.add(r);
        if !isn {
            return false;
        }
        if col.tag.is_null() {
            true
        } else {
            *col.tag.add(r) == 0
        }
    }
}
#[inline]
fn col_tags_clear(col: &SiftColInC, nrows: usize) -> bool {
    if col.tag.is_null() {
        return true;
    }
    let tags = unsafe { sift_pg_base::guard::opt_slice(col.tag, nrows) };
    tags.iter().all(|&t| t == 0)
}
#[inline]
fn col_str_of(col: &SiftColInC, r: usize) -> (*const u8, u32) {
    unsafe {
        if !col.s.is_null() {
            ((*col.s.add(r)).cast::<u8>(), *col.slen.add(r))
        } else {
            let code = *col.dcode.add(r) as usize;
            let pd = &*col.pdict;
            ((*pd.p.add(code)).cast::<u8>(), *pd.len.add(code))
        }
    }
}
pub unsafe fn sift_rs_row_pack_build(
    rows: *const SiftRowsHeadC,
    granules_len: u64,
    out: *mut c_void,
    built_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *built_out = false;
            if !out.is_null() {
                *built_out = row_pack_build_inner(rows, granules_len, out.cast())?;
            }
            Ok(())
        })
    }
}
unsafe fn row_pack_build_inner(
    rows: *const SiftRowsHeadC,
    granules_len: u64,
    dst: *mut sift_abi::handles::StringInfoData,
) -> Result<bool, SiftError> {
    unsafe {
        if rows.is_null() {
            return Ok(false);
        }
        let r = &*rows;
        if r.ncols <= 0 || r.ncols > i32::from(u16::MAX) || r.nrows <= 0 || r.cols.is_null() {
            return Ok(false);
        }
        let (nrows, ncols) = (r.nrows as usize, r.ncols as usize);
        let (col_ins, tids) = (
            sift_pg_base::guard::opt_slice(r.cols, ncols),
            sift_pg_base::guard::opt_slice(r.tid, nrows),
        );
        let mut cols = Vec::with_capacity(ncols);
        for col in col_ins {
            let mut pc = SiftRowPackColC {
                kind: col.kind as u8,
                width: if col.kind == SIFT_CELL_F8 { 8 } else { 0 },
                pad16: 0,
                pad32: 0,
                base: 0,
            };
            let tags_ok = col_tags_clear(col, nrows);
            if col.group1 > 0 || !col.eoff.is_null() || (col.kind != SIFT_CELL_STR && !tags_ok) {
                return Ok(false);
            }
            if col.kind == SIFT_CELL_INT {
                let mut lo = i64::MAX;
                let mut hi = i64::MIN;
                for row_idx in 0..nrows {
                    if !col_is_null(col, row_idx) {
                        let v = *col.i.add(row_idx);
                        lo = lo.min(v);
                        hi = hi.max(v);
                    }
                }
                if lo > hi {
                    pc.base = 0;
                    pc.width = width_of(0);
                } else {
                    pc.base = lo;
                    pc.width = width_of((hi as u64).wrapping_sub(lo as u64));
                }
            }
            cols.push(pc);
        }
        let nblocks = nrows.div_ceil(SIFT_ROW_PACK_ROWS);
        let meta_len = 32 + ncols * 16;
        let dir_off = align8(meta_len + 4);
        let data_off = align8(dir_off + nblocks * 20);
        let mut section = vec![0u8; data_off];
        let mut entries: Vec<SiftRowPackBlockEntryV2C> = Vec::with_capacity(nblocks);
        let mut raw = Vec::new();
        let mut null_bm = vec![0u8; null_bytes(ncols)];
        let (mut has_wide, mut sampled, mut built) = (false, 0u64, true);
        let lz4_avail = sift_host_colz_available(SIFT_CC_ALG_LZ4);
        let share_pct = if cfg!(feature = "testing") {
            SHARE_PERCENT.load(Ordering::Relaxed)
        } else {
            SIFT_ROW_PACK_SHARE_PERCENT as i32
        };
        for b in 0..nblocks {
            if !built {
                break;
            }
            sift_pg_base::pg::check_interrupts()?;
            let from = b * SIFT_ROW_PACK_ROWS;
            let n = SIFT_ROW_PACK_ROWS.min(nrows - from);
            raw.clear();
            raw.resize((n + 1) * 4, 0);
            let mut offs = Vec::with_capacity(n + 1);
            for i in 0..n {
                let row_idx = from + i;
                offs.push(raw.len() as u32);
                null_bm.fill(0);
                for (c, col) in col_ins.iter().enumerate() {
                    if col_is_null(col, row_idx) {
                        null_bm[c / 8] |= 1u8 << (c % 8);
                    }
                }
                raw.extend_from_slice(&tids[row_idx].to_le_bytes());
                raw.extend_from_slice(&null_bm);
                let fixed_at = raw.len();
                raw.extend_from_slice(&0u16.to_le_bytes());
                for (c, col) in col_ins.iter().enumerate() {
                    if col.kind != SIFT_CELL_STR && (null_bm[c / 8] & (1u8 << (c % 8))) == 0 {
                        if col.kind == SIFT_CELL_F8 {
                            let fv = *col.f.add(row_idx);
                            raw.extend_from_slice(&fv.to_le_bytes());
                        } else {
                            let iv = *col.i.add(row_idx);
                            let diff = (iv as u64).wrapping_sub(cols[c].base as u64);
                            let le = diff.to_le_bytes();
                            raw.extend_from_slice(&le[..usize::from(cols[c].width)]);
                        }
                    }
                }
                let fixed_bytes = (raw.len() - fixed_at - 2) as u16;
                raw[fixed_at..fixed_at + 2].copy_from_slice(&fixed_bytes.to_le_bytes());
                for (c, col) in col_ins.iter().enumerate() {
                    if col.kind == SIFT_CELL_STR && (null_bm[c / 8] & (1u8 << (c % 8))) == 0 {
                        let (sp, slen) = col_str_of(col, row_idx);
                        let ext_tag = !col.tag.is_null() && *col.tag.add(row_idx) != 0;
                        let is_ext = ext_tag || (slen as usize) > SIFT_ROW_PACK_INLINE_MAX;
                        let stored = if is_ext {
                            has_wide = true;
                            SIFT_ROW_PACK_EXT_SENTINEL
                        } else {
                            slen as u16
                        };
                        raw.extend_from_slice(&stored.to_le_bytes());
                        if !is_ext && slen > 0 {
                            let sbytes = sift_pg_base::guard::opt_slice(sp, slen as usize);
                            raw.extend_from_slice(sbytes);
                        }
                    }
                }
            }
            offs.push(raw.len() as u32);
            for (idx, off) in offs.iter().enumerate() {
                raw[idx * 4..idx * 4 + 4].copy_from_slice(&off.to_le_bytes());
            }
            let mut base = SiftRowPackBlockEntryC {
                off_qwords: ((section.len() - data_off) / 8) as u32,
                comp_len: raw.len() as u32,
                raw_len: raw.len() as u32,
                nrows: n as u16,
                codec_flags: SIFT_RPACK_CODEC_RAW,
            };
            let (mut comp_buf, mut use_comp) = (Vec::new(), false);
            if lz4_avail {
                let cap = sift_host_colz_bound(SIFT_CC_ALG_LZ4, raw.len());
                comp_buf.resize(cap, 0);
                if let Ok(clen) = CAbiHost.lz4_compress(&raw, &mut comp_buf)
                    && clen > 0
                    && clen < raw.len()
                {
                    comp_buf.truncate(clen);
                    base.comp_len = clen as u32;
                    base.codec_flags = SIFT_RPACK_CODEC_LZ4;
                    use_comp = true;
                }
            }
            let payload = if use_comp {
                comp_buf.as_slice()
            } else {
                raw.as_slice()
            };
            let crc = block_crc(&base, payload);
            entries.push(SiftRowPackBlockEntryV2C { base, crc32c: crc });
            if section.len() + payload.len() + 8 >= MAX_ALLOC_SIZE {
                built = false;
            } else {
                section.extend_from_slice(payload);
                while !section.len().is_multiple_of(8) {
                    section.push(0);
                }
            }
            if b < SIFT_ROW_PACK_SAMPLE_BLOCKS {
                sampled += u64::from(base.comp_len);
            }
            let sample_n = SIFT_ROW_PACK_SAMPLE_BLOCKS.min(nblocks);
            if built && b == sample_n - 1 {
                let est = (sampled as f64) * (nblocks as f64) / (sample_n as f64) * 100.0;
                let lim = (granules_len as f64) * (share_pct as f64);
                built = est <= lim;
            }
        }
        if !built {
            si_reset(dst.cast());
            return Ok(false);
        }
        let flags = if has_wide {
            SIFT_RPACK_FLAG_HAS_WIDE
        } else {
            SIFT_RPACK_FLAG_NONE
        };
        section[0..4].copy_from_slice(&SIFT_ROW_PACK_MAGIC.to_le_bytes());
        section[4..6].copy_from_slice(&SIFT_ROW_PACK_VER.to_le_bytes());
        section[6..8].copy_from_slice(&flags.to_le_bytes());
        section[8..10].copy_from_slice(&(ncols as u16).to_le_bytes());
        section[10..12].copy_from_slice(&(SIFT_ROW_PACK_ROWS as u16).to_le_bytes());
        section[12..16].copy_from_slice(&(nblocks as u32).to_le_bytes());
        section[16..20].copy_from_slice(&(nrows as u32).to_le_bytes());
        section[20..24].copy_from_slice(&(dir_off as u32).to_le_bytes());
        section[24..32].copy_from_slice(&(data_off as u64).to_le_bytes());
        for (c, col) in cols.iter().enumerate() {
            let o = 32 + c * 16;
            section[o] = col.kind;
            section[o + 1] = col.width;
            section[o + 8..o + 16].copy_from_slice(&col.base.to_le_bytes());
        }
        let meta_crc = crc32c(&section[..meta_len]);
        section[meta_len..meta_len + 4].copy_from_slice(&meta_crc.to_le_bytes());
        for (i, e2) in entries.iter().enumerate() {
            let o = dir_off + i * 20;
            section[o..o + 16].copy_from_slice(&block_entry_bytes(&e2.base));
            section[o + 16..o + 20].copy_from_slice(&e2.crc32c.to_le_bytes());
        }
        let st = si_append(dst, &section);
        if st.is_ok() {
            Ok(true)
        } else {
            Err(SiftError::from_err_buf(st, &SiftErrBuf::default()))
        }
    }
}
pub extern "C" fn sift_rs_row_pack_set_policy(pct: c_int) -> c_int {
    SHARE_PERCENT.swap(pct, Ordering::Relaxed)
}
pub unsafe extern "C" fn sift_rs_row_pack_get_stats(
    reset: bool,
    blocks_out: *mut u64,
    rows_out: *mut u64,
    ext_out: *mut u64,
) {
    unsafe {
        let (b, r, e) = if reset {
            (
                BLOCKS_READ.swap(0, Ordering::Relaxed),
                ROWS_READ.swap(0, Ordering::Relaxed),
                EXTERNAL_CELLS.swap(0, Ordering::Relaxed),
            )
        } else {
            (
                BLOCKS_READ.load(Ordering::Relaxed),
                ROWS_READ.load(Ordering::Relaxed),
                EXTERNAL_CELLS.load(Ordering::Relaxed),
            )
        };
        sift_pg_base::guard::write_opt(blocks_out, b);
        sift_pg_base::guard::write_opt(rows_out, r);
        sift_pg_base::guard::write_opt(ext_out, e);
    }
}
#[inline]
const fn width_of(range: u64) -> u8 {
    if range <= u8::MAX as u64 {
        1
    } else if range <= u16::MAX as u64 {
        2
    } else if range <= u32::MAX as u64 {
        4
    } else {
        8
    }
}
