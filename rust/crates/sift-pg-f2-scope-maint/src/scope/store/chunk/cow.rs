use crate::f2::consts::SEC_SCOPE_COW_DIR;
use crate::f2::scope::common::{SEC_SCOPE_COW_MM, SIFT_SCOPE_COW_VERSION};
use crate::scope::store::SEC_SCOPE_HDR;
use crate::scope::store::pg_leaf::sift_pg_part_header_blk;
use crate::scope::store::{CRelFileLocator, INVALID_BLOCK_NUMBER, MAX_ALLOC_SIZE, SEC_SCOPE_COW_CHUNK, host_palloc};
use core::mem::size_of;
use sift_pg_col::host::types::CSiftPart;
use sift_pg_f2_storage::{
    host::HostBytes,
    storage::abi::{PartSection, PartViewRef},
};

use sift_abi::HostRel;
use sift_abi::format::SIFT_CC_ALG_ZSTD;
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
    rel: &HostRel,
    root_gen: u64,
    msg: &core::ffi::CStr,
) -> Result<Option<ScopeDirectory<'a>>, SiftError> {
    unsafe { sift_f2b_hook_cow_seg_corrupt(rel.as_ptr(), root_gen, msg.as_ptr()).map(|()| None) }
}
pub(crate) struct ScopeDirectory<'a> {
    pub data: PartSection<'a>,
    pub raw: *const CScopeCowDir,
    pub spans: &'a [CScopeCowSpan],
}
pub(crate) unsafe fn open_directory<'a>(
    rel: &HostRel,
    root: &'a CSiftPart,
) -> Result<Option<ScopeDirectory<'a>>, SiftError> {
    unsafe {
        let view = PartViewRef::from(sift_pg_col::host::types::OpenPart::borrow(root)?);
        let Some(sec) = view.section(SEC_SCOPE_COW_DIR) else { return Ok(None) };
        let root_gen = root.hdr().part_gen;
        let sec_len = sec.entry().len;
        let Some(data) =
            view.section(SEC_SCOPE_HDR).filter(|_| (sift_scope_cow_size(0)..=MAX_ALLOC_SIZE as u64).contains(&sec_len))
        else {
            return cow_corrupt(rel, root_gen, c"Invalid scope chunk directory size.");
        };
        let root_blk = sift_pg_part_header_blk(root);
        let mut bytes = sec.read(rel)?;
        if bytes.len() as u64 != sec_len {
            return cow_corrupt(rel, root_gen, c"Invalid scope chunk directory size.");
        }
        let dir = &*bytes.as_ptr().cast::<CScopeCowDir>();
        let (ver, n, total_len) = (dir.version, dir.n, dir.len);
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
            let mut unpacked = HostBytes::zeroed(full_sz as usize)?;
            unpacked[..hdr_sz].copy_from_slice(&bytes[..hdr_sz]);
            if colz::decompress(SIFT_CC_ALG_ZSTD, &bytes[hdr_sz..], &mut unpacked[hdr_sz..]).is_err() {
                return cow_corrupt(rel, root_gen, c"Invalid compressed scope chunk directory.");
            }
            bytes = unpacked;
        }
        let dir = bytes.into_slice().into_raw().cast::<CScopeCowDir>();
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
        if nlocal != data.entry().len {
            return cow_corrupt(rel, root_gen, c"Scope chunk directory does not match the root stream.");
        }
        Ok(Some(ScopeDirectory { data, raw: dir, spans }))
    }
}
pub(crate) unsafe fn sift_scope_cow_has_range(dir: *const CScopeCowDir, off: u64, len: u64, tag: u16) -> bool {
    unsafe { dir.as_ref().and_then(|dir| reusable_spans(dir, off, len, tag)).is_some() }
}
pub(crate) unsafe fn reusable_spans(dir: &CScopeCowDir, off: u64, len: u64, tag: u16) -> Option<&[CScopeCowSpan]> {
    if len == 0 || !range_within(off, len, dir.len) {
        return None;
    }
    let spans = unsafe { cow_spans(dir) };
    let spans = &spans[span_index(spans, off)..];
    let (end, mut pos) = (off + len, off);
    for (i, s) in spans.iter().enumerate() {
        if s.off != pos || s.len == 0 || s.len > end - pos || s.tag != tag || s.part_gen == 0 {
            return None;
        }
        pos += s.len;
        if pos == end {
            return Some(&spans[..=i]);
        }
    }
    None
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
pub(crate) use crate::scope::store::cow::rt::sift_f2b_hook_cow_reader_read as sift_rs_f2b_cow_read;
