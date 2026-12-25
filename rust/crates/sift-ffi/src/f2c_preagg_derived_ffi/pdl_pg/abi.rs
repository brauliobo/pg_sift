//! PG constants and C-ABI struct mirrors for `pdl_pg`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

/* ---- PG & Sift constants (prefixed to avoid no-sift-abi-redecl collisions) ---- */
pub(crate) const PDL_ERR_FEATURE_NOT_SUPPORTED: u64 = 1088;
pub(crate) const PDL_ERR_INVALID_PARAM: u64 = 50_856_066;
pub(crate) const PDL_ERR_INVALID_OBJ_DEF: u64 = 117_833_860;
pub(crate) const PDL_ERR_OBJ_NOT_IN_STATE: u64 = 325;
pub(crate) const PDL_ERR_PROGRAM_LIMIT: u64 = 261;
pub(crate) const PDL_ERR_WRONG_OBJ_TYPE: u64 = 151_027_844;
pub(crate) const PDL_ERR_SYNTAX: u64 = 16_801_924;
pub(crate) const PDL_ERR_LOCK_NOT_AVAIL: u64 = 50_463_045;
pub(crate) const PDL_ERR_DEP_OBJECTS: u64 = 16_909_442;
pub(crate) const PDL_ERR_UNDEF_COL: u64 = 50_360_452;
pub(crate) const PDL_ERR_DATATYPE_MISMATCH: u64 = 67_141_764;
pub(crate) const PDL_ERR_AMBIGUOUS_COL: u64 = 33_583_236;
pub(crate) const PDL_ERR_UNDEF_OBJ: u64 = 67_137_668;
pub(crate) const PDL_ERR_RAISE_EXC: i32 = 16_777_248;
pub(crate) const PDL_ERR_CAT_SYNTAX: i32 = 132;
pub(crate) const PDL_ERR_CAT_DATA: i32 = 130;
pub(crate) const PDL_ERR_CAT_FEAT: i32 = 1088;
pub(crate) const PDL_ERR_CAT_SCHEMA: i32 = 1411;
pub(crate) const PDL_ERR_CAT_CATALOG: i32 = 1283;

pub(crate) const PDL_ELEVEL_ERROR: i64 = 21;
pub(crate) const PDL_ELEVEL_WARNING: i64 = 19;
pub(crate) const PDL_ELEVEL_NOTICE: i64 = 18;

pub(crate) const PDL_NO_LOCK: u64 = 0;
pub(crate) const PDL_ACCESS_SHARE_LOCK: u64 = 1;
pub(crate) const PDL_ROW_EXCL_LOCK: u64 = 3;
pub(crate) const PDL_SHARE_UPDATE_EXCL_LOCK: u64 = 4;
pub(crate) const PDL_SHARE_LOCK: u64 = 5;

pub(crate) const PDL_RELKIND_RELATION: u64 = b'r' as u64;
pub(crate) const PDL_RELKIND_INDEX: u64 = b'i' as u64;
pub(crate) const PDL_RELKIND_PART_INDEX: u64 = b'I' as u64;
pub(crate) const PDL_RELPERSISTENCE_TEMP: u64 = b't' as u64;
pub(crate) const PDL_FIRST_LOW_ATTNO: i32 = -7;

pub(crate) const PDL_AM_PROJ: i32 = 5;
pub(crate) const PDL_AM_PREAGG: i32 = 6;
pub(crate) const PDL_AM_SCOPE: i32 = 7;

pub(crate) const PDL_DERIVED_ASYNC: i32 = 1;
pub(crate) const PDL_DERIVED_VACUUM: i32 = 2;
pub(crate) const PDL_DERIVED_MANUAL: i32 = 3;
pub(crate) const PDL_SKIP_VACUUM: u64 = 1;
pub(crate) const PDL_F21_DERIVED_INDEX: u64 = 65_536;
pub(crate) const PDL_PROJ_PART_ID: u32 = 1;
pub(crate) const PDL_FMT2_MAJOR: u16 = 2;
pub(crate) const PDL_META_QUARANTINED: u32 = 262_144;
pub(crate) const PDL_FMT_KNOWN: i32 = 1;
pub(crate) const PDL_DTRIG_BASE_DV: u32 = 1;
pub(crate) const PDL_DTRIG_BASE_L0: u32 = 2;
pub(crate) const PDL_DTRIG_LOOKUP_JOURNAL: u32 = 3;
pub(crate) const PDL_REFRESH_BUILDING_FAST: u8 = 1;
pub(crate) const PDL_REFRESH_BUILDING_SCOPE: u8 = 2;

pub(crate) const PDL_PREAGG_PART: i32 = 0;
pub(crate) const PDL_PREAGG_GRANULE: i32 = 1;
pub(crate) const PDL_PREAGG_GLOBAL: i32 = 2;

pub(crate) const PDL_MSTEP_DONE: i32 = 0;
pub(crate) const PDL_MSTEP_BUSY: i32 = 2;
pub(crate) const PDL_MSTEP_GONE: i32 = 5;

pub(crate) const PDL_DERIVED_BUILDING: u8 = 1;
pub(crate) const PDL_DERIVED_READY: u8 = 2;
pub(crate) const PDL_DERIVED_DETACHED: u8 = 3;
pub(crate) const PDL_DERIVED_STALE: u8 = 4;
pub(crate) const PDL_DERIVED_PART_1TO1: u8 = 1;
pub(crate) const PDL_DERIVED_GRANULE_LINKS: u8 = 3;

