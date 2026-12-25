//! Format 1 connection option parser (`src/col/f1/conn/decl.c` parsing & formatting cutover).

use core::ffi::{CStr, c_char};
use core::mem::size_of;
use core::ptr;

use crate::am_table_ffi::host_helpers::{host_alloc, host_free};
use crate::r3_f1_bm_ffi::abi::{SIFT_CONN_MAX_CONNECTIONS, sift_r3_mcxt_current};
use crate::r3_f1_bm_ffi::conn::{SiftConnSpecC, SiftConnSpecsC};

unsafe fn pstrdup_bytes(bytes: &[u8]) -> *mut c_char {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
    let cx = unsafe { sift_r3_mcxt_current() };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
    let p: *mut u8 = unsafe { host_alloc(cx, bytes.len() + 1, 1, false) }.cast();
    if !bytes.is_empty() {
        // SAFETY: Source and destination buffers are valid, non-overlapping, and sized for the copy.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len()) };
    }
    // SAFETY: `p.add` is valid and within bounds per caller contract.
    unsafe { *p.add(bytes.len()) = 0 };
    p.cast()
}

/// Pure C-ABI export for `sift_conn_skip_ws`.
///
/// # Safety
/// `p` must be a valid NUL-terminated C string.
pub unsafe extern "C" fn sift_conn_skip_ws(mut p: *const c_char) -> *const c_char {
    loop {
        // SAFETY: `p` is valid and within bounds per caller contract.
        let b = unsafe { *p } as u8;
        if b == b' ' || b == b'\t' || b == b'\n' {
            // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
            p = unsafe { p.add(1) };
        } else {
            return p;
        }
    }
}

/// Pure C-ABI export for `sift_conn_read_name`.
///
/// # Safety
/// `p`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_conn_read_name(
    mut p: *const c_char,
    out: *mut *mut c_char,
    err: *mut *const c_char,
) -> *const c_char {
    let mut buf: Vec<u8> = Vec::new();
    // SAFETY: `p` is valid and within bounds per caller contract.
    if (unsafe { *p } as u8) == b'"' {
        // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
        p = unsafe { p.add(1) };
        // SAFETY: `p` is valid and within bounds per caller contract.
        while unsafe { *p } != 0 {
            // SAFETY: `p` is valid and within bounds per caller contract.
            let b = unsafe { *p } as u8;
            if b == b'"' {
                // SAFETY: `p.add` is valid and within bounds per caller contract.
                if (unsafe { *p.add(1) } as u8) == b'"' {
                    // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
                    p = unsafe { p.add(1) };
                    buf.push(b'"');
                } else {
                    break;
                }
            } else {
                buf.push(b);
            }
            // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
            p = unsafe { p.add(1) };
        }
        // SAFETY: `p` is valid and within bounds per caller contract.
        if (unsafe { *p } as u8) != b'"' || buf.is_empty() {
            // SAFETY: `err` is valid and within bounds per caller contract.
            unsafe { *err = c"a quoted name is not closed or is empty".as_ptr() };
            return ptr::null();
        }
        // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
        p = unsafe { p.add(1) };
    } else {
        // SAFETY: `p` is valid and within bounds per caller contract.
        let first = unsafe { *p } as u8;
        if !(first.is_ascii_alphabetic() || first == b'_' || (first & 0x80) != 0) {
            // SAFETY: `err` is valid and within bounds per caller contract.
            unsafe { *err = c"a name is expected here".as_ptr() };
            return ptr::null();
        }
        loop {
            // SAFETY: `p` is valid and within bounds per caller contract.
            let b = unsafe { *p } as u8;
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || (b & 0x80) != 0 {
                buf.push(if (b & 0x80) != 0 {
                    b
                } else {
                    b.to_ascii_lowercase()
                });
                // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
                p = unsafe { p.add(1) };
            } else {
                break;
            }
        }
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `pstrdup_bytes`.
    unsafe { *out = pstrdup_bytes(&buf) };
    p
}

/// Pure C-ABI export for `sift_conn_read_qualified`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_conn_read_qualified(
    p: *const c_char,
    schema: *mut *mut c_char,
    name: *mut *mut c_char,
    err: *mut *const c_char,
) -> *const c_char {
    let mut first: *mut c_char = ptr::null_mut();
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_read_name`.
    let next = unsafe { sift_conn_read_name(p, &mut first, err) };
    if next.is_null() {
        return ptr::null();
    }
    // SAFETY: `next` is valid and within bounds per caller contract.
    if (unsafe { *next } as u8) != b'.' {
        // SAFETY: `name` is valid and within bounds per caller contract.
        unsafe { *name = first };
        return next;
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_read_name`.
    unsafe {
        *schema = first;
        sift_conn_read_name(next.add(1), name, err)
    }
}

