use core::ffi::{c_char, c_int, c_long, c_void};
pub use sift_abi::ffi::{CItemPointerData, CRelFileLocator, CStringInfoData};
pub type PgExitCb = unsafe extern "C" fn(c_int, usize);
pub type PgXactCb = unsafe extern "C" fn(c_int, *mut c_void);
pub type PgSubXactCb = unsafe extern "C" fn(c_int, u32, u32, *mut c_void);
pub type PgSyscacheCb = unsafe extern "C" fn(usize, c_int, u32);
/// Canonical C-ABI mirror of PostgreSQL `MemoryContextCallback` (`utils/palloc.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PgMemoryContextCallback {
    pub func: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
    pub next: *mut c_void,
}
/// C-ABI mirror of PostgreSQL `LOCKTAG` (`storage/lock.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLockTag {
    pub f1: u32,
    pub f2: u32,
    pub f3: u32,
    pub f4: u16,
    pub locktag_type: u8,
    pub lockmethodid: u8,
}
/// C-ABI mirror of PostgreSQL `ObjectAccessDrop` (`catalog/objectaccess.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CObjectAccessDrop {
    pub dropflags: c_int,
}
/// C-ABI dependency edge carrier shared across catalog hooks (`src/core/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDependEdge {
    pub rel: u32,
    pub rel_subid: i32,
    pub other_subid: i32,
    pub deptype: c_char,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCtxSum {
    pub name: *const c_char,
    pub n: c_int,
    pub bytes: usize,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMetaRelInfoOut {
    pub oid: u32,
    pub loc: CRelFileLocator,
    pub rk: c_char,
    pub pers: c_char,
    pub has_storage: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStripVarOut {
    pub levelsup: u32,
    pub attno: i16,
    pub is_var: bool,
}
/// Prefix mirror of PostgreSQL `BufferUsage` (`executor/instrument.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CBufferUsageHead {
    pub shared_blks_hit: i64,
    pub shared_blks_read: i64,
}
/// Prefix mirror of PostgreSQL `WalUsage` (`executor/instrument.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWalUsageHead {
    pub wal_records: i64,
    pub wal_fpi: i64,
    pub wal_bytes: u64,
}
/// Prefix mirror of PostgreSQL `ErrorData` (`utils/elog.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CErrorDataHead {
    pub _pad: [u8; 48],
    pub sqlerrcode: c_int,
    pub _pad2: c_int,
    pub message: *mut c_char,
    pub detail: *mut c_char,
}
/// C-ABI mirror of POSIX `struct rusage`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRusage {
    pub ru_utime: [c_long; 2],
    pub ru_stime: [c_long; 2],
    pub ru_maxrss: c_long,
    pub _rest: [c_long; 13],
}
crate::from_zeros!(CRusage);
/// C-ABI mirror of glibc `struct mallinfo2`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMallinfo2 {
    pub arena: usize,
    pub ordblks: usize,
    pub smblks: usize,
    pub hblks: usize,
    pub hblkhd: usize,
    pub usmblks: usize,
    pub fsmblks: usize,
    pub uordblks: usize,
    pub fordblks: usize,
    pub keepcost: usize,
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftPreaggOps {
    pub keeps_cubes: unsafe extern "C" fn(u32, bool) -> bool,
    pub answered: unsafe extern "C" fn(
        u32,
        bool,
        *const sift_abi::handles::SiftAggSpec,
        *mut sift_abi::PgList,
    ) -> f64,
    pub stored_share: unsafe extern "C" fn(*const sift_abi::handles::SiftAggSpec) -> f64,
    pub stored_read_cost: Option<
        unsafe extern "C" fn(*const sift_abi::handles::SiftAggSpec, f64, f64, *mut u32) -> f64,
    >,
    pub cohort_worth_stored: Option<
        unsafe extern "C" fn(*const *const sift_abi::handles::SiftAggSpec, i32, f64, f64) -> bool,
    >,
}
