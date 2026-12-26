#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;
#[cfg(feature = "host-pg")]
use sift_pg_core::sys::root::col::abi::SiftColDef;

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Debug)]
pub struct CCacheKind {
    pub name: *const c_char,
    pub oldest: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    pub evict_one: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub evict_all: Option<unsafe extern "C" fn(*mut c_void)>,
    pub counts: *mut c_void,
    pub bytes: Option<unsafe extern "C" fn(*mut c_void) -> usize>,
    pub ctx: *mut c_void,
}

#[cfg(feature = "host-pg")]
/// Output clustering summary (`src/col/cluster.h` `SiftLeafClust`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftLeafClust {
    pub n: i64,
    pub useful_pct: f64,
    pub point: f64,
    pub range: f64,
    pub ideal: f64,
    pub depth: f64,
    pub corr: f64,
    pub has_range: bool,
    pub has_corr: bool,
    pub verdict: *const c_char,
}

#[cfg(feature = "host-pg")]
/// Opaque JSONB/array shredding adapter (`src/col/pg.h` `SiftColShredAdapter`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftColShredAdapter {
    pub spec: *mut c_void,
    pub sh: *mut c_void,
    pub mcxt: *mut HostMemCtx,
    pub keep_payloads: bool,
    pub natts: c_int,
    pub attr: *mut ShredAttr,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Default, Debug)]
pub struct SlotData {
    pub state: u8,
    pub tag: u8,
    pub val_i: i64,
    pub val_f: f64,
    pub str_off: u32,
    pub str_len: u32,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Default, Debug)]
pub struct SpecColInfo {
    pub name: *const c_char,
    pub shred_type: c_int,
    pub group: c_int,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Default, Debug)]
pub struct SpecGroupInfo {
    pub name: *const c_char,
    pub kind: c_int,
    pub ncols: c_int,
    pub cols: *const c_int,
}

#[cfg(feature = "host-pg")]
/// Name change event (`src/col/names.h` `SiftNameChange`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftNameChange {
    pub kind: SiftNameKind,
    pub relid: u32,
    pub from_schema: *const c_char,
    pub from: *const c_char,
    pub to_schema: *const c_char,
    pub to: *const c_char,
}

#[cfg(feature = "host-pg")]
/// Name change kind (`src/col/names.h` `SiftNameKind`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiftNameKind {
    Column = 0,
    Table = 1,
    Index = 2,
    Schema = 3,
}

#[cfg(feature = "host-pg")]
pub use sift_pg_base::abi::consts::EXCLUSIVE_LOCK;

#[cfg(feature = "host-pg")]
pub const HOST_ROW_EXCLUSIVE_LOCK: i64 = sift_pg_base::abi::consts::ROW_EXCLUSIVE_LOCK as i64;
#[cfg(feature = "host-pg")]
pub use HOST_ROW_EXCLUSIVE_LOCK as ROW_EXCLUSIVE_LOCK;

#[cfg(feature = "host-pg")]
pub const HOST_FORMAT_MAJOR: u32 = sift_pg_base::abi::consts::SIFT_FORMAT_MAJOR as u32;
#[cfg(feature = "host-pg")]
pub use HOST_FORMAT_MAJOR as SIFT_FORMAT_MAJOR;

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Debug)]
pub struct ShredAttr {
    pub name: *mut c_char,
    pub attno: c_int,
    pub n: c_int,
    pub leaf: *mut ShredLeaf,
    pub array: bool,
    pub base: c_int,
    pub image: bool,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ShredLeaf {
    pub def: SiftColDef,
    pub kind: LeafKind,
    pub col: c_int,
    pub group: c_int,
}

#[cfg(feature = "host-pg")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum LeafKind {
    RootCol = 0,
    Group = 1,
    ChildCol = 2,
    MapKey = 3,
    Present = 4,
}
