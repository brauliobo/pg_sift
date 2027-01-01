use crate::f2::consts::SEC_SCOPE_COW_DIR;
use crate::f2::scope::common::{SEC_SCOPE_COW_MM, SIFT_SCOPE_COW_VERSION};
use crate::scope::store::SEC_SCOPE_HDR;
use crate::scope::store::pg_leaf::{sift_pg_part_header_blk, sift_pg_part_read_sec, sift_pg_part_section};
use crate::scope::store::{
    CRelFileLocator, INVALID_BLOCK_NUMBER, MAX_ALLOC_SIZE, SEC_SCOPE_COW_CHUNK, host_palloc, host_pfree,
};
use core::mem::size_of;
use sift_pg_col::host::types::CSiftPart;

use sift_abi::format::SIFT_CC_ALG_ZSTD;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_scope_store::chunk_wire::SIFT_SCOPE_PACK_LEVEL;
pub use sift_f2_scope_store::store_chunk_cow_wire_types::{CScopeCowDir, CScopeCowSpan};
use sift_host::SiftError;
use sift_pg_base::colz;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeHotSubKey {
    pub locator: CRelFileLocator,
    pub pad: u32,
    pub chunk_gen: u64,
    pub stream_id: u32,
    pub sub_idx: u32,
}
use crate::scope::store::cow::rt::sift_f2b_phase_visit_cow_span_index;
pub(crate) use crate::scope::store::cow::rt::{
    sift_f2b_hook_cow_batch_cost, sift_f2b_hook_cow_flush_batch, sift_f2b_hook_cow_same_payload,
};

