use crate::c::{
    sift_host_colz_available, sift_host_colz_bound, sift_host_zstd_compress,
    sift_host_zstd_decompress,
};
use crate::f2::scope::common::{SEC_SCOPE_COW_MM, SIFT_SCOPE_COW_VERSION};
use crate::scope::store::{
    CRelFileLocator, INVALID_BLOCK_NUMBER, MAX_ALLOC_SIZE, SEC_SCOPE_COW_CHUNK, host_palloc,
    host_pfree,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::format::SIFT_CC_ALG_ZSTD;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::SIFT_SCOPE_PACK_LEVEL;
use sift_host::SiftError;
use sift_pg_base::host_result;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeCowSpan {
    pub off: u64,
    pub len: u64,
    pub part_gen: u64,
    pub part_bytes: u64,
    pub header_blk: u32,
    pub crc: u32,
    pub tag: u16,
    pub pad: u16,
    pub part_off: u32,
    pub part_slot: u32,
    pub part_len: u32,
}
/// Exact C ABI header of `ScopeCowDir` (16 bytes, followed by `n` `CScopeCowSpan`s).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeCowDir {
    pub len: u64,
    pub n: u32,
    pub version: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeHotSubKey {
    pub locator: CRelFileLocator,
    pub pad: u32,
    pub chunk_gen: u64,
    pub stream_id: u32,
    pub sub_idx: u32,
}
use crate::scope::store::cow::rt::{
    SiftF2bHookCowOpenRawArgs, sift_f2b_hook_cow_open_raw, sift_f2b_phase_visit_cow_span_index,
};
pub(crate) use crate::scope::store::cow::rt::{
    sift_f2b_hook_cow_batch_cost, sift_f2b_hook_cow_flush_batch, sift_f2b_hook_cow_link_run,
    sift_f2b_hook_cow_plan_read_packed, sift_f2b_hook_cow_repack_run,
    sift_f2b_hook_cow_root_close_cx, sift_f2b_hook_cow_root_open_dir,
    sift_f2b_hook_cow_same_payload,
};
use crate::scope::store::pg_leaf::sift_pg_seg_corrupt as sift_f2b_hook_cow_seg_corrupt;
pub(crate) use crate::scope::store::pg_leaf::{
    sift_f2b_hook_ctree_cow_ptr, sift_f2b_hook_scope_write, sift_f2b_hook_write_meta,
};
#[inline]
pub(crate) unsafe fn cow_spans<'a>(dir: *const CScopeCowDir) -> &'a [CScopeCowSpan] {
    unsafe {
        let n = (*dir).n as usize;
        if n == 0 {
            return &[];
        }
        slice::from_raw_parts(dir.add(1).cast::<CScopeCowSpan>(), n)
    }
}
#[inline]
pub(crate) unsafe fn cow_spans_mut<'a>(dir: *mut CScopeCowDir) -> &'a mut [CScopeCowSpan] {
    unsafe {
        let n = (*dir).n as usize;
        if n == 0 {
            return &mut [];
        }
        slice::from_raw_parts_mut(dir.add(1).cast::<CScopeCowSpan>(), n)
    }
}
pub(crate) use sift_abi::bytes::range_within;
#[inline]
fn span_index(spans: &[CScopeCowSpan], off: u64) -> usize {
    sift_f2b_phase_visit_cow_span_index();
    spans.partition_point(|s| s.off + s.len <= off)
}
pub extern "C" fn sift_scope_cow_size(n: u32) -> u64 {
    (size_of::<CScopeCowDir>() as u64) + u64::from(n) * (size_of::<CScopeCowSpan>() as u64)
}
pub(crate) unsafe fn sift_rs_f2b_cow_encode(
    dir: *const CScopeCowDir,
    len_out: &mut u64,
    ptr_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let hdr = size_of::<CScopeCowDir>();
            let n = (*dir).n;
            let raw = (sift_scope_cow_size(n) as usize) - hdr;
            let bound = sift_host_colz_bound(SIFT_CC_ALG_ZSTD, raw);
            let cap = if bound <= MAX_ALLOC_SIZE - hdr {
                bound
            } else {
                0
            };
            let bytes = host_palloc(hdr + raw.max(cap), false)?.cast::<u8>();
            ptr::copy_nonoverlapping(dir.cast::<u8>(), bytes, hdr);
            let mut clen = 0usize;
            let mut eb = SiftErrBuf::default();
            let compressed = if cap > 0 && raw > 0 {
                sift_host_zstd_compress(
                    dir.add(1).cast::<u8>(),
                    raw,
                    SIFT_SCOPE_PACK_LEVEL,
                    bytes.add(hdr),
                    cap,
                    &mut clen,
                    &mut eb,
                ) == SiftStatus::Ok
                    && clen > 0
                    && clen < raw
            } else {
                false
            };
            let body_len = if compressed {
                clen
            } else {
                if raw > 0 {
                    ptr::copy_nonoverlapping(dir.add(1).cast::<u8>(), bytes.add(hdr), raw);
                }
                raw
            };
            *len_out = (hdr + body_len) as u64;
            *ptr_out = bytes.cast::<c_void>();
            Ok(())
        };
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
struct CowOpenRaw {
    root_gen: u64,
    root_blk: u32,
    data_len: u64,
    sec_len: u64,
    raw_ptr: *mut u8,
}
unsafe fn cow_open_raw(
    rel: *mut HostRel,
    root: *const sift_pg_col::host::types::CSiftPart,
    data_sec: *const c_void,
) -> Result<CowOpenRaw, SiftError> {
    let (g, blk, dlen, slen, p) = sift_pg_base::guard::host_out(
        (0u64, 0u32, 0u64, 0u64, ptr::null_mut()),
        |(g, blk, dlen, slen, p), eb| unsafe {
            sift_f2b_hook_cow_open_raw(SiftF2bHookCowOpenRawArgs {
                rel,
                root,
                data_sec: data_sec.cast(),
                root_gen_out: g,
                root_blk_out: blk,
                data_len_out: dlen,
                sec_len_out: slen,
                raw_out: p,
                err: eb,
            })
        },
    )?;
    Ok(CowOpenRaw {
        root_gen: g,
        root_blk: blk,
        data_len: dlen,
        sec_len: slen,
        raw_ptr: p,
    })
}
fn cow_corrupt(rel: *mut HostRel, root_gen: u64, msg: &core::ffi::CStr) -> Result<(), SiftError> {
    unsafe { host_result!(sift_f2b_hook_cow_seg_corrupt(rel, root_gen, msg.as_ptr())) }
}
pub(crate) unsafe fn sift_rs_f2b_cow_open(
    rel: *mut HostRel,
    root: *const sift_pg_col::host::types::CSiftPart,
    data_sec: *const c_void,
    dir_out: &mut *const CScopeCowDir,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            *dir_out = ptr::null();
            let CowOpenRaw {
                root_gen,
                root_blk,
                data_len,
                sec_len,
                raw_ptr,
            } = cow_open_raw(rel, root, data_sec)?;
            if raw_ptr.is_null() {
                return Ok(());
            }
            let mut dir = raw_ptr.cast::<CScopeCowDir>();
            let (ver, n, total_len) = ((*dir).version, (*dir).n, (*dir).len);
            let full_sz = sift_scope_cow_size(n);
            if ver != SIFT_SCOPE_COW_VERSION || sec_len > full_sz || full_sz > MAX_ALLOC_SIZE as u64
            {
                return cow_corrupt(rel, root_gen, c"Invalid scope chunk directory.");
            }
            if sec_len < full_sz {
                if !sift_host_colz_available(SIFT_CC_ALG_ZSTD) {
                    return Err(SiftError::unsupported(
                        "sift index has a scope chunk directory compressed with Zstandard"
                            .to_owned(),
                        "Install the Zstandard library and rebuild pg_sift without SIFT_NO_ZSTD."
                            .to_owned(),
                    ));
                }
                let hdr_sz = size_of::<CScopeCowDir>();
                let unpacked = host_palloc(full_sz as usize, false)?.cast::<u8>();
                let mut eb = SiftErrBuf::uninit_header();
                let dst_st = {
                    ptr::copy_nonoverlapping(raw_ptr, unpacked, hdr_sz);
                    sift_host_zstd_decompress(
                        raw_ptr.add(hdr_sz),
                        (sec_len as usize) - hdr_sz,
                        unpacked.add(hdr_sz),
                        (full_sz as usize) - hdr_sz,
                        eb.as_mut_ptr(),
                    )
                };
                if dst_st != SiftStatus::Ok {
                    return cow_corrupt(
                        rel,
                        root_gen,
                        c"Invalid compressed scope chunk directory.",
                    );
                }
                host_pfree(raw_ptr);
                dir = unpacked.cast::<CScopeCowDir>();
            }
            let spans = cow_spans(dir);
            let (mut end, mut nlocal) = (0u64, total_len);
            for (i, s) in spans.iter().enumerate() {
                let slot = s.part_slot as usize;
                let bad = s.off < end
                    || s.len == 0
                    || !range_within(s.off, s.len, total_len)
                    || s.part_gen == 0
                    || s.part_gen == root_gen
                    || s.header_blk == root_blk
                    || slot > i
                    || spans[slot].part_gen != s.part_gen
                    || spans[slot].header_blk != s.header_blk
                    || spans[slot].tag != s.tag
                    || spans[slot].part_len != s.part_len
                    || s.header_blk == INVALID_BLOCK_NUMBER
                    || s.tag < SEC_SCOPE_COW_CHUNK
                    || s.tag > SEC_SCOPE_COW_MM;
                if bad {
                    return cow_corrupt(rel, root_gen, c"Invalid scope chunk reference.");
                }
                end = s.off + s.len;
                nlocal -= s.len;
            }
            if nlocal != data_len {
                return cow_corrupt(
                    rel,
                    root_gen,
                    c"Scope chunk directory does not match the root stream.",
                );
            }
            *dir_out = dir;
            Ok(())
        };
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub(crate) unsafe fn sift_scope_cow_has_range(
    dir: *const CScopeCowDir,
    off: u64,
    len: u64,
    tag: u16,
) -> bool {
    if dir.is_null() || len == 0 {
        return false;
    }
    let (dlen, spans) = unsafe { ((*dir).len, cow_spans(dir)) };
    if spans.is_empty() || !range_within(off, len, dlen) {
        return false;
    }
    let (end, mut pos) = (off + len, off);
    for s in &spans[span_index(spans, off)..] {
        if pos >= end {
            break;
        }
        if s.off != pos || s.len == 0 || s.len > end - pos || s.tag != tag || s.part_gen == 0 {
            return false;
        }
        pos += s.len;
    }
    pos == end
}
pub unsafe extern "C" fn sift_scope_cow_key(
    dir: *const CScopeCowDir,
    off: u64,
    len: u64,
    key: *mut CScopeHotSubKey,
) {
    unsafe {
        if dir.is_null() || key.is_null() {
            return;
        }
        let spans = cow_spans(dir);
        let i = span_index(spans, off);
        if let Some(s) = spans.get(i)
            && s.off == off
            && s.len == len
        {
            (*key).chunk_gen = s.part_gen;
            (*key).stream_id = s.part_off;
        }
    }
}
pub(crate) struct SiftRsF2bCowCopySpansArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) prior: *const CScopeCowDir,
    pub(crate) old_off: u64,
    pub(crate) len: u64,
    pub(crate) tag: u16,
    pub(crate) new_off: u64,
    pub(crate) spans_p: &'a0 mut *mut CScopeCowSpan,
    pub(crate) borrowed_p: &'a1 mut *mut u64,
    pub(crate) nspans_p: &'a2 mut u32,
    pub(crate) cap_p: &'a3 mut u32,
    pub(crate) borrowed_total: &'a4 mut u64,
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) ok_out: &'a5 mut bool,
}
pub(crate) unsafe fn sift_rs_f2b_cow_copy_spans(
    SiftRsF2bCowCopySpansArgs {
        prior,
        old_off,
        len,
        tag,
        new_off,
        spans_p,
        borrowed_p,
        nspans_p,
        cap_p,
        borrowed_total,
        mcxt,
        ok_out,
    }: SiftRsF2bCowCopySpansArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !sift_scope_cow_has_range(prior, old_off, len, tag) {
            *ok_out = false;
            return Ok(());
        }
        let pspans = cow_spans(prior);
        let mut pos = old_off;
        let mut i = span_index(pspans, old_off);
        while pos < old_off + len {
            let mut s = pspans[i];
            i += 1;
            let (nspans, cap) = (&mut *nspans_p, &mut *cap_p);
            if *nspans == *cap {
                let ncap = (*cap).saturating_mul(2).max(16).max(*nspans + 1);
                {
                    let mut sp_raw = (*spans_p).cast::<u8>();
                    let mut sp_cap = (*cap as usize) * size_of::<CScopeCowSpan>();
                    let mut br_raw = (*borrowed_p).cast::<u8>();
                    let mut br_cap = (*cap as usize) * size_of::<u64>();
                    crate::scope::store::host_grow_buf(
                        mcxt,
                        &mut sp_raw,
                        &mut sp_cap,
                        (ncap as usize) * size_of::<CScopeCowSpan>(),
                    )?;
                    *spans_p = sp_raw.cast::<CScopeCowSpan>();
                    crate::scope::store::host_grow_buf(
                        mcxt,
                        &mut br_raw,
                        &mut br_cap,
                        (ncap as usize) * size_of::<u64>(),
                    )?;
                    *borrowed_p = br_raw.cast::<u64>();
                }
                *cap = ncap;
            }
            s.off = new_off + (s.off - old_off);
            *borrowed_total += s.len;
            *(*spans_p).add(*nspans as usize) = s;
            *(*borrowed_p).add(*nspans as usize) = *borrowed_total;
            *nspans += 1;
            pos += s.len;
        }
        *ok_out = true;
        Ok(())
    }
}
pub(crate) use crate::scope::store::cow::rt::sift_f2b_hook_cow_reader_read as sift_rs_f2b_cow_read;
