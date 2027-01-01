use core::ffi::{c_char, c_int, c_void};
use sift_abi::HostMemCtx;
pub use sift_pg_base::abi::shared_types::CCacheKind;
use sift_pg_core::sys::root::col::abi::SiftColDef;
/// Output clustering summary (`src/col/ffi.h` `SiftLeafClust`).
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
pub use sift_col_api::types_sys_wire_types::{LeafKind, SiftNameKind, SlotData};
#[derive(Default, Debug)]
pub struct SpecColInfo {
    pub name: *const c_char,
    pub shred_type: c_int,
    pub group: c_int,
}
#[derive(Default, Debug)]
pub struct SpecGroupInfo {
    pub name: *const c_char,
    pub kind: c_int,
    pub ncols: c_int,
    pub cols: *const c_int,
}
/// Name change event (`src/col/ffi.h` `SiftNameChange`).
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
pub use sift_pg_base::abi::consts::EXCLUSIVE_LOCK;
pub const HOST_ROW_EXCLUSIVE_LOCK: i64 = sift_pg_base::abi::consts::ROW_EXCLUSIVE_LOCK as i64;
pub use HOST_ROW_EXCLUSIVE_LOCK as ROW_EXCLUSIVE_LOCK;
pub const HOST_FORMAT_MAJOR: u32 = sift_pg_base::abi::consts::SIFT_FORMAT_MAJOR as u32;
pub use HOST_FORMAT_MAJOR as SIFT_FORMAT_MAJOR;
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
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ShredLeaf {
    pub def: SiftColDef,
    pub kind: LeafKind,
    pub col: c_int,
    pub group: c_int,
}
impl SiftColShredAdapter {
    /// The attributes of the relation, after an unused entry 0.
    pub fn attrs(&self) -> &[ShredAttr] {
        // SAFETY: the adapter is made with `natts + 1` entries, which live as long as it does.
        unsafe { sift_pg_base::guard::opt_slice(self.attr, self.natts.max(0) as usize + 1) }
    }

    pub fn attrs_mut(&mut self) -> &mut [ShredAttr] {
        // SAFETY: as in `attrs`, and the adapter is borrowed for writing.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.attr, self.natts.max(0) as usize + 1) }
    }
}
impl ShredAttr {
    pub fn leaves(&self) -> &[ShredLeaf] {
        // SAFETY: the first `n` leaves were added one by one.
        unsafe { sift_pg_base::guard::opt_slice(self.leaf, self.n.max(0) as usize) }
    }

    /// The name of an attribute that can be shredded.
    pub fn name(&self) -> Option<&core::ffi::CStr> {
        // SAFETY: null, or a string that the adapter copied.
        (!self.name.is_null()).then(|| unsafe { core::ffi::CStr::from_ptr(self.name) })
    }
}
