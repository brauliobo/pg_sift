use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
pub use sift_f2_derived::pdl_consts::*;
/* ---- PG & Sift constants (prefixed to avoid no-sift-abi-redecl collisions) ---- */
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/* ---- ABI mirrors of Sift structs specific to pdl_pg ---- */
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPdlDerivedOptions {
    pub maint: [u8; 16],
    pub delay: c_int,
    pub threshold: c_int,
    pub scale: f64,
    pub base: c_int,
    pub populate: c_int,
    pub refresh: c_int,
    pub _pad: u32,
}
const _: () = assert!(size_of::<CPdlDerivedOptions>() == 48);
const _: () = assert!(offset_of!(CPdlDerivedOptions, base) == 32);
const _: () = assert!(offset_of!(CPdlDerivedOptions, refresh) == 40);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPdlPreaggIndexOptions {
    pub common: CPdlDerivedOptions,
    pub measures: c_int,
    pub sketches: c_int,
    pub unnest: c_int,
    pub dims: c_int,
    pub list_lookup: c_int,
    pub element_enum: c_int,
    pub grouping_sets: c_int,
    pub granularity: c_int,
}
const _: () = assert!(size_of::<CPdlPreaggIndexOptions>() == 80);
const _: () = assert!(offset_of!(CPdlPreaggIndexOptions, list_lookup) == 64);
const _: () = assert!(offset_of!(CPdlPreaggIndexOptions, granularity) == 76);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPdlRefreshPolicy {
    pub dirty: u64,
    pub trigger: f64,
    pub delay_ms: c_int,
    pub _pad0: u32,
    pub flags: u8,
    pub _pad1: [u8; 7],
}
const _: () = assert!(size_of::<CPdlRefreshPolicy>() == 32);
const _: () = assert!(offset_of!(CPdlRefreshPolicy, flags) == 24);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPdlMetaPeek {
    pub status: c_int,
    pub major: u16,
    pub minor: u16,
    pub flags: u32,
    pub magic: u32,
    pub used: u32,
}
const _: () = assert!(size_of::<CPdlMetaPeek>() == 20);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPdlJournalIdentity {
    pub status: c_int,
    pub _pad0: u32,
    pub unique_oid: u32,
    pub bound_attnum: i16,
    pub _pad1: u16,
}
const _: () = assert!(size_of::<CPdlJournalIdentity>() == 16);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPdlDependEdge {
    pub rel: u32,
    pub rel_subid: i32,
    pub subid: i32,
    pub deptype: u8,
    pub _pad: [u8; 3],
}
const _: () = assert!(size_of::<CPdlDependEdge>() == 16);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPdlListLookupResolved {
    pub heap: [*mut c_void; 2],
    pub journal: [*mut c_void; 2],
    pub unique: u32,
    pub entity_pk: i16,
    pub entity_attr: i16,
    pub lk_attr: i16,
    pub key: [i16; 2],
    pub out: [i16; 2],
    pub _pad0: u16,
    pub fk: c_int,
    pub group: c_int,
    pub raw: [c_int; 2],
    pub bypass: c_int,
    pub qual: *mut sift_abi::PgList,
    pub where_columns: *mut c_void,
    pub where_value_atts: *mut sift_abi::PgBitmapset,
    pub where_str: *const c_char,
}
const _: () = assert!(size_of::<CPdlListLookupResolved>() == 104);
const _: () = assert!(offset_of!(CPdlListLookupResolved, unique) == 32);
const _: () = assert!(offset_of!(CPdlListLookupResolved, fk) == 52);
const _: () = assert!(offset_of!(CPdlListLookupResolved, qual) == 72);
const _: () = assert!(offset_of!(CPdlListLookupResolved, where_str) == 96);
impl Default for CPdlListLookupResolved {
    fn default() -> Self {
        Self {
            heap: [ptr::null_mut(); 2],
            journal: [ptr::null_mut(); 2],
            unique: 0,
            entity_pk: 0,
            entity_attr: 0,
            lk_attr: 0,
            key: [0; 2],
            out: [0; 2],
            _pad0: 0,
            fk: 0,
            group: 0,
            raw: [0; 2],
            bypass: 0,
            qual: ptr::null_mut(),
            where_columns: ptr::null_mut(),
            where_value_atts: ptr::null_mut(),
            where_str: ptr::null(),
        }
    }
}
pub use sift_pg_f2_storage::host::CPdlLookupKey;
const _: () = assert!(size_of::<CPdlLookupKey>() == 40);
pub use sift_pg_f2_storage::host::CPdlLookupEntry;
const _: () = assert!(size_of::<CPdlLookupEntry>() == 80);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPdlPathMeasure {
    pub name: *const c_char,
    pub func: c_int,
    pub fact: bool,
    pub _pad: [u8; 3],
}
const _: () = assert!(size_of::<CPdlPathMeasure>() == 16);
impl Default for CPdlPathMeasure {
    fn default() -> Self {
        Self {
            name: ptr::null(),
            func: 0,
            fact: false,
            _pad: [0; 3],
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPdlPathSpec {
    pub unnest: *const c_char,
    pub dims: *const *const c_char,
    pub ndims: c_int,
    pub _pad0: u32,
    pub measures: *const CPdlPathMeasure,
    pub nmeasures: c_int,
    pub _pad1: u32,
    pub bucket: *const c_char,
    pub element_enum: *const c_char,
    pub cuts: [f64; 2],
    pub per_fact: bool,
    pub _pad2: [u8; 7],
    pub list_lookup: *const c_void,
}
const _: () = assert!(size_of::<CPdlPathSpec>() == 88);
impl Default for CPdlPathSpec {
    fn default() -> Self {
        Self {
            unnest: ptr::null(),
            dims: ptr::null(),
            ndims: 0,
            _pad0: 0,
            measures: ptr::null(),
            nmeasures: 0,
            _pad1: 0,
            bucket: ptr::null(),
            element_enum: ptr::null(),
            cuts: [0.0; 2],
            per_fact: false,
            _pad2: [0; 7],
            list_lookup: ptr::null(),
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPdlPaths {
    pub group: c_int,
    pub dim: [c_int; 16],
    pub _pad0: u32,
    pub measure: *mut c_int,
    pub bucket: c_int,
    pub enum_leaf: c_int,
    pub fk: c_int,
    pub raw: [c_int; 2],
    pub bypass: c_int,
}
sift_pg_base::from_zeros!(CPdlPaths);
const _: () = assert!(size_of::<CPdlPaths>() == 104);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPdlColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub col_type: u8,
    pub _pad0: [u8; 5],
    pub path: *const c_char,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub _pad1: [u8; 5],
    pub name: *const c_char,
}
const _: () = assert!(size_of::<CPdlColDef>() == 40);
const _: () = assert!(offset_of!(CPdlColDef, attno) == 8);
const _: () = assert!(offset_of!(CPdlColDef, path) == 16);
const _: () = assert!(offset_of!(CPdlColDef, lanes) == 25);
const _: () = assert!(offset_of!(CPdlColDef, lane) == 26);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPdlDerivedListHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub entity_relid: u32,
    pub entity_jrnl_oid: u32,
    pub entity_rel_loc: [u32; 3],
    pub entity_jrnl_loc: [u32; 3],
    pub entity_stamp: crate::f2::preagg::derived::abi::SiftConnStamp,
    pub lookup_relid: u32,
    pub lookup_jrnl_oid: u32,
    pub lookup_rel_loc: [u32; 3],
    pub lookup_jrnl_loc: [u32; 3],
    pub lookup_stamp: crate::f2::preagg::derived::abi::SiftConnStamp,
    pub fk_leaf: i16,
    pub list_group1: i16,
    pub bypass_leaf: i16,
    pub n_out: u16,
    pub raw_key_leaf: [i16; 2],
    pub out_attnum: [i16; 2],
    pub entity_pk_attnum: i16,
    pub entity_attr_attnum: i16,
    pub lk_attr_attnum: i16,
    pub lk_key_attnum: [i16; 2],
    pub _pad0: u16,
    pub where_str_off: u32,
    pub where_str_len: u32,
    pub dict_off: [u32; 2],
    pub dict_len: [u32; 2],
    pub preagg_off: u32,
    pub preagg_len: u32,
    pub _pad1: u32,
}
sift_pg_base::from_zeros!(CPdlDerivedListHdr);
const _: () = assert!(size_of::<CPdlDerivedListHdr>() == 168);
const _: () = assert!(offset_of!(CPdlDerivedListHdr, fk_leaf) == 104);
const _: () = assert!(offset_of!(CPdlDerivedListHdr, where_str_len) == 136);
const _: () = assert!(offset_of!(CPdlDerivedListHdr, preagg_off) == 156);
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
#[inline]
pub(crate) fn sift_derived_meta_has_dir_rs(compat_flags: u64) -> bool {
    (compat_flags & ((1u64 << 17) | (1u64 << 30) | (1u64 << 59))) != 0
}
#[inline]
pub(crate) fn sift_preagg_trunc_stride_rs(kind: i32) -> i64 {
    use crate::f2::consts::STRIDES;
    if (5..=18).contains(&kind) {
        STRIDES[((kind - 5) as usize) % 7]
    } else {
        0
    }
}
