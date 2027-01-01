use crate::host_helpers::host_alloc;
use crate::row::pack::{
    BLOCKS_READ, EXTERNAL_CELLS, ROWS_READ, RPACK_NO_VALUE, SiftF2CellC, SiftRowPackBlkC, SiftRowPackBlockEntryV2C,
    SiftRowPackCellC, SiftRowPackColC, SiftRowPackRowC, SiftStrCellC, block_crc, column_valid, null_bytes, raw_len_max,
};
use core::ffi::{c_char, c_int};

use core::sync::atomic::Ordering;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::align::align8;
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_host::SiftError;
use sift_pg_base::colz;
use sift_pg_base::pg::{McxtOps, McxtRef, PgBox, PgSlice, borrow::PgRef};

use sift_simd::agg::crc32c;
use sift_table_f2::row::{
    SIFT_ROW_PACK_EXT_SENTINEL, SIFT_ROW_PACK_MAGIC, SIFT_ROW_PACK_ROWS, SIFT_ROW_PACK_VER, SIFT_ROW_PACK_VER_1,
    SIFT_RPACK_CODEC_LZ4, SIFT_RPACK_CODEC_MASK, SIFT_RPACK_CODEC_RAW,
};
pub fn sift_rs_row_pack_validate_head(bytes: &[u8], ncols: c_int, sec_len: u64, blk: u32) -> Result<(), SiftError> {
    if ncols <= 0 || bytes.len() < 32 {
        return Err(SiftError::corrupt_data("sift: a row pack is shorter than its header"));
    }

    let le_u16 = |o| sift_abi::bytes::u16_at(bytes, o);
    let le_u32 = |o| sift_abi::bytes::u32_at(bytes, o);
    let le_u64 = |o| sift_abi::bytes::u64_at(bytes, o);
    let magic = le_u32(0);
    let version = le_u16(4);
    let h_ncols = le_u16(8);
    let rows_per_blk = le_u16(10);
    let nblocks = le_u32(12);
    let dir_off = le_u32(20);
    let data_off = le_u64(24);
    let v2 = version == SIFT_ROW_PACK_VER;
    let meta_len = 32 + (ncols as usize) * 16;
    let need_head = meta_len + if v2 { 4 } else { 0 };
    let entry_sz: u64 = if v2 { 20 } else { 16 };
    if magic != SIFT_ROW_PACK_MAGIC
        || (version != SIFT_ROW_PACK_VER_1 && !v2)
        || i32::from(h_ncols) != ncols
        || usize::from(rows_per_blk) != SIFT_ROW_PACK_ROWS
        || blk >= nblocks
        || bytes.len() < need_head
        || sec_len < need_head as u64
        || u64::from(dir_off) < need_head as u64
        || u64::from(dir_off) + u64::from(nblocks) * entry_sz > sec_len
        || data_off > sec_len
    {
        return Err(SiftError::corrupt_data("sift: a row pack does not match its part"));
    }
    if v2 && crc32c(&bytes[..meta_len]) != le_u32(meta_len) {
        return Err(SiftError::corrupt_data("sift: a row pack header checksum does not match"));
    }
    for c in 0..(ncols as usize) {
        let o = 32 + c * 16;
        let col =
            SiftRowPackColC { kind: bytes[o], width: bytes[o + 1], pad16: 0, pad32: 0, base: le_u64(o + 8) as i64 };
        if !column_valid(&col) {
            return Err(SiftError::corrupt_data(format!(
                "sift: column {c} of a row pack is of kind {} and width {}",
                col.kind, col.width
            )));
        }
    }
    Ok(())
}
pub fn sift_rs_row_pack_decode_block<'cx>(
    cx: McxtRef<'cx>,
    cols_bytes: &[u8],
    entry: &SiftRowPackBlockEntryV2C,
    v2: bool,
    bounds: (u64, u64),
    comp: &[u8],
) -> Result<PgSlice<'cx, u8>, SiftError> {
    let ncols = cols_bytes.len() / size_of::<SiftRowPackColC>();
    let (data_off, sec_len) = bounds;

    if !cols_bytes.len().is_multiple_of(size_of::<SiftRowPackColC>())
        || ncols == 0
        || ncols > u16::MAX as usize
        || comp.len() != entry.base.comp_len as usize
    {
        return Err(SiftError::corrupt_data("sift: a row pack block does not match its entry"));
    }
    let e2 = *entry;
    let e = e2.base;
    let codec = e.codec_flags & SIFT_RPACK_CODEC_MASK;
    if e.nrows == 0
        || usize::from(e.nrows) > SIFT_ROW_PACK_ROWS
        || data_off.checked_add(u64::from(e.off_qwords) * 8 + u64::from(e.comp_len)).is_none_or(|end| end > sec_len)
        || u64::from(e.raw_len) < (u64::from(e.nrows) + 1) * 4
        || u64::from(e.raw_len) > raw_len_max(ncols, u32::from(e.nrows))
        || codec > SIFT_RPACK_CODEC_LZ4
        || (codec == SIFT_RPACK_CODEC_RAW && e.comp_len != e.raw_len)
    {
        return Err(SiftError::corrupt_data("sift: a row pack block does not match its entry"));
    }

    if v2 && block_crc(&e, comp) != e2.crc32c {
        return Err(SiftError::corrupt_data("sift: a row pack block checksum does not match"));
    }
    let hdr_sz = core::mem::size_of::<SiftRowPackBlkC>();
    let cols_sz = ncols * core::mem::size_of::<SiftRowPackColC>();
    let total = hdr_sz + cols_sz + (e.raw_len as usize);
    let mut block_owner = cx.zeroed_slice::<u8>(total)?;
    let (header, body) = block_owner.split_at_mut(hdr_sz);
    let (cols, block) = body.split_at_mut(cols_sz);
    header[..4].copy_from_slice(&u32::from(e.nrows).to_ne_bytes());
    header[4..8].copy_from_slice(&e.raw_len.to_ne_bytes());
    header[8..10].copy_from_slice(&(ncols as u16).to_ne_bytes());
    cols.copy_from_slice(cols_bytes);
    if codec == SIFT_RPACK_CODEC_RAW {
        block.copy_from_slice(comp);
    } else {
        if !colz::available(SIFT_CC_ALG_LZ4) {
            return Err(SiftError::unsupported(
                "row pack block requires LZ4 compression",
                "Rebuild pg_sift with liblz4 support.",
            ));
        }

        if colz::decompress(SIFT_CC_ALG_LZ4, comp, block).is_err() {
            return Err(SiftError::corrupt_data("sift: a row pack block does not decompress"));
        }
    }
    if cfg!(feature = "testing") {
        BLOCKS_READ.fetch_add(1, Ordering::Relaxed);
    }
    Ok(block_owner)
}
#[derive(Clone, Copy, Debug)]
pub struct RowPackBlock<'a> {
    pub nrows: u32,
    cols: &'a [u8],
    rows: &'a [u8],
}
impl<'a> RowPackBlock<'a> {
    pub fn read(bytes: &'a [u8]) -> Result<Self, SiftError> {
        let Some((header, body)) = bytes.split_at_checked(size_of::<SiftRowPackBlkC>()) else {
            return Err(SiftError::corrupt_data("short row pack block header"));
        };
        let nrows = u32::from_ne_bytes([header[0], header[1], header[2], header[3]]);
        let len = u32::from_ne_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let ncols = u16::from_ne_bytes([header[8], header[9]]);
        let (cols, rows) = body
            .split_at_checked(usize::from(ncols) * size_of::<SiftRowPackColC>())
            .ok_or_else(|| SiftError::corrupt_data("short row pack columns"))?;
        if nrows == 0
            || nrows as usize > SIFT_ROW_PACK_ROWS
            || ncols == 0
            || rows.len() != len
            || len < (nrows as usize + 1) * 4
        {
            return Err(SiftError::corrupt_data("invalid row pack block length"));
        }
        Ok(Self { nrows, cols, rows })
    }
    pub(crate) unsafe fn cached(block: PgRef<'a, SiftRowPackBlkC>) -> Self {
        let base = block.as_ptr();
        let h = unsafe { base.read_unaligned() };
        let start = unsafe { base.cast::<u8>().add(size_of::<SiftRowPackBlkC>()) };
        let size = usize::from(h.ncols) * size_of::<SiftRowPackColC>();
        let data = unsafe { sift_pg_base::guard::opt_slice(start, size + h.len as usize) };
        let (cols, rows) = data.split_at(size);
        Self { nrows: h.nrows, cols, rows }
    }
    fn row(self, row: u32) -> Result<&'a [u8], SiftError> {
        let bytes = self.rows;
        if row >= self.nrows {
            return Err(SiftError::corrupt_other_data("sift: a row of a row pack is damaged"));
        }
        let o0 = (row as usize) * 4;
        let o1 = o0 + 4;
        if o1 + 4 > bytes.len() {
            return Err(SiftError::corrupt_other_data("sift: a row of a row pack is damaged"));
        }
        let from = u32::from_le_bytes([bytes[o0], bytes[o0 + 1], bytes[o0 + 2], bytes[o0 + 3]]) as usize;
        let to = u32::from_le_bytes([bytes[o1], bytes[o1 + 1], bytes[o1 + 2], bytes[o1 + 3]]) as usize;
        if from < (self.nrows as usize + 1) * 4 || from > to || to > bytes.len() || to - from < 8 {
            return Err(SiftError::corrupt_other_data("sift: a row of a row pack is damaged"));
        }
        Ok(&bytes[from..to])
    }
}
pub fn row_pack_holds(b: RowPackBlock<'_>, row: u32, tid: u64) -> Result<bool, SiftError> {
    if row >= b.nrows {
        return Ok(false);
    }
    let rb = b.row(row)?;
    Ok(u64::from_le_bytes([rb[0], rb[1], rb[2], rb[3], rb[4], rb[5], rb[6], rb[7]]) == tid)
}
pub unsafe fn sift_rs_row_pack_row<'cx>(
    cx: McxtRef<'cx>,
    br: RowPackBlock<'_>,
    row: u32,
) -> Result<PgBox<'cx, SiftRowPackRowC>, SiftError> {
    unsafe {
        let rb = br.row(row)?;
        let ncols = br.cols.len() / size_of::<SiftRowPackColC>();
        let head = align8(core::mem::size_of::<SiftRowPackRowC>());
        let cols_sz = ncols * core::mem::size_of::<SiftRowPackColC>();
        let off_sz = ncols * core::mem::size_of::<u32>();
        let total = head + cols_sz + off_sz + rb.len();
        let mem = host_alloc(cx.as_ptr(), total, 8, true).cast::<u8>();
        if mem.is_null() {
            return Err(SiftError::oom("out of memory", String::new()));
        }
        let rp = mem.cast::<SiftRowPackRowC>();
        let cols_dst = mem.add(head).cast::<SiftRowPackColC>();
        let off_dst = mem.add(head + cols_sz).cast::<u32>();
        let row_dst = mem.add(head + cols_sz + off_sz);
        sift_pg_base::guard::write_slice(cols_dst.cast::<u8>(), br.cols);
        sift_pg_base::guard::write_slice(row_dst, rb.as_ref());
        *rp = SiftRowPackRowC { ncols: ncols as u16, len: rb.len() as u32, cols: cols_dst, row: row_dst, off: off_dst };
        let mut owner = PgBox::from_raw(rp).ok_or_else(|| SiftError::oom("out of memory", String::new()))?;
        let nbm = null_bytes(ncols);
        if rb.len() < 8 + nbm + 2 {
            return Err(SiftError::corrupt_other_data("sift: a row of a row pack is damaged"));
        }
        let fixed_bytes = u16::from_le_bytes([rb[8 + nbm], rb[8 + nbm + 1]]) as usize;
        let mut fixed = 8 + nbm + 2;
        let mut strs = fixed + fixed_bytes;
        let rr = &mut *owner;
        let (cols_slice, off_slice) =
            (sift_pg_base::guard::opt_slice(rr.cols, ncols), sift_pg_base::guard::opt_slice_mut(rr.off, ncols));
        for (c, pc) in cols_slice.iter().enumerate() {
            if (rb[8 + c / 8] & (1u8 << (c % 8))) != 0 {
                off_slice[c] = RPACK_NO_VALUE;
            } else if u32::from(pc.kind) == SIFT_CELL_STR {
                if strs + 2 > rb.len() {
                    return Err(SiftError::corrupt_other_data("sift: a row of a row pack is damaged"));
                }
                let slen = u16::from_le_bytes([rb[strs], rb[strs + 1]]);
                off_slice[c] = strs as u32;
                strs += 2 + if slen == SIFT_ROW_PACK_EXT_SENTINEL { 0 } else { usize::from(slen) };
            } else {
                off_slice[c] = fixed as u32;
                fixed += if u32::from(pc.kind) == SIFT_CELL_F8 { 8 } else { usize::from(pc.width) };
            }
        }
        if fixed > 8 + nbm + 2 + fixed_bytes || strs > rb.len() {
            return Err(SiftError::corrupt_other_data("sift: a row of a row pack is damaged"));
        }
        if cfg!(feature = "testing") {
            ROWS_READ.fetch_add(1, Ordering::Relaxed);
        }
        Ok(owner)
    }
}
pub unsafe fn sift_row_pack_cell(rr: &SiftRowPackRowC, col: c_int, out: &mut SiftF2CellC) -> SiftRowPackCellC {
    unsafe {
        if !(0..i32::from(rr.ncols)).contains(&col) {
            return SiftRowPackCellC::Null;
        }
        *out = crate::row::pack::SiftF2CellC::default();
        let c = col as usize;
        let off = *rr.off.add(c);
        if off == RPACK_NO_VALUE {
            out.isnull = true;
            return crate::row::pack::SiftRowPackCellC::Null;
        }
        let (pc, p) = (*rr.cols.add(c), rr.row.add(off as usize));
        match u32::from(pc.kind) {
            SIFT_CELL_F8 => {
                let mut b = [0u8; 8];
                sift_pg_base::guard::copy_opt(p, b.as_mut_ptr(), 8);
                out.f = f64::from_le_bytes(b);
            }
            SIFT_CELL_INT => {
                let mut b = [0u8; 8];
                sift_pg_base::guard::copy_opt(p, b.as_mut_ptr(), usize::from(pc.width));
                let delta = u64::from_le_bytes(b);
                out.i = (pc.base as u64).wrapping_add(delta) as i64;
            }
            _ => {
                let mut lb = [0u8; 2];
                sift_pg_base::guard::copy_opt(p, lb.as_mut_ptr(), 2);
                let slen = u16::from_le_bytes(lb);
                if slen == SIFT_ROW_PACK_EXT_SENTINEL {
                    if cfg!(feature = "testing") {
                        EXTERNAL_CELLS.fetch_add(1, Ordering::Relaxed);
                    }
                    return crate::row::pack::SiftRowPackCellC::External;
                }
                let sp = p.add(2).cast::<c_char>();
                out.s = SiftStrCellC { p: sp, len: u32::from(slen), isnull: false };
            }
        }
        crate::row::pack::SiftRowPackCellC::Value
    }
}
