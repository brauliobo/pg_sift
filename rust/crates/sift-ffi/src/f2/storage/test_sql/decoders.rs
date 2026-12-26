//! SQL test harnesses for `decoders` (`sift_test_dec_*`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of, zeroed};
use core::ptr;
use core::slice;

use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, PG_MAX_ALLOC_SIZE};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftColMetaPageData};
use sift_f2_part::point_dir::{PointCol, PointHdr};
use sift_f2_part::tid::{TidHashHdr, TidHashSlotV2};
use sift_f2_wire::page::crc32c;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_table_f2::blob::SiftTblBlobRefHdr;
use sift_table_f2::row::pack::{SiftRowPackBlockEntry, SiftRowPackCol, SiftRowPackHdr};

use crate::am_table_ffi::table_row_pack_read::{sift_row_pack_cell, sift_rs_row_pack_row};
use crate::f2d_storage_ffi::abi::{CExtent, SEC_PREAGG, SIFT_CELL_INT};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftPart, CSiftPartDesc, CSiftPartitionEntry, CSiftPreaggSecHdr,
};
use crate::f2d_storage_ffi::granule_abi::{
    CChunk, CChunkRef, CGranuleHeader, CGranuleView, SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_COMPRESSED,
};
use crate::f2d_storage_ffi::hybrid_splice_ffi::CSiftPreaggCubeDesc;
use crate::f2d_storage_ffi::test_sql::common::{
    manifest_new_gen, part_blocks_rs, part_l0_head_rs, part_open_desc_rs, part_open_rs,
    part_write_rs, read_all_partitions, read_parts_vec,
};
use crate::f2d_storage_ffi::test_sql::host::{
    BUF_LOCK_EXCL, BufPin, F2tCall, LOCK_NO, LOCK_ROW_EXCL, RelGuard, SqlRet, arg_i32, arg_i64,
    check_st, err_msg, host_call, pg_xact_ctx, run_subxact,
};
use crate::f2d_storage_ffi::tid_ffi::sift_rs_tid_hash_find;
use crate::r3_col_ffi::compress::{sift_colz_bound, sift_colz_compress};
use crate::r3_f2_gp_ffi::granule_dec_ffi::exports::{
    sift_chunk_close, sift_r3_chunk_open, sift_r3_chunk_strs_own,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{CPartIn, CSecInput};
use crate::r3_tbl2_ffi::tbl_blob::sift_rs_tbl_blob_read;

#[allow(unused_imports)]
use crate::abi::consts::SEC_ROW_PACK;
#[allow(unused_imports)]
use crate::abi::consts::SEC_SCHEMA;
#[allow(unused_imports)]
use crate::abi::consts::SEC_TID_HASH;
#[allow(unused_imports)]
use crate::f2::consts::SEC_POINT;

const F2T_ROW_PACK_MAGIC: u32 = 0x5250_4B32;
const F2T_ROW_PACK_VER_1: u16 = 1;
const F2T_ROW_PACK_ROWS: u16 = 64;
const F2T_RPACK_CODEC_RAW: u16 = 0;
const F2T_RPACK_CODEC_LZ4: u16 = 1;
const F2T_TBL_BLOB_MAGIC: u32 = 0x424C_4F42;
const F2T_BLOB_FLAG_LZ4: u16 = 1;
const F2T_CC_ALG_LZ4: u32 = 1;
const F2T_CENC_INT_CONST: u16 = 4;
const F2T_CENC_STR_INLINE: u16 = 6;
const F2T_TID_HASH_MAGIC: u32 = 0x4844_4954;
const F2T_TID_HASH_VER_V2: u16 = 2;
use crate::f2::storage::abi::consts::F2T_PREAGG_MAGIC;
const F2T_PREAGG_VERSION: u16 = 5;
use crate::f2::storage::abi::consts::F2T_POINT_MAGIC;
use crate::f2::storage::abi::consts::F2T_POINT_NO_LEAF;
use crate::f2::storage::abi::consts::F2T_POINT_ROW_BITS;
use crate::f2::storage::abi::consts::F2T_POINT_VERSION;
const F2T_L0_COMPACT_HDR: u32 = 16;

#[repr(C)]
struct CL0BatchHdrHead {
    nrows: u16,
    flags: u16,
    bytes: u32,
}

#[repr(C)]
struct CL0SlabPageHead {
    _words: [u64; 5],
}

fn push_pod<T: Copy>(buf: &mut Vec<u8>, v: &T) {
    // SAFETY: `T` is a `#[repr(C)]` POD struct; copy its raw byte representation.
    let s = unsafe { slice::from_raw_parts((&raw const *v).cast::<u8>(), size_of::<T>()) };
    buf.extend_from_slice(s);
}

fn make_sec(tag: u16, data: &[u8]) -> CSecInput {
    CSecInput {
        tag,
        flags: 0,
        _pad0: 0,
        data: data.as_ptr().cast(),
        len: data.len() as u64,
        inline_in_header: false,
        _pad1: [0; 7],
        fill: None,
        fill_arg: ptr::null_mut(),
    }
}

fn write_part_desc(
    rel: *mut c_void,
    ncols: u16,
    ngranules: u32,
    nrows: u64,
    secs: &[CSecInput],
) -> Result<(CSiftPartDesc, *mut CSiftPart), SiftError> {
    let pgen = manifest_new_gen(rel, 1)?;
    // SAFETY: `CPartIn` is POD.
    let mut pin: CPartIn = unsafe { zeroed() };
    pin.part_id = 1;
    pin.part_gen = pgen;
    pin.level = 1;
    pin.ncols = ncols;
    pin.nrows = nrows;
    pin.ngranules = ngranules;
    pin.sections = secs.as_ptr();
    pin.nsections = secs.len() as c_int;
    let d = part_write_rs(rel, &pin)?;
    let part = part_open_rs(rel, d.header_blk, pgen, 1)?;
    Ok((d, part))
}

fn commit_add_part(rel: *mut c_void, d: &CSiftPartDesc) -> Result<(), SiftError> {
    let lo = [0u8; SIFT_BOUND_BYTES];
    let _ = crate::f2d_storage_ffi::test_sql::common::manifest_commit_rs(
        rel,
        1,
        lo.as_ptr(),
        ptr::null(),
        0,
        d,
        1,
        0,
        ptr::null(),
        0,
        ptr::null(),
        0,
    )?;
    Ok(())
}

fn check_keys_call(rel: *mut c_void) -> Result<(), SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = rel;
    host_call(117, &mut c)
}

