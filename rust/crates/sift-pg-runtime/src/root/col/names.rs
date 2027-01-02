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
static BEFORE_STATE: Mutex<BeforeState> = Mutex::new(BeforeState { relid: 0, schema: Vec::new(), name: Vec::new() });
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
pub fn sift_rs_names_before_set(relid: u32, schema: Option<&CStr>, name: Option<&CStr>) {
    if let Ok(mut st) = BEFORE_STATE.lock() {
        st.relid = relid;
        st.schema.clear();
        st.name.clear();
        if let Some(s) = schema {
            st.schema.extend_from_slice(s.to_bytes());
        }
        if let Some(n) = name {
            st.name.extend_from_slice(n.to_bytes());
        }
    }
}
pub fn sift_rs_names_before_get(relid: u32) -> Option<(*mut c_char, *mut c_char)> {
    let Ok(st) = BEFORE_STATE.lock() else {
        return None;
    };
    if st.relid == 0 || st.relid != relid {
        return None;
    }
    let s = unsafe { host_strdup_bytes(ptr::null_mut(), &st.schema) };
    let n = unsafe { host_strdup_bytes(ptr::null_mut(), &st.name) };
    Some((s, n))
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
    p += sql.get(p..).map_or(0, |s| s.iter().take_while(|&&b| ident_char(b)).count());
    p
}
pub fn sift_rs_names_splice_expr(sql: &CStr, prefix_len: usize, locs: &[c_int], to: &CStr) -> *mut c_char {
    let sql_bytes = sql.to_bytes();
    let quoted_to = sift_flip7_quote_identifier(to);
    let mut sorted_locs: Vec<usize> = locs.iter().filter_map(|&v| usize::try_from(v).ok()).collect();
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
            out.extend_from_slice(quoted_to.as_bytes());
            at = end;
        }
    }
    if at <= sql_bytes.len() {
        out.extend_from_slice(&sql_bytes[at..]);
    }
    let slice = if prefix_len <= out.len() { &out[prefix_len..] } else { &out[..] };
    unsafe { host_strdup_bytes(ptr::null_mut(), slice) }
}
