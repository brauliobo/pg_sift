//! C-ABI FFI exports for `FST1` streaming builder, zero-copy reader, lookup,
//! and prefix/wildcard/fuzzy/regex automaton intersection (`src/bm25/dict/fst.h`),
//! replacing `src/bm25/dict/{fst.c,fst_nfa.c}` and backed by `sift_bm25::dict::fst`.

use crate::guard::opt_slice;
use core::ffi::{c_char, c_int};
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::dict::fst::{FstBuilder, FstView};
use sift_host::SiftError;

use crate::bm25::{SiftFst, SiftQNode};
use crate::ffi_guard;

/// Optional C hash function override for collision testing (`SiftFstHashFn`).
pub type SiftFstHashFn = Option<unsafe extern "C" fn(*const u8, usize) -> u64>;

/// Heap-allocated Rust FST builder wrapped behind opaque `SiftFstBuilder*` (with C sink metadata
/// managed by `rs_bridge.c` so `sift_sw_write`/`sift_spool_write` never longjmp across Rust).
#[derive(Debug)]
pub struct RsFstBuilder {
    inner: FstBuilder,
    hash_fn: SiftFstHashFn,
}

#[allow(unused_imports)]
use crate::abi::consts::SQ_PREFIX;
#[allow(unused_imports)]
use crate::abi::consts::SQ_WILDCARD;
use crate::bm25::consts::{SQ_FUZZY, SQ_REGEX};

/// Allocates a new Rust `FstBuilder` core.
pub extern "C" fn sift_rs_fst_builder_new() -> *mut RsFstBuilder {
    Box::into_raw(Box::new(RsFstBuilder {
        inner: FstBuilder::new(),
        hash_fn: None,
    }))
}

/// Drops a `RsFstBuilder` allocated by `sift_rs_fst_builder_new`.
///
/// # Safety
/// `b` must be null or a pointer returned by `sift_rs_fst_builder_new` not previously freed.
pub unsafe extern "C" fn sift_rs_fst_builder_drop(b: *mut RsFstBuilder) {
    if !b.is_null() {
        // SAFETY: `b` was created by `Box::into_raw`.
        let _ = unsafe { Box::from_raw(b) };
    }
}

/// Sets the optional custom suffix-registry hash function for collision testing.
///
/// # Safety
/// `b` must be a valid pointer returned by `sift_rs_fst_builder_new`.
pub unsafe extern "C" fn sift_rs_fst_builder_set_hash(b: *mut RsFstBuilder, fn_ptr: SiftFstHashFn) {
    if let Some(builder) = {
        // SAFETY: caller guarantees `b` is valid or null.
        unsafe { b.as_mut() }
    } {
        builder.hash_fn = fn_ptr;
    }
}

/// Adds `(term[0..len], val)` to the streaming FST builder.
///
/// # Safety
/// `b` must be valid; `term` must point to `len` readable bytes.
pub unsafe extern "C" fn sift_rs_fst_builder_add(
    b: *mut RsFstBuilder,
    term: *const c_char,
    len: c_int,
    val: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `b` is a valid `RsFstBuilder`.
        let builder = unsafe { b.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift fst: null builder".to_owned(),
        })?;
        if len < 1 || term.is_null() {
            return Err(SiftError::Invariant {
                msg: format!("sift fst: invalid term len {len}"),
            });
        }
        // SAFETY: caller guarantees `term` points to `len` readable bytes.
        let slice = unsafe { slice::from_raw_parts(term.cast::<u8>(), len as usize) };
        if let Some(hf) = builder.hash_fn {
            let wrapper = |canon: &[u8]| {
                // SAFETY: caller-provided test hash callback is infallible.
                unsafe { hf(canon.as_ptr(), canon.len()) }
            };
            builder.inner.add_with_hash(slice, val, Some(&wrapper))
        } else {
            builder.inner.add(slice, val)
        }
    })
}

/// Returns buffered payload byte count waiting to be flushed to the C sink.
///
/// # Safety
/// `b` must be null or a valid `RsFstBuilder`.
pub unsafe extern "C" fn sift_rs_fst_builder_buffered(b: *const RsFstBuilder) -> usize {
    // SAFETY: caller guarantees `b` is null or valid.
    unsafe { b.as_ref() }.map_or(0, |builder| builder.inner.buffered_len())
}

