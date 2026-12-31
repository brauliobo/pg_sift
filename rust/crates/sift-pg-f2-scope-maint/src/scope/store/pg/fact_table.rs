//! The table whose rows a scope summary counts.
use super::storage;
use core::ops::Deref;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::{LockMode, OpenRel, RelFields, TableRel, guard};
use sift_pg_sys::pg::{CheckRelationOidLockedByMe, ConditionalLockRelationOid};

/// A table with scopes of its own is its own fact table. That of an index is opened, and its lock stays until the
/// transaction ends.
#[derive(Debug)]
pub(crate) enum FactTable<'r> {
    Itself(&'r HostRel),
    Opened(OpenRel<TableRel>),
}
impl<'r> FactTable<'r> {
    pub(crate) fn of(rel: &'r HostRel) -> Result<Self, SiftError> {
        if rel.indexed_table().is_none() {
            return Ok(Self::Itself(rel));
        }
        Ok(Self::Opened(OpenRel::<TableRel>::open(fact_oid(rel)?, LockMode::ACCESS_SHARE)?.locked_to_commit()))
    }
    /// `None` when another session has a lock that conflicts.
    pub(crate) fn without_wait(rel: &'r HostRel) -> Result<Option<Self>, SiftError> {
        if rel.indexed_table().is_none() {
            return Ok(Some(Self::Itself(rel)));
        }
        let (fact, share) = (fact_oid(rel)?, LockMode::ACCESS_SHARE.as_raw());
        // SAFETY: both functions take any object id.
        let locked = guard(|| unsafe {
            CheckRelationOidLockedByMe(fact, share, true) || ConditionalLockRelationOid(fact, share)
        })?;
        Ok(if locked { Some(Self::Opened(OpenRel::<TableRel>::open(fact, LockMode::NO_LOCK)?)) } else { None })
    }
    /// Gives the open table away; the caller closes it unless it is the relation itself.
    pub(crate) fn into_raw(self) -> *mut HostRel {
        match self {
            Self::Itself(rel) => rel.as_ptr(),
            Self::Opened(rel) => rel.into_raw(),
        }
    }
}
impl Deref for FactTable<'_> {
    type Target = HostRel;
    fn deref(&self) -> &HostRel {
        match self {
            Self::Itself(rel) => rel,
            Self::Opened(rel) => rel,
        }
    }
}
fn fact_oid(index: &HostRel) -> Result<u32, SiftError> {
    let mut oid = 0;
    // SAFETY: a `&HostRel` is an open relation.
    call_host(|err| unsafe { storage::sift_f2s_pg_scope_fact_oid(index.as_ptr(), &raw mut oid, err) })?;
    Ok(oid as u32)
}
