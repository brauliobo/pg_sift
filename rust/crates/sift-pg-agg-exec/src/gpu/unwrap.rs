use core::ffi::{CStr, c_char};
use sift_abi::format::SIFT_CC_ALG_ZSTD;
use sift_gpu::unwrap::{BlobUnwrapOutcome, unwrap_codec_blob};
use sift_pg_base::colz;
use sift_pg_base::string_info;
const fn unwrap_err_cstr(msg: &str) -> &'static CStr {
    match msg.as_bytes() {
        b"a blob of a chunk is shorter than its header" => c"a blob of a chunk is shorter than its header",
        b"a blob of a chunk has more rows than a chunk holds" => c"a blob of a chunk has more rows than a chunk holds",
        b"a byte plane node of a chunk is shorter than its rows" => {
            c"a byte plane node of a chunk is shorter than its rows"
        }
        b"a byte delta node of a chunk is shorter than its rows" => {
            c"a byte delta node of a chunk is shorter than its rows"
        }
        b"a chunk has a byte node of fewer than two values" => c"a chunk has a byte node of fewer than two values",
        b"a node of a chunk is shorter than its head" => c"a node of a chunk is shorter than its head",
        b"a node of a chunk is longer than its parent says" => c"a node of a chunk is longer than its parent says",
        b"a node of a chunk has a child of more rows than a chunk holds" => {
            c"a node of a chunk has a child of more rows than a chunk holds"
        }
        b"a chunk has a wrapper that is neither LZ4 nor zstd" => c"a chunk has a wrapper that is neither LZ4 nor zstd",
        b"a wrapper of a chunk is longer than its parent says" => {
            c"a wrapper of a chunk is longer than its parent says"
        }
        b"a wrapper of a chunk unwraps to a length out of range" => {
            c"a wrapper of a chunk unwraps to a length out of range"
        }
        b"a chunk is wrapped in zstd and this build has no zstd" => {
            c"a chunk is wrapped in zstd and this build has no zstd"
        }
        b"a zstd wrapper of a chunk does not unwrap" => c"a zstd wrapper of a chunk does not unwrap",
        b"a chunk has a node the device does not know" => c"a chunk has a node the device does not know",
        b"the nodes of a chunk are nested too deep" => c"the nodes of a chunk are nested too deep",
        _ => c"invalid GPU chunk blob",
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_blob_unwrap(
    blob: *const u8,
    blen: u32,
    out: *mut sift_pg_base::sys::pg::StringInfoData,
    why: *mut *const c_char,
) -> bool {
    unsafe {
        let bytes = if blen == 0 || blob.is_null() { &[] } else { crate::guard::opt_slice(blob, blen as usize) };
        let res = unwrap_codec_blob(bytes, |src, dst| {
            if !colz::available(SIFT_CC_ALG_ZSTD) {
                return Err("a chunk is wrapped in zstd and this build has no zstd");
            }
            colz::decompress(SIFT_CC_ALG_ZSTD, src, dst).map_err(|_| "a zstd wrapper of a chunk does not unwrap")
        });
        match res {
            Ok(BlobUnwrapOutcome::Unchanged) => true,
            Ok(BlobUnwrapOutcome::Rewritten(tmp)) => {
                if string_info::append(out.cast(), &tmp).is_err() {
                    if !why.is_null() {
                        *why = c"out of memory unwrapping GPU blob".as_ptr();
                    }
                    return false;
                }
                true
            }
            Err(msg) => {
                if !why.is_null() {
                    *why = unwrap_err_cstr(msg).as_ptr();
                }
                false
            }
        }
    }
}
