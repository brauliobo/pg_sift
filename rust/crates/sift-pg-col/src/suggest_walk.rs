//! Rust JSONB document walker for `sift.suggest_paths` (replacing C `walk_container` /
//! `walk_value` / `skip_container` / `suggest_doc` in `col_suggest_hooks.c`).
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_pg_base::host_result;

use crate::{
    shred::pg::CR3JsonbVal, shred::pg::JBV_BINARY, shred::pg::JBV_BOOL, shred::pg::JBV_NULL,
    shred::pg::JBV_NUMERIC, shred::pg::JBV_STRING, shred::pg::sift_r3_check_stack_depth,
    shred::pg::sift_r3_jb_container_is_array, shred::pg::sift_r3_jb_iter_free,
    shred::pg::sift_r3_jb_iter_init, shred::pg::sift_r3_jb_iter_next,
    shred::pg::sift_r3_jb_root_info, shred::pg::sift_r3_numeric_out,
};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_core::c_host::sift_host_free;
use sift_shred::suggest::SuggestTree;

pub(super) const WJB_DONE: c_int = 0;
pub(super) use crate::common::WJB_ELEM;
pub(super) use crate::common::WJB_KEY;
pub(super) use sift_abi::pg::WJB_VALUE;
pub(super) const WJB_BEGIN_ARRAY: c_int = 4;
pub(super) const WJB_END_ARRAY: c_int = 5;
use crate::shred::abi::SIFT_SHRED_MAX_STEPS;
pub(super) use sift_abi::pg::WJB_BEGIN_OBJECT;
pub(super) use sift_abi::pg::WJB_END_OBJECT;

fn walk_container(
    tree: &mut SuggestTree,
    over_mem: bool,
    node: usize,
    cont: *const c_void,
    is_obj: bool,
    depth: c_int,
) -> Result<(), SiftError> {
    // SAFETY: checks PG stack depth and interrupts.
    unsafe { host_result!(sift_r3_check_stack_depth()) }?;
    sift_pg_base::pg::check_interrupts()?;

    // SAFETY: initializes pooled `FastJbIter` over `cont`.
    let mut it = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        sift_r3_jb_iter_init(cont, output, eb)
    })?;
    let mut jbv = [0u64; 8];
    let mut val = CR3JsonbVal {
        ty: 0,
        boolean: false,
        ptr: ptr::null(),
        len: 0,
    };
    let mut tok = WJB_DONE;

    let res = (|| -> Result<(), SiftError> {
        loop {
            // SAFETY: advances pooled JSONB iterator.
            unsafe {
                sift_pg_base::host_result!(sift_r3_jb_iter_next(
                    &mut it,
                    jbv.as_mut_ptr().cast(),
                    &mut val,
                    &mut tok
                ))
            }?;
            match tok {
                WJB_DONE | WJB_END_OBJECT | WJB_END_ARRAY => return Ok(()),
                WJB_BEGIN_OBJECT | WJB_BEGIN_ARRAY => continue,
                WJB_KEY if is_obj => {
                    let kbytes = if val.ptr.is_null() || val.len <= 0 {
                        &[]
                    } else {
                        // SAFETY: `val.ptr` holds `val.len` UTF-8 key bytes.
                        unsafe {
                            core::slice::from_raw_parts(val.ptr.cast::<u8>(), val.len as usize)
                        }
                    };
                    let mut vval = CR3JsonbVal {
                        ty: 0,
                        boolean: false,
                        ptr: ptr::null(),
                        len: 0,
                    };
                    // SAFETY: fetches value paired with key.
                    let vtok = sift_pg_base::guard::host_out(WJB_DONE, |output, eb| unsafe {
                        sift_r3_jb_iter_next(
                            &mut it,
                            jbv.as_mut_ptr().cast(),
                            &mut vval,
                            output,
                            eb,
                        )
                    })?;
                    if kbytes.is_empty() {
                        continue;
                    }
                    let child = if over_mem {
                        tree.sink()
                    } else {
                        let kstr = core::str::from_utf8(kbytes).unwrap_or("");
                        tree.kid_find(node, kstr, over_mem)
                    };
                    if vtok == WJB_VALUE {
                        walk_value(tree, over_mem, child, &vval, depth + 1)?;
                    }
                }
                WJB_ELEM if !is_obj => {
                    let elem = tree.elem_node(node, over_mem);
                    walk_value(tree, over_mem, elem, &val, depth + 1)?;
                }
                _ => {}
            }
        }
    })();

    // SAFETY: releases iterator back to `FastJbIter` pool or pfree.
    unsafe { sift_r3_jb_iter_free(it) };
    res
}

fn walk_value(
    tree: &mut SuggestTree,
    over_mem: bool,
    node: usize,
    v: &CR3JsonbVal,
    depth: c_int,
) -> Result<(), SiftError> {
    match v.ty {
        JBV_NULL => tree.record_hit(node, 0, 0, ""),
        JBV_BOOL => tree.record_hit(node, 1, 0, ""),
        JBV_STRING => tree.record_hit(node, 2, v.len.max(0) as u32, ""),
        JBV_NUMERIC => {
            // SAFETY: formats PG `Numeric` to C string.
            let s = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
                sift_r3_numeric_out(v.ptr, output, eb)
            })?;
            if !s.is_null() {
                // SAFETY: `s` is NUL-terminated palloc'd string.
                let txt = unsafe { CStr::from_ptr(s) }.to_str().unwrap_or("");
                tree.record_hit(node, 3, 0, txt);
                // SAFETY: frees `s`.
                unsafe { sift_host_free(s) };
            }
        }
        JBV_BINARY => {
            // SAFETY: inspects nested `JsonbContainer` header.
            let is_arr = unsafe { sift_r3_jb_container_is_array(v.ptr) };
            tree.record_hit(node, if is_arr { 5 } else { 4 }, 0, "");
            if depth < SIFT_SHRED_MAX_STEPS as i32 {
                walk_container(tree, over_mem, node, v.ptr, !is_arr, depth)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Walks one PG `Jsonb *` document into `SuggestTree`, returning whether the root was a container.
///
/// # Safety
/// `tree`, `jb`, `cont_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_suggest_walk_doc(
    tree: *mut SuggestTree,
    jb: *const c_void,
    over_mem: bool,
    cont_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let mut is_scalar = false;
        let mut cont = ptr::null();
        let mut cont_len = 0;
        // SAFETY: reads `Jsonb` root container header.
        unsafe { sift_r3_jb_root_info(jb, &mut is_scalar, &mut cont, &mut cont_len) };
        if is_scalar {
            // SAFETY: `cont_out` is writable.
            unsafe { *cont_out = false };
            return Ok(());
        }
        // SAFETY: checks whether root container is array or object.
        let is_arr = unsafe { sift_r3_jb_container_is_array(cont) };
        let is_obj = !is_arr;
        // SAFETY: `tree` is a live `SuggestTree`.
        let t = unsafe { &mut *tree };
        let root = t.begin_doc(is_obj);
        walk_container(t, over_mem, root, cont, is_obj, 1)?;
        // SAFETY: `cont_out` is writable.
        unsafe { *cont_out = true };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
