//! The PostgreSQL types that structs shared with the embedded builds point to. No value of them exists there.
#![allow(missing_debug_implementations)]

macro_rules! opaque {
    ($($name:ident,)*) => { $(#[repr(C)] pub struct $name { _private: [u8; 0] })* };
}
opaque! {
    BufferAccessStrategyData,
    BufferUsage,
    ConditionVariable,
    FileSet,
    HeapTupleData,
    IndexFetchTableData,
    ParallelContext,
    ResourceOwnerData,
    StringInfoData,
    Tuplestorestate,
    WalUsage,
}

pub const TOAST_PGLZ_COMPRESSION_ID: i32 = 0;

unsafe extern "C" {
    pub fn palloc(size: usize) -> *mut core::ffi::c_void;
}