/// Returns total payload bytes emitted so far (streamed + buffered).
///
/// # Safety
/// `b` must be null or a valid `RsFstBuilder`.
pub unsafe extern "C" fn sift_rs_fst_builder_written(b: *const RsFstBuilder) -> u64 {
    // SAFETY: caller guarantees `b` is null or valid.
    unsafe { b.as_ref() }.map_or(0, |builder| builder.inner.written_bytes())
}

/// Returns estimated total bytes (`sizeof(SiftFstHeader) + written + 8`).
///
/// # Safety
/// `b` must be null or a valid `RsFstBuilder`.
pub unsafe extern "C" fn sift_rs_fst_builder_bytes(b: *const RsFstBuilder) -> u64 {
    // SAFETY: caller guarantees `b` is null or valid.
    unsafe { b.as_ref() }.map_or(0, |builder| builder.inner.estimated_bytes())
}

/// Seals remaining frontier states and appends the 8-byte `root_off` trailer.
///
/// # Safety
/// `b` must be a valid `RsFstBuilder`.
pub unsafe extern "C" fn sift_rs_fst_builder_seal(b: *mut RsFstBuilder) {
    // SAFETY: caller guarantees `b` is valid or null.
    let Some(builder) = (unsafe { b.as_mut() }) else {
        return;
    };
    if let Some(hf) = builder.hash_fn {
        let wrapper = |canon: &[u8]| {
            // SAFETY: caller-provided test hash callback is infallible.
            unsafe { hf(canon.as_ptr(), canon.len()) }
        };
        builder.inner.seal_with_hash(Some(&wrapper));
    } else {
        builder.inner.seal_with_hash::<fn(&[u8]) -> u64>(None);
    }
}

/// Drains buffered bytes from the builder into `(out_ptr, out_len, out_cap)` so C can flush them
/// to `SiftStreamWriter`/`SiftSpool` without crossing Rust frames. Free with `sift_rs_vec_u8_free`.
///
/// # Safety
/// `b` must be valid; output pointers must be writable.
pub unsafe extern "C" fn sift_rs_fst_builder_take_chunk(
    b: *mut RsFstBuilder,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) {
    if out_ptr.is_null() || out_len.is_null() || out_cap.is_null() {
        return;
    }
    // SAFETY: caller guarantees `b` is valid or null.
    let Some(builder) = (unsafe { b.as_mut() }) else {
        // SAFETY: output pointers validated non-null above.
        unsafe {
            *out_ptr = core::ptr::null_mut();
            *out_len = 0;
            *out_cap = 0;
        }
        return;
    };
    // SAFETY: output pointers validated non-null above.
    unsafe {
        crate::guard::export_vec_parts(builder.inner.take_chunk(), out_ptr, out_len, out_cap)
    };
}

/// Validates an in-memory FST payload and populates `out` (zero-copy).
///
/// # Safety
/// `data` must point to `len` readable bytes; `out` must be writable.
pub unsafe extern "C" fn sift_rs_fst_open_mem(
    data: *const u8,
    len: u64,
    out: *mut SiftFst,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fst_open_mem: null output".to_owned(),
            });
        }
        // SAFETY: caller guarantees `data` points to `len` readable bytes.
        let bytes = unsafe { opt_slice(data, len as usize) };
        let view = FstView::open_slice(bytes)?;
        // SAFETY: caller guarantees `out` is writable.
        unsafe {
            *out = SiftFst {
                data,
                len: view.body_len() as u64,
                root_off: view.root_off(),
            };
        }
        Ok(())
    })
}

#[inline]
unsafe fn fst_as_view<'a>(fst: *const SiftFst) -> Option<FstView<'a>> {
    // SAFETY: caller guarantees `fst` is null or points to an initialized `SiftFst`.
    let f = unsafe { fst.as_ref() }?;
    // SAFETY: `SiftFst` holds a validated payload slice of `f.len` bytes.
    let body = unsafe { opt_slice(f.data, f.len as usize) };
    Some(FstView::from_parts(body, f.root_off))
}

