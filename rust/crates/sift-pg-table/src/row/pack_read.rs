//! `SEC_ROW_PACK` (`RPK2` ver 1/2) reader, validator, and cell extractor.

use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::align::align8;
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_pg_base::guard::opt_slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shred::hash::crc32c;
use sift_table_f2::row::{
    SIFT_ROW_PACK_EXT_SENTINEL, SIFT_ROW_PACK_MAGIC, SIFT_ROW_PACK_ROWS, SIFT_ROW_PACK_VER,
    SIFT_ROW_PACK_VER_1, SIFT_RPACK_CODEC_LZ4, SIFT_RPACK_CODEC_MASK, SIFT_RPACK_CODEC_RAW,
};

use crate::host_helpers::{host_alloc, write_err};
use crate::row::pack::{
    BLOCKS_READ, EXTERNAL_CELLS, ROWS_READ, RPACK_NO_VALUE, SiftF2CellC, SiftRowPackBlkC,
    SiftRowPackBlockEntryV2C, SiftRowPackCellC, SiftRowPackColC, SiftRowPackRowC, SiftStrCellC,
    block_crc, column_valid, null_bytes, raw_len_max,
};
use sift_pg_base::c::sift_host_colz_available;
use sift_pg_base::c::sift_host_lz4_decompress;

/// Validates a `SiftRowPackHdr` + columns + CRC32C against `ncols`, `sec_len`, and `blk`.
///
/// # Safety
/// `head` must be readable for `head_len` bytes; `err` must be null or writable.
pub unsafe fn sift_rs_row_pack_validate_head(
    head: *const u8,
    head_len: usize,
    ncols: c_int,
    sec_len: u64,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if head.is_null() || ncols <= 0 || head_len < 32 {
            write_err(
                err,
                SiftStatus::ErrCorruptData,
                "sift: a row pack is shorter than its header",
                "",
                "",
            );

            return SiftStatus::ErrCorruptData;
        }
        let bytes = core::slice::from_raw_parts(head, head_len);
        let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        let h_ncols = u16::from_le_bytes([bytes[8], bytes[9]]);
        let rows_per_blk = u16::from_le_bytes([bytes[10], bytes[11]]);
        let nblocks = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let dir_off = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        let data_off = u64::from_le_bytes([
            bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
        ]);

        if magic != SIFT_ROW_PACK_MAGIC
            || (version != SIFT_ROW_PACK_VER_1 && version != SIFT_ROW_PACK_VER)
            || i32::from(h_ncols) != ncols
            || usize::from(rows_per_blk) != SIFT_ROW_PACK_ROWS
            || blk >= nblocks
        {
            write_err(
                err,
                SiftStatus::ErrCorruptData,
                "sift: a row pack does not match its part",
                "",
                "",
            );

            return SiftStatus::ErrCorruptData;
        }

        let v2 = version == SIFT_ROW_PACK_VER;
        let meta_len = 32 + (ncols as usize) * 16;
        let need_head = meta_len + if v2 { 4 } else { 0 };
        let entry_sz: u64 = if v2 { 20 } else { 16 };
        if head_len < need_head
            || sec_len < need_head as u64
            || u64::from(dir_off) < need_head as u64
            || u64::from(dir_off) + u64::from(nblocks) * entry_sz > sec_len
            || data_off > sec_len
        {
            write_err(
                err,
                SiftStatus::ErrCorruptData,
                "sift: a row pack does not match its part",
                "",
                "",
            );

            return SiftStatus::ErrCorruptData;
        }

        if v2 {
            let stored_crc = u32::from_le_bytes([
                bytes[meta_len],
                bytes[meta_len + 1],
                bytes[meta_len + 2],
                bytes[meta_len + 3],
            ]);
            if crc32c(&bytes[..meta_len]) != stored_crc {
                write_err(
                    err,
                    SiftStatus::ErrCorruptData,
                    "sift: a row pack header checksum does not match",
                    "",
                    "",
                );

                return SiftStatus::ErrCorruptData;
            }
        }

        for c in 0..(ncols as usize) {
            let o = 32 + c * 16;
            let col = SiftRowPackColC {
                kind: bytes[o],
                width: bytes[o + 1],
                pad16: 0,
                pad32: 0,
                base: i64::from_le_bytes([
                    bytes[o + 8],
                    bytes[o + 9],
                    bytes[o + 10],
                    bytes[o + 11],
                    bytes[o + 12],
                    bytes[o + 13],
                    bytes[o + 14],
                    bytes[o + 15],
                ]),
            };
            if !column_valid(&col) {
                let msg = format!(
                    "sift: column {c} of a row pack is of kind {} and width {}",
                    col.kind, col.width
                );
                write_err(err, SiftStatus::ErrCorruptData, &msg, "", "");
                return SiftStatus::ErrCorruptData;
            }
        }
        SiftStatus::Ok
    }
}

