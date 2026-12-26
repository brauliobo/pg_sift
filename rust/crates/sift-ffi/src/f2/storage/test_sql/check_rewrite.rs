//! SQL test harnesses for `check` (`sift_test_check_flip`, `sift_test_check_legacy_delvec`,
//! `sift_test_check_rewrite`).

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of, zeroed};
use core::ptr;
use core::slice;

use sift_abi::SiftErrBuf;
use sift_f2_wire::page::crc32c;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::codec_policy::SiftCcPolicy;
use crate::f2_derived_compact_ffi::preagg_types::{SiftPreaggDistRef, SiftPreaggGroupHdr};
use crate::f2d_storage_ffi::abi::{CGranuleDesc, SEC_PREAGG, SEC_ZONES, pg_free};
use crate::f2d_storage_ffi::abi_structs::{CSiftF2Store, CSiftPart};
use crate::f2d_storage_ffi::f2_root_ffi::sift_f2_spec_key_sig;
use crate::f2d_storage_ffi::granule_abi::{
    CChunkRef, CGranuleHeader, CZone, SIFT_CENC_STR_BLOCK, SIFT_DICT_KIND_STR, SIFT_ENC_MASK,
};
use crate::f2d_storage_ffi::test_sql::common::{
    col_meta_read, part_blocks_rs, part_dict_load_rs, part_read_granule_rs, part_read_sec_rs,
};
use crate::f2d_storage_ffi::test_sql::host::{
    F2tCall, LOCK_NO, LOCK_ROW_EXCL, RELKIND_INDEX_BYTE, RelGuard, SqlRet, arg_i32, check_st,
    err_msg, host_call, rel_info,
};
use crate::flip3_f2_storage::codec_blob_ffi::sift_rs_cc_encode_strs;
use crate::flip3_f2_storage::codec_ffi::sift_rs_cc_buf_free;

#[allow(unused_imports)]
use crate::abi::consts::SEC_GRANULES;
#[allow(unused_imports)]
use crate::f2::consts::SEC_DICTS;
#[allow(unused_imports)]
use crate::f2::consts::SEC_GRANULE_DIR;
#[allow(unused_imports)]
use crate::f2::consts::SEC_KEY_MARKS;
#[allow(unused_imports)]
use crate::f2::consts::SEC_TID_OFFSETS;

use crate::f2::storage::abi::consts::F2T_AM_PREAGG;
const F2T_PDIM_DICT32: u8 = 2;
const F2T_PDIST_DICT_BM: u8 = 1;
use crate::f2::storage::abi::consts::F2T_PDIST_I64_COUNTED;
use crate::f2::storage::abi::consts::F2T_PDIST_I64_DELTA_C;
use crate::f2::storage::abi::consts::F2T_PDIST_I64_LIST;
use crate::f2::storage::abi::consts::F2T_PDIST_INLINE_I64;
use crate::f2::storage::abi::consts::F2T_PDIST_INLINE_U32;
use crate::f2::storage::abi::consts::F2T_PDIST_U32_LIST;
const F2T_DICT_KIND_SHIFT: u16 = 12;
const F2T_DICT_NCHUNKS_MASK: u16 = (1 << 12) - 1;

use crate::f2::storage::codec::p1::CDictsEntry;

#[repr(C)]
struct CKeyMarksHdr {
    _magic: u32,
    _version: u16,
    _nkey_cols: u8,
    key_bytes: u8,
}

use super::check::*;
use super::check_preagg::*;