/// Exact term lookup in an FST (`sift_fst_lookup`).
///
/// # Safety
/// `fst` must be a valid `SiftFst`; `term` must point to `len` readable bytes; `val` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fst_lookup(
    fst: *const SiftFst,
    term: *const c_char,
    len: c_int,
    val: *mut u64,
) -> bool {
    if len < 0 || val.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `fst`.
    let Some(view) = (unsafe { fst_as_view(fst) }) else {
        return false;
    };
    // SAFETY: caller guarantees `term` points to `len` readable bytes.
    let bytes = unsafe { opt_slice(term.cast::<u8>(), len as usize) };
    let Some(v) = view.lookup(bytes) else {
        return false;
    };
    // SAFETY: caller guarantees `val` is writable.
    unsafe { *val = v };
    true
}

/// Intersects `fst` with an expansion leaf (`SQ_PREFIX`, `SQ_WILDCARD`, `SQ_FUZZY`, `SQ_REGEX`),
/// collecting distinct matching dictionary block IDs in ascending order into a host-allocated
/// `CurrentMemoryContext` array so the C caller (`rs_bridge.c`) can invoke `cb(arg, block_id)`
/// safely without any risk of `siglongjmp` crossing a Rust frame.
///
/// Sets `*handled = true` if the automaton handled the leaf (even if 0 blocks matched).
///
/// # Safety
/// `fst` and `leaf` must be valid pointers; `out_blocks`, `out_count`, and `handled` must be writable.
pub unsafe extern "C" fn sift_rs_fst_scan_collect(
    fst: *const SiftFst,
    leaf: *const SiftQNode,
    field: c_char,
    out_blocks: *mut *mut u64,
    out_count: *mut usize,
    handled: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_blocks.is_null() || out_count.is_null() || handled.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fst_scan_collect: null output pointer".to_owned(),
            });
        }
        // SAFETY: output pointers validated non-null above.
        unsafe {
            *out_blocks = core::ptr::null_mut();
            *out_count = 0;
            *handled = false;
        }
        // SAFETY: caller guarantees valid `fst` and `leaf`.
        let (Some(view), Some(node)) = (unsafe { fst_as_view(fst) }, unsafe { leaf.as_ref() })
        else {
            return Ok(());
        };
        let field_opt = (field != 0).then_some(field as u8);
        // SAFETY: `node.text` holds `node.textlen` readable bytes.
        let text = unsafe { opt_slice(node.text.cast::<u8>(), node.textlen.max(0) as usize) };

        let mut blocks: Vec<u64> = Vec::new();
        let mut visitor = |blk: u64| -> bool {
            blocks.push(blk);
            true
        };
        let ok = match node.kind {
            SQ_PREFIX => {
                view.scan_prefix(text, field_opt, &mut visitor);
                true
            }
            SQ_WILDCARD => view.scan_wildcard(text, field_opt, &mut visitor),
            SQ_REGEX => view.scan_regex(text, field_opt, &mut visitor),
            SQ_FUZZY => {
                let headlen = (node.headlen.max(0) as usize).min(text.len());
                // SAFETY: `node.tail` holds `node.ntail` `pg_wchar` (`u32`) values.
                let tail = unsafe { opt_slice(node.tail, node.ntail.max(0) as usize) };
                view.scan_fuzzy_u32(
                    &text[..headlen],
                    tail,
                    node.fuzzy.clamp(0, 255) as u8,
                    field_opt,
                    &mut visitor,
                )
            }
            _ => false,
        };
        if !ok {
            return Ok(());
        }
        if !blocks.is_empty() {
            let nbytes = blocks.len() * core::mem::size_of::<u64>();
            // SAFETY: allocates in active host `CurrentMemoryContext` without longjmp.
            let dst =
                unsafe { crate::bm25::host_alloc_checked(core::ptr::null_mut(), nbytes, false)? }
                    .cast::<u64>();
            // SAFETY: `dst` has room for `blocks.len()` `u64`s, disjoint from `blocks`.
            unsafe { core::ptr::copy_nonoverlapping(blocks.as_ptr(), dst, blocks.len()) };
            // SAFETY: output pointers validated non-null above.
            unsafe {
                *out_blocks = dst;
                *out_count = blocks.len();
            }
        }
        // SAFETY: `handled` validated non-null above.
        unsafe { *handled = true };
        Ok(())
    })
}
