#![cfg(feature = "host-pg")]
use core::ffi::c_void;
use sift_abi::PgNode;

#[derive(Debug)]
pub struct RunCteReadersRaiseAlikeRsArgs {
    pub top: *mut PgNode,
    pub owner: *mut PgNode,
    pub cte: *mut PgNode,
    pub folded_cache: *mut c_void,
    pub proof: u32,
    pub max_copies: i32,
    pub safe_queries: *mut PgNode,
    pub force_where_raises: bool,
    pub has_fj_out: bool,
    pub want_mb: bool,
    pub want_fr: bool,
    pub want_dr: bool,
}
