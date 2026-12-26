//! C-ABI mirrors of `AggScan`, `AggCol`, `AggMember`, `AggBin`, `AggRaises`, `SiftF2Batch`,
//! `SiftAggDerived`, and `AggSliceFill` (`src/col/f2/agg/scan_int.h`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::agg::{SAGG_C_DATUM, SAGG_C_TEXT};
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftStrView, CSiftVec};
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftZone};
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::preagg_scope::CSiftKeyDict;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::flip5_agg_exec::filter_eval::CSiftClause;
use crate::r3_aex_ffi::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use crate::r3_aex_ffi::vet::CSiftAggVet;

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_AGG_SCORE_ATTNO;
pub(crate) const SIFT_AGG_MAX_MAP_LAYOUTS: usize = 8;
pub(crate) use crate::f2::storage::abi::consts::SIFT_VEC_ALIGN;
pub(crate) use crate::f2::storage::abi::consts::SIFT_VEC_PAD;

pub(crate) const SIFT_EL_PAYLOAD_GRANULE_DECODES: c_int = 0;
pub(crate) const SIFT_EL_PAYLOAD_COL_FILLS: c_int = 1;
pub(crate) const SIFT_EL_REJECTED_GRANULES_SKIPPED: c_int = 2;
pub(crate) const SIFT_EL_FILTER_GATED_SKIPS: c_int = 3;

pub(crate) use crate::f2::agg::consts::AGG_DCAP_BLOCK;
pub(crate) use crate::f2::agg::consts::AGG_DCAP_COUNT;
pub(crate) use crate::f2::agg::consts::AGG_DCAP_DIST;
pub(crate) use crate::f2::agg::consts::AGG_DCAP_FILTER;
pub(crate) use crate::f2::agg::consts::AGG_DCAP_GROUP;

/// C-ABI mirror of `AggMember` (`src/col/f2/agg/scan_int.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggMember {
    pub group: c_int,
    pub key: c_int,
    pub name: *const c_char,
    pub len: u32,
    pub key_datum: *mut c_void,
    pub path: *mut c_void,
    pub numeric_match: *const c_void,
    pub doc_att: i16,
    pub length: bool,
}

/// C-ABI mirror of `SiftAggDocCacheEntry` (`src/col/f2/agg/late_stats.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggDocCacheEntry {
    pub tid: u64,
    pub att: i16,
    pub isnull: bool,
    pub jb: *mut c_void,
}

/// C-ABI mirror of `AggMapLayout` (`src/col/f2/agg/scan_int.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggMapLayout {
    pub group_leaf: c_int,
    pub len_ptr: *const i64,
    pub lay: CSiftArrayLayout,
}

/// C-ABI mirror of `AggBin` (`src/col/f2/agg/scan_int.h`, 120 bytes).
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

/// C-ABI mirror of `AggCol` (`src/col/f2/agg/scan_int.h`, 760 bytes).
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
    pub buf: *mut c_void,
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

/// C-ABI mirror of `AggRaises` (`src/col/f2/agg/scan_int.h`, 9408 bytes).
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

/// C-ABI mirror of `SiftF2Batch` (`src/col/f2/sink/sink.h`, 88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Batch {
    pub views: *const CColView,
    pub tid: *const u64,
    pub live: *const u64,
    pub scores: *const f32,
    pub maybe: *const u64,
    pub part: *const c_void,
    pub n: c_int,
    pub load_leaves:
        Option<unsafe extern "C" fn(*mut c_void, *const c_int, c_int, *const u64, c_int)>,
    pub load_elems: Option<unsafe extern "C" fn(*mut c_void, c_int, *const u16, c_int)>,
    pub leaf_zone:
        Option<unsafe extern "C" fn(*mut c_void, c_int, *mut SiftZone, *mut u32) -> bool>,
    pub load_ctx: *mut c_void,
}

/// C-ABI mirror of `SiftAggDerived` (`src/agg/expr/str.h`, 2696 bytes).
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

/// C-ABI mirror of `AggSliceFill` (`src/col/f2/agg/scan_int.h`, 56 bytes).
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
    pub cx: *mut c_void,
}

