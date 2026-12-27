//! Format 1 connection option parser (`src/col/f1/conn/decl.c` parsing & formatting cutover).

use core::ffi::{CStr, c_char};
use core::mem::size_of;
use core::ptr;

use crate::abi::bm::{SIFT_CONN_MAX_CONNECTIONS, sift_r3_mcxt_current};
use crate::conn::{SiftConnSpecC, SiftConnSpecsC};
use crate::table::host_helpers::{host_alloc, host_free};

fn pstrdup_bytes(bytes: &[u8]) -> *mut c_char {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cx = sift_r3_mcxt_current();
        let p: *mut u8 = host_alloc(cx, bytes.len() + 1, 1, false).cast();
        sift_pg_base::guard::write_slice(p, bytes.as_ref());
        *p.add(bytes.len()) = 0;
        p.cast()
    }
}

/// Pure C-ABI export for `sift_conn_skip_ws`.
///
/// # Safety
/// `p` must be a valid NUL-terminated C string.
pub unsafe fn sift_conn_skip_ws(mut p: *const c_char) -> *const c_char {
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
pub unsafe fn sift_conn_read_name(
    mut p: *const c_char,
    out: *mut *mut c_char,
    err: *mut *const c_char,
) -> *const c_char {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut buf: Vec<u8> = Vec::new();
        if ((*p) as u8) == b'"' {
            p = p.add(1);
            while *p != 0 {
                let b = (*p) as u8;
                if b == b'"' {
                    if ((*p.add(1)) as u8) == b'"' {
                        p = p.add(1);
                        buf.push(b'"');
                    } else {
                        break;
                    }
                } else {
                    buf.push(b);
                }
                p = p.add(1);
            }
            if ((*p) as u8) != b'"' || buf.is_empty() {
                *err = c"a quoted name is not closed or is empty".as_ptr();
                return ptr::null();
            }
            p = p.add(1);
        } else {
            let first = (*p) as u8;
            if !(first.is_ascii_alphabetic() || first == b'_' || (first & 0x80) != 0) {
                *err = c"a name is expected here".as_ptr();
                return ptr::null();
            }
            loop {
                let b = (*p) as u8;
                if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || (b & 0x80) != 0 {
                    buf.push(if (b & 0x80) != 0 {
                        b
                    } else {
                        b.to_ascii_lowercase()
                    });
                    p = p.add(1);
                } else {
                    break;
                }
            }
        }
        *out = pstrdup_bytes(&buf);
        p
    }
}

/// Pure C-ABI export for `sift_conn_read_qualified`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_conn_read_qualified(
    p: *const c_char,
    schema: &mut *mut c_char,
    name: &mut *mut c_char,
    err: *mut *const c_char,
) -> *const c_char {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut first = ptr::null_mut();
        let next = sift_conn_read_name(p, &mut first, err);
        if next.is_null() {
            return ptr::null();
        }
        if ((*next) as u8) != b'.' {
            *name = first;
            return next;
        }

        *schema = first;
        sift_conn_read_name(next.add(1), name, err)
    }
}

unsafe fn parse_one(pp: &mut *const c_char, err: *mut *const c_char) -> *mut SiftConnSpecC {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cx = sift_r3_mcxt_current();
        let s: *mut SiftConnSpecC = host_alloc(cx, size_of::<SiftConnSpecC>(), 8, true).cast();
        let sr = &mut *s;
        let mut p = sift_conn_skip_ws(*pp);
        p = sift_conn_read_name(p, &mut sr.fk, err);
        if p.is_null() {
            return ptr::null_mut();
        }
        p = sift_conn_skip_ws(p);
        if ((*p) as u8) != b'-' || ((*p.add(1)) as u8) != b'>' {
            *err =
                c"expected '->' after the column of this index that holds the parent key".as_ptr();
            return ptr::null_mut();
        }
        p = sift_conn_skip_ws(p.add(2));
        p = sift_conn_read_qualified(p, &mut sr.parent_schema, &mut sr.parent_table, err);
        if p.is_null() {
            return ptr::null_mut();
        }
        p = sift_conn_skip_ws(p);
        if ((*p) as u8) != b'(' {
            *err = c"expected '(' and the key column of the parent table after its name".as_ptr();
            return ptr::null_mut();
        }
        p = sift_conn_read_name(sift_conn_skip_ws(p.add(1)), &mut sr.parent_key, err);
        if p.is_null() {
            return ptr::null_mut();
        }
        p = sift_conn_skip_ws(p);
        if ((*p) as u8) != b')' {
            *err = c"expected ')' after the key column: the key is one column".as_ptr();
            return ptr::null_mut();
        }
        *pp = sift_conn_skip_ws(p.add(1));
        s
    }
}

/// Pure C-ABI export for `sift_conn_parse`.
///
/// # Safety
/// `text` and `err` must be valid pointers.
pub unsafe extern "C" fn sift_conn_parse(
    text: *const c_char,
    err: *mut *const c_char,
) -> *mut SiftConnSpecsC {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cx = sift_r3_mcxt_current();
        let all: *mut SiftConnSpecsC = host_alloc(cx, size_of::<SiftConnSpecsC>(), 8, true).cast();
        let ar = &mut *all;
        let mut p = text;
        let slice = CStr::from_ptr(text).to_bytes();
        if slice.starts_with(b"auto:") {
            ar.automatic = true;
            p = p.add(5);
        }
        loop {
            if (ar.n as usize) == SIFT_CONN_MAX_CONNECTIONS {
                let msg = format!(
                    "too many connections ({SIFT_CONN_MAX_CONNECTIONS} at most in an index)"
                );
                *err = pstrdup_bytes(msg.as_bytes());
                return ptr::null_mut();
            }
            let s = parse_one(&mut p, err);
            if s.is_null() {
                return ptr::null_mut();
            }
            let new_fk = CStr::from_ptr((*s).fk).to_bytes();
            for i in 0..(ar.n as usize) {
                let cur_fk = CStr::from_ptr((*ar.c[i]).fk).to_bytes();
                if cur_fk == new_fk {
                    let fk_str = core::str::from_utf8(new_fk).unwrap_or("");
                    let msg = format!(
                        "column \"{fk_str}\" is connected twice: one connection for each column that holds a parent key"
                    );
                    *err = pstrdup_bytes(msg.as_bytes());
                    return ptr::null_mut();
                }
            }
            ar.c[ar.n as usize] = s;
            ar.n += 1;
            p = sift_conn_skip_ws(p);
            let b = (*p) as u8;
            if b == b';' {
                p = p.add(1);
                continue;
            }
            if b != 0 {
                *err = c"unexpected text after the connection".as_ptr();
                return ptr::null_mut();
            }
            break;
        }
        all
    }
}

/// Pure C-ABI export for `sift_conn_specs_free`.
///
/// # Safety
/// `all` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_specs_free(all: *mut SiftConnSpecsC) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ar = &*all;
        for i in 0..(ar.n as usize) {
            let s = &*ar.c[i];

            host_free(s.fk);
            if !s.parent_schema.is_null() {
                host_free(s.parent_schema);
            }
            host_free(s.parent_table);
            host_free(s.parent_key);
            host_free(ar.c[i]);
        }
        host_free(all);
    }
}

/// Pure C-ABI export for `sift_conn_integer_type`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_conn_integer_type(typid: u32) -> bool {
    matches!(typid, 21 | 23 | 20) // INT2OID, INT4OID, INT8OID
}
