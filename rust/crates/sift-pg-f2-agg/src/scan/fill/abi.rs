use super::array::ScanArray;
use crate::preagg::scope::CSiftKeyDict;
use crate::source::pred::CColView;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use sift_abi::agg::{SAGG_C_DATUM, SAGG_C_TEXT};
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::vet::CSiftAggVet;
use sift_pg_agg_exec::filter_eval::CSiftClause;
use sift_pg_agg_exec::{CSiftBatchSel, CSiftStrView, CSiftVec, CSiftVecParts};
pub(crate) use sift_pg_base::abi::consts::SIFT_AGG_SCORE_ATTNO;
use sift_pg_base::pg::mem::{alloc_typed_in, palloc_aligned_in_checked};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftZone};
use sift_pg_table::col::api::SiftColSchema;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub(crate) const SIFT_AGG_MAX_MAP_LAYOUTS: usize = 8;
pub(crate) use sift_pg_f2_storage::storage::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
pub(crate) const SIFT_EL_PAYLOAD_GRANULE_DECODES: c_int = 0;
pub(crate) const SIFT_EL_PAYLOAD_COL_FILLS: c_int = 1;
pub(crate) const SIFT_EL_REJECTED_GRANULES_SKIPPED: c_int = 2;
pub(crate) const SIFT_EL_FILTER_GATED_SKIPS: c_int = 3;
pub(crate) use crate::consts::{AGG_DCAP_BLOCK, AGG_DCAP_COUNT, AGG_DCAP_DIST, AGG_DCAP_FILTER, AGG_DCAP_GROUP};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggMember {
    pub group: c_int,
    pub key: c_int,
    pub name: *const c_char,
    pub len: u32,
    pub key_datum: *mut sift_abi::handles::Varlena,
    pub path: *mut sift_abi::PgNode,
    pub numeric_match: *const sift_pg_sys::pg::Const,
    pub doc_att: i16,
    pub length: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggDocCacheEntry {
    pub tid: u64,
    pub att: i16,
    pub isnull: bool,
    pub jb: *mut sift_pg_sys::pg::Jsonb,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggMapLayout {
    pub group_leaf: c_int,
    pub len_ptr: *const i64,
    pub lay: CSiftArrayLayout,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggBin {
    pub key: c_int,
    pub bin: [u64; 3],
    pub src: *const CSiftVec,
    pub out: *mut i64,
    pub nulls: *mut u64,
    pub vec: CSiftVec,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggCol {
    pub leaf: c_int,
    pub attno: c_int,
    pub scale: c_int,
    pub json: bool,
    pub jtype: bool,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub jbase: u8,
    pub typid: u32,
    pub cls: u32,
    pub nan_ok: bool,
    pub vec: CSiftVec,
    pub buf: *mut u8,
    pub valid: [u64; VEC_WORDS],
    pub nan: [u64; VEC_WORDS],
    pub key_only: bool,
    pub dict_caps: u8,
    pub kdict: CSiftKeyDict,
    pub def: *const SiftColDef,
    pub typlen: i16,
    pub typbyval: bool,
    pub bare: bool,
    pub is_table: bool,
    pub lane: bool,
    pub member_key: bool,
    pub stage: u8,
    pub jmember: c_int,
    pub member: *const CAggMember,
    pub member_dict: *const c_void,
    pub member_dict_gen: u64,
    pub member_code: u32,
    pub gates: u64,
    pub fcol_used: bool,
    pub ungated: bool,
    pub fclause_reads: u64,
    pub non_filter_use: bool,
}
sift_pg_base::from_zeros!(CAggCol);
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CAggRaises {
    pub cols: *const *mut u64,
    pub _pad0: [u8; 56],
    pub kept: CSiftBatchSel,
    pub uncast: CSiftBatchSel,
    pub rows: [u64; VEC_WORDS],
    pub r#where: [u64; VEC_WORDS],
}
pub use sift_pg_f2_storage::storage::build::scan::types::SIFT_BATCH_HAS_COL_DELTA;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct F2ScanBatch {
    pub views: *const CColView,
    pub tid: *const u64,
    pub live: *const u64,
    pub scores: *const f32,
    pub maybe: *const u64,
    pub part: *const c_void,
    pub n: c_int,
    pub batch_flags: u32,
    pub load_leaves: Option<unsafe fn(*mut c_void, *const c_int, c_int, *const u64, c_int)>,
    pub load_elems: Option<unsafe fn(*mut c_void, c_int, *const u16, c_int)>,
    pub leaf_zone: Option<unsafe fn(*mut c_void, c_int, *mut SiftZone, *mut u32) -> bool>,
    pub load_ctx: *mut c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggDerived {
    pub d: *const u8,
    pub src: *const CSiftVec,
    pub cond: [*const CSiftVec; 4],
    pub prefix: *const CAggDerived,
    pub pg: *const u8,
    pub pgin: [*const CSiftVec; 256],
    pub out_vec: CSiftVec,
    pub _pad_out: [u8; 520],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggSliceFill {
    pub s: *mut CAggScan,
    pub views: *const CColView,
    pub score: *const f32,
    pub tid: *const u64,
    pub part_gen: u64,
    pub off: c_int,
    pub n: c_int,
    pub cx: *mut HostMemCtx,
}
/// The columns of the index or table a scan reads, by leaf.
#[repr(transparent)]
#[derive(Debug)]
pub struct ScanSchema(*const SiftColSchema);
impl ScanSchema {
    /// # Safety
    /// A schema that is not null stays valid and unchanged for as long as this is read.
    pub const unsafe fn new(schema: *const SiftColSchema) -> Self {
        Self(schema)
    }
    pub fn defs(&self) -> &[SiftColDef] {
        // SAFETY: as `new` requires.
        unsafe { self.0.as_ref() }.map_or(&[], SiftColSchema::cols)
    }
    pub fn def(&self, leaf: c_int) -> Option<&SiftColDef> {
        self.defs().get(usize::try_from(leaf).ok()?)
    }
}
#[repr(C, align(64))]
#[derive(Debug)]
pub struct CAggScan {
    pub spec: *const CSiftAggSpec,
    pub group: *mut c_void,
    pub rows: *mut c_void,
    pub emit: Option<unsafe extern "C" fn(*mut c_void, *const CSiftBatchSel, *const *mut c_void, *const *mut c_void)>,
    pub emit_arg: *mut c_void,
    pub into: *mut c_void,
    pub stats: *mut CSiftAggScanStats,
    pub vet: CSiftAggVet,
    pub rows_rel: *mut sift_abi::HostRel,
    pub rows_snap: *mut sift_abi::HostSnap,
    pub reread: CSiftAggVet,
    pub members: bool,
    pub preagg: *mut c_void,
    pub cols: ScanArray<CAggCol>,
    pub scope_member: *const CSiftVec,
    pub keyvec: ScanArray<*mut CSiftVec>,
    pub argvec: ScanArray<*mut CSiftVec>,
    pub bins: ScanArray<CAggBin>,
    pub derived: ScanArray<CAggDerived>,
    pub is_table: bool,
    pub host: *mut sift_abi::HostRel,
    pub bq: *mut c_void,
    pub bq_uncast: *mut c_void,
    pub _pad3: [u8; 16],
    pub bs: CSiftBatchSel,
    pub read_again: [u64; VEC_WORDS],
    pub cx: *mut HostMemCtx,
    pub batch_cx: *mut HostMemCtx,
    pub shortcuts: u32,
    pub count_only: bool,
    pub minmax_only: bool,
    pub visible_part: *const c_void,
    pub vis: crate::stats::vis::VisMap,
    pub stat: *mut c_void,
    pub schema: ScanSchema,
    pub star: *mut c_void,
    pub pipe: *mut c_void,
    pub first: *const c_int,
    pub fact: ScanArray<*const CSiftVec>,
    pub tidvec: CSiftVec,
    pub gate: *const c_void,
    pub shared_batch: bool,
    pub router: *const c_void,
    pub all_visible: bool,
    pub plan_fenced: bool,
    pub scan: *mut sift_abi::HostIndexScan,
    pub store_scan: *mut c_void,
    pub unsatisfiable: bool,
    pub leaves: *mut c_int,
    pub nleaves: c_int,
    pub recheck: sift_pg_agg_exec::abi::spec::HybridRecheck,
    pub recheck_arg: *mut c_void,
    pub nstore: c_int,
    pub fold_cols: *const c_void,
    pub gate_clause: ScanArray<CSiftClause>,
    pub has_gated_args: bool,
    pub fclause_provable: u64,
    pub batch_filter_all_true: u64,
    pub cur_batch: *const F2ScanBatch,
    pub batch_gen: u64,
    pub doc_cache: *mut CAggDocCacheEntry,
    pub doc_cache_n: c_int,
    pub doc_cache_cap: c_int,
    pub doc_cache_last_tid: u64,
    pub doc_cache_has_tid: bool,
    pub map_lay_views: *const CColView,
    pub map_lay_n: c_int,
    pub map_lay: [CAggMapLayout; SIFT_AGG_MAX_MAP_LAYOUTS],
    pub map_lay_cx: *mut HostMemCtx,
    pub par: *mut c_void,
    pub pin: *mut c_void,
    pub grans: sift_pg_table::types::CSiftF2GranCounts,
    pub grans0: u64,
    pub _pad_tail: [u8; 24],
}
impl CAggScan {
    /// The vectors of the columns that the FILTER clauses read, after `filter_vec` others.
    pub fn filter_vectors(&self, filter_vec: usize) -> &[*mut CSiftVec] {
        self.argvec.get(filter_vec..).unwrap_or_default()
    }
}
sift_pg_base::from_zeros!(CAggScan);
sift_pg_base::from_zeros!(CAggBin, CAggDerived);
const _: () = {
    assert!(size_of::<CAggMember>() == 56);
    assert!(offset_of!(CAggMember, doc_att) == 48);
    assert!(offset_of!(CAggMember, length) == 50);
    assert!(size_of::<CAggBin>() == 120);
    assert!(offset_of!(CAggBin, vec) == 56);
    assert!(size_of::<CAggMapLayout>() == 48);
    assert!(size_of::<CAggDocCacheEntry>() == 24);
    assert!(size_of::<CAggSliceFill>() == 56);
    assert!(size_of::<CAggCol>() == 760);
    assert!(offset_of!(CAggCol, vec) == 32);
    assert!(offset_of!(CAggCol, valid) == 104);
    assert!(offset_of!(CAggCol, kdict) == 624);
    assert!(offset_of!(CAggCol, stage) == 687);
    assert!(offset_of!(CAggCol, gates) == 728);
    assert!(offset_of!(CAggCol, non_filter_use) == 752);
    assert!(size_of::<CAggRaises>() == 9408);
    assert!(offset_of!(CAggRaises, kept) == 64);
    assert!(offset_of!(CAggRaises, uncast) == 4480);
    assert!(offset_of!(CAggRaises, rows) == 8896);
    assert!(offset_of!(CAggRaises, r#where) == 9152);
    assert!(size_of::<F2ScanBatch>() == 88);
    assert!(offset_of!(F2ScanBatch, n) == 48);
    assert!(offset_of!(F2ScanBatch, load_leaves) == 56);
    assert!(offset_of!(F2ScanBatch, leaf_zone) == 72);
    assert!(offset_of!(F2ScanBatch, load_ctx) == 80);
    assert!(size_of::<CAggDerived>() == 2696);
    assert!(offset_of!(CAggDerived, out_vec) == 2112);
    assert!(size_of::<CAggScan>() == 6208);
    assert!(offset_of!(CAggScan, vet) == 56);
    assert!(offset_of!(CAggScan, reread) == 152);
    assert!(offset_of!(CAggScan, cols) == 248);
    assert!(offset_of!(CAggScan, bins) == 304);
    assert!(offset_of!(CAggScan, bq) == 352);
    assert!(offset_of!(CAggScan, bs) == 384);
    assert!(offset_of!(CAggScan, read_again) == 4800);
    assert!(offset_of!(CAggScan, batch_cx) == 5064);
    assert!(offset_of!(CAggScan, vis) == 5088);
    assert!(offset_of!(CAggScan, pipe) == 5264);
    assert!(offset_of!(CAggScan, tidvec) == 5296);
    assert!(offset_of!(CAggScan, shared_batch) == 5368);
    assert!(offset_of!(CAggScan, recheck) == 5432);
    assert!(offset_of!(CAggScan, recheck_arg) == 5440);
    assert!(offset_of!(CAggScan, nstore) == 5448);
    assert!(offset_of!(CAggScan, fold_cols) == 5456);
    assert!(offset_of!(CAggScan, gate_clause) == 5464);
    assert!(offset_of!(CAggScan, fclause_provable) == 5488);
    assert!(offset_of!(CAggScan, batch_filter_all_true) == 5496);
    assert!(offset_of!(CAggScan, cur_batch) == 5504);
    assert!(offset_of!(CAggScan, doc_cache) == 5520);
    assert!(offset_of!(CAggScan, doc_cache_has_tid) == 5544);
    assert!(offset_of!(CAggScan, map_lay) == 5568);
    assert!(offset_of!(CAggScan, par) == 5960);
    assert!(offset_of!(CAggScan, grans) == 5976);
    assert!(offset_of!(CAggScan, grans0) == 6176);
};
#[inline]
pub(crate) const fn col_dict_ok(c: &CAggCol) -> bool {
    c.cls == SAGG_C_TEXT
        && !c.json
        && (c.dict_caps & (AGG_DCAP_GROUP | AGG_DCAP_DIST | AGG_DCAP_FILTER | AGG_DCAP_COUNT)) != 0
        && (c.dict_caps & AGG_DCAP_BLOCK) == 0
}
#[inline]
pub(crate) unsafe fn ensure_col_buf(cx: *mut HostMemCtx, c: &mut CAggCol, err: &mut SiftErrBuf) -> *mut c_void {
    unsafe {
        if c.buf.is_null() {
            let elem_sz = if c.cls == SAGG_C_TEXT || c.cls == SAGG_C_DATUM || c.json {
                size_of::<CSiftStrView>()
            } else {
                size_of::<i64>()
            };
            let bytes = VEC_LEN * elem_sz + SIFT_VEC_PAD;
            c.buf = match palloc_aligned_in_checked(cx, bytes, SIFT_VEC_ALIGN, false) {
                Ok(p) => p.cast(),
                Err(e) => return crate::common::or_err(err, Err(e), core::ptr::null_mut()),
            };
        }
        c.buf.cast()
    }
}
#[inline]
pub(crate) unsafe fn mark_raise_bit(
    batch_cx: *mut HostMemCtx,
    raises: &mut *mut u64,
    i: usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if raises.is_null() {
            *raises = alloc_typed_in(batch_cx, VEC_WORDS, true)?;
        }
        *(*raises).add(i >> 6) |= 1u64 << (i & 63);
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn fill_scan_tidvec(s: &mut CAggScan, tid: *const u64, off: usize, n: usize) {
    unsafe {
        sift_pg_base::guard::copy_opt(tid.add(off), s.tidvec.data_mut_ptr().cast::<u64>(), n);
        if let Ok(v) = CSiftVec::from_parts(CSiftVecParts {
            len: n as u16,
            all_valid: true,
            dense: true,
            r#type: sift_abi::agg::SVEC_I64,
            ..s.tidvec.parts()
        }) {
            s.tidvec = v;
        }
    }
}