/// C-ABI mirror of `SiftAggScan` (`src/col/f2/agg/scan_int.h`, 6208 bytes).
#[repr(C, align(64))]
#[allow(missing_debug_implementations)]
pub struct CAggScan {
    pub spec: *const CSiftAggSpec,
    pub group: *mut c_void,
    pub rows: *mut c_void,
    pub emit: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const CSiftBatchSel,
            *const *mut c_void,
            *const *mut c_void,
        ),
    >,
    pub emit_arg: *mut c_void,
    pub into: *mut c_void,
    pub stats: *mut CSiftAggScanStats,
    pub vet: CSiftAggVet,
    pub rows_rel: *mut c_void,
    pub rows_snap: *mut c_void,
    pub reread: CSiftAggVet,
    pub members: bool,
    pub preagg: *mut c_void,
    pub ncols: c_int,
    pub cols_cap: c_int,
    pub cols: *mut CAggCol,
    pub scope_member: *const CSiftVec,
    pub keyvec: *mut *mut CSiftVec,
    pub argvec: *mut *mut CSiftVec,
    pub nbins: c_int,
    pub bins: *mut CAggBin,
    pub nderived: c_int,
    pub derived: *mut CAggDerived,
    pub is_table: bool,
    pub host: *mut c_void,
    pub bq: *mut c_void,
    pub bq_uncast: *mut c_void,
    pub _pad3: [u8; 32],
    pub bs: CSiftBatchSel,
    pub read_again: [u64; VEC_WORDS],
    pub cx: *mut c_void,
    pub batch_cx: *mut c_void,
    pub shortcuts: u32,
    pub count_only: bool,
    pub minmax_only: bool,
    pub visible_part: *const c_void,
    pub vis: [u8; 152],
    pub stat: *mut c_void,
    pub defs: *const SiftColDef,
    pub star: *mut c_void,
    pub pipe: *mut c_void,
    pub first: *const c_int,
    pub fact: *mut *const CSiftVec,
    pub tidvec: CSiftVec,
    pub gate: *const c_void,
    pub shared_batch: bool,
    pub router: *const c_void,
    pub all_visible: bool,
    pub plan_fenced: bool,
    pub scan: *mut c_void,
    pub store_scan: *mut c_void,
    pub unsatisfiable: bool,
    pub leaves: *mut c_int,
    pub nleaves: c_int,
    pub _pad_fold: [u8; 32],
    pub gate_clause: *mut CSiftClause,
    pub has_gated_args: bool,
    pub fclause_provable: u64,
    pub batch_filter_all_true: u64,
    pub cur_batch: *const CSiftF2Batch,
    pub batch_gen: u64,
    pub doc_cache: *mut CAggDocCacheEntry,
    pub doc_cache_n: c_int,
    pub doc_cache_cap: c_int,
    pub doc_cache_last_tid: u64,
    pub doc_cache_has_tid: bool,
    pub map_lay_views: *const CColView,
    pub map_lay_n: c_int,
    pub map_lay: [CAggMapLayout; SIFT_AGG_MAX_MAP_LAYOUTS],
    pub map_lay_cx: *mut c_void,
    pub par: *mut c_void,
    pub pin: *mut c_void,
    pub grans: [u8; 200],
    pub grans0: u64,
    pub _pad_tail: [u8; 40],
}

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
    assert!(size_of::<CSiftF2Batch>() == 88);
    assert!(offset_of!(CSiftF2Batch, n) == 48);
    assert!(offset_of!(CSiftF2Batch, load_leaves) == 56);
    assert!(offset_of!(CSiftF2Batch, leaf_zone) == 72);
    assert!(offset_of!(CSiftF2Batch, load_ctx) == 80);
    assert!(size_of::<CAggDerived>() == 2696);
    assert!(offset_of!(CAggDerived, out_vec) == 2112);
    assert!(size_of::<CAggScan>() == 6208);
    assert!(offset_of!(CAggScan, vet) == 56);
    assert!(offset_of!(CAggScan, reread) == 152);
    assert!(offset_of!(CAggScan, ncols) == 248);
    assert!(offset_of!(CAggScan, bins) == 296);
    assert!(offset_of!(CAggScan, bq) == 336);
    assert!(offset_of!(CAggScan, bs) == 384);
    assert!(offset_of!(CAggScan, read_again) == 4800);
    assert!(offset_of!(CAggScan, batch_cx) == 5064);
    assert!(offset_of!(CAggScan, vis) == 5088);
    assert!(offset_of!(CAggScan, pipe) == 5264);
    assert!(offset_of!(CAggScan, tidvec) == 5288);
    assert!(offset_of!(CAggScan, shared_batch) == 5360);
    assert!(offset_of!(CAggScan, gate_clause) == 5456);
    assert!(offset_of!(CAggScan, fclause_provable) == 5472);
    assert!(offset_of!(CAggScan, batch_filter_all_true) == 5480);
    assert!(offset_of!(CAggScan, cur_batch) == 5488);
    assert!(offset_of!(CAggScan, doc_cache) == 5504);
    assert!(offset_of!(CAggScan, doc_cache_has_tid) == 5528);
    assert!(offset_of!(CAggScan, map_lay) == 5552);
    assert!(offset_of!(CAggScan, grans) == 5960);
    assert!(offset_of!(CAggScan, grans0) == 6160);
};

