use super::externs::{index_close, relation_close, table_close};
use core::ffi::c_int;
use sift_abi::HostRel;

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
