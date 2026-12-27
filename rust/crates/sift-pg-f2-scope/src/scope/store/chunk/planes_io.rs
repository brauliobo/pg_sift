//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/chunk_plane_spans.c`
//! - `src/col/f2/scope/chunk_em.c`
//! - `src/col/f2/scope/chunk_tree_verify.c`
//! - `src/col/f2/scope/pack_chunk_io.c`

use core::ffi::c_void;
use sift_pg_base::host_result;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::scope::store::CScopePlaneSpan;
use crate::scope::store::CSiftScopeSection;
use crate::scope::store::SEC_SCOPE_COW_CHUNK;
use crate::scope::store::SEC_SCOPE_ENT_ROUTE;
use crate::scope::store::SEC_SCOPE_HDR;
use crate::scope::store::SEC_SCOPE_L0_SLICE;
use crate::scope::store::SEC_SCOPE_L1;
use crate::scope::store::SEC_SCOPE_L2;
use crate::scope::store::SEC_SCOPE_MEMBER_KEYS;
use crate::scope::store::SEC_SCOPE_TOPK;
use crate::scope::store::SIFT_ENT_ROUTE_MAGIC;
use crate::scope::store::SIFT_ENT_ROUTE_VER;
use crate::scope::store::SIFT_PAGE_PAYLOAD;
use crate::scope::store::SIFT_SCOPE_CHUNK_BYTES;
use crate::scope::store::SIFT_SCOPE_EXTENT_BIT;
use crate::scope::store::SIFT_SCOPE_KEY_BLOCK;
use crate::scope::store::SIFT_SCOPE_META_MAGIC;
use crate::scope::store::SIFT_SCOPE_SECTIONS_CAP;
use crate::scope::store::SIFT_SEC_FOOTER_OFF64;
use crate::scope::store::SIFT_SEC_TOPK_BLOCKS;
use crate::scope::store::SIFT_SMETA_TOPK_WIDE;
const L0_SLICE_ENTRY_SIZE: u32 = 32;
use crate::f2::consts::{L1_NODE_SIZE, L2_ROOT_SIZE};
const TOPK_ENTRY_SIZE: u32 = 12;
const TOPK_ENTRY_WIDE_SIZE: u32 = 16;
const TOPK_BLOCK_SIZE: u64 = 8;

pub(crate) use crate::scope::store::pg_leaf::sift_f2b_hook_cow_has_range;
pub(crate) use crate::scope::store::pg_leaf::sift_f2b_hook_ctree_em_info;
pub(crate) use crate::scope::store::pg_leaf::sift_f2b_hook_ctree_has_cow;
use crate::scope::store::pg_leaf::sift_f2b_hook_ctree_packed_read;
pub(crate) use crate::scope::store::pg_leaf::sift_f2b_hook_write_add_len;
use crate::scope::store::pg_leaf::sift_f2b_hook_write_mark;
pub(crate) use crate::scope::store::pg_leaf::sift_f2b_hook_write_mark_reused;
pub(crate) use crate::scope::store::pg_leaf::sift_f2b_hook_write_meta;
pub(crate) use crate::scope::store::pg_leaf::sift_pg_chunk_stats_add as sift_f2b_hook_chunk_stats_add;
use crate::scope::store::syn_rt::ctree_verify_part as sift_f2b_hook_ctree_verify_part;

pub(crate) use crate::host::read_u16_le as le_u16;

pub(crate) use crate::f2::scope::store::chunk::part_plan::le_u32;

pub(crate) use crate::f2::scope::store::chunk::part_plan::le_u64;

fn raw_read(obj: *const CSiftScopeSection, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
    crate::scope::store::section_read_bytes(obj, off, dst)
}

pub(crate) fn bytes_read(
    obj: *const CSiftScopeSection,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    crate::scope::store::section_read_bytes(obj, off, dst)
}

