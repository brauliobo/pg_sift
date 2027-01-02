use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::structs::CSiftF2PartPin;
use crate::f2::storage::build::scan::types::{CScanBatchView, CSiftF2GranOffer};
pub(crate) use crate::f2::storage::col_delta::run_pg_out as run_store;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::sync::atomic::AtomicU32;
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::handles::{FormDataPgAttribute, SiftColSchema, SiftF2Store, SiftPartTailView, SiftPartitionEntry};
use sift_f2_wire::synopses::spsy::SiftScopePlanSynopsisKey;
use sift_host::SiftError;
use sift_pg_sys::pg::ScanKeyData;
pub(crate) const PG_RELKIND_INDEX: u64 = b'i' as u64;
pub(crate) const PG_FLOAT4OID: u32 = 700;
pub(crate) const PG_FLOAT8OID: u32 = 701;
pub(crate) use crate::f2::consts::PG_INVALID_BLOCK;
pub use sift_abi::pg::JSONBOID as PG_JSONBOID;
pub use sift_abi::pg::NUMERICOID as PG_NUMERICOID;
pub(crate) const PG_USECS_PER_DAY: i64 = 86_400_000_000;
pub use crate::f2::consts::SIFT_F2_HOST_TABLE;
pub use crate::f2::storage::abi::consts::{SIFT_COL_TID_IDX, SIFT_F2_HOST_INDEX, SIFT_POINT_ROWS_MAX, SIFT_SEL_SLACK};
pub use crate::f2::storage::abi::{
    SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_DICT_KIND_STR, SIFT_KEY_PLAN_EMPTY,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_TAIL_BACKED,
};
pub use sift_abi::agg::{
    SAGG_AVG, SAGG_BOOL_AND, SAGG_BOOL_OR, SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS,
    SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_SUM, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR,
};
pub(crate) use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_IIN, SIFT_COL_CMP_IN, SIFT_COL_CMP_PREFIX, SIFT_COLK_GROUP, SIFT_COLS_INT,
    SIFT_COLT_DATE, SIFT_COLT_TEXT, SIFT_COLTAG_WIDE_BLOB,
};
pub use sift_abi::format::{
    SIFT_DV_MASK_WORDS, SIFT_GRANULE_ROWS, SIFT_PART_EXT_PREAGG, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1,
    SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_NULLFLAG,
};
pub(crate) const SIFT_SEC_VARIANT_EXC: c_int = 273;
pub use crate::abi::SIFT_CDCOL_IS_NULL;
pub(crate) use crate::abi::consts::SIFT_GDESC_ALL_FROZEN;
pub use crate::f2::consts::{SIFT_GVIS_PER_ROW, SIFT_GVIS_SETTLED};
pub use crate::f2::storage::abi::consts::SIFT_CDCOL_HAS_TAG;
pub(crate) use crate::f2::storage::abi::consts::{SIFT_DICT_KIND_FSST, SIFT_PART_F21_DYN_JSONB};
pub use crate::f2::storage::abi::consts::{
    SIFT_PMEAS_F4, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS, SIFT_SKIP_ALL_MATCH,
    SIFT_SKIP_PRUNE,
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
pub(crate) const SIFT_ERRCTX_BYTES: usize = 200;
pub(crate) const JOIN_INNER_EQUI: u8 = sift_pg_base::abi::consts::SAGG_J_INNER_EQUI as u8;
pub const JOIN_SEMI_EQUI: u8 = sift_pg_base::abi::consts_shared::SAGG_J_SEMI_EQUI as u8;
pub use crate::f2::consts::SAGG_J_RANGE_SMALL;
pub(crate) const SOURCE_ATTRIBUTE: u8 = sift_pg_base::abi::consts::SAGG_SRC_ATTR as u8;
pub use sift_f2_wire::store_abi_types::{CQualInfo, CSiftF2Packer, CSpecColInfo, CStoreAttrPackInfo, SOURCE_ELEMENT};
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
sift_pg_base::from_zeros!(CStoreAttField);
impl Default for CStoreAttField {
    fn default() -> Self {
        sift_pg_base::zero::FromZeros::new_zeroed()
    }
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
    pub summary_alone: bool,
    pub pad: [u8; 2],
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
/// Mirror of `SiftScopePlanSynopsis` (2032 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopePlanSynopsis {
    pub _pad0a: [u8; 6],
    pub ntop_keys: u16,
    pub flags: u32,
    pub _pad1: [u8; 36],
    pub derived_state: u8,
    pub _pad1b: [u8; 31],
    pub summary_gen: u64,
    pub covered_base_rows: u64,
    pub _pad2: [u8; 8],
    pub total_granules: u64,
    pub _pad3: [u8; 8],
    pub median_key_rows: u64,
    pub _rest: [u8; 368],
    pub top_keys: [SiftScopePlanSynopsisKey; 64],
}
impl CSiftScopePlanSynopsis {
    pub fn mean_top_members(&self) -> u64 {
        let top = &self.top_keys[..usize::from(self.ntop_keys).min(self.top_keys.len())];
        top.iter().map(|k| u64::from(k.member_count)).sum::<u64>().div_ceil(top.len().max(1) as u64)
    }
}
sift_pg_base::from_zeros!(CSiftScopePlanSynopsis);
const _: () = assert!(size_of::<CSiftScopePlanSynopsis>() == 2032);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, ntop_keys) == 6);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, top_keys) == 496);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, flags) == 8);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, derived_state) == 48);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, summary_gen) == 80);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, total_granules) == 104);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, median_key_rows) == 120);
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
    pub _pad3: u32,
}
const _: () = assert!(offset_of!(JpathKey, _pad3) + core::mem::size_of::<u32>() == core::mem::size_of::<JpathKey>());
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
            _pad3: 0,
        }
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct JpathShm {
    pub next_victim: AtomicU32,
    pub _pad: u32,
    pub slots: [super::jpath_slot::JpathShmSlot; JPATH_CACHE_SLOTS],
}
sift_pg_base::pg_extern! {
    #[link_name = "RecoveryInProgress"]
    pub(crate) fn sift_store_recovery() -> bool;
}
#[repr(C)]
struct ScopeRelC {
    schema: *const c_char,
    name: *const c_char,
    a: *const c_char,
    b: *const c_char,
    index_name: *const c_char,
}
#[repr(C)]
struct ScopeSpecC {
    key_name: *const c_char,
    fk: *const c_char,
    rel: ScopeRelC,
    joined: *const ScopeRelC,
    via: *const ScopeRelC,
}
#[repr(C)]
struct ScopeSpecsC {
    n: c_int,
    s: [*const ScopeSpecC; 16],
}
unsafe extern "C" fn store_oldest_cb(_ctx: *mut c_void) -> u64 {
    super::sift_rs_store_oldest(0)
}
unsafe extern "C" fn store_evict_one_cb(_ctx: *mut c_void) -> bool {
    super::sift_rs_store_evict_one(0)
}
static STORE_CACHE_KIND: sift_pg_table::common::SyncCacheKind =
    sift_pg_table::common::SyncCacheKind(crate::host::CCacheKind {
        name: c"f2_store_cache".as_ptr(),
        oldest: Some(store_oldest_cb),
        evict_one: Some(store_evict_one_cb),
        evict_all: None,
        counts: core::ptr::null_mut(),
        bytes: None,
        ctx: core::ptr::null_mut(),
    });
