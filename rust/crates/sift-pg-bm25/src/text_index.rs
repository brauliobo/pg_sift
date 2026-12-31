use crate::bm25::sift_try_open_index;
use crate::index_access::host::system::{Bm25aIndexInfo, bm25a_index_info};
use core::ffi::CStr;
use core::ops::Deref;
use sift_abi::HostRel;
use sift_pg_base::pg::externs::sift_r3_host_rel_name;
use sift_pg_base::pg::{LockMode, OpenRel, PgError, guard};

/// An open text index: a relation whose options and pages are those of this access method.
#[repr(transparent)]
#[derive(Debug)]
pub(crate) struct TextIndex(HostRel);

impl TextIndex {
    /// # Safety
    /// `index` must be a text index that stays open for `'a`.
    #[inline]
    pub(crate) const unsafe fn from_raw<'a>(index: *mut HostRel) -> &'a Self {
        // SAFETY: the caller's; the layouts are equal.
        unsafe { &*index.cast::<Self>() }
    }

    /// `None` when `index` has another access method.
    pub(crate) fn of(index: &HostRel) -> Option<&Self> {
        let mut info = Bm25aIndexInfo::default();
        // SAFETY: the relation is open for as long as the reference lives.
        unsafe {
            bm25a_index_info(index.as_ptr(), &mut info);
            info.is_sift_am.then(|| Self::from_raw(index.as_ptr()))
        }
    }
}

impl Deref for TextIndex {
    type Target = HostRel;

    #[inline]
    fn deref(&self) -> &HostRel {
        &self.0
    }
}

/// Opens an index after its table is locked; `None` when it was dropped.
pub(crate) fn try_open(oid: u32, lock: LockMode) -> Result<Option<OpenRel>, PgError> {
    // SAFETY: the function takes no pointers, and hands over the relation that it opened.
    unsafe { Ok(OpenRel::from_raw(guard(|| sift_try_open_index(oid, lock.as_raw()))?, lock)) }
}

/// Opens the index that a user names by `oid`.
#[cfg(feature = "testing")]
pub(crate) fn open_named(oid: u32, lock: LockMode) -> Result<OpenRel, PgError> {
    // SAFETY: the function takes no pointers.
    OpenRel::index(guard(|| unsafe { crate::planner_maintenance::pg_syms::bm25a_rel_must_exist(oid) })?, lock)
}

/// The name of an open relation.
pub(crate) fn name(rel: &HostRel) -> &CStr {
    // SAFETY: the relation is open, and has its name as long as it is.
    unsafe { CStr::from_ptr(sift_r3_host_rel_name(rel.as_ptr()).cast()) }
}
