//! Safe slice-oriented wrappers over `bitmap::{check, chunk, blob}` for thin C-ABI shims.

use core::ffi::CStr;

use sift_host::SiftError;

use crate::bitmap::{
    ContainerType, SiftTid, check_blob, chunk_check, chunk_encode, decode_array_entry,
    decode_keylist, pages_count, stn, w_for,
};

/// Maps a `chunk_check` / `check_blob` / `decode_keylist` error message to a static C string.
#[must_use]
pub(crate) fn bitmap_err_cstr(err: &SiftError) -> &'static CStr {
    let msg = match err.kind() {
        sift_host::SiftErrorKind::CorruptData { msg, .. } => msg.as_str(),
        _ => "",
    };
    match msg {
        "shorter than its header" => c"shorter than its header",
        "offset width out of range" => c"offset width out of range",
        "shorter than its page mask" => c"shorter than its page mask",
        "shorter than the offsets of its pages" => c"shorter than the offsets of its pages",
        "shorter than its entries" => c"shorter than its entries",
        "an entry is outside the pages or the offset width" => {
            c"an entry is outside the pages or the offset width"
        }
        "entries are not ascending" => c"entries are not ascending",
        "blob header is invalid" | "LIST blob header is invalid" => c"blob header is invalid",
        "LIST offset bits out of range" => c"LIST offset bits out of range",
        "LIST header overruns the blob" | "LIST count exceeds u32" => {
            c"LIST header overruns the blob"
        }
        "LIST block header overruns the blob" => c"LIST block header overruns the blob",
        "LIST block range is out of bounds" => c"LIST block range is out of bounds",
        "LIST block header is out of bounds" => c"LIST block header is out of bounds",
        "LIST block overruns the blob" => c"LIST block overruns the blob",
        "LIST block high bits do not count its postings" => {
            c"LIST block high bits do not count its postings"
        }
        "LIST block postings are not strictly increasing" => {
            c"LIST block postings are not strictly increasing"
        }
        "LIST tf stream overruns the blob" => c"LIST tf stream overruns the blob",
        "GROUPED header overruns the blob" => c"GROUPED header overruns the blob",
        "GROUPED group count is out of range" => c"GROUPED group count is out of range",
        "GROUPED tables overrun the blob" => c"GROUPED tables overrun the blob",
        "GROUPED payload overruns the blob" => c"GROUPED payload overruns the blob",
        "GROUPED offsets do not start at zero and end at the count" => {
            c"GROUPED offsets do not start at zero and end at the count"
        }
        "GROUPED groups are out of order" => c"GROUPED groups are out of order",
        "GROUPED group width is invalid" => c"GROUPED group width is invalid",
        "GROUPED group extents are out of order" => c"GROUPED group extents are out of order",
        "GROUPED array group has the wrong size" => c"GROUPED array group has the wrong size",
        "GROUPED array entry lies outside its page bitmap" => {
            c"GROUPED array entry lies outside its page bitmap"
        }
        "GROUPED array entries are not strictly increasing" => {
            c"GROUPED array entries are not strictly increasing"
        }
        "GROUPED bitmap group is shorter than its page mask" => {
            c"GROUPED bitmap group is shorter than its page mask"
        }
        "GROUPED bitmap group does not match its page mask" => {
            c"GROUPED bitmap group does not match its page mask"
        }
        "GROUPED bitmap group has an empty page" => c"GROUPED bitmap group has an empty page",
        "GROUPED bitmap group does not hold its posting count" => {
            c"GROUPED bitmap group does not hold its posting count"
        }
        "GROUPED packed group has the wrong size" => c"GROUPED packed group has the wrong size",
        "GROUPED packed group does not end a page with its last posting" => {
            c"GROUPED packed group does not end a page with its last posting"
        }
        "GROUPED packed group does not match its page mask" => {
            c"GROUPED packed group does not match its page mask"
        }
        "GROUPED packed offsets are outside their page bitmap or not ascending" => {
            c"GROUPED packed offsets are outside their page bitmap or not ascending"
        }
        "blob kind is unknown" => c"blob kind is unknown",
        _ => c"corrupt posting blob",
    }
}

/// Validates a standalone chunk, returning `None` if valid or a static C error string.
#[must_use]
pub fn chunk_check_cstr(chunk: &[u8]) -> Option<&'static CStr> {
    chunk_check(chunk).err().map(|e| bitmap_err_cstr(&e))
}

/// Validates a posting blob, returning `None` if valid or a static C error string.
#[must_use]
pub fn check_blob_cstr(blob: &[u8]) -> Option<&'static CStr> {
    check_blob(blob).err().map(|e| bitmap_err_cstr(&e))
}

/// Decodes a `LIST` blob to a `Vec<SiftTid>` or returns a static C error string.
pub fn decode_keylist_cstr(blob: &[u8]) -> Result<Vec<SiftTid>, &'static CStr> {
    decode_keylist(blob).map_err(|e| bitmap_err_cstr(&e))
}

/// Encodes one superblock's page mask and offset masks into `out` (or measures size when `out` is `None`),
/// using caller-supplied `(count, maxbit)` from `om_scan`.
pub fn chunk_encode_with_scan(
    pm: &[u64; 4],
    om: &[u64],
    count: u32,
    maxbit: u32,
    ctype: ContainerType,
    out: Option<&mut [u8]>,
) -> usize {
    if let Some(dst) = out {
        let encoded = chunk_encode(pm, om, ctype);
        dst[..encoded.len()].copy_from_slice(&encoded);
        return encoded.len();
    }
    let np = pages_count(pm) as usize;
    let w = w_for(maxbit);
    let es = if w <= 32 { 2usize } else { 4usize };
    let is_arr = matches!(ctype, ContainerType::Array)
        || (matches!(ctype, ContainerType::Auto) && (count as usize) * es < 32 + np * w);
    if is_arr {
        4 + (count as usize) * es
    } else {
        36 + np * w
    }
}

/// Decodes an array chunk's payload (`entries` after the 4-byte header) into `pages` and `buf`.
pub fn chunk_decode_array_into(
    entries: &[u8],
    n: u32,
    w: usize,
    pages: &mut [u64; 4],
    buf: &mut [u8],
) -> Result<(), &'static CStr> {
    *pages = [0u64; 4];
    let mut cur = 0u64;
    let mut r = 0usize;
    let mut last = u32::MAX;
    for k in 0..n as usize {
        let (pg, o) = decode_array_entry(entries, k, w);
        if pg != last {
            if last != u32::MAX && pg < last {
                return Err(c"postings of a group are not in page order");
            }
            if w <= 8 && last != u32::MAX {
                stn(&mut buf[(r - 1) * w..r * w], w, cur);
            }
            cur = 0;
            r += 1;
            last = pg;
            pages[(pg >> 6) as usize] |= 1u64 << (pg & 63);
            if w > 8 {
                buf[(r - 1) * w..r * w].fill(0);
            }
        }
        if w <= 8 {
            cur |= 1u64 << o;
        } else {
            buf[(r - 1) * w + (o >> 3) as usize] |= 1u8 << (o & 7);
        }
    }
    if w <= 8 && last != u32::MAX {
        stn(&mut buf[(r - 1) * w..r * w], w, cur);
    }
    Ok(())
}