pub(crate) unsafe fn sift_store_build(rel: *mut HostRel) -> *mut SiftF2Store {
    unsafe {
        let cx = (crate::host::bindings().crt.sift_cache_create_context_in)(
            sift_pg_base::pg::externs::CurrentMemoryContext,
            c"sift cache f2 store".as_ptr(),
        );
        let s = sift_pg_base::pg::server::MemoryContextAllocZero(
            cx,
            core::mem::size_of::<sift_pg_table::types::CSiftF2Store>(),
        )
        .cast::<sift_pg_table::types::CSiftF2Store>();
        let r = &*rel.cast::<sift_pg_sys::pg::RelationData>();
        (*s).relid = r.rd_id;
        (*s).locator = core::ptr::read((&raw const r.rd_locator).cast());
        (*s).host = if (*r.rd_rel).relkind == b'i' as c_char {
            &raw const crate::storage::ops_vtables::sift_col_host_ops
        } else {
            &raw const sift_pg_table::leaf::sift_tbl_host_ops
        };
        (*s).cx = cx;
        if (*(*s).host).host_kind != super::SIFT_F2_HOST_INDEX {
            (*s).row_cx = sift_pg_sys::pg::AllocSetContextCreateInternal(
                cx.cast(),
                c"sift cache f2 row".as_ptr(),
                sift_pg_sys::pg::ALLOCSET_SMALL_MINSIZE as usize,
                sift_pg_sys::pg::ALLOCSET_SMALL_INITSIZE as usize,
                crate::consts::SIFT_MEM_MAX_BLOCK as usize,
            )
            .cast();
        }
        (*s).natts = (*r.rd_att).natts;
        ((*(*s).host).load_options)(rel, s, cx);
        s.cast()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_store_invalidate(oid: u32) {
    unsafe {
        let cr = sift_pg_base::pg::server::table_open(
            sift_pg_sys::pg::RelationRelationId,
            sift_pg_sys::pg::AccessShareLock as c_int,
        );
        let tup = sift_pg_sys::pg::SearchSysCache1(
            sift_pg_sys::pg::SysCacheIdentifier::RELOID,
            sift_pg_sys::pg::ObjectIdGetDatum(oid),
        );
        if !tup.is_null() {
            sift_pg_sys::pg::CacheInvalidateHeapTuple(cr.cast(), tup, core::ptr::null_mut());
            sift_pg_sys::pg::ReleaseSysCache(tup);
        }
        sift_pg_base::pg::externs::table_close(cr, sift_pg_sys::pg::AccessShareLock as c_int);
    }
}
pub(crate) unsafe fn sift_store_register() {
    unsafe {
        sift_pg_base::pg::externs::sift_f2_invalidator_register(super::sift_rs_store_invalidate);
        sift_pg_base::pg::externs::sift_syscache_register(
            sift_pg_sys::pg::SysCacheIdentifier::ATTNUM.0 as c_int,
            super::sift_rs_store_att_bump,
            0,
        );
        sift_pg_base::pg::externs::sift_syscache_register(
            sift_pg_sys::pg::SysCacheIdentifier::INDEXRELID.0 as c_int,
            super::sift_rs_store_idx_bump,
            0,
        );
        (crate::host::bindings().crt.sift_cache_register)(&STORE_CACHE_KIND.0);
    }
}
pub(crate) unsafe fn sift_store_attr_pack(
    rel: *mut HostRel,
    input: *mut FormDataPgAttribute,
    pos: c_int,
    pi: *mut sift_abi::handles::CStoreAttrPackInfo,
) {
    unsafe {
        let att: *const sift_pg_sys::pg::FormData_pg_attribute = if !input.is_null() {
            input.cast()
        } else {
            sift_pg_sys::pg::TupleDescAttr((*rel.cast::<sift_pg_sys::pg::RelationData>()).rd_att, pos as usize)
        };
        let typid = (*att).atttypid;
        let is_bare_bytes = matches!(typid, 25 | 1043 | 1042 | 17 | 19);
        let mut scale = 0u8;
        let is_num64 = (crate::host::bindings().agg.sift_f2_attr_num64)(att.cast(), &mut scale);
        *pi.cast::<sift_f2_wire::store_abi_types::CStoreAttrPackInfo>() =
            sift_f2_wire::store_abi_types::CStoreAttrPackInfo {
                atttypid: typid,
                attlen: (*att).attlen,
                attbyval: (*att).attbyval,
                is_num64,
                is_bare_bytes,
                scale,
                pad: [0; 2],
            };
    }
}
pub(crate) unsafe fn sift_store_pack(
    kind: c_int,
    scale: u8,
    len: i16,
    value: u64,
    row_cx: *mut sift_abi::HostMemCtx,
    spill: bool,
    cell: *mut sift_pg_base::abi::CSiftCell,
) {
    unsafe {
        match kind {
            0 => (crate::host::bindings().agg.sift_f2_num64_cell)(value as usize, scale, row_cx.as_ref(), &mut *cell),
            1 | 9 | 10 => {
                let s = value as *const c_char;
                (*cell).s = s;
                (*cell).slen = match kind {
                    1 => crate::guard::opt_slice(s.cast::<u8>(), 64).iter().position(|&b| b == 0).unwrap_or(64) as u32,
                    9 => len as u32,
                    _ => (core::ffi::CStr::from_ptr(s).to_bytes().len() + 1) as u32,
                };
            }
            2 | 11 => {
                let _g = sift_pg_base::pg::PgMcxtGuard::switch(row_cx);
                let v = if kind == 2 {
                    sift_pg_base::pg::server::pg_detoast_datum_packed(value as *mut c_void)
                } else {
                    sift_pg_sys::pg::pg_detoast_datum(value as *mut sift_pg_sys::pg::varlena).cast()
                };
                drop(_g);
                (*cell).s = if kind == 2 { sift_pg_sys::pg::VARDATA_ANY(v) } else { v.cast() };
                (*cell).slen = if kind == 2 {
                    sift_pg_sys::pg::VARSIZE_ANY_EXHDR(v) as u32
                } else {
                    sift_pg_sys::pg::VARSIZE_ANY(v) as u32
                };
                let eff = if kind == 2 { (*cell).slen } else { (*cell).slen.saturating_sub(4) };
                if spill && eff > 4096 {
                    *cell = sift_pg_base::abi::CSiftCell {
                        isnull: true,
                        tag: 0xFD,
                        xp: v.cast(),
                        xplen: sift_pg_sys::pg::VARSIZE_ANY(v) as u32,
                        ..Default::default()
                    };
                }
            }
            3 => (*cell).f = f64::from(f32::from_bits(value as u32)),
            4 => (*cell).f = f64::from_bits(value),
            5 => (*cell).i = value as i64,
            6 => (*cell).i = i64::from(value as i32),
            7 => (*cell).i = i64::from(value as i16),
            8 => (*cell).i = i64::from(value as i8),
            _ => {}
        }
    }
}
pub(crate) unsafe fn sift_store_shred(
    st_raw: *mut SiftF2Store,
    cx: *mut sift_abi::HostMemCtx,
    values: *mut u64,
    nulls: *mut bool,
    cells: *mut sift_pg_base::abi::CSiftCell,
    elem_raw: *mut sift_pg_base::abi::CSiftCell,
) {
    unsafe {
        let _g = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let st = &*st_raw.cast::<sift_pg_table::types::CSiftF2Store>();
        let ncols = st.ncols.max(0) as usize;
        let val =
            sift_pg_base::pg::mem::alloc_typed::<sift_pg_core::sys::root::col::abi::SiftColValue>(ncols.max(1), true)
                .unwrap_or(core::ptr::null_mut());
        let el = sift_pg_base::pg::mem::alloc_typed::<*mut sift_pg_core::sys::root::col::abi::SiftColValue>(
            ncols.max(1),
            true,
        )
        .unwrap_or(core::ptr::null_mut());
        let mut row =
            sift_pg_core::sys::root::col::abi::SiftColRow { tid: core::mem::zeroed(), ncols: st.ncols, val, elem: el };
        sift_pg_col::shred::jsonb_values::sift_col_shred_row(
            st.paths.cast(),
            values.cast(),
            nulls,
            (&raw mut row).cast(),
            st.path_first,
            cx,
        );
        let parents = crate::guard::opt_slice(st.parent, ncols);
        let kinds = crate::guard::opt_slice(st.kinds, ncols);
        let cells_s = crate::guard::opt_slice_mut(cells, ncols);
        let vals_s = crate::guard::opt_slice(row.val, ncols);
        for c in 0..ncols {
            if super::leaf_is_path_impl(Some(st), c as c_int) && parents[c] < 0 {
                cells_s[c] = crate::storage::root::rel::rel::sift_f2_value_cell(
                    kinds[c],
                    &*core::ptr::from_ref(&vals_s[c]).cast(),
                );
            }
        }
        if st.has_groups {
            crate::storage::root::rel::rel::sift_f2_overflow_large_groups(st.schema.cast(), st.ncols, cells);
        }
        let elem_ptrs = crate::guard::opt_slice_mut(elem_raw.cast::<*mut sift_pg_base::abi::CSiftCell>(), ncols);
        let row_elems = crate::guard::opt_slice(row.elem, ncols);
        for c in 0..ncols {
            let g = parents[c];
            if g < 0 {
                continue;
            }
            let n = if cells_s[g as usize].isnull { 0 } else { cells_s[g as usize].i.max(0) as usize };
            if n == 0 {
                elem_ptrs[c] = core::ptr::null_mut();
                continue;
            }
            let dst = sift_pg_base::pg::mem::alloc_typed::<sift_pg_base::abi::CSiftCell>(n, false)
                .unwrap_or(core::ptr::null_mut());
            elem_ptrs[c] = dst;
            let dst_s = crate::guard::opt_slice_mut(dst, n);
            let src_s = crate::guard::opt_slice(row_elems[c], n);
            for (d, s) in dst_s.iter_mut().zip(src_s.iter()) {
                *d = crate::storage::root::rel::rel::sift_f2_value_cell(kinds[c], &*core::ptr::from_ref(s).cast());
            }
        }
    }
}
pub(crate) unsafe fn sift_store_windows(
    rel: *mut HostRel,
    s_raw: *mut SiftF2Store,
    quals: *mut ScanKeyData,
    att: c_int,
    nquals: c_int,
    leaf: u64,
    los: *mut i64,
    his: *mut i64,
    count: *mut u64,
) -> bool {
    unsafe {
        let s = &*s_raw.cast::<sift_pg_table::types::CSiftF2Store>();
        let sch = &*s.schema;
        let mut ck = sift_pg_col::host::types::CColKeys {
            defs: sch.cols().as_ptr().cast(),
            ndefs: sch.ncols() as c_int,
            first: s.att_first,
            idesc: (*rel.cast::<sift_pg_sys::pg::RelationData>()).rd_att.cast(),
            bare_bytea: false,
            whole_jsonb: false,
            infix: false,
            key_leaf: None,
            key_leaf_arg: core::ptr::null(),
            recheck: false,
        };
        let mut nw = 0usize;
        let mut valid = true;
        let nq = nquals.max(0) as usize;
        let q_s = crate::guard::opt_slice(quals.cast::<sift_pg_sys::pg::ScanKeyData>(), nq);
        for q in q_s {
            if c_int::from(q.sk_attno) != att || (q.sk_flags & sift_pg_sys::pg::SK_ROW_HEADER) != 0 {
                continue;
            }
            let mut pred = <sift_pg_core::sys::root::col::abi::SiftColPred<
                sift_pg_core::sys::root::col::abi::SiftColValue,
            > as sift_pg_base::zero::FromZeros>::new_zeroed();
            let mut use_win = false;
            let (mut lo, mut hi) = (0i64, 0i64);
            if !sift_pg_col::am::index_api::sift_col_key_preds(
                core::ptr::from_ref(q).cast(),
                1,
                &raw mut ck,
                (&raw mut pred).cast(),
            ) || !crate::storage::part::prune::time_bounds::sift_f2_time_window_leaf(
                leaf as c_int,
                core::ptr::from_ref(&pred).cast(),
                1,
                &mut use_win,
                &mut lo,
                &mut hi,
            ) {
                valid = false;
                break;
            }
            if use_win {
                *los.add(nw) = lo;
                *his.add(nw) = hi;
                nw += 1;
            }
        }
        *count = nw as u64;
        valid
    }
}
pub(crate) unsafe fn sift_store_join_stats(
    owner: *mut HostRel,
    ord: c_int,
    pages: *mut f64,
    rows: *mut f64,
    via: *mut i64,
) -> bool {
    unsafe {
        let specs = &*(crate::host::bindings().agg.sift_scope_specs)(&*owner).cast::<ScopeSpecsC>();
        let spec = &*specs.s[ord as usize];
        if !spec.joined.is_null() {
            let r = &*owner.cast::<sift_pg_sys::pg::RelationData>();
            let foid = if !r.rd_index.is_null() { (*r.rd_index).indrelid } else { r.rd_id };
            let hops = [core::ptr::from_ref(&spec.rel), spec.joined, spec.via];
            let mut vals = [0.0f64; 3];
            for (h, hop) in hops.into_iter().enumerate() {
                let roid =
                    (crate::host::bindings().agg.sift_conn_relation_oid)(foid, (*hop).schema, (*hop).name, 0, true);
                let tup = if roid != 0 {
                    sift_pg_sys::pg::SearchSysCache1(
                        sift_pg_sys::pg::SysCacheIdentifier::RELOID,
                        sift_pg_sys::pg::ObjectIdGetDatum(roid),
                    )
                } else {
                    core::ptr::null_mut()
                };
                if !tup.is_null() {
                    let cls = &*sift_pg_sys::pg::GETSTRUCT::<sift_pg_sys::pg::FormData_pg_class>(tup);
                    vals[0] += f64::from(cls.relpages).max(1.0);
                    if h > 0 {
                        vals[h] = f64::from(cls.reltuples).max(0.0);
                    }
                    sift_pg_sys::pg::ReleaseSysCache(tup);
                }
            }
            *pages = vals[0];
            *rows = vals[1];
            *via = vals[2] as i64;
        }
        !spec.joined.is_null()
    }
}
pub(crate) unsafe fn sift_store_wide(
    st_raw: *mut SiftF2Store,
    rel: *mut HostRel,
    reference: *const c_char,
    cx: *mut sift_abi::HostMemCtx,
    attno: c_int,
    len: u64,
    size: *mut u64,
) -> *mut c_void {
    unsafe {
        let desc = (*rel.cast::<sift_pg_sys::pg::RelationData>()).rd_att;
        if attno < 1 || attno > (*desc).natts {
            sift_pg_base::pg::error::pg_ereport(
                sift_pg_sys::pg::ERROR,
                sift_host::SqlState(sift_host::pg_consts::ERRCODE_INTERNAL_ERROR as c_int),
                &format!("sift_store_wide: attno {attno} out of range"),
                None,
            );
        }
        let att = sift_pg_sys::pg::TupleDescAttr(desc, (attno - 1) as usize);
        let st = &*st_raw.cast::<sift_pg_table::types::CSiftF2Store>();
        let read_wide = (*st.host).read_wide_blob.expect("read_wide_blob");
        let value = read_wide(rel, reference, len as u32, (*att).atttypid, (*att).attlen, cx) as *mut c_void;
        *size = sift_pg_sys::pg::VARSIZE_ANY(value) as u64;
        value
    }
}
pub(crate) unsafe fn sift_store_numeric(value: i64, scale: c_int, size: *mut u64) -> *mut c_void {
    unsafe {
        let num = (crate::host::bindings().agg.sift_f2_num64_datum)(value, scale as u8) as *mut c_void;
        *size = sift_pg_sys::pg::VARSIZE_ANY(num) as u64;
        num
    }
}
pub(crate) unsafe fn sift_store_numeric_exception(
    data: *const c_char,
    len: u64,
    cx: *mut sift_abi::HostMemCtx,
) -> *mut c_void {
    unsafe { (crate::host::bindings().agg.sift_f2_num64_exception_datum)(data, len as u32, cx.as_ref()) as *mut c_void }
}
pub(crate) unsafe fn sift_store_schema(rel: *mut HostRel) -> *mut SiftColSchema {
    unsafe {
        (*sift_pg_col::am::index_api::sift_col_rel(rel).cast::<sift_pg_col::am::index_options::CSiftColRel>())
            .schema
            .cast()
    }
}
pub(crate) unsafe fn sift_store_indexes(rel: *mut HostRel, count: *mut c_int) -> *mut u32 {
    unsafe {
        let idxs = sift_pg_sys::pg::RelationGetIndexList(rel.cast());
        let len = if idxs.is_null() { 0 } else { (*idxs).length.max(0) as usize };
        let oids = sift_pg_base::pg::mem::alloc_typed::<u32>(len.max(1), false).unwrap_or(core::ptr::null_mut());
        if !oids.is_null() && len > 0 {
            let cells = crate::guard::opt_slice((*idxs).elements, len);
            let dst = crate::guard::opt_slice_mut(oids, len);
            for (d, c) in dst.iter_mut().zip(cells.iter()) {
                *d = c.oid_value;
            }
        }
        if !idxs.is_null() {
            super::op_dispatch_scan::list_free(idxs.cast());
        }
        *count = len as c_int;
        oids
    }
}
pub(crate) unsafe fn sift_store_index_keys(rel: *mut HostRel, pk: *mut u32, repl: *mut u32) {
    unsafe {
        let r = &*rel.cast::<sift_pg_sys::pg::RelationData>();
        *pk = r.rd_pkindex;
        *repl = r.rd_replidindex;
    }
}
pub(crate) unsafe fn sift_store_row(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    cx: *mut sift_abi::HostMemCtx,
    tid: *const sift_abi::ffi::CItemPointerData,
    values: *const u64,
    nulls: *const bool,
    cells: *mut sift_pg_base::abi::CSiftCell,
    elem: *mut sift_pg_base::abi::CSiftCell,
    key: *mut u8,
) {
    unsafe {
        let col_rel = (*store).host_data.cast::<sift_pg_col::am::index_options::CSiftColRel>();
        crate::storage::root::rel::rel::sift_f2_row(
            rel,
            (*col_rel).f2.cast(),
            cx,
            tid,
            values,
            nulls,
            cells,
            elem.cast(),
            key,
        );
    }
}
pub(crate) unsafe fn sift_store_att_bloom(
    rel: *mut HostRel,
    entry: *mut SiftPartitionEntry,
    tail: *mut SiftPartTailView,
    part: *mut sift_pg_col::host::types::CSiftPart,
    version: u64,
    bloom: u64,
) -> u64 {
    unsafe {
        let mut vis: sift_pg_table::types::CSiftTblVis = sift_pg_base::zero::FromZeros::new_zeroed();
        vis.snap = (&raw mut sift_pg_sys::pg::SnapshotAnyData).cast();
        sift_pg_table::cd::api_io::sift_col_delta_part_att_bloom(
            rel,
            entry,
            tail,
            part.cast(),
            (&raw mut vis).cast(),
            version,
            bloom,
        )
    }
}
pub(crate) unsafe fn sift_store_index_att(rel: *mut HostRel, att: c_int) -> c_int {
    unsafe {
        let r = &*rel.cast::<sift_pg_sys::pg::RelationData>();
        if r.rd_index.is_null() {
            return att;
        }
        let idx = &*r.rd_index;
        let natts = idx.indnatts.max(0) as usize;
        let vals = crate::guard::opt_slice(idx.indkey.values.as_ptr(), natts);
        for (i, &v) in vals.iter().enumerate() {
            if c_int::from(v) == att {
                return (i + 1) as c_int;
            }
        }
        -1
    }
}
pub(crate) unsafe fn sift_store_scoped(rel: *mut HostRel) -> bool {
    unsafe {
        if !(crate::host::bindings().scope.sift_f2_scoped)(rel) {
            return false;
        }
        let r = &*rel.cast::<sift_pg_sys::pg::RelationData>();
        if u64::from((*r.rd_rel).relkind as u8) != PG_RELKIND_INDEX {
            return true;
        }
        let cr = &*sift_pg_col::am::index_api::sift_col_rel(rel).cast::<sift_pg_col::am::index_options::CSiftColRel>();
        cr.track && !cr.stale
    }
}
pub(crate) unsafe fn sift_store_count_scan(rel: *mut HostRel) {
    unsafe { sift_pg_sys::pg::pgstat_count_index_scan(rel.cast()) };
}
pub(crate) unsafe fn sift_store_sort(list: *mut sift_abi::PgList) {
    unsafe {
        let l = list.cast::<sift_pg_sys::pg::List>();
        if l.is_null() || (*l).length <= 1 {
            return;
        }
        let cells = crate::guard::opt_slice_mut((*l).elements, (*l).length as usize);
        cells.sort_by_key(|c| (*c.ptr_value.cast::<CSiftStorePart>()).rank);
    }
}
pub(crate) fn sift_store_close_rel(rel: &HostRel, unlock: bool) {
    use sift_pg_base::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
    // SAFETY: caller owns an open relation handle and chooses whether to release its lock.
    unsafe {
        sift_pg_base::pg::externs::relation_close(rel.as_ptr(), if unlock { ACCESS_SHARE_LOCK } else { NO_LOCK })
    };
}
crate::pg_safe_fns! {
    #[inline]
    pub(crate) sift_store_natts(rel: &HostRel) -> c_int => sift_pg_base::sys::pg_tupdesc_natts(sift_pg_base::sys::pg_relation_desc(rel.as_ptr().cast()));
}
#[inline]
pub(crate) fn sift_store_kind(rel: &HostRel) -> u64 {
    u64::from(sift_pg_base::pg::RelFields::kind(rel))
}
crate::pg_safe_fns! {
    #[inline]
    pub(crate) sift_store_pages(rel: &HostRel) -> u64 => sift_pg_base::sys::pg_pg_class_pages(sift_pg_base::sys::pg_relation_class(rel.as_ptr().cast())) as u64;
    #[inline]
    pub(crate) sift_store_local(rel: &HostRel) -> bool => sift_pg_base::sys::pg_pg_class_persistence(sift_pg_base::sys::pg_relation_class(rel.as_ptr().cast())) == b't';
}
#[inline]
pub(crate) fn sift_store_snapshot<'a>() -> Option<&'a sift_abi::HostSnap> {
    unsafe {
        if sift_pg_sys::pg::ActiveSnapshotSet() { sift_pg_base::pg::server::GetActiveSnapshot().as_ref() } else { None }
    }
}
pub(crate) fn sift_store_attributes(rel: &HostRel, fields: &mut [CStoreAttField]) {
    let layout = sift_pg_base::sys::pg_layout();
    // SAFETY: `rel` is an open relation; iterate within both `natts` and `fields.len()`.
    unsafe {
        let desc = sift_pg_base::sys::pg_relation_desc(rel.as_ptr().cast());
        if desc.is_null() {
            return;
        }
        let natts = (sift_pg_base::sys::pg_tupdesc_natts(desc).max(0) as usize).min(fields.len());
        for (i, slot) in fields[..natts].iter_mut().enumerate() {
            let att = sift_pg_base::sys::pg_tupdesc_full_attr(desc, i);
            *slot = CStoreAttField {
                atttypid: sift_pg_base::sys::pg_att_type(att),
                atttypmod: sift_pg_base::sys::pg_att_typmod(att),
                attcollation: sift_pg_base::sys::pg_att_collation(att),
                attisdropped: sift_pg_base::sys::pg_att_isdropped(att),
                attgenerated: att.byte_add(layout.att_generated).cast::<u8>().read(),
                pad: 0,
                name: att.byte_add(layout.att_name).cast::<c_char>(),
            };
        }
    }
}
#[inline]
pub(crate) fn sift_store_mvcc(snap: &sift_abi::HostSnap) -> bool {
    let layout = sift_pg_base::sys::pg_layout();
    unsafe { snap.as_ptr().byte_add(layout.snap_type).cast::<i32>().read_unaligned() == layout.snapshot_mvcc }
}
pub(crate) fn sift_store_snapshot_bounds() -> Option<(u64, u64, u64)> {
    // SAFETY: called on the backend thread; checks `ActiveSnapshotSet` before reading snapshot bounds.
    unsafe {
        if !sift_pg_sys::pg::ActiveSnapshotSet() {
            return None;
        }
        let sn = sift_pg_base::pg::server::GetActiveSnapshot();
        if sn.is_null() {
            return None;
        }
        let layout = sift_pg_base::sys::pg_layout();
        let xcnt = sn.byte_add(layout.snap_xcnt).cast::<u32>().read_unaligned();
        let subxcnt = sn.byte_add(layout.snap_subxcnt).cast::<i32>().read_unaligned();
        if xcnt != 0 || subxcnt != 0 || !sift_store_mvcc(&*sn) {
            return None;
        }
        Some((
            u64::from(sift_pg_base::sys::pg_snap_xmin(sn.cast())),
            u64::from(sift_pg_base::sys::pg_snap_xmax(sn.cast())),
            u64::from(sift_pg_base::sys::pg_snap_cid(sn.cast())),
        ))
    }
}
pub(crate) fn sift_store_quals(quals: &sift_abi::PgList, out: &mut [CQualInfo]) -> (bool, c_int) {
    unsafe {
        let quals = core::ptr::from_ref(quals).cast_mut();
        let layout = sift_pg_base::sys::pg_layout();
        let mut n = 0;
        let mut valid = true;
        let cap = out.len() as c_int;
        for clause in sift_pg_base::pg::list_iter::<sift_abi::PgNode>(quals) {
            let vars = sift_pg_base::pg::server::pull_var_clause(clause, 0);
            let mut attno = 0i16;
            if vars.is_null() || n >= cap {
                valid = false;
                break;
            }
            for v in sift_pg_base::pg::list_iter::<sift_pg_base::sys::Var>(vars) {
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
            let first_var =
                sift_pg_base::pg::list_nth::<sift_pg_base::sys::Var>(vars, 0).unwrap_or(core::ptr::null_mut());
            let vartype = sift_pg_base::sys::pg_var_type(first_var);
            {
                out[n as usize] = CQualInfo { attno, is_nulltest, argisrow, vartype };
            }
            n += 1;
        }
        (valid, n)
    }
}
pub(crate) fn sift_store_visible(rel: &HostRel) -> Result<f64, SiftError> {
    use sift_pg_base::pg::{LockMode, OpenRel, RelFields};
    let Some(hoid) = rel.indexed_table() else {
        return Ok(0.0);
    };
    let hrel = OpenRel::<sift_abi::HostRel>::open(hoid, LockMode::ACCESS_SHARE)?;
    // SAFETY: `hrel` is open; `rd_rel` holds `relpages` and `relallvisible`.
    let (pages, allvis) = unsafe {
        let cls = sift_pg_base::sys::pg_relation_class(hrel.as_ptr().cast());
        if cls.is_null() {
            (0, 0)
        } else {
            (sift_pg_base::sys::pg_pg_class_pages(cls), sift_pg_base::sys::pg_pg_class_allvisible(cls))
        }
    };
    Ok(if pages > 0 { (f64::from(allvis) / f64::from(pages)).min(1.0) } else { 0.0 })
}
pub use crate::f2::storage::root::tail::prims::partentry_disk_tail_blk;
pub use crate::pg::externs::sift_f2_rel_hash;
pub use sift_f2_part::granule_state::cd_att_bit;
pub(crate) use sift_pg_base::pg::server::lappend;
#[inline]
pub(crate) fn scan_mask_empty(mask: &[u64], n: usize) -> bool {
    let words = n.div_ceil(64);
    mask.iter().take(words).all(|&w| w == 0)
}
#[inline]
pub(crate) fn scan_mask_intersect(src: Option<&[u64]>, dst: &mut [u64], n: usize) {
    let Some(s) = src else {
        return;
    };
    let words = n.div_ceil(64);
    for (d, &m) in dst.iter_mut().take(words).zip(s) {
        *d &= m;
    }
}
#[derive(Debug)]
pub struct StoreMcxtGuard {
    pub cx: *mut sift_abi::HostMemCtx,
    pub prev: Option<sift_pg_base::pg::PgMcxtGuard>,
}
impl Drop for StoreMcxtGuard {
    fn drop(&mut self) {
        self.prev.take();
        if !self.cx.is_null() {
            let _ = unsafe { super::op_dispatch::delete_context(self.cx) };
        }
    }
}
pub use sift_pg_base::guard::free_opt as pg_free;
pub(crate) use sift_pg_base::pg::check_interrupts as pg_check_interrupts;
#[inline]
pub(crate) fn pin_gdir(pin: &CSiftF2PartPin, g: u32) -> &CGranuleDesc {
    &pin.granules()[g as usize]
}
const _: () = assert!(size_of::<CSiftF2GranOffer>() == 168);
const _: () = assert!(size_of::<CScanBatchView>() == 88);