unsafe fn parse_one(pp: &mut *const c_char, err: *mut *const c_char) -> *mut SiftConnSpecC {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
    let cx = unsafe { sift_r3_mcxt_current() };
    let s: *mut SiftConnSpecC =
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
        unsafe { host_alloc(cx, size_of::<SiftConnSpecC>(), 8, true) }.cast();
    // SAFETY: `s` is valid and properly aligned per caller contract.
    let sr = unsafe { &mut *s };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_skip_ws`.
    let mut p = unsafe { sift_conn_skip_ws(*pp) };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_read_name`.
    p = unsafe { sift_conn_read_name(p, &mut sr.fk, err) };
    if p.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_skip_ws`.
    p = unsafe { sift_conn_skip_ws(p) };
    // SAFETY: `p` is valid and within bounds per caller contract.
    if (unsafe { *p } as u8) != b'-' || (unsafe { *p.add(1) } as u8) != b'>' {
        // SAFETY: `err` is valid and within bounds per caller contract.
        unsafe {
            *err =
                c"expected '->' after the column of this index that holds the parent key".as_ptr()
        };
        return ptr::null_mut();
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_skip_ws`.
    p = unsafe { sift_conn_skip_ws(p.add(2)) };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_read_qualified`.
    p = unsafe { sift_conn_read_qualified(p, &mut sr.parent_schema, &mut sr.parent_table, err) };
    if p.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_skip_ws`.
    p = unsafe { sift_conn_skip_ws(p) };
    // SAFETY: `p` is valid and within bounds per caller contract.
    if (unsafe { *p } as u8) != b'(' {
        // SAFETY: `err` is valid and within bounds per caller contract.
        unsafe {
            *err = c"expected '(' and the key column of the parent table after its name".as_ptr()
        };
        return ptr::null_mut();
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_read_name`, `sift_conn_skip_ws`.
    p = unsafe { sift_conn_read_name(sift_conn_skip_ws(p.add(1)), &mut sr.parent_key, err) };
    if p.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_skip_ws`.
    p = unsafe { sift_conn_skip_ws(p) };
    // SAFETY: `p` is valid and within bounds per caller contract.
    if (unsafe { *p } as u8) != b')' {
        // SAFETY: `err` is valid and within bounds per caller contract.
        unsafe { *err = c"expected ')' after the key column: the key is one column".as_ptr() };
        return ptr::null_mut();
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_skip_ws`.
    *pp = unsafe { sift_conn_skip_ws(p.add(1)) };
    s
}

/// Pure C-ABI export for `sift_conn_parse`.
///
/// # Safety
/// `text` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_parse(
    text: *const c_char,
    err: *mut *const c_char,
) -> *mut SiftConnSpecsC {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
    let cx = unsafe { sift_r3_mcxt_current() };
    let all: *mut SiftConnSpecsC =
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
        unsafe { host_alloc(cx, size_of::<SiftConnSpecsC>(), 8, true) }.cast();
    // SAFETY: `all` is valid and properly aligned per caller contract.
    let ar = unsafe { &mut *all };
    let mut p = text;
    // SAFETY: `text` is a valid NUL-terminated C string.
    let slice = unsafe { CStr::from_ptr(text) }.to_bytes();
    if slice.starts_with(b"auto:") {
        ar.automatic = true;
        // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
        p = unsafe { p.add(5) };
    }
    loop {
        if (ar.n as usize) == SIFT_CONN_MAX_CONNECTIONS {
            let msg =
                format!("too many connections ({SIFT_CONN_MAX_CONNECTIONS} at most in an index)");
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `pstrdup_bytes`, `as_bytes`.
            unsafe { *err = pstrdup_bytes(msg.as_bytes()) };
            return ptr::null_mut();
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `parse_one`.
        let s = unsafe { parse_one(&mut p, err) };
        if s.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: `(*s` is a valid NUL-terminated C string.
        let new_fk = unsafe { CStr::from_ptr((*s).fk) }.to_bytes();
        for i in 0..(ar.n as usize) {
            // SAFETY: `(*ar.c[i]` is a valid NUL-terminated C string.
            let cur_fk = unsafe { CStr::from_ptr((*ar.c[i]).fk) }.to_bytes();
            if cur_fk == new_fk {
                let fk_str = core::str::from_utf8(new_fk).unwrap_or("");
                let msg = format!(
                    "column \"{fk_str}\" is connected twice: one connection for each column that holds a parent key"
                );
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `pstrdup_bytes`, `as_bytes`.
                unsafe { *err = pstrdup_bytes(msg.as_bytes()) };
                return ptr::null_mut();
            }
        }
        ar.c[ar.n as usize] = s;
        ar.n += 1;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_skip_ws`.
        p = unsafe { sift_conn_skip_ws(p) };
        // SAFETY: `p` is valid and within bounds per caller contract.
        let b = unsafe { *p } as u8;
        if b == b';' {
            // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
            p = unsafe { p.add(1) };
            continue;
        }
        if b != 0 {
            // SAFETY: `err` is valid and within bounds per caller contract.
            unsafe { *err = c"unexpected text after the connection".as_ptr() };
            return ptr::null_mut();
        }
        break;
    }
    all
}

/// Pure C-ABI export for `sift_conn_specs_free`.
///
/// # Safety
/// `all` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_specs_free(all: *mut SiftConnSpecsC) {
    // SAFETY: `all` is valid and properly aligned per caller contract.
    let ar = unsafe { &*all };
    for i in 0..(ar.n as usize) {
        // SAFETY: `ar.c` is valid and properly aligned per caller contract.
        let s = unsafe { &*ar.c[i] };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_free`.
        unsafe {
            host_free(s.fk.cast());
            if !s.parent_schema.is_null() {
                host_free(s.parent_schema.cast());
            }
            host_free(s.parent_table.cast());
            host_free(s.parent_key.cast());
            host_free(ar.c[i].cast());
        }
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_free`.
    unsafe { host_free(all.cast()) };
}

/// Pure C-ABI export for `sift_conn_integer_type`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_conn_integer_type(typid: u32) -> bool {
    matches!(typid, 21 | 23 | 20) // INT2OID, INT4OID, INT8OID
}
