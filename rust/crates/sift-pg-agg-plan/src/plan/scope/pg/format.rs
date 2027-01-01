//! Calls into the scope format of a column store about the summaries of a table.
use crate::plan::abi::scope::CSiftScopeOpsPrefix;
use sift_f2_wire::store_abi_types::ScopeKeyStats;
use sift_host::SiftError;
use sift_pg_base::pg::guard;
/// The scope keys of a query on one summary of a table.
#[derive(Clone, Copy, Debug)]
pub struct SummaryKeys<'a> {
    pub relid: u32,
    pub summary_oid: u32,
    pub ord: i32,
    pub keys: &'a [i64],
}

pub fn key_rows(format: &CSiftScopeOpsPrefix, read: SummaryKeys<'_>) -> Result<Option<ScopeKeyStats>, SiftError> {
    let Some(method) = format.key_rows else { return Ok(None) };
    let mut rows = ScopeKeyStats::default();
    let SummaryKeys { relid, summary_oid, ord, keys } = read;
    let known = guard(|| unsafe { method(relid, summary_oid, ord, keys.as_ptr(), keys.len() as i32, &mut rows) })?;
    Ok(known.then_some(rows))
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
    let Some(method) = format.members_covered else { return Ok(false) };
    Ok(guard(|| unsafe { method(relid, summary_oid, ord, key, members.as_ptr(), members.len() as i32) })?)
}

#[derive(Clone, Copy, Debug)]
pub struct KeyState {
    pub published: bool,
    pub dirty_members: i32,
    pub dirty_lookup_pages: f64,
}

pub fn key_summary_state(format: &CSiftScopeOpsPrefix, read: SummaryKeys<'_>) -> Result<Option<KeyState>, SiftError> {
    let Some(method) = format.key_summary_state else { return Ok(None) };
    let SummaryKeys { relid, summary_oid, ord, keys } = read;
    let (mut published, mut dirty_members, mut dirty_lookup_pages) = (false, 0, 0.0f64);
    let known = guard(|| unsafe {
        method(
            relid,
            summary_oid,
            ord,
            keys.as_ptr(),
            keys.len() as i32,
            &mut published,
            &mut dirty_members,
            &mut dirty_lookup_pages,
        )
    })?;
    Ok(known.then_some(KeyState { published, dirty_members, dirty_lookup_pages }))
}
