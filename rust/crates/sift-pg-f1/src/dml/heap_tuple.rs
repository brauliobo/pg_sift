//! Heap tuples that rows of a table are read into.
use crate::dml::leaf::Q_F1_TUP_FIELDS;
use crate::table::f2::leaf::{heap_freetuple, tbl_q};
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_sys::pg::HeapTupleData;
use sift_table_f1::relcache::check_minimal_tuple;
/// A heap tuple that somebody else keeps.
#[derive(Copy, Clone, Debug)]
pub(crate) struct TupleRef<'t>(NonNull<HeapTupleData>, PhantomData<&'t HeapTupleData>);
impl<'t> TupleRef<'t> {
    pub(crate) const fn from_ref(tuple: &'t HeapTupleData) -> Self {
        Self(NonNull::from_ref(tuple), PhantomData)
    }
    pub(crate) const fn as_ptr(self) -> *mut HeapTupleData {
        self.0.as_ptr()
    }
}
/// A heap tuple that is freed when dropped.
#[derive(Debug)]
pub(crate) struct HeapTuple(NonNull<HeapTupleData>);
impl HeapTuple {
    /// Takes ownership of a palloc'd PostgreSQL `HeapTuple`.
    ///
    /// # Safety
    /// `tuple` is null or an exclusively owned palloc'd `HeapTupleData` freed via `heap_freetuple`.
    pub(crate) unsafe fn from_raw<T>(tuple: *mut T) -> Result<Self, SiftError> {
        NonNull::new(tuple.cast()).map(Self).ok_or_else(|| SiftError::invariant("a stored row without its tuple"))
    }
    /// Makes the tuple of the stored minimal tuple `bytes`, in the current memory context.
    pub(crate) fn expand(bytes: &mut [u8]) -> Result<Self, SiftError> {
        check_minimal_tuple(bytes)?;
        let tuple = crate::table::f2::pg::expand_tuple(bytes.as_mut_ptr().cast())?;
        NonNull::new(tuple.cast()).map(Self).ok_or_else(|| SiftError::invariant("a minimal tuple expands to a tuple"))
    }
    pub(crate) fn as_ref(&self) -> TupleRef<'_> {
        TupleRef(self.0, PhantomData)
    }
    pub(crate) const fn as_data(&self) -> &HeapTupleData {
        // SAFETY: this value owns a live `HeapTupleData`.
        unsafe { self.0.as_ref() }
    }
    pub(crate) fn key(&self) -> u64 {
        tbl_q(Q_F1_TUP_FIELDS, self.0.as_ptr().cast(), ptr::null(), 0)
    }
    /// Says which row of which table the tuple is.
    pub(crate) fn place(&mut self, tid: CItemPointerData, relid: u32) {
        // SAFETY: this value owns the tuple, and both types of a row address have the same layout.
        unsafe {
            let tuple = self.0.as_mut();
            (&raw mut tuple.t_self).cast::<CItemPointerData>().write(tid);
            tuple.t_tableOid = relid.into();
        }
    }
    /// Hands the tuple over to the caller, who frees it.
    pub(crate) fn into_raw(self) -> *mut HeapTupleData {
        core::mem::ManuallyDrop::new(self).0.as_ptr()
    }
}
impl Drop for HeapTuple {
    fn drop(&mut self) {
        // SAFETY: this value owns the tuple.
        unsafe { heap_freetuple(self.0.as_ptr().cast()) }
    }
}