/// Validates a block entry, verifies CRC32C (v2), decompresses LZ4 if needed, and
/// constructs a `palloc`'d `SiftRowPackBlk`.
///
/// # Safety
/// `cols_bytes` has `ncols * 16` readable bytes; `payload` has `entry.comp_len` readable bytes;
/// `out_blk` and `err` must be valid writable pointers.
pub unsafe fn sift_rs_row_pack_decode_block(
    ncols: c_int,
    cols_bytes: *const u8,
    entry: *const SiftRowPackBlockEntryV2C,
    v2: bool,
    data_off: u64,
    sec_len: u64,
    payload: *const u8,
    out_blk: &mut *mut SiftRowPackBlkC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out_blk = ptr::null_mut();
        if entry.is_null() || cols_bytes.is_null() || ncols <= 0 {
            return SiftStatus::ErrCorruptData;
        }
        let e2 = *entry;
        let e = e2.base;
        let codec = e.codec_flags & SIFT_RPACK_CODEC_MASK;
        if e.nrows == 0
            || usize::from(e.nrows) > SIFT_ROW_PACK_ROWS
            || data_off + u64::from(e.off_qwords) * 8 + u64::from(e.comp_len) > sec_len
            || u64::from(e.raw_len) < (u64::from(e.nrows) + 1) * 4
            || u64::from(e.raw_len) > raw_len_max(ncols as usize, u32::from(e.nrows))
            || codec > SIFT_RPACK_CODEC_LZ4
            || (codec == SIFT_RPACK_CODEC_RAW && e.comp_len != e.raw_len)
        {
            write_err(
                err,
                SiftStatus::ErrCorruptData,
                "sift: a row pack block does not match its entry",
                "",
                "",
            );

            return SiftStatus::ErrCorruptData;
        }

        let comp = opt_slice(payload, e.comp_len as usize);
        if v2 && block_crc(&e, comp) != e2.crc32c {
            write_err(
                err,
                SiftStatus::ErrCorruptData,
                "sift: a row pack block checksum does not match",
                "",
                "",
            );

            return SiftStatus::ErrCorruptData;
        }

        let hdr_sz = core::mem::size_of::<SiftRowPackBlkC>();
        let cols_sz = (ncols as usize) * core::mem::size_of::<SiftRowPackColC>();
        let total = hdr_sz + cols_sz + (e.raw_len as usize);
        let raw_ptr = host_alloc(ptr::null_mut(), total, 8, false).cast::<u8>();
        if raw_ptr.is_null() {
            write_err(err, SiftStatus::ErrOom, "out of memory", "", "");
            return SiftStatus::ErrOom;
        }
        let blk_ptr = raw_ptr.cast::<SiftRowPackBlkC>();

        *blk_ptr = SiftRowPackBlkC {
            nrows: u32::from(e.nrows),
            len: e.raw_len,
            ncols: ncols as u16,
            pad: 0,
        };
        ptr::copy_nonoverlapping(cols_bytes, raw_ptr.add(hdr_sz), cols_sz);

        let dst_bytes = raw_ptr.add(hdr_sz + cols_sz);
        if codec == SIFT_RPACK_CODEC_RAW {
            sift_pg_base::guard::write_slice(dst_bytes, comp.as_ref());
        } else {
            if !sift_host_colz_available(SIFT_CC_ALG_LZ4) {
                write_err(
                    err,
                    SiftStatus::ErrUnsupported,
                    "row pack block requires LZ4 compression",
                    "",
                    "Rebuild pg_sift with liblz4 support.",
                );

                return SiftStatus::ErrUnsupported;
            }
            let mut de_eb = SiftErrBuf::zeroed();
            let dst = sift_host_lz4_decompress(
                comp.as_ptr(),
                comp.len(),
                dst_bytes,
                e.raw_len as usize,
                &mut de_eb,
            );
            if !dst.is_ok() {
                write_err(
                    err,
                    SiftStatus::ErrCorruptData,
                    "sift: a row pack block does not decompress",
                    "",
                    "",
                );

                return SiftStatus::ErrCorruptData;
            }
        }

        if cfg!(feature = "testing") {
            BLOCKS_READ.fetch_add(1, Ordering::Relaxed);
        }
        *out_blk = blk_ptr;
        SiftStatus::Ok
    }
}