fn rewrite_dicts_unsorted(
    rel: *mut c_void,
    part: *const CSiftPart,
    sec: &mut Vec<u8>,
) -> Result<String, SiftError> {
    let nents = u32::from_ne_bytes(sec[0..4].try_into().unwrap_or([0; 4])) as usize;
    let mut ents = Vec::with_capacity(nents);
    let mut target_col = None;
    for i in 0..nents {
        let off = 8 + i * size_of::<CDictsEntry>();
        // SAFETY: `CDictsEntry` is POD.
        let e = unsafe { ptr::read_unaligned(sec.as_ptr().add(off).cast::<CDictsEntry>()) };
        if target_col.is_none()
            && c_int::from(e.nchunks >> F2T_DICT_KIND_SHIFT) == SIFT_DICT_KIND_STR
        {
            target_col = Some(e.col);
        }
        ents.push(e);
    }
    let col = target_col.ok_or_else(|| err_msg("the part has no dictionary of strings"))?;
    let d = part_dict_load_rs(rel, part, i32::from(col), SIFT_DICT_KIND_STR as u16)?;
    // SAFETY: `d` is valid when non-null.
    let (dn, doff, dbytes) = if d.is_null() {
        return Err(err_msg(format!(
            "column {col} has no dictionary of two strings"
        )));
    } else {
        unsafe { ((*d).n as usize, (*d).off, (*d).bytes.cast::<u8>()) }
    };
    if dn < 2 {
        return Err(err_msg(format!(
            "column {col} has no dictionary of two strings"
        )));
    }
    let mut bytes = Vec::new();
    let mut off = vec![0u32; dn + 1];
    for i in 0..dn {
        let k = if i < 2 { 1 - i } else { i };
        // SAFETY: `doff` has `dn + 1` entries into `dbytes`.
        unsafe {
            let o0 = *doff.add(k) as usize;
            let o1 = *doff.add(k + 1) as usize;
            bytes.extend_from_slice(slice::from_raw_parts(dbytes.add(o0), o1 - o0));
        }
        off[i + 1] = bytes.len() as u32;
    }
    // SAFETY: `SiftCcPolicy` is POD.
    let pol: SiftCcPolicy = unsafe { zeroed() };
    let mut blob_ptr: *mut u8 = ptr::null_mut();
    let mut blob_len = 0usize;
    let mut blob_cap = 0usize;
    let mut used_dict = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_cc_encode_strs` returns `SiftStatus`.
    check_st(
        unsafe {
            sift_rs_cc_encode_strs(
                off.as_ptr(),
                bytes.as_ptr().cast(),
                dn as u32,
                &pol,
                ptr::null_mut(),
                ptr::null(),
                &mut used_dict,
                &mut blob_ptr,
                &mut blob_len,
                &mut blob_cap,
                &mut eb,
            )
        },
        &eb,
    )?;
    // SAFETY: copy encoded blob and free it via `sift_rs_cc_buf_free`.
    let blob = unsafe {
        let v = slice::from_raw_parts(blob_ptr, blob_len).to_vec();
        if !blob_ptr.is_null() {
            sift_rs_cc_buf_free(blob_ptr, blob_len, blob_cap);
        }
        v
    };
    let hdr_bytes = 8 + nents * size_of::<CDictsEntry>();
    let mut out = Vec::with_capacity(sec.len() + blob.len());
    out.extend_from_slice(&sec[..hdr_bytes]);
    for e in &mut ents {
        let at = out.len() as u64;
        if e.col == col && c_int::from(e.nchunks >> F2T_DICT_KIND_SHIFT) == SIFT_DICT_KIND_STR {
            out.extend_from_slice(&(blob.len() as u32).to_ne_bytes());
            out.extend_from_slice(&(dn as u32).to_ne_bytes());
            out.extend_from_slice(&blob);
            e.nchunks =
                ((SIFT_DICT_KIND_STR as u16) << F2T_DICT_KIND_SHIFT) | (1 & F2T_DICT_NCHUNKS_MASK);
        } else {
            out.extend_from_slice(&sec[e.off as usize..e.off as usize + e.len as usize]);
        }
        pad8(&mut out);
        e.off = at;
        e.len = out.len() as u64 - at;
    }
    // SAFETY: `CDictsEntry` is POD; write updated directory back at offset 8.
    let ent_bytes = unsafe {
        slice::from_raw_parts(ents.as_ptr().cast::<u8>(), nents * size_of::<CDictsEntry>())
    };
    out[8..8 + ent_bytes.len()].copy_from_slice(ent_bytes);
    *sec = out;
    Ok("two strings swapped".to_owned())
}

fn rewrite_part(rel: *mut c_void, mode: i32, col: i32) -> Result<String, SiftError> {
    let (entry, fdesc, part) = first_part(rel)?;
    // SAFETY: `part` is valid.
    let (hdr, is_packed, secdir) = unsafe {
        (
            (*part).hdr,
            (*part).is_packed,
            slice::from_raw_parts((*part).secdir, (*part).hdr.nsec as usize).to_vec(),
        )
    };
    if is_packed {
        return Err(err_msg("the part is packed: give the table more rows"));
    }
    let (tag1, tag2): (u16, Option<u16>) = match mode {
        0 => (SEC_ZONES, None),
        1 | 2 | 6 | 8 => (SEC_PREAGG, None),
        3 => (SEC_DICTS, None),
        4 => (SEC_KEY_MARKS, None),
        5 => (SEC_TID_OFFSETS, None),
        7 => (SEC_GRANULES, Some(SEC_GRANULE_DIR)),
        _ => return Err(err_msg("no such rewrite")),
    };
    let mut sec_bufs: Vec<Vec<u8>> = Vec::with_capacity(secdir.len());
    let mut what: Option<String> = None;

    for sd in &secdir {
        let mut data = match part_read_sec_rs(rel, part, sd.tag)? {
            Some((ptr, len)) => {
                // SAFETY: copy section bytes and free PG buffer.
                let v = unsafe { slice::from_raw_parts(ptr, len as usize) }.to_vec();
                unsafe { pg_free(ptr.cast()) };
                v
            }
            None => Vec::new(),
        };
        if sd.tag == tag1 {
            what = Some(match mode {
                0 => {
                    let zoff = ((col as usize) * (hdr.ngranules as usize)) * size_of::<CZone>();
                    // SAFETY: `CZone` is POD.
                    let mut z =
                        unsafe { ptr::read_unaligned(data.as_ptr().add(zoff).cast::<CZone>()) };
                    z.nnull += 1;
                    // SAFETY: write back `CZone`.
                    unsafe { ptr::write_unaligned(data.as_mut_ptr().add(zoff).cast::<CZone>(), z) };
                    format!("nnull {}", z.nnull)
                }
                1 => preagg_cells_rewrite(&mut data, |_h, cd, cell, _s| {
                    // SAFETY: `cell` begins with `SiftPreaggGroupHdr`.
                    let mut gh =
                        unsafe { ptr::read_unaligned(cell.as_ptr().cast::<SiftPreaggGroupHdr>()) };
                    for d in 0..cd.ndims as usize {
                        if cd.dim_kind[d] == F2T_PDIM_DICT32 && (gh.dim_null_mask & (1 << d)) == 0 {
                            gh.keys[d] = 1_000_000;
                            // SAFETY: write back updated group header.
                            unsafe {
                                ptr::write_unaligned(
                                    cell.as_mut_ptr().cast::<SiftPreaggGroupHdr>(),
                                    gh,
                                )
                            };
                            return Some("code 1000000".to_owned());
                        }
                    }
                    None
                })?,
                2 => preagg_cells_rewrite(&mut data, |h, cd, cell, s| {
                    for d in 0..pag_cell_ndist(cd) {
                        let doff = pag_dist_off(cd, d);
                        // SAFETY: `SiftPreaggDistRef` is POD inside `cell`.
                        let mut r = unsafe {
                            ptr::read_unaligned(cell.as_ptr().add(doff).cast::<SiftPreaggDistRef>())
                        };
                        let set_off = h.dist_off as usize + r.off as usize;
                        let msg = match r.mode {
                            F2T_PDIST_INLINE_U32 => {
                                r.off = u32::MAX;
                                Some("a code past the dictionary")
                            }
                            F2T_PDIST_INLINE_I64 => {
                                r.count = 0;
                                Some("an inline integer with zero multiplicity")
                            }
                            F2T_PDIST_I64_DELTA_C | F2T_PDIST_I64_COUNTED | F2T_PDIST_I64_LIST => {
                                r.count = r.count.wrapping_add(1);
                                Some("a count past the values")
                            }
                            F2T_PDIST_U32_LIST => {
                                s[set_off..set_off + 4].fill(0xFF);
                                Some("a code past the dictionary")
                            }
                            F2T_PDIST_DICT_BM => {
                                r.len = r.len.wrapping_add(1);
                                Some("a bitmap a byte long")
                            }
                            _ => None,
                        };
                        if let Some(m) = msg {
                            // SAFETY: write back updated `SiftPreaggDistRef`.
                            unsafe {
                                ptr::write_unaligned(
                                    cell.as_mut_ptr().add(doff).cast::<SiftPreaggDistRef>(),
                                    r,
                                )
                            };
                            return Some(m.to_owned());
                        }
                    }
                    None
                })?,
                3 => rewrite_dicts_unsorted(rel, part, &mut data)?,
                4 => {
                    // SAFETY: `CKeyMarksHdr` is POD.
                    let kb = unsafe { (*data.as_ptr().cast::<CKeyMarksHdr>()).key_bytes as usize };
                    data[size_of::<CKeyMarksHdr>()..size_of::<CKeyMarksHdr>() + kb].fill(0);
                    "the first mark zeroed".to_owned()
                }
                5 => {
                    let v =
                        u32::from_ne_bytes(data[0..4].try_into().unwrap_or([0; 4])).wrapping_sub(8);
                    data[0..4].copy_from_slice(&v.to_ne_bytes());
                    "the end of the addresses 8 bytes early".to_owned()
                }
                6 => preagg_cells_rewrite(&mut data, |h, cd, cell, s| {
                    for d in 0..pag_cell_ndist(cd) {
                        let doff = pag_dist_off(cd, d);
                        // SAFETY: `SiftPreaggDistRef` is POD inside `cell`.
                        let mut r = unsafe {
                            ptr::read_unaligned(cell.as_ptr().add(doff).cast::<SiftPreaggDistRef>())
                        };
                        if r.mode == F2T_PDIST_DICT_BM
                            && r.len > 1
                            && s[h.dist_off as usize + r.off as usize + r.len as usize - 1] == 0
                        {
                            r.len -= 1;
                            // SAFETY: write back updated `SiftPreaggDistRef`.
                            unsafe {
                                ptr::write_unaligned(
                                    cell.as_mut_ptr().add(doff).cast::<SiftPreaggDistRef>(),
                                    r,
                                )
                            };
                            return Some("a bitmap without its trailing zero byte".to_owned());
                        }
                    }
                    None
                })?,
                7 => {
                    let (rec, gd) = part_read_granule_rs(rel, part, 0)?;
                    // SAFETY: free unused record buffer.
                    unsafe { pg_free(rec.cast()) };
                    let coff = gd.data_off as usize
                        + size_of::<CGranuleHeader>()
                        + ((col + 1) as usize) * size_of::<CChunkRef>();
                    // SAFETY: `CChunkRef` is POD.
                    let mut cref =
                        unsafe { ptr::read_unaligned(data.as_ptr().add(coff).cast::<CChunkRef>()) };
                    let msg = format!(
                        "encoding {} to {SIFT_CENC_STR_BLOCK}",
                        cref.enc & SIFT_ENC_MASK
                    );
                    cref.enc = (cref.enc & !SIFT_ENC_MASK) | SIFT_CENC_STR_BLOCK;
                    // SAFETY: write back `CChunkRef`.
                    unsafe {
                        ptr::write_unaligned(data.as_mut_ptr().add(coff).cast::<CChunkRef>(), cref)
                    };
                    msg
                }
                8 => {
                    let (repacked, ov, nv) = preagg_repack_legacy(&data)?;
                    data = repacked;
                    format!("v{ov}->v{nv}")
                }
                _ => return Err(err_msg("no such rewrite")),
            });
        } else if tag2 == Some(sd.tag) {
            let (rec, _gd) = part_read_granule_rs(rel, part, 0)?;
            // SAFETY: mutate chunk[col + 1].enc in `rec`, recompute header crc32c, update `gd[0].crc32c`.
            let new_crc = unsafe {
                let nc = (*rec.cast::<CGranuleHeader>()).nchunks as usize;
                let coff =
                    size_of::<CGranuleHeader>() + ((col + 1) as usize) * size_of::<CChunkRef>();
                let mut cref = ptr::read_unaligned(rec.cast::<u8>().add(coff).cast::<CChunkRef>());
                cref.enc = (cref.enc & !SIFT_ENC_MASK) | SIFT_CENC_STR_BLOCK;
                ptr::write_unaligned(rec.cast::<u8>().add(coff).cast::<CChunkRef>(), cref);
                let hlen = size_of::<CGranuleHeader>() + nc * size_of::<CChunkRef>();
                let c = crc32c(slice::from_raw_parts(rec.cast::<u8>(), hlen));
                pg_free(rec.cast());
                c
            };
            let crc_off = offset_of!(CGranuleDesc, crc32c);
            data[crc_off..crc_off + 4].copy_from_slice(&new_crc.to_ne_bytes());
        }
        sec_bufs.push(data);
    }

    let what = what.ok_or_else(|| err_msg(format!("the part has no section 0x{tag1:04x}")))?;
    let old_ext = part_blocks_rs(part)?;
    let nd = write_rewritten_part(
        rel,
        entry.part_id as u32,
        fdesc.level,
        &hdr,
        fdesc.min_xid,
        fdesc.max_xid,
        &secdir,
        &sec_bufs,
    )?;

    let mut d = fdesc;
    d.part_gen = nd.part_gen;
    d.header_blk = nd.header_blk;
    d.nbytes = nd.nbytes;
    d.flags = nd.flags;
    d.ext_flags = nd.ext_flags;

    let info = rel_info(rel, false)?;
    let key_sig = if info.relkind == RELKIND_INDEX_BYTE {
        0
    } else {
        let mut sc = F2tCall::default();
        sc.p[0] = rel;
        sc.i[0] = 2;
        host_call(110, &mut sc)?;
        // SAFETY: `sift_f2_spec_key_sig` is pure Rust over `CSiftF2Store.spec`.
        unsafe { sift_f2_spec_key_sig((&raw const (*sc.p[1].cast::<CSiftF2Store>()).spec).cast()) }
    };
    let drop_gen = fdesc.part_gen;
    let _ = crate::f2d_storage_ffi::test_sql::common::manifest_commit_rs(
        rel,
        entry.part_id,
        entry.key_lo.as_ptr(),
        &drop_gen,
        1,
        &d,
        1,
        key_sig,
        old_ext.as_ptr(),
        old_ext.len() as i32,
        ptr::null(),
        0,
    )?;
    Ok(what)
}

pub fn sql_check_rewrite(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mode = arg_i32(fcinfo, 1)?;
    let col = arg_i32(fcinfo, 2)?;
    if !(0..=8).contains(&mode) {
        return Err(err_msg("no such rewrite"));
    }
    let what =
        if mode == 8 && (col != 0 || col_meta_read(rel.raw())?.common.am_kind == F2T_AM_PREAGG) {
            match preagg_wire_op(rel.raw(), col != 0)? {
                Some(s) => s,
                None => rewrite_part(rel.raw(), mode, col)?,
            }
        } else {
            rewrite_part(rel.raw(), mode, col)?
        };
    SqlRet::text(&what)
}
