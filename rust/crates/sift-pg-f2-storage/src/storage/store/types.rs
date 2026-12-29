use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::structs::CSiftF2PartPin;
use crate::f2::storage::build::scan::types::{CScanBatchView, CSiftF2GranOffer};
use crate::f2::storage::col_delta::run_pg_out;
use crate::f2::storage::common::err_from_buf;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::sync::atomic::AtomicU32;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::handles::{
    FormDataPgAttribute, ScanKeyData, SiftColSchema, SiftF2Store, SiftPartTailView,
    SiftPartitionEntry,
};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub(crate) const PG_RELKIND_INDEX: u64 = b'i' as u64;
pub(crate) const PG_FLOAT4OID: u32 = 700;
pub(crate) const PG_FLOAT8OID: u32 = 701;
pub(crate) use crate::f2::consts::PG_INVALID_BLOCK;
pub use sift_abi::pg::JSONBOID as PG_JSONBOID;
pub use sift_abi::pg::NUMERICOID as PG_NUMERICOID;
pub(crate) const PG_USECS_PER_DAY: i64 = 86_400_000_000;
pub use crate::f2::consts::SIFT_F2_HOST_TABLE;
pub use crate::f2::storage::abi::consts::{
    SIFT_COL_TID_IDX, SIFT_F2_HOST_INDEX, SIFT_POINT_ROWS_MAX, SIFT_SEL_SLACK,
};
pub use crate::f2::storage::abi::{
    SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_DICT_KIND_STR, SIFT_KEY_PLAN_EMPTY,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_TAIL_BACKED,
};
pub use sift_abi::agg::{
    SAGG_AVG, SAGG_BOOL_AND, SAGG_BOOL_OR, SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT,
    SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_SUM, SIFT_CELL_F8,
    SIFT_CELL_INT, SIFT_CELL_STR,
};
pub(crate) use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_IIN, SIFT_COL_CMP_IN, SIFT_COL_CMP_PREFIX, SIFT_COLK_GROUP,
    SIFT_COLS_INT, SIFT_COLT_DATE, SIFT_COLT_TEXT, SIFT_COLTAG_WIDE_BLOB,
};
pub use sift_abi::format::{
    SIFT_DV_MASK_WORDS, SIFT_GRANULE_ROWS, SIFT_PART_EXT_PREAGG, SIFT_PART_FLAG_HAS_TIME0,
    SIFT_PART_FLAG_HAS_TIME1, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, SIFT_PDIM_DICT32,
    SIFT_PDIM_INT64, SIFT_PDIM_NULLFLAG,
};
pub(crate) const SIFT_SEC_VARIANT_EXC: c_int = 273;
pub use crate::abi::SIFT_CDCOL_IS_NULL;
pub(crate) use crate::abi::consts::SIFT_GDESC_ALL_FROZEN;
pub use crate::f2::storage::abi::consts::SIFT_CDCOL_HAS_TAG;
pub(crate) use crate::f2::storage::abi::consts::{SIFT_DICT_KIND_FSST, SIFT_PART_F21_DYN_JSONB};
pub(crate) const SIFT_DYN_Z_HAS_FLOAT: u16 = 2;
pub use crate::f2::consts::{SIFT_GVIS_PER_ROW, SIFT_GVIS_SETTLED};
pub use crate::f2::storage::abi::consts::{
    SIFT_PMEAS_F4, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS,
    SIFT_SKIP_ALL_MATCH, SIFT_SKIP_PRUNE,
};
pub(crate) use crate::f2::storage::abi::consts::{SIFT_TIDPROBE_NO, SIFT_VIS_PART_CLEAN};
pub(crate) const SIFT_SSYN_HAS_SUMMARY: u32 = 1;
pub(crate) const SIFT_SSYN_CLUSTERED: u32 = 512;
pub use crate::f2::consts::SIFT_DERIVED_READY;
pub(crate) const SIFT_BIND_EXT_OP: u32 = 2;
pub(crate) const SIFT_BIND_CF_STR: u32 = 4;
pub(crate) const SIFT_BIND_UNDECIDED: u32 = 8;
pub(crate) const SIFT_BIND_FSST_OP: u32 = 16;
pub(crate) const SIFT_PRED_SET_BYTES: usize = 88;
pub(crate) const SIFT_TID_INDEX_ENTRY_BYTES: usize = 24;
pub(crate) const SIFT_ERRCTX_BYTES: usize = 200;
pub(crate) const SIFT_COL_PRUNE_BYTES: usize = 104;
pub(crate) const JOIN_INNER_EQUI: u8 = sift_pg_base::abi::consts::SAGG_J_INNER_EQUI as u8;
pub const JOIN_SEMI_EQUI: u8 = sift_pg_base::abi::consts_shared::SAGG_J_SEMI_EQUI as u8;
pub use crate::f2::consts::SAGG_J_RANGE_SMALL;
pub(crate) const SOURCE_ATTRIBUTE: u8 = sift_pg_base::abi::consts::SAGG_SRC_ATTR as u8;
pub const SOURCE_ELEMENT: u8 = 2;
pub(crate) const JPATH_MASK_WORDS: usize = 8;
pub(crate) const JPATH_MAX_LEAF: usize = JPATH_MASK_WORDS * 64;
pub(crate) const JPATH_CACHE_SLOTS: usize = 64;
pub use sift_pg_table::types::CPlanSnapshot;
/// Mirror of `CStoreAttField` (`f2_store_pg.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStoreAttField {
    pub atttypid: u32,
    pub atttypmod: i32,
    pub attcollation: u32,
    pub attisdropped: bool,
    pub attgenerated: u8,
    pub pad: u16,
    pub name: *const c_char,
}
impl Default for CStoreAttField {
    fn default() -> Self {
        Self {
            atttypid: 0,
            atttypmod: 0,
            attcollation: 0,
            attisdropped: false,
            attgenerated: 0,
            pad: 0,
            name: core::ptr::null(),
        }
    }
}
/// Mirror of `CStoreAttrPackInfo` (`f2_store_pg.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStoreAttrPackInfo {
    pub atttypid: u32,
    pub attlen: i16,
    pub attbyval: bool,
    pub is_num64: bool,
    pub is_bare_bytes: bool,
    pub scale: u8,
    pub pad: [u8; 2],
}
/// Mirror of `struct SiftF2Packer` (`store.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2Packer {
    pub kind: c_int,
    pub scale: u8,
    pub _pad0: u8,
    pub len: i16,
    pub attr: c_int,
    pub leaf: c_int,
}
/// Mirror of `CQualInfo` (`f2_store_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CQualInfo {
    pub attno: i16,
    pub is_nulltest: bool,
    pub argisrow: bool,
    pub vartype: u32,
}
/// Mirror of `CSpecColInfo` (`f2_store_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSpecColInfo {
    pub attno: i16,
    pub jleaf: i16,
    pub src: u8,
    pub slot: u8,
    pub kind: u8,
    pub pad: u8,
    pub typid: u32,
    pub has_bin: bool,
    pub date_source: bool,
    pub pad2: [u8; 6],
    pub stride_us: i64,
    pub origin: i64,
}
/// Mirror of `CSpecPreaggInfo` (`f2_store_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSpecPreaggInfo {
    pub relid: u32,
    pub is_table: bool,
    pub has_ext: bool,
    pub unnest: bool,
    pub has_resid: bool,
    pub elem_fn: u8,
    pub count_only_base: bool,
    pub has_route: bool,
    pub route_has_keys: bool,
    pub route_summary_oid: u32,
    pub route_share: f64,
    pub derived_list_preagg: u32,
    pub derived_preagg: u32,
    pub prune_share_ppm: i32,
    pub nparts: i32,
    pub has_vqual: bool,
    pub tid_range: bool,
    pub has_scope_weights: bool,
    pub rows: bool,
    pub lock_k: i32,
    pub affine: bool,
    pub pad: [u8; 3],
    pub key_runs: i32,
    pub key_share: f64,
    pub ndims: i32,
    pub elem_ncols: i32,
    pub nkeys: i32,
    pub nfcols: i32,
    pub naggs: i32,
    pub dim_mode: [u8; 16],
    pub dim_ok: [u8; 16],
    pub dim_fatt: [i16; 16],
    pub elem_col_leaf: [i32; 16],
    pub elem_col_type: [u32; 16],
    pub keys: [CSpecColInfo; SIFT_PREAGG_MAX_DIMS],
    pub fcols: [CSpecColInfo; SIFT_PREAGG_MAX_DIMS],
    pub aggs: [CSpecColInfo; SIFT_PREAGG_MAX_MEAS],
}
sift_pg_base::from_zeros!(CSpecPreaggInfo);
/// Mirror of `SiftCell` (56 bytes).
pub use crate::abi::sift_types::CSiftCell;
const _: () = assert!(size_of::<CSiftCell>() == 56);
pub use sift_pg_table::leaf::ddl::CSiftPartColIdentity;
const _: () = assert!(size_of::<CSiftPartColIdentity>() == 8);
pub use super::types_scan::*;
pub use crate::host::CSiftPreaggPart;
const _: () = assert!(size_of::<CSiftPreaggPart>() == 13512);
const _: () = assert!(offset_of!(CSiftPreaggPart, ncubes) == 14);
const _: () = assert!(offset_of!(CSiftPreaggPart, ngranules) == 16);
const _: () = assert!(offset_of!(CSiftPreaggPart, cube) == 40);
/// Mirror of `SiftScopeSpan` (24 bytes).
pub use crate::host::CSiftScopeSpan;
const _: () = assert!(size_of::<CSiftScopeSpan>() == 24);
/// Mirror of `SiftScopeMembers` (24 bytes).
pub use crate::host::CScopeMemberArrays;
const _: () = assert!(size_of::<CScopeMemberArrays>() == 24);
/// Mirror of `SiftScopePlanSynopsisKey` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopePlanSynopsisKey {
    pub key: i64,
    pub row_count: u64,
    pub granule_count: u32,
    pub _pad: u32,
}
const _: () = assert!(size_of::<CSiftScopePlanSynopsisKey>() == 24);
/// Mirror of `SiftScopePlanSynopsis` (2032 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopePlanSynopsis {
    pub _pad0: [u8; 8],
    pub flags: u32,
    pub _pad1: [u8; 36],
    pub derived_state: u8,
    pub _pad1b: [u8; 31],
    pub summary_gen: u64,
    pub _pad2: [u8; 16],
    pub total_granules: u64,
    pub _pad3: [u8; 8],
    pub median_key_rows: u64,
    pub _rest: [u8; 1904],
}
sift_pg_base::from_zeros!(CSiftScopePlanSynopsis);
const _: () = assert!(size_of::<CSiftScopePlanSynopsis>() == 2032);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, flags) == 8);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, derived_state) == 48);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, summary_gen) == 80);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, total_granules) == 104);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, median_key_rows) == 120);
/// Mirror of `SiftScopeL2Root` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeL2Root {
    pub key: i64,
    pub row_count: u64,
    pub _rest: [u8; 88],
}
sift_pg_base::from_zeros!(CSiftScopeL2Root);
const _: () = assert!(size_of::<CSiftScopeL2Root>() == 104);
/// Mirror of `SiftScopeRouter` (40 bytes: `SiftScopeReadMask` at 0..24 + tail).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeRouter {
    pub n: u32,
    pub _pad0: u32,
    pub want: *const u64,
    pub kept: u64,
    pub _rest: [u8; 16],
}
const _: () = assert!(size_of::<CSiftScopeRouter>() == 40);
const _: () = assert!(offset_of!(CSiftScopeRouter, kept) == 16);
/// Mirror of `JpathKey` for shared and local JSONB path coverage caches.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct JpathKey {
    pub locator: CRelFileLocator,
    pub _pad0: u32,
    pub manifest_version: u64,
    pub total_rows: u64,
    pub total_bytes: u64,
    pub first_part_gen: u64,
    pub limit_bits: u64,
    pub l0_hash: u64,
    pub mask: [u64; JPATH_MASK_WORDS],
    pub first_header_blk: u32,
    pub snap_xmin: u32,
    pub snap_xmax: u32,
    pub snap_curcid: u32,
    pub schema_hash: u32,
    pub npartitions: u32,
    pub total_parts: u32,
    pub is_table: bool,
    pub has_limit: bool,
    pub has_l0: bool,
    pub _pad1: u8,
    pub strict_leaf1: u16,
    pub _pad2: u16,
}
impl Default for JpathKey {
    fn default() -> Self {
        Self {
            locator: CRelFileLocator::default(),
            _pad0: 0,
            manifest_version: 0,
            total_rows: 0,
            total_bytes: 0,
            first_part_gen: 0,
            limit_bits: 0,
            l0_hash: 0,
            mask: [0; JPATH_MASK_WORDS],
            first_header_blk: 0,
            snap_xmin: 0,
            snap_xmax: 0,
            snap_curcid: 0,
            schema_hash: 0,
            npartitions: 0,
            total_parts: 0,
            is_table: false,
            has_limit: false,
            has_l0: false,
            _pad1: 0,
            strict_leaf1: 0,
            _pad2: 0,
        }
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct JpathShmSlot {
    pub seq: AtomicU32,
    pub covered: bool,
    pub _pad: [u8; 3],
    pub key: JpathKey,
}
#[repr(C)]
#[derive(Debug)]
pub struct JpathShm {
    pub next_victim: AtomicU32,
    pub _pad: u32,
    pub slots: [JpathShmSlot; JPATH_CACHE_SLOTS],
}
sift_pg_base::pg_extern! {
    pub(crate) fn sift_store_schema(rel: *mut HostRel) -> *mut SiftColSchema;
    #[link_name = "RecoveryInProgress"]
    pub(crate) fn sift_store_recovery() -> bool;
    pub(crate) fn sift_store_indexes(rel: *mut HostRel, count: *mut c_int) -> *mut u32;
    pub(crate) fn sift_store_index_keys(rel: *mut HostRel, pk: *mut u32, repl: *mut u32);
    pub(crate) fn sift_store_build(rel: *mut HostRel) -> *mut SiftF2Store;
    pub(crate) fn sift_store_invalidate(oid: u32);
    pub(crate) fn sift_store_register();
    pub(crate) fn sift_store_pack(kind: c_int, scale: u8, len: i16, value: u64, cx: *mut sift_abi::HostMemCtx, spill: bool, cell: *mut sift_pg_base::abi::CSiftCell);
    pub(crate) fn sift_store_attr_pack(rel: *mut HostRel, input: *mut FormDataPgAttribute, pos: c_int, pi: *mut sift_abi::handles::CStoreAttrPackInfo);
    pub(crate) fn sift_store_row(rel: *mut HostRel, store: *mut sift_pg_table::types::CSiftF2Store, cx: *mut sift_abi::HostMemCtx, tid: *const sift_abi::ffi::CItemPointerData, values: *const u64, nulls: *const bool, cells: *mut sift_pg_base::abi::CSiftCell, elem: *mut sift_pg_base::abi::CSiftCell, key: *mut u8);
    pub(crate) fn sift_store_shred(st: *mut SiftF2Store, cx: *mut sift_abi::HostMemCtx, values: *mut u64, nulls: *mut bool, cells: *mut sift_pg_base::abi::CSiftCell, elem: *mut sift_pg_base::abi::CSiftCell);
    pub(crate) fn sift_store_att_bloom(rel: *mut HostRel, entry: *mut SiftPartitionEntry, tail: *mut SiftPartTailView, part: *mut sift_pg_col::host::types::CSiftPart, version: u64, bloom: u64) -> u64;
    pub(crate) fn sift_store_index_att(rel: *mut HostRel, att: c_int) -> c_int;
    pub(crate) fn sift_store_scoped(rel: *mut HostRel) -> bool;
    pub(crate) fn sift_store_windows(rel: *mut HostRel, s: *mut SiftF2Store, quals: *mut ScanKeyData, att: c_int, nquals: c_int, leaf: u64, los: *mut i64, his: *mut i64, count: *mut u64) -> bool;
    pub(crate) fn sift_store_join_stats(owner: *mut sift_abi::HostRel, ord: c_int, pages: *mut f64, rows: *mut f64, via: *mut i64) -> bool;
    pub(crate) fn sift_store_count_scan(rel: *mut HostRel);
    pub(crate) fn sift_store_sort(list: *mut sift_abi::PgList);
    pub(crate) fn sift_store_wide(st: *mut SiftF2Store, rel: *mut HostRel, reference: *const c_char, cx: *mut sift_abi::HostMemCtx, attno: c_int, len: u64, size: *mut u64) -> *mut c_void;
    pub(crate) fn sift_store_numeric(value: i64, scale: c_int, size: *mut u64) -> *mut c_void;
    pub(crate) fn sift_store_numeric_exception(data: *const c_char, len: u64, cx: *mut sift_abi::HostMemCtx) -> *mut c_void;
}
pub(crate) unsafe fn sift_store_close_rel(rel: *mut HostRel, unlock: bool) {
    use sift_pg_base::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
    unsafe {
        sift_pg_base::pg::externs::relation_close(
            rel,
            if unlock { ACCESS_SHARE_LOCK } else { NO_LOCK },
        );
    }
}
pub(crate) unsafe fn sift_store_close_table(rel: *mut HostRel) {
    unsafe {
        sift_pg_base::pg::externs::table_close(rel, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK);
    }
}
#[inline]
pub(crate) unsafe fn sift_store_natts(rel: *mut HostRel) -> c_int {
    unsafe { sift_pg_base::sys::pg_tupdesc_natts(sift_pg_base::sys::pg_relation_desc(rel.cast())) }
}
#[inline]
pub(crate) unsafe fn sift_store_kind(rel: *mut HostRel) -> u64 {
    unsafe {
        u64::from(sift_pg_base::sys::pg_pg_class_relkind(
            sift_pg_base::sys::pg_relation_class(rel.cast()),
        ))
    }
}
#[inline]
pub(crate) unsafe fn sift_store_pages(rel: *mut HostRel) -> u64 {
    unsafe {
        sift_pg_base::sys::pg_pg_class_pages(sift_pg_base::sys::pg_relation_class(rel.cast()))
            as u64
    }
}
#[inline]
pub(crate) unsafe fn sift_store_local(rel: *mut HostRel) -> bool {
    unsafe {
        sift_pg_base::sys::pg_pg_class_persistence(sift_pg_base::sys::pg_relation_class(rel.cast()))
            == b't'
    }
}
#[inline]
pub(crate) unsafe fn sift_store_heap_oid(rel: *mut HostRel) -> u64 {
    unsafe {
        u64::from(sift_pg_base::sys::pg_pg_index_indrelid(
            sift_pg_base::sys::pg_relation_index(rel.cast()),
        ))
    }
}
#[inline]
pub(crate) unsafe fn sift_store_blocks(rel: *mut HostRel) -> u64 {
    unsafe {
        u64::from(sift_pg_base::pg::server::RelationGetNumberOfBlocksInFork(
            rel,
            sift_pg_base::sys::pg_layout().main_forknum,
        ))
    }
}
#[inline]
pub(crate) unsafe fn sift_store_invalidations() -> i64 {
    unsafe { sift_pg_base::pg::externs::SharedInvalidMessageCounter as i64 }
}
#[inline]
pub(crate) unsafe fn sift_store_command() -> i64 {
    unsafe { i64::from(sift_pg_base::pg::externs::GetCurrentCommandId(false)) }
}
#[inline]
pub(crate) unsafe fn sift_store_snapshot() -> *mut sift_abi::HostSnap {
    unsafe {
        if sift_pg_base::pg::server::ActiveSnapshotSet() {
            sift_pg_base::pg::server::GetActiveSnapshot()
        } else {
            core::ptr::null_mut()
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_store_locator(
    rel: *mut HostRel,
    loc: *mut sift_abi::ffi::CRelFileLocator,
) -> u32 {
    let layout = sift_pg_base::sys::pg_layout();
    let base = rel.cast::<u8>();
    unsafe {
        let rd = |off| base.byte_add(off).cast::<u32>().read_unaligned();
        (*loc).spc_oid = rd(layout.relation_spc);
        (*loc).db_oid = rd(layout.relation_db);
        (*loc).rel_number = rd(layout.relation_number);
        sift_pg_base::sys::pg_relation_id(rel.cast())
    }
}
pub(crate) unsafe fn sift_store_attributes(
    rel: *mut HostRel,
    fields: *mut sift_abi::handles::CStoreAttField,
) {
    let layout = sift_pg_base::sys::pg_layout();
    unsafe {
        let desc = sift_pg_base::sys::pg_relation_desc(rel.cast());
        let natts = sift_pg_base::sys::pg_tupdesc_natts(desc).max(0) as usize;
        let out = fields.cast::<CStoreAttField>();
        for i in 0..natts {
            let att = sift_pg_base::sys::pg_tupdesc_full_attr(desc, i);
            out.add(i).write(CStoreAttField {
                atttypid: sift_pg_base::sys::pg_att_type(att),
                atttypmod: sift_pg_base::sys::pg_att_typmod(att),
                attcollation: sift_pg_base::sys::pg_att_collation(att),
                attisdropped: sift_pg_base::sys::pg_att_isdropped(att),
                attgenerated: att.byte_add(layout.att_generated).cast::<u8>().read(),
                pad: 0,
                name: att.byte_add(layout.att_name).cast::<c_char>(),
            });
        }
    }
}
pub(crate) unsafe fn sift_store_bitmap(
    set: *mut sift_abi::PgBitmapset,
    dst: *mut c_int,
    limit: c_int,
    overflow: *mut bool,
) -> c_int {
    unsafe {
        let mut cnt = 0;
        let mut m = sift_pg_base::pg::externs::bms_next_member(set, -1);
        while m >= 0 {
            if m >= limit {
                *overflow = true;
            } else if !dst.is_null() {
                *dst.add(cnt as usize) = m;
                cnt += 1;
            } else {
                cnt += 1;
            }
            m = sift_pg_base::pg::externs::bms_next_member(set, m);
        }
        cnt
    }
}
pub(crate) unsafe fn sift_store_strings(
    list: *mut sift_abi::PgList,
    dst: *mut c_char,
    limit: c_int,
) -> c_int {
    unsafe {
        let mut k = 0;
        if !dst.is_null() {
            let out = dst.cast::<*const c_char>();
            for s in { sift_pg_base::pg::list_iter::<sift_pg_base::sys::String>(list) } {
                if k < limit {
                    *out.add(k as usize) = sift_pg_base::sys::pg_str_value(s);
                    k += 1;
                }
            }
        }
        sift_pg_base::pg::list_len(list) as c_int
    }
}
#[inline]
pub(crate) unsafe fn sift_store_mvcc(snap: *mut sift_abi::HostSnap) -> bool {
    let layout = sift_pg_base::sys::pg_layout();
    unsafe {
        snap.byte_add(layout.snap_type)
            .cast::<i32>()
            .read_unaligned()
            == layout.snapshot_mvcc
    }
}
pub(crate) unsafe fn sift_store_snapshot_bounds(
    xmin: *mut u64,
    xmax: *mut u64,
    cid: *mut u64,
) -> bool {
    unsafe {
        let sn = sift_store_snapshot();
        if sn.is_null() {
            return false;
        }
        let layout = sift_pg_base::sys::pg_layout();
        {
            let xcnt = sn.byte_add(layout.snap_xcnt).cast::<u32>().read_unaligned();
            let subxcnt = sn
                .byte_add(layout.snap_subxcnt)
                .cast::<i32>()
                .read_unaligned();
            if xcnt != 0 || subxcnt != 0 || !sift_store_mvcc(sn) {
                return false;
            }
            *xmin = u64::from(sift_pg_base::sys::pg_snap_xmin(sn.cast()));
            *xmax = u64::from(sift_pg_base::sys::pg_snap_xmax(sn.cast()));
            *cid = u64::from(sift_pg_base::sys::pg_snap_cid(sn.cast()));
            true
        }
    }
}
pub(crate) unsafe fn sift_store_quals(
    quals: *mut sift_abi::PgList,
    dst: *mut sift_abi::handles::CQualInfo,
    cap: c_int,
    count: *mut c_int,
) -> bool {
    unsafe {
        let layout = sift_pg_base::sys::pg_layout();
        let mut n = 0;
        let mut valid = true;
        let out = dst.cast::<CQualInfo>();
        for clause in { sift_pg_base::pg::list_iter::<sift_abi::PgNode>(quals) } {
            let vars = sift_pg_base::pg::server::pull_var_clause(clause, 0);
            let mut attno = 0i16;
            if vars.is_null() || n >= cap {
                valid = false;
                break;
            }
            for v in { sift_pg_base::pg::list_iter::<sift_pg_base::sys::Var>(vars) } {
                let a = sift_pg_base::sys::pg_var_attno(v);
                if attno == 0 {
                    attno = a;
                } else if attno != a {
                    valid = false;
                }
            }
            if !valid {
                break;
            }
            let is_nulltest = sift_pg_base::sys::pg_node_tag(clause.cast()) == layout.t_nulltest;
            let argisrow = is_nulltest && { sift_pg_base::sys::pg_null_row(clause.cast()) };
            let first_var = sift_pg_base::pg::list_nth::<sift_pg_base::sys::Var>(vars, 0)
                .unwrap_or(core::ptr::null_mut());
            let vartype = sift_pg_base::sys::pg_var_type(first_var);
            {
                out.add(n as usize).write(CQualInfo {
                    attno,
                    is_nulltest,
                    argisrow,
                    vartype,
                });
            }
            n += 1;
        }
        *count = n;
        valid
    }
}
pub(crate) unsafe fn sift_store_visible(rel: *mut HostRel) -> f64 {
    use sift_pg_base::abi::consts::ACCESS_SHARE_LOCK;
    unsafe {
        let hoid = sift_pg_base::sys::pg_pg_index_indrelid(sift_pg_base::sys::pg_relation_index(
            rel.cast(),
        ));
        let hrel = sift_pg_base::pg::server::relation_open(hoid, ACCESS_SHARE_LOCK);
        let cls = sift_pg_base::sys::pg_relation_class(hrel.cast());
        let pages = sift_pg_base::sys::pg_pg_class_pages(cls);
        let allvis = sift_pg_base::sys::pg_pg_class_allvisible(cls);
        let share = if pages > 0 {
            (f64::from(allvis) / f64::from(pages)).min(1.0)
        } else {
            0.0
        };
        sift_pg_base::pg::externs::relation_close(hrel, ACCESS_SHARE_LOCK);
        share
    }
}
#[inline]
pub(crate) unsafe fn sift_store_append(
    list: *mut sift_abi::PgList,
    item: *mut sift_abi::HostPendingIndex,
) -> *mut sift_abi::PgList {
    unsafe { sift_pg_base::pg::server::lappend(list, item.cast()) }
}
pub use crate::pg::externs::sift_f2_rel_hash;
pub(crate) fn run_store<T>(
    rel: *mut HostRel,
    default: T,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> T {
    run_pg_out(rel, default, f)
}
#[inline]
pub fn cd_att_bit(attno: i16) -> u64 {
    1u64 << ((attno as u32) & 63)
}
pub use crate::f2::storage::root::tail::prims::partentry_disk_tail_blk;
#[inline]
pub(crate) fn scan_mask_empty(mask: &[u64], n: usize) -> bool {
    let words = n.div_ceil(64);
    mask.iter().take(words).all(|&w| w == 0)
}
#[inline]
pub(crate) fn scan_mask_intersect(src: *const u64, dst: &mut [u64], n: usize) {
    if src.is_null() {
        return;
    }
    let words = n.div_ceil(64);
    let s = unsafe { crate::guard::opt_slice(src, words) };
    for (d, &m) in dst.iter_mut().take(words).zip(s) {
        *d &= m;
    }
}
#[derive(Debug)]
pub struct StoreMcxtGuard {
    pub cx: *mut sift_abi::HostMemCtx,
    pub prev: *mut sift_abi::HostMemCtx,
}
impl StoreMcxtGuard {
    fn owned(cx: *mut sift_abi::HostMemCtx) -> Self {
        Self {
            cx,
            prev: core::ptr::null_mut(),
        }
    }
    pub(crate) fn new_allocset(
        parent: *mut sift_abi::HostMemCtx,
        name: &'static core::ffi::CStr,
    ) -> Result<Self, SiftError> {
        let parent = context_or_current(parent);
        unsafe {
            pg_try(move || crate::host::sift_mem_allocset_create(parent, name.as_ptr()).cast())
                .map(Self::owned)
        }
    }
    pub(crate) fn new_small(
        parent: *mut sift_abi::HostMemCtx,
        name: &'static core::ffi::CStr,
    ) -> Result<Self, SiftError> {
        let mut cx = core::ptr::null_mut();
        let mut err = SiftErrBuf::default();
        let status = unsafe {
            crate::f2::storage::col_delta::sift_host_pg_mcxt_create_small(
                context_or_current(parent),
                name.as_ptr(),
                &mut cx,
                &mut err,
            )
        };
        sift_pg_base::pg::error::check_status(status, &err)?;
        Ok(Self::owned(cx))
    }
    pub fn switch_to(&mut self) {
        self.prev = pg_mcxt_switch(self.cx);
    }
    pub(crate) fn restore(&mut self) {
        if !self.prev.is_null() {
            pg_mcxt_switch(self.prev);
            self.prev = core::ptr::null_mut();
        }
    }
    pub(crate) fn disarm(&mut self) -> *mut sift_abi::HostMemCtx {
        self.restore();
        let c = self.cx;
        self.cx = core::ptr::null_mut();
        c
    }
}
impl Drop for StoreMcxtGuard {
    fn drop(&mut self) {
        self.restore();
        if !self.cx.is_null() {
            let _ = super::op_dispatch::delete_context(self.cx);
        }
    }
}
use super::op_dispatch::context_or_current;
use crate::f2::storage::compact::runner::pg_try::pg_try;
pub(crate) fn pg_alloc0(cx: *mut sift_abi::HostMemCtx, bytes: usize) -> Result<*mut u8, SiftError> {
    crate::f2::storage::common::mcxt_alloc(context_or_current(cx), bytes.max(1), true)
}
pub fn pg_alloc(cx: *mut sift_abi::HostMemCtx, bytes: usize) -> Result<*mut u8, SiftError> {
    crate::f2::storage::common::mcxt_alloc(context_or_current(cx), bytes.max(1), false)
}
pub(crate) fn pg_alloc_huge(
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
) -> Result<*mut c_void, SiftError> {
    let cx = context_or_current(cx);
    let sz = bytes.max(1);
    unsafe {
        pg_try(move || {
            sift_pg_base::pg::externs::MemoryContextAllocExtended(
                cx,
                sz,
                sift_pg_base::abi::consts::MCXT_ALLOC_HUGE,
            )
            .cast()
        })
    }
}
pub fn pg_free(p: *mut c_void) {
    if !p.is_null() {
        unsafe { crate::c::sift_host_free(p) };
    }
}
pub fn pg_mcxt_switch(cx: *mut sift_abi::HostMemCtx) -> *mut sift_abi::HostMemCtx {
    unsafe { crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(2, cx) }
}
pub(crate) fn pg_check_interrupts() -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    let st =
        unsafe { crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try(&mut eb) };
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, &eb))
    }
}
#[inline]
pub(crate) unsafe fn pin_gdir(pin: *const CSiftF2PartPin, g: u32) -> *const CGranuleDesc {
    unsafe { (*pin).gdir.add(g as usize) }
}
const _: () = assert!(size_of::<CSiftF2GranOffer>() == 168);
const _: () = assert!(size_of::<CScanBatchView>() == 88);
