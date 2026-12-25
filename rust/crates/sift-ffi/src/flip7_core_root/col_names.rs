//! Identifier-span SQL expression rewriting and DDL rename tracking state replacing `src/col/names.c`.

use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use std::sync::Mutex;

use super::host_alloc_in;

unsafe extern "C" {
    fn sift_flip7_quote_identifier(ident: *const c_char) -> *const c_char;
}

struct BeforeState {
    relid: u32,
    schema: Vec<u8>,
    name: Vec<u8>,
}

static BEFORE_STATE: Mutex<BeforeState> = Mutex::new(BeforeState {
    relid: 0,
    schema: Vec::new(),
    name: Vec::new(),
});

static FOLLOWING_FLAG: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Returns whether the rename-following event trigger is active.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_names_is_following() -> bool {
    FOLLOWING_FLAG.load(core::sync::atomic::Ordering::Acquire)
}

/// Sets the rename-following active flag.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_names_set_following(val: bool) {
    FOLLOWING_FLAG.store(val, core::sync::atomic::Ordering::Release);
}

/// Clears the pre-`SET SCHEMA` table identity snapshot.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_names_before_clear() {
    if let Ok(mut st) = BEFORE_STATE.lock() {
        st.relid = 0;
        st.schema.clear();
        st.name.clear();
    }
}

/// Records the table OID, schema, and name before `ALTER TABLE .. SET SCHEMA`.
///
/// # Safety
/// `schema` and `name` must be valid NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_names_before_set(
    relid: u32,
    schema: *const c_char,
    name: *const c_char,
) {
    if let Ok(mut st) = BEFORE_STATE.lock() {
        st.relid = relid;
        st.schema.clear();
        st.name.clear();
        if !schema.is_null() {
            // SAFETY: caller passes a valid NUL-terminated string.
            st.schema
                .extend_from_slice(unsafe { CStr::from_ptr(schema) }.to_bytes());
        }
        if !name.is_null() {
            // SAFETY: caller passes a valid NUL-terminated string.
            st.name
                .extend_from_slice(unsafe { CStr::from_ptr(name) }.to_bytes());
        }
    }
}

/// Reads the stored pre-`SET SCHEMA` schema and name for `relid` into `CurrentMemoryContext`.
///
/// # Safety
/// `schema_out` and `name_out` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_names_before_get(
    relid: u32,
    schema_out: *mut *mut c_char,
    name_out: *mut *mut c_char,
) -> bool {
    let Ok(st) = BEFORE_STATE.lock() else {
        return false;
    };
    if st.relid == 0 || st.relid != relid {
        return false;
    }
    // SAFETY: allocates NUL-terminated copies in `CurrentMemoryContext`.
    unsafe {
        let s = alloc_cstr_cur(&st.schema);
        let n = alloc_cstr_cur(&st.name);
        if !schema_out.is_null() {
            *schema_out = s;
        }
        if !name_out.is_null() {
            *name_out = n;
        }
    }
    true
}

#[inline]
fn ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || (b & 0x80) != 0
}

fn ident_end(sql: &[u8], mut p: usize) -> usize {
    if sql.get(p) == Some(&b'"') {
        p += 1;
        while p < sql.len() {
            if sql[p] == b'"' {
                if p + 1 < sql.len() && sql[p + 1] == b'"' {
                    p += 2;
                    continue;
                }
                return p + 1;
            }
            p += 1;
        }
        return p;
    }
    while p < sql.len() && ident_char(sql[p]) {
        p += 1;
    }
    p
}

unsafe fn alloc_cstr_cur(bytes: &[u8]) -> *mut c_char {
    // SAFETY: allocates NUL-terminated buffer in `CurrentMemoryContext`.
    let p = unsafe { host_alloc_in(ptr::null_mut(), bytes.len() + 1, 1, false) }.cast::<u8>();
    if p.is_null() {
        return ptr::null_mut();
    }
    if !bytes.is_empty() {
        // SAFETY: `p` has `bytes.len() + 1` bytes.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len()) };
    }
    // SAFETY: writes trailing NUL.
    unsafe { *p.add(bytes.len()) = 0 };
    p.cast::<c_char>()
}

/// Splices renamed column references at parsed byte offsets `locs[0..nlocs]` inside
/// `sql` (`"SELECT " + expr`) replacing the trailing identifier of each reference with
/// `quote_identifier(to)`, returning the rewritten expression after `prefix_len`.
///
/// # Safety
/// `sql` and `to` must be valid NUL-terminated C strings; when `nlocs > 0`, `locs` must hold
/// `nlocs` readable `c_int` offsets within `sql`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_names_splice_expr(
    sql: *const c_char,
    prefix_len: usize,
    locs: *const c_int,
    nlocs: c_int,
    to: *const c_char,
) -> *mut c_char {
    if sql.is_null() || to.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `sql` is NUL-terminated.
    let sql_bytes = unsafe { CStr::from_ptr(sql) }.to_bytes();
    // SAFETY: quotes `to` via PG `quote_identifier`.
    let q_ptr = unsafe { sift_flip7_quote_identifier(to) };
    // SAFETY: `q_ptr` is NUL-terminated.
    let quoted_to = if q_ptr.is_null() {
        // SAFETY: `to` is NUL-terminated.
        unsafe { CStr::from_ptr(to) }.to_bytes()
    } else {
        // SAFETY: `q_ptr` is NUL-terminated.
        unsafe { CStr::from_ptr(q_ptr) }.to_bytes()
    };

    let mut sorted_locs: Vec<usize> = if nlocs > 0 && !locs.is_null() {
        // SAFETY: `locs` has `nlocs` readable elements.
        unsafe { core::slice::from_raw_parts(locs, nlocs as usize) }
            .iter()
            .filter_map(|&v| usize::try_from(v).ok())
            .collect()
    } else {
        Vec::new()
    };
    sorted_locs.sort_unstable();

    let mut out = Vec::with_capacity(sql_bytes.len() + 32);
    let mut at = 0usize;
    for loc in sorted_locs {
        if loc > sql_bytes.len() {
            continue;
        }
        let mut last = loc;
        let mut end = ident_end(sql_bytes, last);
        while end < sql_bytes.len() && sql_bytes[end] == b'.' {
            last = end + 1;
            end = ident_end(sql_bytes, last);
        }
        if last >= at && last <= sql_bytes.len() {
            out.extend_from_slice(&sql_bytes[at..last]);
            out.extend_from_slice(quoted_to);
            at = end;
        }
    }
    if at <= sql_bytes.len() {
        out.extend_from_slice(&sql_bytes[at..]);
    }
    let slice = if prefix_len <= out.len() {
        &out[prefix_len..]
    } else {
        &out[..]
    };
    // SAFETY: allocates rewritten C string in `CurrentMemoryContext`.
    unsafe { alloc_cstr_cur(slice) }
}
