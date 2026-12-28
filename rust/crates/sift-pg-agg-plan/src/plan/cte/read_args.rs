#![cfg(feature = "host-pg")]
use core::ffi::c_void;
use sift_abi::PgNode;

pub(super) struct RunTryOneArgs {
    pub(super) top: *mut c_void,
    pub(super) cte: *mut c_void,
    pub(super) owner: *mut c_void,
    pub(super) body: *mut c_void,
    pub(super) raising: *mut c_void,
    pub(super) folded: *mut c_void,
    pub(super) rest: bool,
    pub(super) where_r: bool,
    pub(super) folded_cache: *mut c_void,
    pub(super) safe_queries: *mut c_void,
    pub(super) parents_tf: *mut c_void,
    pub(super) indim: bool,
    pub(super) max_copies: i32,
    pub(super) sflags: u32,
    pub(super) has_fj_out: bool,
    pub(super) want_mb: bool,
    pub(super) want_fr: bool,
    pub(super) want_dr: bool,
}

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
