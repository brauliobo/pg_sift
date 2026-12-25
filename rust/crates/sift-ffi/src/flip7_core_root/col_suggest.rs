//! Thin C-ABI shim for JSONB path-suggestion trie (`sift_shred::suggest`).

use core::ffi::{CStr, c_char, c_int};
use core::ptr;

use sift_shred::suggest::SUGGEST_MAX_SPEC_BYTES;
pub use sift_shred::suggest::SuggestTree;

use crate::guard::opt_slice;

use super::host_alloc_in;

/// Allocates a new Rust `SuggestTree`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_suggest_new(ncols: c_int, ngroups: c_int) -> *mut SuggestTree {
    Box::into_raw(Box::new(SuggestTree::new(ncols, ngroups)))
}

/// Frees a `SuggestTree`.
///
/// # Safety
/// `tree` must be null or a pointer returned by `sift_rs_suggest_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_suggest_free(tree: *mut SuggestTree) {
    if !tree.is_null() {
        // SAFETY: `tree` came from `Box::into_raw`.
        drop(unsafe { Box::from_raw(tree) });
    }
}

/// Records the root container of one document and returns root node ID (`0`).
///
/// # Safety
/// `tree` must be a valid `SuggestTree`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_suggest_begin_doc(tree: *mut SuggestTree, is_obj: bool) -> usize {
    // SAFETY: caller guarantees `tree` is valid.
    unsafe { &mut *tree }.begin_doc(is_obj)
}

/// Returns current sampled document count.
///
/// # Safety
/// `tree` must be a valid `SuggestTree`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_suggest_docs(tree: *const SuggestTree) -> u32 {
    // SAFETY: caller guarantees `tree` is valid.
    unsafe { &*tree }.docs()
}

/// Looks up or inserts object child key under `parent` node.
///
/// # Safety
/// `tree` must be valid; `key` must point to `len` readable UTF-8 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_suggest_kid(
    tree: *mut SuggestTree,
    parent: usize,
    key: *const c_char,
    len: c_int,
    over_mem: bool,
) -> usize {
    // SAFETY: caller guarantees `tree` is valid; `key` holds `len` bytes when non-null.
    let (t, bytes) = unsafe { (&mut *tree, opt_slice(key.cast::<u8>(), len.max(0) as usize)) };
    if over_mem || bytes.is_empty() {
        return t.sink();
    }
    let kstr = core::str::from_utf8(bytes).unwrap_or("");
    t.kid_find(parent, kstr, over_mem)
}

/// Looks up or allocates array element child node under `parent`.
///
/// # Safety
/// `tree` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_suggest_elem(
    tree: *mut SuggestTree,
    parent: usize,
    over_mem: bool,
) -> usize {
    // SAFETY: caller guarantees `tree` is valid.
    unsafe { &mut *tree }.elem_node(parent, over_mem)
}

/// Records one scalar or container value hit at `node`.
///
/// # Safety
/// `tree` must be valid; for `kind == 3`, `num_str` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_suggest_hit(
    tree: *mut SuggestTree,
    node: usize,
    kind: c_int,
    val_len: u32,
    num_str: *const c_char,
) {
    // SAFETY: caller guarantees `tree` is valid and `num_str` is null or NUL-terminated.
    let (t, s) = unsafe {
        let s = if kind == 3 && !num_str.is_null() {
            CStr::from_ptr(num_str).to_str().unwrap_or("")
        } else {
            ""
        };
        (&mut *tree, s)
    };
    t.record_hit(node, kind, val_len, s);
}

/// Emits the final suggested `paths` spec in `CurrentMemoryContext` (or null if empty),
/// updating `*ncols_io` and `*ngroups_io`.
///
/// # Safety
/// `tree`, `col`, `ncols_io`, and `ngroups_io` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_suggest_emit(
    tree: *mut SuggestTree,
    col: *const c_char,
    ncols_io: *mut c_int,
    ngroups_io: *mut c_int,
) -> *mut c_char {
    // SAFETY: caller guarantees `tree` is valid and `col` is null or NUL-terminated.
    let (t, col_str) = unsafe {
        let s = if col.is_null() {
            ""
        } else {
            CStr::from_ptr(col).to_str().unwrap_or("")
        };
        (&mut *tree, s)
    };
    let out = t.emit_spec(col_str, SUGGEST_MAX_SPEC_BYTES);
    // SAFETY: caller guarantees non-null `ncols_io` and `ngroups_io` are writable.
    unsafe {
        if !ncols_io.is_null() {
            *ncols_io = t.ncols();
        }
        if !ngroups_io.is_null() {
            *ngroups_io = t.ngroups();
        }
    }
    if out.is_empty() {
        return ptr::null_mut();
    }
    let bytes = out.as_bytes();
    // SAFETY: allocates NUL-terminated spec string in `CurrentMemoryContext`.
    let p = unsafe { host_alloc_in(ptr::null_mut(), bytes.len() + 1, 1, false) }.cast::<u8>();
    if p.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `p` has `bytes.len() + 1` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        *p.add(bytes.len()) = 0;
    }
    p.cast::<c_char>()
}
