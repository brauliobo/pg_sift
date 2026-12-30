use crate::f2::storage::common::{host_palloc_copy, host_palloc_slice};
use crate::f2::storage::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_OK, SiftTierErrC, map_tier_status, write_tier_err,
};
use crate::f2::storage::tier::obj::{
    SiftRemoteIdxEntryC, SiftRemotePartHeaderC, SiftRemoteRangeC, SiftRemoteRootMetaC,
    SiftTierPartRefC,
};
use core::ffi::c_void;
use core::ptr;
use sift_f2_tier::TierError;
use sift_f2_tier::obj::{
    ParsedV2IdxBlock, parse_base_tail, parse_header, parse_v2_idx_block, parse_v2_root,
    ranges_cover,
};
use sift_f2_tier::wire::{RemoteFooter, RemotePartHeader, RemoteRange};

fn copy_items<T: Copy>(items: &[T]) -> Result<*mut T, TierError> {
    let out = host_palloc_slice(items);
    if !items.is_empty() && out.is_null() {
        return Err(TierError::arg("out of memory"));
    }
    Ok(out)
}

pub unsafe fn sift_tier_obj_parse_header(
    buf: *const u8,
    hdr: *mut SiftRemotePartHeaderC,
    err: *mut SiftTierErrC,
) -> i32 {
    unsafe {
        if buf.is_null() || hdr.is_null() {
            return write_tier_err(err, SIFT_TIER_E_ARG, "null header buffer");
        }
        let raw = sift_pg_base::guard::opt_slice(buf.cast::<u8>(), RemotePartHeader::WIRE_SIZE);
        sift_pg_base::guard::copy_opt(raw.as_ptr(), hdr.cast::<u8>(), RemotePartHeader::WIRE_SIZE);
        match parse_header(raw) {
            Ok(parsed) => {
                ptr::write(hdr, parsed);
                SIFT_TIER_OK
            }
            Err(e) => write_tier_err(err, map_tier_status(e.status), &e.msg),
        }
    }
}
pub unsafe fn sift_tier_obj_parse_tail(
    hdr: &SiftRemotePartHeaderC,
    tail: *const c_void,
    ranges: *mut *mut SiftRemoteRangeC,
    err: *mut SiftTierErrC,
) -> i32 {
    unsafe {
        if tail.is_null() || ranges.is_null() {
            return write_tier_err(err, SIFT_TIER_E_ARG, "null tail argument");
        }
        let tail_len = (hdr.nranges as usize) * RemoteRange::WIRE_SIZE + RemoteFooter::WIRE_SIZE;
        let tail_bytes = sift_pg_base::guard::opt_slice(tail.cast::<u8>(), tail_len);
        *ranges = ptr::null_mut();
        match parse_base_tail(hdr, tail_bytes).and_then(|items| copy_items(&items)) {
            Ok(out) => {
                *ranges = out;
                SIFT_TIER_OK
            }
            Err(e) => write_tier_err(err, map_tier_status(e.status), &e.msg),
        }
    }
}

pub unsafe fn sift_tier_obj_parse_v2_root(
    buf: *const u8,
    len: u32,
    ref_p: *const SiftTierPartRefC,
    hdr: *mut SiftRemotePartHeaderC,
    image: *mut *mut u8,
    rmeta: *mut SiftRemoteRootMetaC,
    inline_ranges: *mut *mut SiftRemoteRangeC,
    root_entries: *mut *mut SiftRemoteIdxEntryC,
    err: *mut SiftTierErrC,
) -> i32 {
    unsafe {
        sift_pg_base::guard::write_opt(image, ptr::null_mut());
        sift_pg_base::guard::write_opt(inline_ranges, ptr::null_mut());
        sift_pg_base::guard::write_opt(root_entries, ptr::null_mut());
        if buf.is_null() || ref_p.is_null() || hdr.is_null() || image.is_null() || rmeta.is_null() {
            return write_tier_err(err, SIFT_TIER_E_ARG, "null v2 root argument");
        }
        let (raw, wire_ref) = (
            sift_pg_base::guard::opt_slice(buf.cast::<u8>(), len as usize),
            (*ref_p).to_wire(),
        );
        let parsed = match parse_v2_root(raw, &wire_ref) {
            Ok(r) => r,
            Err(e) => {
                return write_tier_err(err, map_tier_status(e.status), &e.msg);
            }
        };
        hdr.write(parsed.header);
        rmeta.write(SiftRemoteRootMetaC {
            pad: 0,
            ..parsed.root_meta
        });
        if !inline_ranges.is_null() {
            match copy_items(&parsed.inline_ranges) {
                Ok(out) => inline_ranges.write(out),
                Err(e) => return write_tier_err(err, map_tier_status(e.status), &e.msg),
            }
        }
        if !root_entries.is_null() {
            match copy_items(&parsed.root_entries) {
                Ok(out) => root_entries.write(out),
                Err(e) => return write_tier_err(err, map_tier_status(e.status), &e.msg),
            }
        }
        let img_ptr = host_palloc_copy(&parsed.image);
        if img_ptr.is_null() {
            return write_tier_err(err, SIFT_TIER_E_ARG, "out of memory");
        }
        *image = img_ptr;
        SIFT_TIER_OK
    }
}
fn index_items(block: ParsedV2IdxBlock) -> Result<(u32, *mut c_void), TierError> {
    match block {
        ParsedV2IdxBlock::Leaf(ranges) => Ok((ranges.len() as u32, copy_items(&ranges)?.cast())),
        ParsedV2IdxBlock::Interior(entries) => {
            Ok((entries.len() as u32, copy_items(&entries)?.cast()))
        }
    }
}

pub unsafe fn sift_tier_obj_parse_v2_idx_block(
    buf: *const u8,
    len: u32,
    expected_level: u16,
    expected_crc: u32,
    stream_len: u64,
    nentries: *mut u32,
    items_out: &mut *mut c_void,
    err: *mut SiftTierErrC,
) -> i32 {
    unsafe {
        sift_pg_base::guard::write_opt(nentries, 0);
        *items_out = ptr::null_mut();
        if buf.is_null() || nentries.is_null() {
            return write_tier_err(err, SIFT_TIER_E_ARG, "null v2 idx block argument");
        }
        let raw = sift_pg_base::guard::opt_slice(buf.cast::<u8>(), len as usize);
        match parse_v2_idx_block(raw, expected_level, expected_crc, stream_len)
            .and_then(index_items)
        {
            Ok((count, items)) => {
                *nentries = count;
                *items_out = items;
                SIFT_TIER_OK
            }
            Err(e) => write_tier_err(err, map_tier_status(e.status), &e.msg),
        }
    }
}
pub fn sift_tier_ranges_cover(
    ranges: &[SiftRemoteRangeC],
    n: u32,
    off: u64,
    len: u64,
    first: &mut u32,
) -> u32 {
    if n == 0 || ranges.is_empty() {
        *first = 0;
        return 0;
    }
    let (start, count) = ranges_cover(ranges, off, len);
    *first = start as u32;
    count as u32
}