pub(crate) const PDL_AGG_REFUSE_UNLINKED: u64 = 16;
pub(crate) const PDL_AGG_REFUSE_DETACHED: u64 = 17;
pub(crate) const PDL_AGG_REFUSE_STALE: u64 = 18;

pub(crate) const PDL_BASE_L0_PUBLISHED: i32 = 2;
pub(crate) const PDL_BASE_COMPRESSED: i32 = 4;
pub(crate) const PDL_BASE_REBUILT: i32 = 8;

pub(crate) const PDL_LOOKUP_OK: i32 = 0;
pub(crate) const PDL_LOOKUP_BUSY: i32 = 1;
pub(crate) const PDL_LOOKUP_BIND: i32 = 2;
pub(crate) const PDL_LOOKUP_PREDICATE: i32 = 3;
pub(crate) const PDL_LOOKUP_JOURNAL: i32 = 4;
pub(crate) const PDL_LOOKUP_SNAPSHOT: i32 = 5;
pub(crate) const PDL_LOOKUP_PROBE: i32 = 6;
pub(crate) const PDL_LOOKUP_CACHE: i32 = 7;

pub(crate) const PDL_HEAP_TABLE_AM_OID: u64 = 2;
pub(crate) const PDL_PG_CATALOG_NS: u64 = 11;
pub(crate) const PDL_ANUM_INDPRS: i64 = 20;
pub(crate) const PDL_ANUM_INDPRED: i64 = 21;
pub(crate) const PDL_F_INT2EQ: u32 = 63;
pub(crate) const PDL_F_INT4EQ: u32 = 65;
pub(crate) const PDL_F_INT8EQ: u32 = 467;
pub(crate) const PDL_F_TEXTEQ: u32 = 67;
pub(crate) const PDL_BTORDER_PROC: i64 = 1;
pub(crate) const PDL_BTEQUAL_STRAT: i64 = 3;
pub(crate) const PDL_SK_SEARCHARRAY: i64 = 0x0020;
pub(crate) const PDL_SUBXACT_ROLLBACK: u64 = 1;
pub(crate) const PDL_DEPENDENCY_NORMAL: u8 = b'n';

pub(crate) const PDL_BOOLOID: u32 = 16;
pub(crate) const PDL_INT8OID: u32 = 20;
pub(crate) const PDL_INT2OID: u32 = 21;
pub(crate) const PDL_INT4OID: u32 = 23;
pub(crate) const PDL_TEXTOID: u32 = 25;
pub(crate) const PDL_VARCHAROID: u32 = 1043;
pub(crate) const PDL_DATEOID: u32 = 1082;
pub(crate) const PDL_REGCLASSOID: u32 = 2205;

pub(crate) const PDL_JID_OK: i32 = 0;
pub(crate) const PDL_JID_AMBIGUOUS: i32 = 3;
pub(crate) const PDL_JID_CONFLICT: i32 = 4;
pub(crate) const PDL_CONN_OK: u64 = 0;
pub(crate) const PDL_CONN_TRIMMED: u64 = 4;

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
    pub qual: *mut c_void,
    pub where_columns: *mut c_void,
    pub where_value_atts: *mut c_void,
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

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPdlLookupKey {
    pub p: [*const c_char; 3],
    pub len: [u32; 3],
    pub _pad: u32,
}
const _: () = assert!(size_of::<CPdlLookupKey>() == 40);

impl Default for CPdlLookupKey {
    fn default() -> Self {
        Self {
            p: [ptr::null(); 3],
            len: [0; 3],
            _pad: 0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPdlLookupEntry {
    pub key: CPdlLookupKey,
    pub charge: usize,
    pub out: [*const c_void; 2],
    pub dict_code: [u32; 2],
    pub dict_gen: u32,
    pub found: bool,
    pub invalid: bool,
    pub _pad: [u8; 2],
}
const _: () = assert!(size_of::<CPdlLookupEntry>() == 80);

impl Default for CPdlLookupEntry {
    fn default() -> Self {
        Self {
            key: CPdlLookupKey::default(),
            charge: 0,
            out: [ptr::null(); 2],
            dict_code: [0; 2],
            dict_gen: 0,
            found: false,
            invalid: false,
            _pad: [0; 2],
        }
    }
}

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
    pub entity_stamp: crate::f2c_preagg_derived_ffi::derived_abi::SiftConnStamp,
    pub lookup_relid: u32,
    pub lookup_jrnl_oid: u32,
    pub lookup_rel_loc: [u32; 3],
    pub lookup_jrnl_loc: [u32; 3],
    pub lookup_stamp: crate::f2c_preagg_derived_ffi::derived_abi::SiftConnStamp,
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
const _: () = assert!(size_of::<CPdlDerivedListHdr>() == 168);
const _: () = assert!(offset_of!(CPdlDerivedListHdr, fk_leaf) == 104);
const _: () = assert!(offset_of!(CPdlDerivedListHdr, where_str_len) == 136);
const _: () = assert!(offset_of!(CPdlDerivedListHdr, preagg_off) == 156);

#[inline]
pub(crate) fn sift_derived_meta_has_dir_rs(compat_flags: u64) -> bool {
    (compat_flags & ((1u64 << 17) | (1u64 << 30) | (1u64 << 59))) != 0
}

#[inline]
pub(crate) fn sift_preagg_trunc_stride_rs(kind: i32) -> i64 {
    const STRIDES: [i64; 7] = [86_400_000_000, -1, 60_000_000, 3_600_000_000, -2, -3, -4];
    if (5..=18).contains(&kind) {
        STRIDES[((kind - 5) as usize) % 7]
    } else {
        0
    }
}

