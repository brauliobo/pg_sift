pub use crate::abi::consts::{SCV_CODE, SCV_I32, SCV_I64};
pub use crate::abi::consts_shared::SIFT_ARR_TEXT;
pub use crate::abi::consts_shared::{BT_EQUAL_STRATEGY, SK_ISNULL};
pub use crate::abi::consts_shared::{SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SSP_RANGE_LIST};
pub use crate::abi::consts_shared::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
pub(crate) use crate::consts::CASHOID;
pub use crate::consts::SIFT_F1_MAX_ELEM_COLS;
pub use crate::consts::{SCL_SCALAR, SCV_F64};
pub use crate::consts::{
    SIFT_AGG_MAX_COLS, SIFT_AGG_SCORE_ATTNO, SIFT_COLSRC_MAX_LEAVES, SIFT_PAGG_CAL, SIFT_SRC_CAL, SIFT_SRCZONE_MAX,
};
pub use crate::consts::{SIFT_COL_IDXPAD, SIFT_SRC_PAD};
pub use crate::consts::{SIFT_COLL_CODE, SIFT_COLL_F64, SIFT_COLL_I32, SIFT_COLL_I64};
pub use crate::consts::{SIFT_COLO_NOACL, SIFT_COLO_POINT_ROWS, SIFT_COLO_POINTS, SSN_ISNULL};
pub use crate::consts::{SIFT_COLZ_CONST, SIFT_COLZ_INLINE, SIFT_COLZ_NAN, SIFT_COLZ_OVERFLOW};
pub use crate::consts::{SIFT_SRC_MAX_MEAS, SIFT_SRC_MAX_RDIMS};
use crate::core::SiftCZoneC;
use crate::core::src_zone::{SiftColPruneC, SiftSrcPruneC, SiftSrcZoneTestsC};
use crate::core::store_card::SiftSrcLayoutC;
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::SiftColDictC;
pub use crate::table::col::runs::SIFT_CRUN_HEAD_MAX;
pub use crate::table::col_am::preds::{COL_STRAT_JSONB_EXISTS, COL_STRAT_JSONB_TYPE};
pub(crate) use crate::table::col_am::preds_core::{SIFT_COL_ROUND_DOWN, SIFT_COL_ROUND_UP};
pub use crate::table::common::SK_SEARCHARRAY;
use core::ffi::{c_char, c_int, c_void};
pub use sift_abi::agg::JSON_EXTRACT_RAISES;
pub use sift_abi::agg::{
    SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SVEC_BOOL, SVEC_DATUM, SVEC_F64,
    SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW,
};
pub use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE,
    SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL, SIFT_COL_CMP_SHAPE,
};
use sift_abi::{HostMemCtx, HostRel};
pub use sift_f1_store::ws_abi_consts::*;
pub use sift_f1_store::ws_abi_types::{
    SiftAggGranCountsC, SiftF1TypeTestC, SiftSrcRollupNeedMeasC, SiftStarRangeC, SiftStoreAttC, SiftStoreStatsC,
};
pub use sift_pg_agg_exec::shared::f1_abi_ws::SIFT_AGG_MAX_MASKS;
pub use sift_pg_core::sys::root::col::abi::SIFT_COLW_NONE;
pub use sift_pg_core::sys::root::col::abi::SIFT_COLW_NONNULL;
pub use sift_pg_core::sys::root::col::abi::SIFT_COLW_SHAPE;
#[inline]
pub const fn col_ovf_bit(i: c_int) -> u32 {
    if i >= 31 { 1u32 << 31 } else { 1u32 << (i as u32) }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcWideC {
    pub cxt: *mut HostMemCtx,
    pub n: u32,
    pub cap: u32,
    pub codes: *mut u32,
    pub isnull: *mut u8,
    pub has_null: bool,
    pub nd: u32,
    pub dcap: u32,
    pub off: *mut u32,
    pub bytes: *mut c_char,
    pub blen: usize,
    pub bcap: usize,
    pub nslot: u32,
    pub slot: *mut u32,
    pub key: *mut u64,
    pub txt: *mut c_char,
}
pub use sift_pg_col::host::types::{SiftColSelC, SiftColUnitC, SiftColVecC, SiftColWTestC};
pub struct SiftSrcSelC<'a> {
    keep: Option<&'a sift_pg_base::abi::engine::SiftFilter>,
    pub compact: bool,
    pub sel: SiftColSelC,
    pub nrow: u32,
    pub units_skipped: i64,
    mcxt: sift_pg_base::pg::McxtRef<'a>,
    idx: &'a mut [u32],
    pub heapoid: u32,
}
impl<'a> SiftSrcSelC<'a> {
    pub fn new(mcxt: sift_pg_base::pg::McxtRef<'a>, heapoid: u32) -> Self {
        Self {
            keep: None,
            compact: false,
            sel: SiftColSelC::default(),
            nrow: 0,
            units_skipped: 0,
            mcxt,
            idx: &mut [],
            heapoid,
        }
    }
    #[inline]
    pub const fn mcxt(&self) -> sift_pg_base::pg::McxtRef<'a> {
        self.mcxt
    }
    #[inline]
    pub const fn has_keep(&self) -> bool {
        self.keep.is_some()
    }
    #[inline]
    pub const fn keep(&self) -> Option<&'a sift_pg_base::abi::engine::SiftFilter> {
        self.keep
    }
    #[inline]
    pub fn set_keep(&mut self, keep: Option<&'a sift_pg_base::abi::engine::SiftFilter>) {
        self.keep = keep;
    }
    #[inline]
    pub fn idx(&self) -> &[u32] {
        &self.idx[..self.sel.count as usize]
    }
    pub(crate) fn ensure_idx(&mut self, need: usize) -> Result<&mut [u32], sift_host::SiftError> {
        use sift_pg_base::pg::McxtOps;
        if self.idx.len() < need {
            self.idx = self.mcxt.alloc_zeroed_slice(need.max(1024))?;
        }
        Ok(self.idx)
    }
}
impl core::fmt::Debug for SiftSrcSelC<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftSrcSelC")
            .field("compact", &self.compact)
            .field("nrow", &self.nrow)
            .field("units_skipped", &self.units_skipped)
            .field("heapoid", &self.heapoid)
            .finish_non_exhaustive()
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColLaneInfoC {
    pub n: u32,
    pub nulls: bool,
    pub ovf: bool,
    pub dict: SiftColDictC,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColZoneC {
    pub min: i64,
    pub max: i64,
    pub sum_i: i64,
    pub sum_f: f64,
    pub nvals: u32,
    pub nnull: u32,
    pub nosum: bool,
    pub has_nan: bool,
    pub is_const: bool,
    pub has_ovf: bool,
    pub inline_vals: bool,
    pub pad_45: [u8; 3],
}
sift_pg_base::from_zeros!(SiftColZoneC);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcDictC {
    pub id: *const c_void,
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub order: Option<unsafe extern "C" fn(octx: *const c_void, rows: u64) -> *const u32>,
    pub octx: *const c_void,
    pub get:
        Option<unsafe extern "C" fn(gctx: *const c_void, code: u32, len: *mut u32, buf: *mut c_char) -> *const c_char>,
    pub full: Option<unsafe extern "C" fn(gctx: *const c_void, self_ptr: *mut SiftSrcDictC)>,
    pub gctx: *const c_void,
}
impl Default for SiftSrcDictC {
    fn default() -> Self {
        sift_pg_base::zero::FromZeros::new_zeroed()
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSrcVecC {
    pub data: *const u8,
    pub isnull: *const u8,
    pub dict: *const SiftSrcDictC,
    pub n: i64,
    pub ovf: *const u64,
    pub eoff: *const u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcBufC {
    pub data: *mut u8,
    pub isnull: *mut u8,
    pub ovf: *mut u64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcLeafBufC {
    pub cap: usize,
    pub data: *mut u8,
    pub isnull: *mut u8,
    pub ovf: *mut u64,
}
sift_pg_base::from_zeros!(SiftSrcWideC, SiftSrcDictC, SiftSrcLeafBufC);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSrcUnitC {
    pub sb: u32,
    pub nrow: c_int,
    pub nsu: u32,
    pub priv_ptr: *mut c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSrcZoneC {
    pub min: i64,
    pub max: i64,
    pub nvals: u32,
    pub nnull: u32,
    pub inexact: bool,
}
sift_pg_base::from_zeros!(SiftSrcUnitC, SiftSrcZoneC);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcUnitAggC {
    pub nvals: i64,
    pub nnull: i64,
    pub has_minmax: bool,
    pub min: i64,
    pub max: i64,
    pub min_f: f64,
    pub max_f: f64,
    pub has_sums: bool,
    pub sum: [u64; 2],
    pub sumsq: [u64; 2],
    pub sum_f: f64,
    pub has_nan: bool,
    pub overflow: bool,
    pub is_const: bool,
    pub loose: bool,
}
sift_pg_base::from_zeros!(SiftSrcUnitAggC);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcPresenceC {
    pub wbase: i64,
    pub nwords: u64,
    pub words: *const u8,
    pub nkeys: u32,
    pub keys: *const i64,
}
impl Default for SiftSrcPresenceC {
    fn default() -> Self {
        Self { wbase: 0, nwords: 0, words: core::ptr::null(), nkeys: 0, keys: core::ptr::null() }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcHistC {
    pub ngroups: u32,
    pub has_null: bool,
    pub key: *const i64,
    pub dict: *const SiftSrcDictC,
    pub count: *const u32,
    pub nmeas: c_int,
    pub meas: [c_int; SIFT_SRC_MAX_MEAS],
    pub nn: [*const u32; SIFT_SRC_MAX_MEAS],
    pub sum: [*const [u64; 2]; SIFT_SRC_MAX_MEAS],
    pub sumf: [*const f64; SIFT_SRC_MAX_MEAS],
    pub min: [*const i64; SIFT_SRC_MAX_MEAS],
    pub max: [*const i64; SIFT_SRC_MAX_MEAS],
    pub grain: c_int,
}
sift_pg_base::from_zeros!(SiftSrcHistC);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcRollupC {
    pub ntuples: u32,
    pub ndims: c_int,
    pub dim: [c_int; SIFT_SRC_MAX_RDIMS],
    pub key: [*const i64; SIFT_SRC_MAX_RDIMS],
    pub isnull: [*const u8; SIFT_SRC_MAX_RDIMS],
    pub dict: [*const SiftSrcDictC; SIFT_SRC_MAX_RDIMS],
    pub count: *const u32,
    pub nmeas: c_int,
    pub meas: [c_int; SIFT_SRC_MAX_MEAS],
    pub nn: [*const u32; SIFT_SRC_MAX_MEAS],
    pub sum: [*const [u64; 2]; SIFT_SRC_MAX_MEAS],
    pub sumf: [*const f64; SIFT_SRC_MAX_MEAS],
    pub min: [*const i64; SIFT_SRC_MAX_MEAS],
    pub max: [*const i64; SIFT_SRC_MAX_MEAS],
    pub minf: [*const f64; SIFT_SRC_MAX_MEAS],
    pub maxf: [*const f64; SIFT_SRC_MAX_MEAS],
}
sift_pg_base::from_zeros!(SiftSrcRollupC);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSrcRollupNeedC {
    pub all: bool,
    pub ndims: c_int,
    pub dim: [c_int; SIFT_SRC_MAX_RDIMS + SIFT_SRC_MAX_MEAS],
    pub nmeas: c_int,
    pub meas: [SiftSrcRollupNeedMeasC; SIFT_SRC_MAX_MEAS],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCHeadEntC {
    pub key: i64,
    pub addr: u64,
}
sift_pg_base::from_zeros!(SiftCHeadEntC);
pub use crate::table::col::runs::SiftCRunC;
pub struct SiftF1IdxC<'cx> {
    cs: &'cx mut crate::abi::src::SiftColSourceC,
    pub unit: SiftColUnitC,
    lay: &'cx SiftSrcLayoutC,
    cxt: sift_pg_base::pg::McxtRef<'cx>,
    dict: &'cx mut [SiftSrcDictC],
    hcx: Option<core::mem::ManuallyDrop<sift_pg_base::pg::PgMemCtx<'cx>>>,
    pub hdict: SiftSrcDictC,
    pub rdict: [SiftSrcDictC; SIFT_SRC_MAX_RDIMS],
    buf: &'cx mut [SiftSrcLeafBufC],
    leaves: &'cx [crate::core::store_card::SiftSrcLeafC],
    index: &'cx HostRel,
    pub sel: SiftSrcSelC<'cx>,
    pub zones: SiftSrcZoneTestsC,
    elems: Option<&'cx SiftColPruneC>,
    zbuf: &'cx mut [SiftColPruneC],
    wide: &'cx mut [SiftSrcWideC],
    wgen: &'cx mut [u64],
    pub ugen: u64,
    pub wseq: u64,
}
impl core::fmt::Debug for SiftF1IdxC<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftF1IdxC")
            .field("unit", &self.unit)
            .field("ugen", &self.ugen)
            .field("wseq", &self.wseq)
            .finish_non_exhaustive()
    }
}
impl<'cx> SiftF1IdxC<'cx> {
    pub(crate) fn new(
        cs: &'cx mut crate::abi::src::SiftColSourceC,
        lay: &'cx SiftSrcLayoutC,
        leaves: &'cx [crate::core::store_card::SiftSrcLeafC],
        cxt: sift_pg_base::pg::McxtRef<'cx>,
        index: &'cx HostRel,
        heapoid: u32,
    ) -> Result<Self, sift_host::SiftError> {
        use sift_pg_base::pg::McxtOps;
        let n = leaves.len();
        Ok(Self {
            cs,
            unit: SiftColUnitC::default(),
            lay,
            cxt,
            dict: cxt.alloc_zeroed_slice(n)?,
            hcx: None,
            hdict: SiftSrcDictC::default(),
            rdict: [SiftSrcDictC::default(); SIFT_SRC_MAX_RDIMS],
            buf: cxt.alloc_zeroed_slice(n)?,
            leaves,
            index,
            sel: SiftSrcSelC::new(cxt, heapoid),
            zones: crate::core::src_zone::SiftSrcZoneTestsC {
                zfor: core::ptr::null(),
                zone: core::ptr::null_mut(),
                nzone: 0,
                zpred: core::ptr::null_mut(),
                nzpred: 0,
                zvals: [core::ptr::null(); SIFT_SRCZONE_MAX],
            },
            elems: None,
            zbuf: &mut [],
            wide: cxt.alloc_zeroed_slice(n)?,
            wgen: cxt.alloc_zeroed_slice(n)?,
            ugen: 1,
            wseq: 0,
        })
    }
    #[inline]
    pub fn cs(&self) -> &crate::abi::src::SiftColSourceC {
        self.cs
    }
    #[inline]
    pub fn cs_mut(&mut self) -> &mut crate::abi::src::SiftColSourceC {
        self.cs
    }
    #[inline]
    pub const fn lay(&self) -> &'cx SiftSrcLayoutC {
        self.lay
    }
    #[inline]
    pub fn leaf(&self, idx: usize) -> &crate::core::store_card::SiftSrcLeafC {
        &self.leaves[idx]
    }
    #[inline]
    pub const fn cxt(&self) -> sift_pg_base::pg::McxtRef<'cx> {
        self.cxt
    }
    #[inline]
    pub const fn index(&self) -> &'cx HostRel {
        self.index
    }
    #[inline]
    pub fn is_wide(&self, idx: usize) -> bool {
        self.leaf(idx).wide
    }
    #[inline]
    pub const fn elems(&self) -> Option<&'cx SiftColPruneC> {
        self.elems
    }
    #[inline]
    pub fn set_elems(&mut self, elems: Option<&'cx SiftColPruneC>) {
        self.elems = elems;
    }
    pub(crate) fn ensure_zbuf(&mut self, need: usize) -> Result<&mut [SiftColPruneC], sift_host::SiftError> {
        use sift_pg_base::pg::McxtOps;
        if self.zbuf.len() < need {
            self.zbuf = self.cxt.alloc_zeroed_slice(need)?;
        }
        Ok(self.zbuf)
    }
    pub(crate) fn hist_cx_parts(
        &mut self,
    ) -> Result<
        (
            sift_pg_base::pg::McxtRef<'_>,
            &crate::abi::src::SiftColSourceC,
            &SiftColUnitC,
            &mut SiftSrcDictC,
            &mut [SiftSrcDictC; SIFT_SRC_MAX_RDIMS],
        ),
        sift_host::SiftError,
    > {
        let hcx = match &mut self.hcx {
            Some(hcx) => hcx,
            slot @ None => {
                let cx = sift_pg_base::pg::PgMemCtx::growing(self.cxt, c"sift f1 histogram")?;
                slot.insert(core::mem::ManuallyDrop::new(cx))
            }
        };
        hcx.reset()?;
        Ok((hcx.mcxt(), self.cs, &self.unit, &mut self.hdict, &mut self.rdict))
    }
    pub(crate) fn read_parts(
        &mut self,
        idx: usize,
    ) -> (
        sift_pg_base::pg::McxtRef<'cx>,
        &'cx crate::core::store_card::SiftSrcLeafC,
        &SiftSrcSelC<'cx>,
        &SiftColUnitC,
        &mut SiftSrcLeafBufC,
        &mut SiftSrcDictC,
    ) {
        (self.cxt, &self.leaves[idx], &self.sel, &self.unit, &mut self.buf[idx], &mut self.dict[idx])
    }
    pub(crate) fn wide_parts(
        &mut self,
        idx: usize,
    ) -> (
        sift_pg_base::pg::McxtRef<'cx>,
        &crate::abi::src::SiftColSourceC,
        &SiftSrcSelC<'cx>,
        &SiftColUnitC,
        &mut SiftSrcWideC,
        &mut u64,
        &mut SiftSrcDictC,
        u64,
        &mut u64,
    ) {
        (
            self.cxt,
            self.cs,
            &self.sel,
            &self.unit,
            &mut self.wide[idx],
            &mut self.wgen[idx],
            &mut self.dict[idx],
            self.ugen,
            &mut self.wseq,
        )
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColLeafMemoC {
    pub leaves: *const c_void,
    pub scope_leaves: *const c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1RangeC {
    pub view: *const c_void,
    pub sb_lo: u32,
    pub sb_hi: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1ElemSpecC {
    pub objects: bool,
    pub image: u32,
    pub null_arrays: bool,
    pub none_is_null: bool,
    pub group_leaf: c_int,
    pub nchild: c_int,
    pub child_leaf: [c_int; SIFT_F1_MAX_ELEM_COLS],
    pub child_type: [c_int; SIFT_F1_MAX_ELEM_COLS],
    pub child_kind: [bool; SIFT_F1_MAX_ELEM_COLS],
    pub child_null_raises: [bool; SIFT_F1_MAX_ELEM_COLS],
    pub child_int_bits: [u8; SIFT_F1_MAX_ELEM_COLS],
}
sift_pg_base::from_zeros!(SiftF1ElemSpecC);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftArrayLayoutC {
    pub n_parents: c_int,
    pub n_elems: u32,
    pub block_elem_off: *const u32,
    pub lengths: *const u32,
    pub offsets: *const u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1ElemBatchC {
    pub layout: SiftArrayLayoutC,
    pub poison: *const u64,
    pub doc_valid: *const u64,
    pub child_data: [*const c_void; SIFT_F1_MAX_ELEM_COLS],
    pub child_valid: [*const u64; SIFT_F1_MAX_ELEM_COLS],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1ScanC {
    pub range: *const SiftF1RangeC,
    pub keep: *const c_void,
    pub elem: *const SiftF1ElemSpecC,
    pub nelem: c_int,
    pub bridge: *const c_void,
    pub ntypes: c_int,
    pub types: [SiftF1TypeTestC; SIFT_F1_MAX_TYPE_TESTS],
    pub nprunes: c_int,
    pub prunes: *mut SiftSrcPruneC,
    pub cube: *const c_void,
    pub texts: *const c_void,
    pub tid_range: bool,
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub bound: *const c_void,
    pub bound_att: c_int,
    pub elems: *const SiftColPruneC,
}
sift_pg_base::from_zeros!(SiftF1ScanC);
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftStrViewC {
    pub len: u32,
    pub prefix: [u8; 4],
    pub u: [u8; 8],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1RelC {
    pub rel: *mut HostRel,
    pub heap: *mut HostRel,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStoreSchemaC {
    pub natts: c_int,
    pub is_table: bool,
    pub has_jsonb: bool,
    pub atts: *mut SiftStoreAttC,
    pub leaves: *mut SiftColSchema,
    pub att_first: *mut c_int,
    pub att_nleaves: *mut c_int,
    pub att_opfamily: *mut u32,
    pub leaf_kinds: *mut c_int,
    pub leaf_hints: *mut u8,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcBoundC {
    pub slot: c_int,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub nvals: c_int,
    pub vals: *const i64,
    pub isnull: bool,
}
sift_pg_base::from_zeros!(SiftSrcBoundC);
pub use sift_pg_base::abi::sift_types::SiftParPlanC;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftUnitZoneC {
    pub min: i64,
    pub max: i64,
    pub rows: u32,
    pub nnull: u32,
    pub pad_24: [u8; 24],
    pub exact: bool,
    pub vals: bool,
    pub pad_50: [u8; 6],
}
sift_pg_base::from_zeros!(SiftUnitZoneC);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggJsonValueC {
    pub text: *const c_char,
    pub tlen: u32,
    pub value: usize,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStarPushC {
    pub kind: c_int,
    pub pad_4: [u8; 44],
    pub nranges: c_int,
    pub ranges: *const SiftStarRangeC,
    pub pad_64: u64,
}
sift_pg_base::from_zeros!(SiftStarPushC);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVexprMaskInC {
    pub bits: *const u64,
    pub valid: *const u64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftAggBatchC {
    pub n: u16,
    pub col: *const c_void,
    pub masks: *const SiftVexprMaskInC,
    pub mask: *const u64,
    pub tag: *const u64,
    pub pad_40: u64,
}
sift_pg_base::from_zeros!(SiftAggBatchC);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1SrcElemsC {
    pub elems: *mut c_void,
    pub group: c_int,
    pub nchild: c_int,
    pub child: [c_int; SIFT_F1_MAX_ELEM_COLS],
}
mod array_hooks;
mod column_hooks;
mod plan_hooks;
pub(crate) use array_hooks::*;
pub use plan_hooks::*;
impl SiftStrViewC {
    /// A view of `bytes`, which holds the address of more than 12 of them.
    #[inline]
    pub fn make(bytes: &[u8]) -> Self {
        let mut sv = Self { len: bytes.len() as u32, prefix: [0; 4], u: [0; 8] };
        let head = bytes.len().min(4);
        sv.prefix[..head].copy_from_slice(&bytes[..head]);
        if bytes.len() > 12 {
            sv.u = (bytes.as_ptr() as usize).to_ne_bytes();
        } else if bytes.len() > 4 {
            sv.u[..bytes.len() - 4].copy_from_slice(&bytes[4..]);
        }
        sv
    }
}