/* ---- Subtransaction test cases ---- */

fn row_pack_case(rel: *mut c_void, mode: i32, check: bool) -> Result<(), SiftError> {
    let kinds: [u8; 4] = [
        SIFT_CELL_INT as u8,
        7,
        SIFT_CELL_INT as u8,
        SIFT_CELL_INT as u8,
    ];
    let widths: [u8; 4] = [8, 8, 64, 3];
    let width: u32 = if mode == 2 { 64 } else { 8 };
    let rowlen = 8 + 1 + 2 + width;
    let hdr_dir_off = (size_of::<SiftRowPackHdr>() + size_of::<SiftRowPackCol>()) as u32;
    let hdr = SiftRowPackHdr {
        magic: F2T_ROW_PACK_MAGIC,
        version: F2T_ROW_PACK_VER_1,
        flags: 0,
        ncols: 1,
        rows_per_blk: F2T_ROW_PACK_ROWS,
        nrows: 1,
        nblocks: 1,
        dir_off: hdr_dir_off,
        data_off: u64::from(hdr_dir_off + size_of::<SiftRowPackBlockEntry>() as u32),
    };
    let mut col = SiftRowPackCol {
        kind: if (0..4).contains(&mode) {
            kinds[mode as usize]
        } else {
            SIFT_CELL_INT as u8
        },
        width: if (0..4).contains(&mode) {
            widths[mode as usize]
        } else {
            8
        },
        pad16: 0,
        pad32: 0,
        base: 0,
    };
    if mode == 2 {
        col.width = 64;
    } else if mode == 3 {
        col.width = 3;
    }
    let off: [u32; 2] = [8, 8 + rowlen];
    let mut entry = SiftRowPackBlockEntry {
        off_qwords: 0,
        comp_len: (size_of::<[u32; 2]>() as u32) + rowlen,
        raw_len: (size_of::<[u32; 2]>() as u32) + rowlen,
        nrows: 1,
        codec_flags: F2T_RPACK_CODEC_RAW,
    };
    if mode == 4 {
        entry.comp_len = 16;
        entry.raw_len = 0x7000_0000;
        entry.codec_flags = F2T_RPACK_CODEC_LZ4;
    }
    let mut s = Vec::new();
    push_pod(&mut s, &hdr);
    push_pod(&mut s, &col);
    push_pod(&mut s, &entry);
    if mode == 4 {
        s.extend(core::iter::repeat_n(b' ', 16));
    } else {
        push_pod(&mut s, &off);
        let tid = 1u64;
        push_pod(&mut s, &tid);
        s.push(b' ');
        let fixed_bytes = width as u16;
        push_pod(&mut s, &fixed_bytes);
        s.extend(core::iter::repeat_n(b' ', width as usize));
    }
    if check {
        let mut schema = [0u16; 8];
        schema[0] = 1;
        schema[1] = 1;
        // SAFETY: `[u16; 8]` reinterpreted as 16 bytes.
        let sb = unsafe { slice::from_raw_parts(schema.as_ptr().cast::<u8>(), 16) };
        let secs = [make_sec(SEC_SCHEMA, sb), make_sec(SEC_ROW_PACK, &s)];
        let (d, _) = write_part_desc(rel, 1, 0, 1, &secs)?;
        commit_add_part(rel, &d)?;
        return check_keys_call(rel);
    }
    let secs = [
        make_sec(SEC_SCHEMA, b"SSSSSSSSSSSSSSSS"),
        make_sec(SEC_ROW_PACK, &s),
    ];
    let (_, part) = write_part_desc(rel, 1, 1, 1, &secs)?;
    let mut rc = F2tCall::default();
    rc.p[0] = rel;
    rc.p[1] = part.cast();
    rc.u[0] = 0;
    host_call(143, &mut rc)?;
    let blk = rc.p[2];
    let mut row_ptr = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_row_pack_row` returns `SiftStatus`.
    check_st(
        unsafe { sift_rs_row_pack_row(blk.cast(), 0, &mut row_ptr, &mut eb) },
        &eb,
    )?;
    // SAFETY: `SiftF2Cell` is 40 bytes (8-byte aligned); `sift_row_pack_cell` is pure Rust.
    let mut cell = [0u64; 5];
    unsafe {
        let _ = sift_row_pack_cell(row_ptr, 0, cell.as_mut_ptr().cast());
    }
    Ok(())
}

fn blob_case(rel: *mut c_void, mode: i32) -> Result<(), SiftError> {
    let stored_len: u32 = 16;
    let raw_len: u32 = match mode {
        1 => 65536,
        2 => (PG_MAX_ALLOC_SIZE as u32) + 1,
        3 => 0,
        _ => 16,
    };
    let mut ext = [CExtent::default(); 4];
    let mut ac = F2tCall::default();
    ac.p[0] = rel;
    ac.u[0] = 1;
    ac.p[1] = ext.as_mut_ptr().cast();
    ac.i[0] = 4;
    host_call(72, &mut ac)?;
    let next = ac.i[1] as usize;
    let page_bytes = b"0123456789abcdef";
    let eff_stored = if mode == 3 { 0 } else { stored_len };
    let hdr = SiftTblBlobRefHdr {
        magic: F2T_TBL_BLOB_MAGIC,
        raw_len,
        stored_len: eff_stored,
        crc32c: crc32c(&page_bytes[..eff_stored as usize]),
        flags: if mode == 2 { F2T_BLOB_FLAG_LZ4 } else { 0 },
        nextents: next as u16,
        pad: 0,
        generation: 77,
    };
    let mut ref_bytes =
        Vec::with_capacity(size_of::<SiftTblBlobRefHdr>() + next * size_of::<CExtent>());
    push_pod(&mut ref_bytes, &hdr);
    for ex in &ext[..next] {
        push_pod(&mut ref_bytes, ex);
    }
    let mut bc = F2tCall::default();
    bc.p[0] = rel;
    bc.p[1] = ext.as_ptr().cast_mut().cast();
    bc.i[0] = next as i64;
    bc.u[0] = hdr.generation;
    bc.p[2] = page_bytes.as_ptr().cast_mut().cast();
    bc.u[1] = u64::from(stored_len);
    host_call(26, &mut bc)?;

    let mut unaligned = Vec::with_capacity(ref_bytes.len() + 1);
    unaligned.push(0u8);
    unaligned.extend_from_slice(&ref_bytes);
    let cx = pg_xact_ctx(0)?.cur_cx;
    let mut out_datum = 0usize;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_tbl_blob_read` returns `SiftStatus`.
    let st = unsafe {
        sift_rs_tbl_blob_read(
            rel,
            unaligned[1..].as_ptr().cast(),
            ref_bytes.len() as u32,
            cx,
            &mut out_datum,
            &mut eb,
        )
    };
    check_st(st, &eb)
}

