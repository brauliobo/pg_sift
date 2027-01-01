//! Calls into the scope format of a column store about the summaries of a table.
use crate::plan::abi::scope::CSiftScopeOpsPrefix;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::fields::*;
use crate::plan::host::invoke;
use core::ptr;
use sift_abi::PgNode;
use sift_f2_wire::store_abi_types::ScopeKeyStats;
use sift_host::SiftError;

/// What `topk_window_in_reach` answers for a format without the method.
pub const TOPK_REACH_UNKNOWN: u64 = 2;

fn method(format: &CSiftScopeOpsPrefix, id: u16) -> *mut PgNode {
    fd_ptr(ptr::from_ref(format).cast(), id)
}

/// The scope keys of a query on one summary of a table.
#[derive(Clone, Copy, Debug)]
pub struct SummaryKeys<'a> {
    pub relid: u32,
    pub summary_oid: u32,
    pub ord: i32,
    pub keys: &'a [i64],
}

impl SummaryKeys<'_> {
    fn args(self) -> (u64, u64, u64, *mut PgNode, u64) {
        let keys = self.keys.as_ptr().cast_mut().cast();
        (self.relid.into(), self.summary_oid.into(), self.ord as u64, keys, self.keys.len() as u64)
    }
}

/// The rows of the scope keys, if the scope format `format` knows them.
pub fn key_rows(format: *const PgNode, read: SummaryKeys<'_>) -> Result<Option<ScopeKeyStats>, SiftError> {
    let method = fd_ptr(format, FD_SIFTSCOPEOPS_KEY_ROWS);
    if method.is_null() {
        return Ok(None);
    }
    let ((relid, summary, ord, keys, nkeys), mut rows) = (read.args(), ScopeKeyStats::default());
    let known = invoke::bool_u32_u32_int_ptr_int_ptr(method, relid, summary, ord, keys, nkeys, (&raw mut rows).cast())?;
    Ok((known != 0).then_some(rows))
}

/// Whether the summary covers the listed `members` of the scope `key`.
pub fn members_covered(
    format: &CSiftScopeOpsPrefix,
    relid: u32,
    summary_oid: u32,
    ord: i32,
    key: i64,
    members: &[i64],
) -> Result<bool, SiftError> {
    let covered = method(format, FD_SIFTSCOPEOPS_MEMBERS_COVERED);
    if covered.is_null() {
        return Ok(false);
    }
    let covered = invoke::bool_u32_u32_int_i64_ptr_int(
        covered,
        relid.into(),
        summary_oid.into(),
        ord as u64,
        key as u64,
        members.as_ptr().cast_mut().cast(),
        members.len() as u64,
    )?;
    Ok(covered != 0)
}

/// Whether the newest `want` rows of the keys reach back to `last`.
pub fn topk_window_in_reach(
    format: &CSiftScopeOpsPrefix,
    read: SummaryKeys<'_>,
    last: i64,
    want: i64,
) -> Result<u64, SiftError> {
    let reach = method(format, FD_SIFTSCOPEOPS_TOPK_WINDOW_IN_REACH);
    if reach.is_null() {
        return Ok(TOPK_REACH_UNKNOWN);
    }
    let (relid, summary, ord, keys, nkeys) = read.args();
    invoke::bool_u32_u32_int_ptr_int_i64_int(reach, relid, summary, ord, keys, nkeys, last as u64, want as u64)
}

#[derive(Clone, Copy, Debug)]
pub struct KeyState {
    pub published: bool,
    pub dirty_members: i32,
    pub dirty_lookup_pages: f64,
}

pub fn key_summary_state(format: &CSiftScopeOpsPrefix, read: SummaryKeys<'_>) -> Result<Option<KeyState>, SiftError> {
    let state = method(format, FD_SIFTSCOPEOPS_KEY_SUMMARY_STATE);
    if state.is_null() {
        return Ok(None);
    }
    let (relid, summary, ord, keys, nkeys) = read.args();
    let (mut published, mut dirty_members, mut dirty_lookup_pages) = (false, 0, 0.0f64);
    let known = invoke::bool_u32_u32_int_ptr_int_ptr_ptr_ptr(
        state,
        relid,
        summary,
        ord,
        keys,
        nkeys,
        (&raw mut published).cast(),
        (&raw mut dirty_members).cast(),
        (&raw mut dirty_lookup_pages).cast(),
    )?;
    Ok((known != 0).then_some(KeyState { published, dirty_members, dirty_lookup_pages }))
}

/// Whether the summary of `relation` keeps column `col` in a ring.
pub fn ring_col(format: &CSiftScopeOpsPrefix, relation: *mut PgNode, col: i32) -> Result<bool, SiftError> {
    let ring = method(format, FD_SIFTSCOPEOPS_RING_COL);
    Ok(!ring.is_null() && invoke::bool_ptr_int(ring, relation, col as u64)? != 0)
}
