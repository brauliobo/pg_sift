use crate::col::names::sift_flip7_quote_identifier;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_pg_table::host_helpers::host_strdup_bytes;
use std::sync::Mutex;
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
pub fn sift_rs_names_is_following() -> bool {
    FOLLOWING_FLAG.load(core::sync::atomic::Ordering::Acquire)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_names_set_following(val: bool) {
    FOLLOWING_FLAG.store(val, core::sync::atomic::Ordering::Release);
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_names_before_clear() {
    if let Ok(mut st) = BEFORE_STATE.lock() {
        st.relid = 0;
        st.schema.clear();
        st.name.clear();
    }
}
pub unsafe fn sift_rs_names_before_set(relid: u32, schema: *const c_char, name: *const c_char) {
    unsafe {
        if let Ok(mut st) = BEFORE_STATE.lock() {
            st.relid = relid;
            st.schema.clear();
            st.name.clear();
            if !schema.is_null() {
                st.schema
                    .extend_from_slice(CStr::from_ptr(schema).to_bytes());
            }
            if !name.is_null() {
                st.name.extend_from_slice(CStr::from_ptr(name).to_bytes());
            }
        }
    }
}
pub unsafe fn sift_rs_names_before_get(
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
    unsafe {
        let s = host_strdup_bytes(ptr::null_mut(), &st.schema);
        let n = host_strdup_bytes(ptr::null_mut(), &st.name);
        sift_pg_base::guard::write_opt(schema_out, s);
        sift_pg_base::guard::write_opt(name_out, n);
    }
    true
}
#[inline]
fn ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || (b & 0x80) != 0
}
fn ident_end(sql: &[u8], mut p: usize) -> usize {
    if sql.get(p) == Some(&b'"') {
        let mut iter = sql[p + 1..].iter().enumerate().peekable();
        while let Some((off, &b)) = iter.next() {
            if b == b'"' {
                if iter.peek().is_some_and(|&(_, &nb)| nb == b'"') {
                    iter.next();
                    continue;
                }
                return p + 1 + off + 1;
            }
        }
        return sql.len();
    }
    p += sql
        .get(p..)
        .map_or(0, |s| s.iter().take_while(|&&b| ident_char(b)).count());
    p
}
pub unsafe fn sift_rs_names_splice_expr(
    sql: *const c_char,
    prefix_len: usize,
    locs: *const c_int,
    nlocs: c_int,
    to: *const c_char,
) -> *mut c_char {
    unsafe {
        if sql.is_null() || to.is_null() {
            return ptr::null_mut();
        }
        let sql_bytes = CStr::from_ptr(sql).to_bytes();
        let q_ptr = sift_flip7_quote_identifier(to);
        let quoted_to = if q_ptr.is_null() {
            sift_pg_base::cstr::cstr_bytes(to)
        } else {
            CStr::from_ptr(q_ptr).to_bytes()
        };
        let mut sorted_locs: Vec<usize> =
            sift_pg_base::guard::opt_slice(locs, usize::try_from(nlocs).unwrap_or(0))
                .iter()
                .filter_map(|&v| usize::try_from(v).ok())
                .collect();
        sorted_locs.sort_unstable();
        let mut out = Vec::with_capacity(sql_bytes.len() + 32);
        let mut at = 0usize;
        for loc in sorted_locs {
            if loc > sql_bytes.len() {
                continue;
            }
            let mut last = loc;
            let mut end = ident_end(sql_bytes, last);
            while sql_bytes.get(end) == Some(&b'.') {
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
        host_strdup_bytes(ptr::null_mut(), slice)
    }
}
