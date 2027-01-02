//! The locks of the tables and indexes that a stored summary is made from, for work that must not wait.
use super::{index_oids, scope_specs};
use crate::scope::store::pg::phase_stats::sift_pg_w5b_rel_is_scope_am;
use crate::scope::store::pg::{pg_catalog_ams, storage};
use core::ffi::c_char;
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::{LockMode, OpenRel, RelFields, guard};
use sift_pg_sys::pg::{ConditionalLockRelationOid, UnlockRelationOid};

#[repr(C)]
struct LookupListNames {
    list_path: *const c_char,
    fk: *const c_char,
    schema: [*const c_char; 2],
    relation: [*const c_char; 2],
}

/// Access share locks of relations. Drop gives them back.
#[derive(Debug, Default)]
pub(crate) struct InputLocks(Vec<u32>);
impl InputLocks {
    /// The locks of the tables of a scope of an index, and of their indexes. `None` when one is busy or gone.
    ///
    /// # Safety
    /// The relation is an index of scope summaries.
    pub(crate) fn of_scope(index: &HostRel, scope: i32) -> Result<Option<Self>, SiftError> {
        // SAFETY: the caller answers for the relation, whose declarations live as long as it is open.
        unsafe {
            let Some(specs) = scope_specs(index).as_ref().filter(|specs| scope < specs.n) else {
                return Ok(Some(Self::default()));
            };
            let spec = &*specs.s[scope as usize];
            let mut fact = 0;
            call_host(|err| storage::sift_f2s_pg_scope_fact_oid(index.as_ptr(), &raw mut fact, err))?;
            let fact = fact as u32;
            let mut tables = vec![fact];
            for rel in [Some(&spec.rel), spec.joined.as_ref(), spec.via.as_ref()].into_iter().flatten() {
                let schema = (!rel.schema.is_null()).then(|| core::ffi::CStr::from_ptr(rel.schema));
                let name = (!rel.name.is_null()).then(|| core::ffi::CStr::from_ptr(rel.name));
                tables.extend(relation_oid(fact, schema, name)?);
            }
            Self::of(tables, Vec::new())
        }
    }
    /// The locks of the inputs of a stored aggregate or a scope summary. `None` when one is busy or gone.
    ///
    /// # Safety
    /// The relation is an index of one of these kinds on the table `heap`.
    pub(crate) fn of_derived(heap: &HostRel, index: &HostRel) -> Result<Option<Self>, SiftError> {
        // SAFETY: the caller answers for the relations.
        unsafe {
            if sift_pg_w5b_rel_is_scope_am(index.as_ptr()) {
                return Self::of_scope(index, 0);
            }
            let (fact, oid) = (heap.oid(), u64::from(index.oid()));
            let (mut base, mut method, mut lookup) = (0, 0, ptr::null_mut());
            call_host(|err| storage::sift_f2s_pg_derived_base_oid(heap.as_ptr(), oid, &raw mut base, err))?;
            let base = base as u32;
            let indexes = if base != 0 && base != fact { vec![base] } else { Vec::new() };
            call_host(|err| storage::sift_f2s_pg_relid_relam(oid, &raw mut method, err))?;
            let (_, preagg) = pg_catalog_ams()?;
            if method as u32 == preagg {
                call_host(|err| storage::sift_f2s_pg_list_lookup_option(index.as_ptr(), &raw mut lookup, err))?;
            }
            let mut tables = Vec::new();
            if let Some(lookup) = lookup.cast::<LookupListNames>().as_ref() {
                for (&schema, &name) in lookup.schema.iter().zip(&lookup.relation) {
                    let schema = (!schema.is_null()).then(|| core::ffi::CStr::from_ptr(schema));
                    let name = (!name.is_null()).then(|| core::ffi::CStr::from_ptr(name));
                    tables.extend(relation_oid(fact, schema, name)?);
                }
            }
            Self::of(tables, indexes)
        }
    }
    /// Locks the tables, their indexes that hold no summary, and `indexes`, in the order of their object ids.
    fn of(mut tables: Vec<u32>, mut indexes: Vec<u32>) -> Result<Option<Self>, SiftError> {
        tables.sort_unstable();
        tables.dedup();
        let mut locks = Self::default();
        for table in tables {
            if !locks.add(table)? {
                return Ok(None);
            }
            let Some(rel) = OpenRel::existing(table, LockMode::NO_LOCK)? else {
                return Ok(None);
            };
            for index in index_oids(&rel)? {
                let mut derived = 0;
                // SAFETY: the function takes any object id.
                call_host(|err| unsafe {
                    storage::sift_f2s_pg_am_oid_is_derived(u64::from(index), &raw mut derived, err)
                })?;
                if derived == 0 {
                    indexes.push(index);
                }
            }
        }
        indexes.sort_unstable();
        for index in indexes {
            if !locks.add(index)? {
                return Ok(None);
            }
        }
        Ok(Some(locks))
    }
    /// Locks one relation, `false` when another session has a lock that conflicts.
    pub(crate) fn add(&mut self, oid: u32) -> Result<bool, SiftError> {
        self.0.reserve(1);
        // SAFETY: the function takes any object id.
        let locked = guard(|| unsafe { ConditionalLockRelationOid(oid, LockMode::ACCESS_SHARE.as_raw()) })?;
        if locked {
            self.0.push(oid);
        }
        Ok(locked)
    }
}
impl Drop for InputLocks {
    fn drop(&mut self) {
        for &oid in &self.0 {
            // SAFETY: this value holds the lock.
            unsafe { UnlockRelationOid(oid, LockMode::ACCESS_SHARE.as_raw()) };
        }
    }
}
fn relation_oid(
    fact: u32,
    schema: Option<&core::ffi::CStr>,
    name: Option<&core::ffi::CStr>,
) -> Result<Option<u32>, SiftError> {
    let mut oid = 0;
    // SAFETY: both names are valid NUL-terminated strings or null.
    call_host(|err| unsafe {
        storage::sift_f2s_pg_conn_relation_oid(
            schema.map_or(ptr::null(), core::ffi::CStr::as_ptr).cast(),
            name.map_or(ptr::null(), core::ffi::CStr::as_ptr).cast(),
            u64::from(fact),
            &raw mut oid,
            err,
        )
    })?;
    Ok((oid != 0).then_some(oid as u32))
}
