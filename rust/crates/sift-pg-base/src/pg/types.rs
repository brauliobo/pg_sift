//! Typed PostgreSQL FFI newtypes for syscache IDs, lock modes, buffer locks, and memory budgets.

use core::ffi::c_int;

/// Strongly typed PostgreSQL `SysCacheIdentifier` obtained exclusively from [`sift_pg_sys::pg_layout`].
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SysCacheId(c_int);

impl SysCacheId {
    #[inline(always)]
    pub fn reloid() -> Self {
        Self(sift_pg_sys::pg_layout().reloid as c_int)
    }

    #[inline(always)]
    pub fn amoid() -> Self {
        Self(sift_pg_sys::pg_layout().amoid as c_int)
    }

    #[inline(always)]
    pub fn indexrelid() -> Self {
        Self(sift_pg_sys::pg_layout().indexrelid as c_int)
    }

    #[inline(always)]
    pub fn namespaceoid() -> Self {
        Self(sift_pg_sys::pg_layout().namespaceoid as c_int)
    }

    #[inline(always)]
    pub fn operoid() -> Self {
        Self(sift_pg_sys::pg_layout().operoid as c_int)
    }

    #[inline(always)]
    pub fn procoid() -> Self {
        Self(sift_pg_sys::pg_layout().procoid as c_int)
    }

    #[inline(always)]
    pub fn statrelattinh() -> Self {
        Self(sift_pg_sys::pg_layout().statrelattinh as c_int)
    }

    #[inline(always)]
    pub const fn as_raw(self) -> c_int {
        self.0
    }
}

/// Strongly typed PostgreSQL `LOCKMODE` matching `storage/lockdefs.h`.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LockMode(c_int);

impl LockMode {
    pub const NO_LOCK: Self = Self(0);
    pub const ACCESS_SHARE: Self = Self(1);
    pub const ROW_SHARE: Self = Self(2);
    pub const ROW_EXCLUSIVE: Self = Self(3);
    pub const SHARE_UPDATE_EXCLUSIVE: Self = Self(4);
    pub const SHARE: Self = Self(5);
    pub const SHARE_ROW_EXCLUSIVE: Self = Self(6);
    pub const EXCLUSIVE: Self = Self(7);
    pub const ACCESS_EXCLUSIVE: Self = Self(8);

    /// The mode that a C caller names. PostgreSQL refuses an unknown one when it is used.
    pub const fn from_raw(raw: c_int) -> Self {
        Self(raw)
    }

    #[inline(always)]
    pub const fn as_raw(self) -> c_int {
        self.0
    }
}

/// Strongly typed PostgreSQL buffer content lock mode matching `storage/bufmgr.h`.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BufferLock(c_int);

impl BufferLock {
    pub const SHARE: Self = Self(1);
    pub const EXCLUSIVE: Self = Self(2);

    #[inline(always)]
    pub const fn as_raw(self) -> c_int {
        self.0
    }
}

/// Strongly typed Sift memory budget class matching `SIFT_BUDGET_*` in `include/core/cachebudget.h`.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BudgetKind(c_int);

impl BudgetKind {
    pub const WORK_MEM: Self = Self(0);
    pub const HASH_MEM: Self = Self(1);
    pub const MAINT_MEM: Self = Self(2);

    #[inline(always)]
    pub const fn as_raw(self) -> c_int {
        self.0
    }
}