fn view_of(payload: &[u8], mut cref: CChunkRef, nrows: u16) -> (Vec<u8>, CGranuleView) {
    let h = CGranuleHeader {
        magic: 0,
        nrows,
        nchunks: 2,
        _pad: [0; 2],
    };
    let none = CChunkRef::default();
    let body_off = (size_of::<CGranuleHeader>() + 2 * size_of::<CChunkRef>()) as u32;
    cref.off = body_off;
    let mut out = Vec::with_capacity(body_off as usize + payload.len() + 64);
    push_pod(&mut out, &h);
    push_pod(&mut out, &none);
    push_pod(&mut out, &cref);
    out.extend_from_slice(payload);
    out.extend(core::iter::repeat_n(b' ', 64));
    // SAFETY: `CGranuleView` is POD.
    let mut v: CGranuleView = unsafe { zeroed() };
    v.rec = out.as_ptr().cast();
    v.len = (out.len() - 64) as u32;
    v.hdr = out.as_ptr().cast();
    (out, v)
}

fn chunk_case(mode: i32) -> Result<(), SiftError> {
    let mut payload = Vec::new();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `CChunk` is POD.
    let mut ck: CChunk = unsafe { zeroed() };
    match mode {
        0 => {
            let raw = 100usize << 20;
            let zeros = vec![0u8; raw];
            let cap = sift_colz_bound(F2T_CC_ALG_LZ4 as c_int, raw);
            let mut z = vec![0u8; cap];
            // SAFETY: `sift_colz_compress` is safe over `zeros` and `z`.
            let zl = unsafe {
                sift_colz_compress(
                    F2T_CC_ALG_LZ4 as c_int,
                    0,
                    zeros.as_ptr().cast(),
                    raw,
                    z.as_mut_ptr().cast(),
                    cap,
                )
            };
            let hdr = [F2T_CC_ALG_LZ4, raw as u32];
            push_pod(&mut payload, &hdr);
            payload.extend_from_slice(&z[..zl]);
            let cref = CChunkRef {
                off: 0,
                len: payload.len() as u32,
                enc: F2T_CENC_INT_CONST,
                flags: SIFT_CHUNK_COMPRESSED | SIFT_CHUNK_ALL_VALID,
                nnonnull: 2,
            };
            let (_buf, v) = view_of(&payload, cref, 2);
            // SAFETY: `sift_r3_chunk_open` returns `SiftStatus`.
            check_st(unsafe { sift_r3_chunk_open(&v, 1, &mut ck, &mut eb) }, &eb)?;
            // SAFETY: `sift_chunk_close` frees chunk resources.
            unsafe { sift_chunk_close(&mut ck) };
            Ok(())
        }
        1 => {
            let offs = [0u32, 4, 0xFFFF_FF00];
            push_pod(&mut payload, &offs);
            payload.extend(core::iter::repeat_n(b' ', 4));
            let cref = CChunkRef {
                off: 0,
                len: payload.len() as u32,
                enc: F2T_CENC_STR_INLINE,
                flags: SIFT_CHUNK_ALL_VALID,
                nnonnull: 2,
            };
            let (_buf, v) = view_of(&payload, cref, 2);
            // SAFETY: `sift_r3_chunk_open` returns `SiftStatus`.
            check_st(unsafe { sift_r3_chunk_open(&v, 1, &mut ck, &mut eb) }, &eb)?;
            let mut p: [*const c_char; 4] = [ptr::null(); 4];
            let mut len = [0u32; 4];
            // SAFETY: `sift_r3_chunk_strs_own` returns `SiftStatus`.
            let st = unsafe {
                sift_r3_chunk_strs_own(
                    &ck,
                    0,
                    2,
                    p.as_mut_ptr(),
                    len.as_mut_ptr(),
                    ptr::null_mut(),
                    &mut eb,
                )
            };
            // SAFETY: always close chunk even on error.
            unsafe { sift_chunk_close(&mut ck) };
            check_st(st, &eb)
        }
        2 => {
            payload.extend(core::iter::repeat_n(b' ', 16));
            let cref = CChunkRef {
                off: 0,
                len: payload.len() as u32,
                enc: F2T_CENC_INT_CONST,
                flags: 0,
                nnonnull: 16,
            };
            let (_buf, v) = view_of(&payload, cref, 60000);
            // SAFETY: `sift_r3_chunk_open` returns `SiftStatus`.
            check_st(unsafe { sift_r3_chunk_open(&v, 1, &mut ck, &mut eb) }, &eb)?;
            // SAFETY: `sift_chunk_close` frees chunk resources.
            unsafe { sift_chunk_close(&mut ck) };
            Ok(())
        }
        _ => Err(err_msg("no such case")),
    }
}

