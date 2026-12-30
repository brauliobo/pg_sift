use super::externs::{index_close, relation_close, table_close};
use crate::abi::pg_types::CRelFileLocator;
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_pg_sys::{
    RelationData, pg_layout, pg_pg_class_am, pg_pg_class_hasindex, pg_pg_class_ispartition,
    pg_pg_class_isshared, pg_pg_class_namespace, pg_pg_class_natts, pg_pg_class_pages,
    pg_pg_class_persistence, pg_pg_class_relkind, pg_pg_class_tuples, pg_relation_class,
    pg_relation_id, pg_relation_islocaltemp,
};

/// Snapshot of core PostgreSQL `RelationData` + `FormData_pg_class` metadata (zero-FFI).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct PgRelInfo {
    pub oid: u32,
    pub locator: CRelFileLocator,
    pub namespace: u32,
    pub am: u32,
    pub relkind: u8,
    pub relpersistence: u8,
    pub natts: i16,
    pub pages: i32,
    pub tuples: f32,
    pub is_local_temp: bool,
    pub has_index: bool,
    pub is_partition: bool,
    pub is_shared: bool,
}

/// Reads core relation metadata directly from a live PostgreSQL `Relation` (zero-FFI).
///
/// Returns `None` when `rel` is null.
///
/// # Safety
/// When non-null, `rel` must point to a live PostgreSQL `RelationData`.
#[inline]
pub unsafe fn rel_info(rel: *const HostRel) -> Option<PgRelInfo> {
    if rel.is_null() {
        return None;
    }
    let rd = rel.cast::<RelationData>();
    let layout = pg_layout();
    // SAFETY: Caller guarantees `rel` is a live `RelationData` matching `pg_layout()`.
    unsafe {
        let oid = pg_relation_id(rd);
        let locator = CRelFileLocator {
            spc_oid: rd.byte_add(layout.relation_spc).cast::<u32>().read(),
            db_oid: rd.byte_add(layout.relation_db).cast::<u32>().read(),
            rel_number: rd.byte_add(layout.relation_number).cast::<u32>().read(),
        };
        let is_local_temp = pg_relation_islocaltemp(rd);
        let mut info = PgRelInfo {
            oid,
            locator,
            is_local_temp,
            ..PgRelInfo::default()
        };
        let cls = pg_relation_class(rd);
        if !cls.is_null() {
            info.namespace = pg_pg_class_namespace(cls);
            info.am = pg_pg_class_am(cls);
            info.relkind = pg_pg_class_relkind(cls);
            info.relpersistence = pg_pg_class_persistence(cls);
            info.natts = pg_pg_class_natts(cls);
            info.pages = pg_pg_class_pages(cls);
            info.tuples = pg_pg_class_tuples(cls);
            info.has_index = pg_pg_class_hasindex(cls);
            info.is_partition = pg_pg_class_ispartition(cls);
            info.is_shared = pg_pg_class_isshared(cls);
        }
        Some(info)
    }
}

/// Kind of close function required when a [`PgRel`] guard drops.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PgRelKind {
    Relation,
    Table,
    Index,
}

/// RAII guard for an open PostgreSQL `Relation` handle.
///
/// Closes the relation with `lockmode` on drop unless released via [`PgRel::into_raw`].
#[derive(Debug)]
pub struct PgRel {
    rel: *mut HostRel,
    lockmode: c_int,
    kind: PgRelKind,
}

impl PgRel {
    /// Wrap an already-opened `Relation` to close with `relation_close`.
    #[inline]
    pub unsafe fn from_relation(rel: *mut HostRel, lockmode: c_int) -> Option<Self> {
        (!rel.is_null()).then_some(Self {
            rel,
            lockmode,
            kind: PgRelKind::Relation,
        })
    }

    /// Wrap an already-opened table `Relation` to close with `table_close`.
    #[inline]
    pub unsafe fn from_table(rel: *mut HostRel, lockmode: c_int) -> Option<Self> {
        (!rel.is_null()).then_some(Self {
            rel,
            lockmode,
            kind: PgRelKind::Table,
        })
    }

    /// Wrap an already-opened index `Relation` to close with `index_close`.
    #[inline]
    pub unsafe fn from_index(rel: *mut HostRel, lockmode: c_int) -> Option<Self> {
        (!rel.is_null()).then_some(Self {
            rel,
            lockmode,
            kind: PgRelKind::Index,
        })
    }

    #[inline]
    pub const fn as_ptr(&self) -> *mut HostRel {
        self.rel
    }

    /// Reads core relation metadata from this open `PgRel` without FFI calls.
    #[inline]
    pub fn info(&self) -> Option<PgRelInfo> {
        // SAFETY: `self.rel` is an open PostgreSQL `Relation` owned by `self`.
        unsafe { rel_info(self.rel) }
    }

    /// Release ownership without closing the relation.
    #[inline]
    pub fn into_raw(mut self) -> *mut HostRel {
        let rel = self.rel;
        self.rel = core::ptr::null_mut();
        rel
    }
}

impl Drop for PgRel {
    #[inline]
    fn drop(&mut self) {
        if self.rel.is_null() {
            return;
        }
        unsafe {
            match self.kind {
                PgRelKind::Relation => relation_close(self.rel, self.lockmode),
                PgRelKind::Table => table_close(self.rel, self.lockmode),
                PgRelKind::Index => index_close(self.rel, self.lockmode),
            }
        }
    }
}
