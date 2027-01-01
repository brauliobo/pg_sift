use crate::pg::{NodeOpt, borrow_node};
use crate::plan::bridge::rewrite::u2p;
use core::ffi::c_char;
use sift_abi::PgNode;
pub fn cstr_str(p: u64) -> String {
    if p == 0 {
        return String::new();
    }
    unsafe { sift_pg_base::cstr::cstr_lossy(u2p::<c_char>(p)) }.into_owned()
}
pub fn pg_ptr<'pg>(u: u64) -> NodeOpt<'pg> {
    unsafe { borrow_node(u as *mut PgNode) }
}
pub fn ptr_u(p: NodeOpt<'_>) -> u64 {
    p.as_ptr() as u64
}

use sift_pg_base::pg::borrow::PgRefOpt;