#[inline]
pub(crate) const fn col_dict_ok(c: &CAggCol) -> bool {
    c.cls == SAGG_C_TEXT
        && !c.json
        && (c.dict_caps & (AGG_DCAP_GROUP | AGG_DCAP_DIST | AGG_DCAP_FILTER | AGG_DCAP_COUNT)) != 0
        && (c.dict_caps & AGG_DCAP_BLOCK) == 0
}

#[inline]
pub(crate) unsafe fn ensure_col_buf(
    s: *mut CAggScan,
    c: *mut CAggCol,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: `s` and `c` are valid scan/col pointers.
    unsafe {
        if (*c).buf.is_null() {
            let elem_sz = if (*c).cls == SAGG_C_TEXT || (*c).cls == SAGG_C_DATUM || (*c).json {
                size_of::<CSiftStrView>()
            } else {
                size_of::<i64>()
            };
            let bytes = VEC_LEN * elem_sz + SIFT_VEC_PAD;
            let p = host_alloc_in((*s).cx.cast::<HostMemCtx>(), bytes, SIFT_VEC_ALIGN, false);
            if p.is_null() {
                (*err).status = SiftStatus::ErrOom as u32;
                return ptr::null_mut();
            }
            (*c).buf = p;
        }
        (*c).buf
    }
}

/// Lazily allocates a `VEC_WORDS` raise bitmap in `s.batch_cx` and sets bit `i`.
#[inline]
pub(crate) unsafe fn mark_raise_bit(s: *mut CAggScan, raises: &mut *mut u64, i: usize) {
    // SAFETY: `s.batch_cx` is valid.
    unsafe {
        if raises.is_null() {
            *raises = host_alloc_in(
                (*s).batch_cx.cast::<HostMemCtx>(),
                VEC_WORDS * size_of::<u64>(),
                8,
                true,
            )
            .cast::<u64>();
        }
        if !raises.is_null() {
            *(*raises).add(i >> 6) |= 1u64 << (i & 63);
        }
    }
}

/// Copies `tid[off..off+n]` into `s.tidvec` for piped row Top-N scans.
#[inline]
pub(crate) unsafe fn fill_scan_tidvec(s: *mut CAggScan, tid: *const u64, off: usize, n: usize) {
    // SAFETY: `s.tidvec.data` has capacity `VEC_LEN`, `tid` covers `off + n`.
    unsafe {
        ptr::copy_nonoverlapping(tid.add(off), (*s).tidvec.data.cast::<u64>(), n);
        (*s).tidvec.len = n as u16;
        (*s).tidvec.all_valid = true;
        (*s).tidvec.dense = true;
        (*s).tidvec.r#type = sift_abi::agg::SVEC_I64;
    }
}

#[inline]
pub(crate) unsafe fn spec_fvec(spec: &CSiftAggSpec) -> usize {
    let naggs = spec.naggs.max(0) as usize;
    let mut at = 2 * naggs;
    if !spec.agg.is_null() {
        for i in 0..naggs {
            // SAFETY: `spec.agg` covers `naggs` elements.
            at += unsafe { (*spec.agg.add(i)).nxcols.max(0) as usize };
        }
    }
    at
}