use crate::scope::store::pg_leaf::sift_pg_seg_corrupt as sift_f2b_hook_cow_seg_corrupt;
#[inline]
pub(crate) unsafe fn cow_spans<'a>(dir: *const CScopeCowDir) -> &'a [CScopeCowSpan] {
    unsafe {
        let n = (*dir).n as usize;
        if n == 0 {
            return &[];
        }
        {
            let ptr: *const CScopeCowSpan = dir.add(1).cast();
            sift_pg_base::guard::opt_slice(ptr, n)
        }
    }
}
#[inline]
pub(crate) unsafe fn cow_spans_mut<'a>(dir: *mut CScopeCowDir) -> &'a mut [CScopeCowSpan] {
    unsafe {
        let n = (*dir).n as usize;
        if n == 0 {
            return &mut [];
        }
        {
            let ptr: *mut CScopeCowSpan = dir.add(1).cast();
            sift_pg_base::guard::opt_slice_mut(ptr, n)
        }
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
pub(crate) unsafe fn encode_directory(dir: *const CScopeCowDir) -> Result<(*mut u8, u64), SiftError> {
    unsafe {
        let hdr = size_of::<CScopeCowDir>();
        let n = (*dir).n;
        let raw = (sift_scope_cow_size(n) as usize) - hdr;
        let bound = colz::bound(SIFT_CC_ALG_ZSTD, raw);
        let cap = if bound <= MAX_ALLOC_SIZE - hdr { bound } else { 0 };
        let bytes = host_palloc(hdr + raw.max(cap), false)?.cast::<u8>();
        sift_pg_base::guard::copy_opt(dir.cast::<u8>(), bytes, hdr);
        let src = sift_pg_base::guard::opt_slice(dir.add(1).cast::<u8>(), raw);
        let dst = sift_pg_base::guard::opt_slice_mut(bytes.add(hdr), cap);
        let packed = colz::shrink(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_PACK_LEVEL, src, dst);
        let body_len = if let Some(len) = packed {
            len
        } else {
            if raw > 0 {
                sift_pg_base::guard::copy_opt(dir.add(1).cast::<u8>(), bytes.add(hdr), raw);
            }
            raw
        };
        Ok((bytes, (hdr + body_len) as u64))
    }
}
fn cow_corrupt<'a>(
    rel: Option<&HostRel>,
    root_gen: u64,
    msg: &core::ffi::CStr,
) -> Result<Option<Directory<'a>>, SiftError> {
    unsafe {
        sift_f2b_hook_cow_seg_corrupt(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), root_gen, msg.as_ptr())
            .map(|()| None)
    }
}
pub(crate) struct Directory<'a> {
    pub raw: *const CScopeCowDir,
    pub spans: &'a [CScopeCowSpan],
}
pub(crate) unsafe fn open_directory<'a>(
    rel: Option<&HostRel>,
    root: &'a CSiftPart,
) -> Result<Option<Directory<'a>>, SiftError> {
    unsafe {
        let Some(sec) = sift_pg_part_section(root, SEC_SCOPE_COW_DIR).as_ref() else { return Ok(None) };
        let root_gen = root.hdr().part_gen;
        let sec_len = sec.len;
        let data = sift_pg_part_section(root, SEC_SCOPE_HDR).as_ref();
        if sec_len < sift_scope_cow_size(0) || sec_len > MAX_ALLOC_SIZE as u64 || data.is_none() {
            return cow_corrupt(rel, root_gen, c"Invalid scope chunk directory size.");
        }
        let root_blk = sift_pg_part_header_blk(root);
        let (mut bytes, mut raw) = (0, core::ptr::null_mut());
        sift_pg_part_read_sec(rel, root, SEC_SCOPE_COW_DIR, &mut bytes, &mut raw)?;
        if bytes != sec_len || raw.is_null() {
            return cow_corrupt(rel, root_gen, c"Invalid scope chunk directory size.");
        }
        let raw_ptr = raw.cast::<u8>();
        let mut dir = raw_ptr.cast::<CScopeCowDir>();
        let (ver, n, total_len) = ((*dir).version, (*dir).n, (*dir).len);
        let full_sz = sift_scope_cow_size(n);
        if ver != SIFT_SCOPE_COW_VERSION || sec_len > full_sz || full_sz > MAX_ALLOC_SIZE as u64 {
            return cow_corrupt(rel, root_gen, c"Invalid scope chunk directory.");
        }
        if sec_len < full_sz {
            if !colz::available(SIFT_CC_ALG_ZSTD) {
                return Err(SiftError::unsupported(
                    "sift index has a scope chunk directory compressed with Zstandard".to_owned(),
                    "Install the Zstandard library and rebuild pg_sift without SIFT_NO_ZSTD.".to_owned(),
                ));
            }
            let hdr_sz = size_of::<CScopeCowDir>();
            let unpacked = host_palloc(full_sz as usize, false)?.cast::<u8>();
            sift_pg_base::guard::copy_opt(raw_ptr, unpacked, hdr_sz);
            let packed = sift_pg_base::guard::opt_slice(raw_ptr.add(hdr_sz), sec_len as usize - hdr_sz);
            let body = sift_pg_base::guard::opt_slice_mut(unpacked.add(hdr_sz), full_sz as usize - hdr_sz);
            if colz::decompress(SIFT_CC_ALG_ZSTD, packed, body).is_err() {
                return cow_corrupt(rel, root_gen, c"Invalid compressed scope chunk directory.");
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
        if Some(nlocal) != data.map(|s| s.len) {
            return cow_corrupt(rel, root_gen, c"Scope chunk directory does not match the root stream.");
        }
        Ok(Some(Directory { raw: dir, spans }))
    }
}
pub(crate) unsafe fn sift_scope_cow_has_range(dir: *const CScopeCowDir, off: u64, len: u64, tag: u16) -> bool {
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
pub unsafe extern "C" fn sift_scope_cow_key(dir: *const CScopeCowDir, off: u64, len: u64, key: *mut CScopeHotSubKey) {
    unsafe {
        if dir.is_null() || key.is_null() {
            return;
        }
        let key = &mut *key;
        let spans = cow_spans(dir);
        let i = span_index(spans, off);
        if let Some(s) = spans.get(i)
            && s.off == off
            && s.len == len
        {
            key.chunk_gen = s.part_gen;
            key.stream_id = s.part_off;
        }
    }
}
pub(crate) unsafe fn sift_rs_f2b_cow_copy_spans(
    prior: *const CScopeCowDir,
    old_off: u64,
    len: u64,
    tag: u16,
    new_off: u64,
    spans_p: &mut *mut CScopeCowSpan,
    borrowed_p: &mut *mut u64,
    nspans_p: &mut u32,
    cap_p: &mut u32,
    borrowed_total: &mut u64,
    mcxt: &HostMemCtx,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !sift_scope_cow_has_range(prior, old_off, len, tag) {
            *ok_out = false;
            return Ok(());
        }
        let pspans = cow_spans(prior);
        let mut pos = old_off;
        let end = old_off + len;
        let i = span_index(pspans, old_off);
        for &span in &pspans[i..] {
            if pos >= end {
                break;
            }
            let mut s = span;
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