fn footer_span_sec(
    obj: *const CSiftScopeSection,
    e_off: u64,
    e_len: u64,
    width: u32,
) -> Result<Option<Option<CScopePlaneSpan>>, SiftError> {
    if e_len < 16 {
        return Ok(None);
    }
    let mut f = [0u8; 8];
    raw_read(obj, e_off + e_len - 16, &mut f)?;
    let nrec = le_u32(&f, 0);
    let flags = le_u32(&f, 4);
    let extra = if (flags & SIFT_SEC_FOOTER_OFF64) != 0 {
        u64::from(nrec) * 4
    } else {
        0
    };
    let span_bytes = u64::from(nrec) * u64::from(width);
    if span_bytes > e_len - 16 || extra > e_len - 16 - span_bytes {
        return Ok(None);
    }
    let span_off = e_off + e_len - 16 - extra - span_bytes;
    if span_off <= u64::from(u32::MAX) && span_bytes <= u64::from(u32::MAX) - span_off {
        return Ok(Some(Some(CScopePlaneSpan {
            off: span_off as u32,
            nrec,
            width,
        })));
    }
    Ok(Some(None))
}

/// Replaces `sift_scope_plane_spans` (`src/col/f2/scope/chunk_plane_spans.c`).
///
/// # Safety
/// `obj` must point to a valid `SiftScopeSection`, `spans` must hold at least
/// `SIFT_SCOPE_SECTIONS_CAP` entries, and `count_out` must be valid.
pub(crate) unsafe fn sift_rs_f2b_plane_spans(
    obj: *const CSiftScopeSection,
    spans: *mut CScopePlaneSpan,
    count_out: *mut i32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: validated non-null by C trampoline.
    let obj_len = unsafe { (*obj).len };
    if obj_len < 16 {
        // SAFETY: caller provides writable `count_out`.
        unsafe { *count_out = -1 };
        return Ok(());
    }
    let mut tr = [0u8; 16];
    raw_read(obj, obj_len - 16, &mut tr)?;
    let magic = le_u32(&tr, 0);
    let nsec = le_u32(&tr, 4);
    let dir_off = le_u64(&tr, 8);
    if magic != SIFT_SCOPE_META_MAGIC
        || nsec as usize > SIFT_SCOPE_SECTIONS_CAP
        || dir_off > obj_len - 16
        || obj_len - 16 - dir_off != u64::from(nsec) * 24
    {
        // SAFETY: caller provides writable `count_out`.
        unsafe { *count_out = -1 };
        return Ok(());
    }
    let mut dir_buf = vec![0u8; (nsec as usize) * 24];
    if !dir_buf.is_empty() {
        raw_read(obj, dir_off, &mut dir_buf)?;
    }
    let mut hdr = [0u8; 160];
    let mut have_hdr = false;
    for i in 0..(nsec as usize) {
        let b = &dir_buf[i * 24..(i + 1) * 24];
        let tag = le_u16(b, 0);
        let off = le_u64(b, 8);
        let len = le_u64(b, 16);
        if tag == SEC_SCOPE_HDR && len >= 160 {
            raw_read(obj, off, &mut hdr)?;
            have_hdr = le_u32(&hdr, 0) == SIFT_SCOPE_META_MAGIC;
        }
    }
    if !have_hdr {
        // SAFETY: caller provides writable `count_out`.
        unsafe { *count_out = -1 };
        return Ok(());
    }
    let hdr_flags = le_u32(&hdr, 8);
    let hdr_nkeys = le_u32(&hdr, 16);
    let ring = if (hdr_flags & SIFT_SMETA_TOPK_WIDE) != 0 {
        TOPK_ENTRY_WIDE_SIZE
    } else {
        TOPK_ENTRY_SIZE
    };
    let mut out_spans: Vec<CScopePlaneSpan> = Vec::with_capacity(SIFT_SCOPE_SECTIONS_CAP);
    for i in 0..(nsec as usize) {
        let b = &dir_buf[i * 24..(i + 1) * 24];
        let tag = le_u16(b, 0);
        let flags = le_u16(b, 2);
        let off = le_u64(b, 8);
        let len = le_u64(b, 16);
        match tag {
            SEC_SCOPE_L0_SLICE | SEC_SCOPE_L1 | SEC_SCOPE_L2 => {
                let rec_sz = match tag {
                    SEC_SCOPE_L0_SLICE => L0_SLICE_ENTRY_SIZE,
                    SEC_SCOPE_L1 => L1_NODE_SIZE,
                    _ => L2_ROOT_SIZE,
                };
                match footer_span_sec(obj, off, len, rec_sz)? {
                    Some(Some(sp)) => out_spans.push(sp),
                    Some(None) => {}
                    None => {
                        // SAFETY: caller provides writable `count_out`.
                        unsafe { *count_out = -1 };
                        return Ok(());
                    }
                }
            }
            SEC_SCOPE_TOPK => {
                if flags == 0 {
                    let nrec = len / u64::from(ring);
                    if off <= u64::from(u32::MAX)
                        && nrec <= u64::from(u32::MAX)
                        && nrec * u64::from(ring) <= u64::from(u32::MAX) - off
                    {
                        out_spans.push(CScopePlaneSpan {
                            off: off as u32,
                            nrec: nrec as u32,
                            width: ring,
                        });
                    }
                } else if flags == SIFT_SEC_TOPK_BLOCKS as u16 && len >= TOPK_BLOCK_SIZE {
                    let nblocks = u64::from(hdr_nkeys).div_ceil(SIFT_SCOPE_KEY_BLOCK as u64) + 1;
                    let body = len.wrapping_sub(nblocks * TOPK_BLOCK_SIZE);
                    let nrec = body / u64::from(ring);
                    let mut end = [0u8; 8];
                    raw_read(obj, off + len - TOPK_BLOCK_SIZE, &mut end)?;
                    let end_raw = u64::from(le_u32(&end, 0));
                    let end_stored = u64::from(le_u32(&end, 4));
                    if end_raw == body
                        && end_stored == body
                        && off <= u64::from(u32::MAX)
                        && nrec <= u64::from(u32::MAX)
                        && nrec * u64::from(ring) <= u64::from(u32::MAX) - off
                    {
                        out_spans.push(CScopePlaneSpan {
                            off: off as u32,
                            nrec: nrec as u32,
                            width: ring,
                        });
                    }
                }
            }
            SEC_SCOPE_ENT_ROUTE | SEC_SCOPE_MEMBER_KEYS
                if len >= 32 && out_spans.len() + 2 <= SIFT_SCOPE_SECTIONS_CAP =>
            {
                let mut rh = [0u8; 32];
                raw_read(obj, off, &mut rh)?;
                let r_magic = le_u32(&rh, 0);
                let r_ver = le_u16(&rh, 4);
                let nentities = le_u32(&rh, 8);
                let nhome = le_u32(&rh, 16);
                let nfences = le_u32(&rh, 20);
                if r_magic == SIFT_ENT_ROUTE_MAGIC && r_ver == SIFT_ENT_ROUTE_VER && nentities > 0 {
                    let ids_off = off + 32 + 8 * u64::from(nhome) + 8 * u64::from(nfences);
                    let refs_off = ids_off + 8 * u64::from(nentities);
                    let refs_end = refs_off + 4 * u64::from(nentities);
                    if refs_end <= off + len && refs_end <= u64::from(u32::MAX) {
                        for (o, w) in [(ids_off as u32, 8u32), (refs_off as u32, 4u32)] {
                            out_spans.push(CScopePlaneSpan {
                                off: o,
                                nrec: nentities,
                                width: w,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out_spans.sort_by_key(|s| s.off);
    // SAFETY: `spans` has capacity `SIFT_SCOPE_SECTIONS_CAP >= out_spans.len()`.
    unsafe {
        sift_pg_base::guard::write_slice(spans, out_spans.as_ref());
        *count_out = out_spans.len() as i32;
    }
    Ok(())
}

/* ---- pack_chunk_io.c ---- */

/// Replaces `sift_scope_align_chunk_out` (`src/col/f2/scope/pack_chunk_io.c`).
///
/// # Safety
/// `out` must be valid.
pub(crate) unsafe fn sift_rs_f2b_align_chunk_out(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    let (out_len, has_mark, _, _) = crate::scope::store::scope_write_meta(out);
    let len64 = u64::from(len);
    let fits_one_page = len64 > 0 && len64.div_ceil(SIFT_PAGE_PAYLOAD as u64) == 1;
    if !has_mark
        && fits_one_page
        && (out_len + len64 - 1) / (SIFT_PAGE_PAYLOAD as u64)
            != out_len / (SIFT_PAGE_PAYLOAD as u64)
    {
        let next = (out_len / (SIFT_PAGE_PAYLOAD as u64) + 1) * (SIFT_PAGE_PAYLOAD as u64);
        let pad = (next - out_len) as usize;
        let zeros = vec![0u8; pad];
        unsafe {
            crate::scope::store::write_scope_data(out, zeros.as_ptr().cast::<c_void>(), pad as u64)
        }?;
    }
    Ok(())
}

/// Replaces `sift_scope_copy_reused_chunk` (`src/col/f2/scope/pack_chunk_io.c`).
///
/// # Safety
/// `out`, `off_out` must be valid; `old` may be null.
pub(crate) unsafe fn sift_rs_f2b_copy_reused_chunk(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old: *mut c_void,
    old_off: u64,
    old_len: u32,
    align_page: bool,
    off_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (out_len, has_mark, has_mark_reused, ref_reused) =
            crate::scope::store::scope_write_meta(out);
        if ref_reused && (old_off & SIFT_SCOPE_EXTENT_BIT) != 0 {
            *off_out = old_off;
            return Ok(());
        }
        let old_has_cow = if old.is_null() {
            false
        } else {
            sift_f2b_hook_ctree_has_cow(old.cast())
        };
        if has_mark_reused
            && old_has_cow
            && crate::scope::store::scope_write_try_mark_reused(
                out,
                old_off,
                u64::from(old_len),
                SEC_SCOPE_COW_CHUNK,
            )?
        {
            *off_out = out_len;
            return Ok(());
        }
        sift_f2b_hook_chunk_stats_add(4, u64::from(old_len));
        let read_packed = |off_p: u64, dst_b: &mut [u8]| -> Result<(), SiftError> {
            crate::scope::store::call_eb(|eb| {
                sift_f2b_hook_ctree_packed_read(
                    old,
                    off_p,
                    dst_b.len() as u64,
                    dst_b.as_mut_ptr().cast(),
                    eb,
                )
            })
        };
        let off = if align_page && u64::from(old_len) <= (SIFT_PAGE_PAYLOAD as u64) {
            let mut buf = vec![0u8; old_len as usize];
            read_packed(old_off, &mut buf)?;
            sift_rs_f2b_align_chunk_out(out, old_len)?;
            crate::scope::store::scope_write_bytes(out, &buf)?;
            crate::scope::store::scope_write_meta(out).0 - u64::from(old_len)
        } else {
            let start = out_len;
            let mut buf = vec![0u8; SIFT_SCOPE_CHUNK_BYTES];
            let mut at = 0u32;
            while at < old_len {
                let n = (old_len - at).min(SIFT_SCOPE_CHUNK_BYTES as u32) as usize;
                read_packed(old_off + u64::from(at), &mut buf[..n])?;
                crate::scope::store::scope_write_bytes(out, &buf[..n])?;
                at += n as u32;
            }
            start
        };
        if has_mark && old_len > 0 {
            sift_f2b_hook_write_mark(out, off, u64::from(old_len), SEC_SCOPE_COW_CHUNK)?;
        }
        *off_out = off;
        Ok(())
    }
}

/* ---- chunk_tree_verify.c ---- */

/// Replaces `sift_scope_ctree_verify` (`src/col/f2/scope/chunk_tree_verify.c`).
///
/// # Safety
/// `rel`, `part`, and `err` must be valid pointers.
pub unsafe fn sift_rs_f2b_ctree_verify(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || host_result!(sift_f2b_hook_ctree_verify_part(rel, part));
        crate::guard::run_ffi(err, _f)
    }
}