fn row_bytes_slice(b: &SiftRowPackBlkC, row: u32) -> Result<&[u8], SiftStatus> {
    let base = core::ptr::from_ref(b).cast::<u8>();
    let cols_sz = usize::from(b.ncols) * core::mem::size_of::<SiftRowPackColC>();
    // SAFETY: `b` has `b.len` payload bytes immediately following header + columns.
    let bytes = unsafe {
        core::slice::from_raw_parts(
            base.add(core::mem::size_of::<SiftRowPackBlkC>() + cols_sz),
            b.len as usize,
        )
    };
    let o0 = (row as usize) * 4;
    let o1 = o0 + 4;
    if o1 + 4 > bytes.len() {
        return Err(SiftStatus::ErrCorruptOtherData);
    }
    let from =
        u32::from_le_bytes([bytes[o0], bytes[o0 + 1], bytes[o0 + 2], bytes[o0 + 3]]) as usize;
    let to = u32::from_le_bytes([bytes[o1], bytes[o1 + 1], bytes[o1 + 2], bytes[o1 + 3]]) as usize;
    if from > to || to > bytes.len() || to - from < 8 {
        return Err(SiftStatus::ErrCorruptOtherData);
    }
    Ok(&bytes[from..to])
}

/// Non-longjmping backing for `sift_row_pack_holds`.
///
/// # Safety
/// `b` must be a valid `SiftRowPackBlk`; `holds_out` and `err` must be valid writable pointers.
pub unsafe fn sift_rs_row_pack_holds(
    b: *const SiftRowPackBlkC,
    row: u32,
    tid: u64,
    holds_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *holds_out = false;
        if b.is_null() {
            return SiftStatus::Ok;
        }
        let br = &*b;
        if row >= br.nrows {
            return SiftStatus::Ok;
        }
        match row_bytes_slice(br, row) {
            Ok(rb) => {
                let stored =
                    u64::from_le_bytes([rb[0], rb[1], rb[2], rb[3], rb[4], rb[5], rb[6], rb[7]]);
                *holds_out = stored == tid;
                SiftStatus::Ok
            }
            Err(st) => {
                write_err(err, st, "sift: a row of a row pack is damaged", "", "");

                st
            }
        }
    }
}