fn schema_nsort_case(rel: *mut c_void, mode: i32) -> Result<(), SiftError> {
    let mut schema = [0u8; 512];
    let hdr = [2u16, mode as u16];
    schema[0..2].copy_from_slice(&hdr[0].to_ne_bytes());
    schema[2..4].copy_from_slice(&hdr[1].to_ne_bytes());
    let secs = [make_sec(SEC_SCHEMA, &schema)];
    let (d, _) = write_part_desc(rel, 2, 0, 0, &secs)?;
    commit_add_part(rel, &d)?;
    check_keys_call(rel)
}

#[inline]
fn tid_hash_mix(tid: u64) -> u64 {
    let mut x = tid;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

fn tid_hash_case(rel: *mut c_void, mode: i32) -> Result<(), SiftError> {
    let tid = 12345u64;
    let h = tid_hash_mix(tid);
    let fp16 = (h & 0xFFFF) as u16;
    let bucket = (h >> 63) as usize;
    let hdr = TidHashHdr {
        magic: F2T_TID_HASH_MAGIC,
        version: F2T_TID_HASH_VER_V2,
        flags: 0,
        log2_buckets: 1,
        nrows: 1,
    };
    let mut start = [0u32; 3];
    for s in &mut start[bucket + 1..3] {
        *s = 1;
    }
    let slot = TidHashSlotV2 {
        row_idx: if mode == 1 { 7 } else { 0 },
        fp16,
        granule_id: if mode == 2 { 65535 } else { 0 },
    };
    let mut s = Vec::new();
    push_pod(&mut s, &hdr);
    push_pod(&mut s, &start);
    push_pod(&mut s, &slot);
    let secs = [
        make_sec(SEC_SCHEMA, b"SSSSSSSSSSSSSSSS"),
        make_sec(SEC_TID_HASH, &s),
    ];
    let (_, part) = write_part_desc(rel, 1, 1, 1, &secs)?;
    let mut hits = ptr::null_mut();
    let mut nhits: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_tid_hash_find` returns `SiftStatus`.
    let st = unsafe {
        sift_rs_tid_hash_find(
            rel,
            part.cast(),
            1,
            tid,
            ptr::null_mut(),
            &mut hits,
            &mut nhits,
            &mut eb,
        )
    };
    check_st(st, &eb)
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CPreaggCaseBytes {
    hdr: CSiftPreaggSecHdr,
    cube: CSiftPreaggCubeDesc,
    gran_dir: [u32; 2],
}

fn preagg_case(rel: *mut c_void, mode: i32) -> Result<(), SiftError> {
    let ngranules = if mode == 1 { u32::MAX } else { 1 };
    // SAFETY: `CPreaggCaseBytes` is POD.
    let mut bytes: CPreaggCaseBytes = unsafe { zeroed() };
    bytes.hdr.magic = F2T_PREAGG_MAGIC;
    bytes.hdr.version = F2T_PREAGG_VERSION;
    bytes.hdr.ncubes = 1;
    bytes.hdr.ngranules = ngranules;
    bytes.hdr.cubes_off = offset_of!(CPreaggCaseBytes, cube) as u64;
    bytes.cube.gran_dir_off = offset_of!(CPreaggCaseBytes, gran_dir) as u32;
    bytes.cube.cells_off = size_of::<CPreaggCaseBytes>() as u64;
    let mut raw = Vec::new();
    push_pod(&mut raw, &bytes);
    let secs = [
        make_sec(SEC_SCHEMA, b"SSSSSSSSSSSSSSSS"),
        make_sec(SEC_PREAGG, &raw),
    ];
    let (_, part) = write_part_desc(rel, 1, ngranules, 1, &secs)?;
    let mut pc = F2tCall::default();
    pc.p[0] = rel;
    pc.p[1] = part.cast();
    host_call(100, &mut pc)
}

/// Dispatched from `f2t_subxact_cb` inside `sift_run_in_subxact(..., SIFT_SUBXACT_ROLLBACK)`.
pub fn dispatch_subxact(
    kind: i32,
    rel: *mut c_void,
    mode: i32,
    check: bool,
) -> Result<(), SiftError> {
    match kind {
        0 => row_pack_case(rel, mode, check),
        1 => blob_case(rel, mode),
        2 => chunk_case(mode),
        3 => schema_nsort_case(rel, mode),
        4 => tid_hash_case(rel, mode),
        5 => preagg_case(rel, mode),
        _ => Err(err_msg("no such decoder subxact case")),
    }
}

fn run_rel_subxact(fcinfo: *mut c_void, kind: i32, check: bool) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mode = arg_i32(fcinfo, 1)?;
    Ok(SqlRet::Datum(run_subxact(kind, rel.raw(), mode, check)?))
}

/* ---- SQL handlers ---- */

pub fn sql_dec_row_pack(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    run_rel_subxact(fcinfo, 0, false)
}

pub fn sql_dec_row_pack_check(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    run_rel_subxact(fcinfo, 0, true)
}

pub fn sql_dec_blob(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    run_rel_subxact(fcinfo, 1, false)
}

pub fn sql_dec_chunk(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let mode = arg_i32(fcinfo, 0)?;
    Ok(SqlRet::Datum(run_subxact(2, ptr::null_mut(), mode, false)?))
}

pub fn sql_dec_schema_nsort(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    run_rel_subxact(fcinfo, 3, false)
}

pub fn sql_dec_tid_hash(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    run_rel_subxact(fcinfo, 4, false)
}

pub fn sql_dec_preagg(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    run_rel_subxact(fcinfo, 5, false)
}

pub fn sql_dec_meta_totals(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let delta = arg_i64(fcinfo, 1)?;
    let pin = BufPin::read(rel.raw(), 2, 0, BUF_LOCK_EXCL)?;
    // SAFETY: `pin.data` points to `SiftColMetaPageData` on the exclusively locked metapage.
    unsafe {
        let meta = &mut *pin.data.cast::<SiftColMetaPageData>();
        meta.total_rows = meta.total_rows.wrapping_add(delta as u64);
    }
    let used = pin.used;
    pin.finish(true, false, Some(used), false)?;
    Ok(SqlRet::Void)
}

fn find_first_part(
    rel: *mut c_void,
    only_dv: bool,
) -> Result<(CSiftPartitionEntry, CSiftPartDesc), SiftError> {
    let (_, entries) = read_all_partitions(rel)?;
    for e in entries {
        let parts = read_parts_vec(rel, &e)?;
        for p in parts {
            if !only_dv || p.dv_blk != INVALID_BLOCK_NUMBER {
                return Ok((e, p));
            }
        }
    }
    Err(err_msg("no such part"))
}

pub fn sql_dec_own(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    if arg_i32(fcinfo, 1)? == 0 {
        let (entry, pd) = find_first_part(rel.raw(), false)?;
        let part = part_open_desc_rs(rel.raw(), &pd, entry.part_id as u32)?;
        // SAFETY: `part` is a valid opened `CSiftPart`.
        let (is_packed, header_blk) = unsafe { ((*part).is_packed, (*part).header_blk) };
        let ext = if is_packed {
            CExtent {
                start: header_blk,
                nblocks: 1,
            }
        } else {
            let blks = part_blocks_rs(part)?;
            blks[0]
        };
        let mut rc = F2tCall::default();
        rc.p[0] = rel.raw();
        rc.p[1] = (&raw const ext).cast_mut().cast();
        rc.i[0] = 1;
        rc.u[0] = 0;
        host_call(74, &mut rc)?;
    } else {
        let mut ext = CExtent::default();
        let mut ac = F2tCall::default();
        ac.p[0] = rel.raw();
        ac.i[0] = 1;
        ac.p[1] = (&raw mut ext).cast();
        host_call(70, &mut ac)?;
    }
    Ok(SqlRet::Void)
}

pub fn sql_dec_damage(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mode = arg_i32(fcinfo, 1)?;
    if mode == 0 {
        let (_, entries) = read_all_partitions(rel.raw())?;
        // SAFETY: `SiftColDeltaAnchor` is POD.
        let mut anchor: SiftColDeltaAnchor = unsafe { zeroed() };
        let mut cc = F2tCall::default();
        cc.p[0] = rel.raw();
        cc.p[1] = (&raw const entries[0]).cast_mut().cast();
        cc.p[2] = (&raw mut anchor).cast();
        host_call(54, &mut cc)?;
        let pin = BufPin::read(rel.raw(), 0, anchor.delta_head_blkno, BUF_LOCK_EXCL)?;
        // SAFETY: offset 64 is inside the page payload.
        unsafe { *pin.data.add(64) ^= 0x55 };
        pin.finish(true, false, None, false)?;
    } else if mode == 1 {
        let (_, pd) = find_first_part(rel.raw(), true)?;
        let pin = BufPin::read(rel.raw(), 0, pd.dv_blk, BUF_LOCK_EXCL)?;
        // SAFETY: offset 64 is inside the page payload.
        unsafe { *pin.data.add(64) ^= 0x55 };
        pin.finish(true, false, None, false)?;
    } else {
        let (_, entries) = read_all_partitions(rel.raw())?;
        let mut slab_blk = None;
        for e in &entries {
            let h = part_l0_head_rs(rel.raw(), e)?;
            if h != INVALID_BLOCK_NUMBER {
                slab_blk = Some(h);
                break;
            }
        }
        let blk = slab_blk.ok_or_else(|| err_msg("no micro-slab"))?;
        let pin = BufPin::read(rel.raw(), 0, blk, BUF_LOCK_EXCL)?;
        // SAFETY: `SiftL0BatchHeader` follows `SiftL0SlabPageData` (40 bytes).
        unsafe {
            let b = &mut *pin
                .data
                .add(size_of::<CL0SlabPageHead>())
                .cast::<CL0BatchHdrHead>();
            if mode == 2 {
                b.nrows = b.nrows.wrapping_add(500);
            } else {
                b.bytes = F2T_L0_COMPACT_HDR + 8;
            }
        }
        pin.finish(true, false, None, false)?;
    }
    Ok(SqlRet::Void)
}

pub fn sql_dec_section(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mode = arg_i32(fcinfo, 1)?;
    let mut schema = [0u16; 8];
    schema[0] = 2;
    schema[1] = 1;
    // SAFETY: `[u16; 8]` reinterpreted as 16 bytes.
    let sb = unsafe { slice::from_raw_parts(schema.as_ptr().cast::<u8>(), 16) };

    let mut pt = Vec::new();
    let phdr = PointHdr {
        magic: F2T_POINT_MAGIC,
        version: F2T_POINT_VERSION,
        ncols: 1,
    };
    let pcol = PointCol {
        leaves: [0, F2T_POINT_NO_LEAF, F2T_POINT_NO_LEAF, F2T_POINT_NO_LEAF],
        nleaves: 1,
        key_kind: 0,
        log2_buckets: 1,
        pad: 0,
        flags: 0,
        nentries: 1,
        off_buckets: (size_of::<PointHdr>() + size_of::<PointCol>()) as u32,
        off_entries: (size_of::<PointHdr>() + size_of::<PointCol>() + 3 * size_of::<u32>()) as u32,
    };
    let buckets = [0u32, u32::from(mode == 0), if mode == 0 { 7 } else { 1 }];
    let entry: u32 = if mode == 0 {
        0
    } else {
        1u32 << F2T_POINT_ROW_BITS
    };
    push_pod(&mut pt, &phdr);
    push_pod(&mut pt, &pcol);
    push_pod(&mut pt, &buckets);
    push_pod(&mut pt, &entry);

    let preagg = [if mode == 3 { 7u32 } else { 0u32 }, 0u32];
    // SAFETY: `[u32; 2]` as bytes.
    let preagg_b = unsafe { slice::from_raw_parts(preagg.as_ptr().cast::<u8>(), 8) };
    let sec1 = if mode < 2 {
        make_sec(SEC_POINT, &pt)
    } else {
        make_sec(
            SEC_PREAGG,
            if mode == 2 { &preagg_b[..4] } else { preagg_b },
        )
    };
    let secs = [make_sec(SEC_SCHEMA, sb), sec1];
    let (d, _) = write_part_desc(rel.raw(), 2, 0, 1, &secs)?;
    commit_add_part(rel.raw(), &d)?;
    Ok(SqlRet::Void)
}