/// Non-longjmping backing for `sift_row_pack_row`.
///
/// # Safety
/// `b` must be a valid `SiftRowPackBlk`; `row_out` and `err` must be valid writable pointers.
pub unsafe fn sift_rs_row_pack_row(
    b: *const SiftRowPackBlkC,
    row: u32,
    row_out: *mut *mut SiftRowPackRowC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *row_out = ptr::null_mut();
        if b.is_null() {
            return SiftStatus::ErrCorruptOtherData;
        }
        let br = &*b;
        let rb = match row_bytes_slice(br, row) {
            Ok(s) => s,
            Err(st) => {
                write_err(err, st, "sift: a row of a row pack is damaged", "", "");
                return st;
            }
        };
        let ncols = usize::from(br.ncols);
        let head = align8(core::mem::size_of::<SiftRowPackRowC>());
        let cols_sz = ncols * core::mem::size_of::<SiftRowPackColC>();
        let off_sz = ncols * core::mem::size_of::<u32>();
        let total = head + cols_sz + off_sz + rb.len();
        let mem = host_alloc(ptr::null_mut(), total, 8, false).cast::<u8>();
        if mem.is_null() {
            write_err(err, SiftStatus::ErrOom, "out of memory", "", "");
            return SiftStatus::ErrOom;
        }
        let rp = mem.cast::<SiftRowPackRowC>();

        let cols_dst = mem.add(head).cast::<SiftRowPackColC>();
        let off_dst = mem.add(head + cols_sz).cast::<u32>();
        let row_dst = mem.add(head + cols_sz + off_sz);
        let src_cols = (b.cast::<u8>()).add(core::mem::size_of::<SiftRowPackBlkC>());
        ptr::copy_nonoverlapping(src_cols, cols_dst.cast::<u8>(), cols_sz);
        sift_pg_base::guard::write_slice(row_dst, rb.as_ref());
        *rp = SiftRowPackRowC {
            ncols: br.ncols,
            len: rb.len() as u32,
            cols: cols_dst,
            row: row_dst,
            off: off_dst,
        };

        // Place column offsets (`place_values`).
        let nbm = null_bytes(ncols);
        if rb.len() < 8 + nbm + 2 {
            write_err(
                err,
                SiftStatus::ErrCorruptOtherData,
                "sift: a row of a row pack is damaged",
                "",
                "",
            );

            return SiftStatus::ErrCorruptOtherData;
        }
        let fixed_bytes = u16::from_le_bytes([rb[8 + nbm], rb[8 + nbm + 1]]) as usize;
        let mut fixed = 8 + nbm + 2;
        let mut strs = fixed + fixed_bytes;
        let rr = &mut *rp;
        let (cols_slice, off_slice) = (
            core::slice::from_raw_parts(rr.cols, ncols),
            core::slice::from_raw_parts_mut(rr.off, ncols),
        );
        for (c, pc) in cols_slice.iter().enumerate() {
            if (rb[8 + c / 8] & (1u8 << (c % 8))) != 0 {
                off_slice[c] = RPACK_NO_VALUE;
            } else if u32::from(pc.kind) == SIFT_CELL_STR {
                if strs + 2 > rb.len() {
                    write_err(
                        err,
                        SiftStatus::ErrCorruptOtherData,
                        "sift: a row of a row pack is damaged",
                        "",
                        "",
                    );

                    return SiftStatus::ErrCorruptOtherData;
                }
                let slen = u16::from_le_bytes([rb[strs], rb[strs + 1]]);
                off_slice[c] = strs as u32;
                strs += 2 + if slen == SIFT_ROW_PACK_EXT_SENTINEL {
                    0
                } else {
                    usize::from(slen)
                };
            } else {
                off_slice[c] = fixed as u32;
                fixed += if u32::from(pc.kind) == SIFT_CELL_F8 {
                    8
                } else {
                    usize::from(pc.width)
                };
            }
        }
        if fixed > 8 + nbm + 2 + fixed_bytes || strs > rb.len() {
            write_err(
                err,
                SiftStatus::ErrCorruptOtherData,
                "sift: a row of a row pack is damaged",
                "",
                "",
            );

            return SiftStatus::ErrCorruptOtherData;
        }

        if cfg!(feature = "testing") {
            ROWS_READ.fetch_add(1, Ordering::Relaxed);
        }
        *row_out = rp;
        SiftStatus::Ok
    }
}

/// Reads column `col` out of a decoded `SiftRowPackRow`.
///
/// # Safety
/// `r` must be a valid `SiftRowPackRow` with `0 <= col < r.ncols`; `cell` must be valid writable.
pub unsafe fn sift_row_pack_cell(
    r: *const SiftRowPackRowC,
    col: c_int,
    cell: *mut SiftF2CellC,
) -> SiftRowPackCellC {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if r.is_null() || cell.is_null() || col < 0 {
            return crate::row::pack::SiftRowPackCellC::Null;
        }
        let (rr, out) = (&*r, &mut *cell);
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
                ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 8);
                out.f = f64::from_le_bytes(b);
            }
            SIFT_CELL_INT => {
                let mut b = [0u8; 8];
                ptr::copy_nonoverlapping(p, b.as_mut_ptr(), usize::from(pc.width));
                let delta = u64::from_le_bytes(b);
                out.i = (pc.base as u64).wrapping_add(delta) as i64;
            }
            _ => {
                let mut lb = [0u8; 2];
                ptr::copy_nonoverlapping(p, lb.as_mut_ptr(), 2);
                let slen = u16::from_le_bytes(lb);
                if slen == SIFT_ROW_PACK_EXT_SENTINEL {
                    if cfg!(feature = "testing") {
                        EXTERNAL_CELLS.fetch_add(1, Ordering::Relaxed);
                    }
                    return crate::row::pack::SiftRowPackCellC::External;
                }
                let sp = p.add(2).cast::<c_char>();
                out.s = SiftStrCellC {
                    p: sp,
                    len: u32::from(slen),
                    isnull: false,
                };
            }
        }
        crate::row::pack::SiftRowPackCellC::Value
    }
}
