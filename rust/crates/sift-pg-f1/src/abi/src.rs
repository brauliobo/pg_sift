use crate::abi::engine::CSiftVis;
use crate::abi::ws::{
    SIFT_AGG_MAX_COLS, SIFT_AGG_MAX_MASKS, SIFT_F1_MAX_ELEM_ARRAYS, SIFT_F1_MAX_ELEM_COLS, SIFT_F1_MAX_TYPE_TESTS,
    SiftF1ElemBatchC, SiftF1RelC, SiftF1SrcElemsC, SiftF1TypeTestC, SiftSrcUnitC, SiftSrcVecC, SiftVexprMaskInC,
};
pub use crate::consts::INDEX_MAX_KEYS;
use crate::core::SiftColBatchC;
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::src_zone::{SiftColPruneC, SiftSrcPruneC};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::scan::{
    COL_TEST_CACHE, ColCursorC, ColGOrdMemC, ColMemC, ColTestC, SIFT_GORD_PIN_MAX, SiftColCountersC, SiftColVisibilityC,
};
use crate::store_run::member::SiftF1MemberC;
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::SiftColValueC;
use crate::wbuf::{SiftCWbufKeysC, SiftCWbufTokenC, SiftSegEntryC};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel};
pub use sift_f1_store::abi_src_abi_types::{SIFT_F1_MAX_TEXT_TESTS, ScanKeyDataC, SiftColIndexStatsC, SiftRingC};
pub use sift_pg_agg_exec::shared::f1_abi_src::{SiftAggInColC, SiftAggInputC};
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
pub const SIFT_TOMB_MEMO: usize = 4;
pub const SIFT_F1_MAX_READ: usize =
    SIFT_AGG_MAX_COLS + SIFT_AGG_MAX_MASKS + SIFT_F1_MAX_ELEM_ARRAYS * (SIFT_F1_MAX_ELEM_COLS + 1);
/// C-ABI mirror of `SiftDirSnapshot` (`src/core/f1/page.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDirSnapshotC {
    pub meta: [u64; 88],
    pub version: u32,
    pub nsegs: c_int,
    pub partial: bool,
    pub chain: *mut u32,
    pub nchain: c_int,
}
impl SiftDirSnapshotC {
    /// # Safety
    /// The snapshot is a whole one: its `nsegs` entries follow it.
    #[inline]
    pub unsafe fn segs(&self) -> &[SiftSegEntryC] {
        // SAFETY: as the caller promises.
        unsafe { sift_pg_base::guard::opt_slice(core::ptr::from_ref(self).add(1).cast(), self.nsegs.max(0) as usize) }
    }
}
/// C-ABI mirror of `SiftAggSource` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggSourceC {
    pub next: *const c_void,
    pub skip: *const c_void,
    pub fetch: *const c_void,
    pub close: *const c_void,
    pub raise: *const c_void,
    pub granules: *const c_void,
}
/// C-ABI mirror of `SiftDeltaReader` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDeltaReaderC {
    pub snapshot: *mut sift_abi::HostSnap,
    pub source: *mut c_void,
    pub position: u32,
}
/// C-ABI mirror of `SiftF1TextTest` (`src/col/f1/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1TextTestC {
    pub leaf: c_int,
    pub q: *const sift_abi::handles::SiftTextQual,
    pub dict: *const c_void,
    pub pass: *mut bool,
}
/// C-ABI mirror of `SiftVec` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVecC {
    pub data: *mut u8,
    pub valid: *mut u64,
    pub sel: *mut u16,
    pub len: u16,
    pub all_valid: bool,
    pub dense: bool,
    pub r#type: c_int,
    pub scale: i16,
    pub dict: *const c_void,
    pub nan: *const u64,
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
}
sift_pg_base::from_zeros!(SiftVecC);
/// C-ABI mirror of `SiftF1Src` (`src/col/f1/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1SrcC {
    pub base: SiftAggSourceC,
    pub cx: *mut HostMemCtx,
    pub unit_cx: *mut HostMemCtx,
    pub batch_cx: *mut HostMemCtx,
    pub rels: SiftF1RelC,
    pub snap: *mut sift_abi::HostSnap,
    pub delta: SiftDeltaReaderC,
    pub rd: *const sift_abi::handles::SiftF1ReaderOps,
    pub src: *mut u8,
    pub units_read: u64,
    pub units_search: u64,
    pub rows_bridge: u64,
    pub rows_read: u64,
    pub rows_reread: u64,
    pub reread: [u64; SIFT_VEC_WORDS],
    pub r#in: SiftAggInputC,
    pub lay: *const SiftSrcLayoutC,
    pub col_leaf: [*const SiftSrcLeafC; SIFT_AGG_MAX_COLS],
    pub col_read: [c_int; SIFT_AGG_MAX_COLS],
    pub col_mem: [*mut SiftF1MemberC; SIFT_AGG_MAX_COLS],
    pub mem_att: [i16; SIFT_AGG_MAX_COLS],
    pub jkind: [u8; SIFT_AGG_MAX_COLS],
    pub jleaf: [*const SiftSrcLeafC; SIFT_AGG_MAX_COLS],
    pub unheld: [*mut u64; SIFT_AGG_MAX_COLS],
    pub has_unheld: [bool; SIFT_AGG_MAX_COLS],
    pub raises: [*mut u64; SIFT_AGG_MAX_COLS],
    pub has_raises: bool,
    pub jtag: [*mut u8; SIFT_AGG_MAX_COLS],
    pub jrootless: [bool; SIFT_AGG_MAX_COLS],
    pub ndocs: c_int,
    pub doc_col: [c_int; SIFT_AGG_MAX_COLS],
    pub doc_att: [i16; SIFT_AGG_MAX_COLS],
    pub mask_leaf: [*const SiftSrcLeafC; SIFT_AGG_MAX_MASKS],
    pub mask_read: [c_int; SIFT_AGG_MAX_MASKS],
    pub nread: c_int,
    pub read_leaf: [c_int; SIFT_F1_MAX_READ],
    pub read_vec: [SiftSrcVecC; SIFT_F1_MAX_READ],
    pub nelem: c_int,
    pub elem: [SiftF1SrcElemsC; SIFT_F1_MAX_ELEM_ARRAYS],
    pub elem_batch: [*const SiftF1ElemBatchC; SIFT_F1_MAX_ELEM_ARRAYS],
    pub unit: SiftSrcUnitC,
    pub in_unit: bool,
    pub vet_unit: bool,
    pub vet_from: c_int,
    pub bits: *mut u64,
    pub pos: c_int,
    pub quals: *mut sift_pg_agg_exec::abi::agg::CSiftAggVexpr,
    pub prune: *const SiftSrcPruneC,
    pub nprune: c_int,
    pub view: *const c_void,
    pub bridge: *const c_void,
    pub hot: *const c_void,
    pub cube: *const c_void,
    pub tid_range: bool,
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub ntypes: c_int,
    pub types: [SiftF1TypeTestC; SIFT_F1_MAX_TYPE_TESTS],
    pub ntexts: c_int,
    pub texts: [SiftF1TextTestC; SIFT_F1_MAX_TEXT_TESTS],
    pub score_col: c_int,
    pub kept: [u64; SIFT_VEC_WORDS],
    pub score: [f32; SIFT_VEC_LEN],
    pub vctx: *mut c_void,
    pub fslot: *mut sift_abi::HostSlot,
    pub doc_estate: *mut sift_abi::PgExecutorState,
    pub doc_expr: *mut *mut sift_pg_base::sys::pg::ExprState,
    pub index_fetch: *mut sift_pg_base::sys::pg::IndexFetchTableData,
    pub vec: [SiftVecC; SIFT_AGG_MAX_COLS],
    pub data: [*mut c_void; SIFT_AGG_MAX_COLS],
    pub valid: [*mut u64; SIFT_AGG_MAX_COLS],
    pub nan: [*mut u64; SIFT_AGG_MAX_COLS],
    pub has_nan: [bool; SIFT_AGG_MAX_COLS],
    pub typlen: [i16; SIFT_AGG_MAX_COLS],
    pub typbyval: [bool; SIFT_AGG_MAX_COLS],
    pub masks: [SiftVexprMaskInC; SIFT_AGG_MAX_MASKS],
    pub mbits: [*mut u64; SIFT_AGG_MAX_MASKS],
    pub mvalid: [*mut u64; SIFT_AGG_MAX_MASKS],
    pub mask: [u64; SIFT_VEC_WORDS],
    pub tag: [u64; SIFT_VEC_LEN],
    pub ords: [u32; SIFT_VEC_LEN],
    pub tids: [CItemPointerData; SIFT_VEC_LEN],
}
/// C-ABI mirror of `SiftTombMemo` (`src/core/f1/tomb/tomb.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftTombMemoC {
    pub xid: [u32; SIFT_TOMB_MEMO],
    pub verdict: [u8; SIFT_TOMB_MEMO],
    pub ring: SiftRingC,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftColSourceC {
    heap: *mut HostRel,
    index: *mut HostRel,
    pub mcxt: *mut HostMemCtx,
    pub arena: *mut HostMemCtx,
    pub scan: *mut HostMemCtx,
    pub snap: *mut sift_abi::HostSnap,
    pub flags: u32,
    pub schema: *const SiftColSchema,
    pub dir_checked: u32,
    pub dir_current: bool,
    pub keys: SiftKeyRangeC,
    pub dirbuf: c_int,
    pub vis: CSiftVis,
    pub visibility: SiftColVisibilityC,
    pub hflog: *mut sift_abi::HostF1Log,
    pub hfmemo: SiftTombMemoC,
    pub hfgen: u64,
    pub hfblocks: *mut c_void,
    pub dvov: *mut c_void,
    pub hf: c_int,
    pub begun: bool,
    pub super_flag: bool,
    pub gxcx: *mut HostMemCtx,
    pub gcx: *mut HostMemCtx,
    pub sd_map: *mut c_void,
    pub chunk_units: *mut u32,
    pub units_loaded: u32,
    pub plan_want: *mut u8,
    pub plan_cold: bool,
    pub ahead_kept: *mut u64,
    pub nseg: c_int,
    pub seg: *mut ColCursorC,
    pub chead: *mut u64,
    pub nchead: c_int,
    pub hvalid: bool,
    pub hstale: bool,
    pub bound: *const c_void,
    pub bound_col: c_int,
    pub back: bool,
    pub mem: *mut ColMemC,
    pub nmem: c_int,
    pub memseq: u32,
    pub capmem: c_int,
    pub mem_loaded: bool,
    pub mem_partial: bool,
    pub mem_keys: SiftCWbufKeysC,
    pub gb: *mut *mut SiftColBatchC,
    pub ngb: c_int,
    pub gb_leaf: c_int,
    pub gb_gleaf: c_int,
    pub gfsrc: bool,
    pub gf_leaf: c_int,
    pub gf_gleaf: c_int,
    pub gf_n: c_int,
    pub gf_vals: [i64; SIFT_GORD_PIN_MAX],
    pub gfmem: [*mut ColGOrdMemC; SIFT_GORD_PIN_MAX],
    pub wtok: *mut SiftCWbufTokenC,
    pub nwtok: c_int,
    pub order: *mut *mut ColMemC,
    pub norder: c_int,
    pub ocur: c_int,
    pub heap_sbs: u32,
    pub unit_seg: *mut c_void,
    pub inl_seq: u64,
    pub sigcx: *mut HostMemCtx,
    pub sig: *mut SiftColPredC,
    pub nsig: c_int,
    pub sigsrc: *mut *const SiftColValueC,
    pub sigtest: *mut *mut SiftCTestC,
    pub sigzone: *const SiftColPruneC,
    pub sig_gen: u32,
    pub counted: u32,
    pub ntests: c_int,
    pub test_ring: SiftRingC,
    pub cnt: SiftColCountersC,
    pub ptid: *mut u64,
    pub ptid_unsorted: bool,
    pub nptid: u32,
    pub capptid: u32,
    pub pstream: c_int,
    pub gpin_leaf: c_int,
    pub galeaf1: c_int,
    pub gpin_n: c_int,
    pub gpin_vals: [i64; SIFT_GORD_PIN_MAX],
    pub dir: *mut SiftDirSnapshotC,
    pub gper: c_int,
    pub gmem: [*mut ColGOrdMemC; SIFT_GORD_PIN_MAX],
    pub tests: [core::mem::MaybeUninit<ColTestC>; COL_TEST_CACHE],
}
impl SiftColSourceC {
    /// # Safety
    /// The context, schema and both open relations must outlive the source.
    /// A table scan supplies its heap as the storage relation.
    pub(crate) unsafe fn allocate<'a>(
        heap: &HostRel,
        index: &HostRel,
        schema: &SiftColSchema,
        mcxt: &HostMemCtx,
        flags: u32,
    ) -> Result<&'a mut Self, sift_host::SiftError> {
        // SAFETY: the context is alive, the new block has room for a source, and its zeroed fields are valid.
        unsafe {
            let parent = McxtRef::from_raw(mcxt.as_ptr());
            let src = crate::common::pg_alloc_aligned(Some(mcxt), size_of::<Self>(), 128, false)?;
            sift_pg_base::zero::zero_slice(src, offset_of!(Self, tests));
            let src = src.cast::<Self>();
            (*src).heap = heap.as_ptr();
            (*src).index = index.as_ptr();
            (*src).mcxt = mcxt.as_ptr();
            (*src).flags = flags;
            (*src).schema = schema;
            (*src).arena = PgMemCtx::growing(parent, c"sift_col arena")?.into_raw();
            (*src).scan = PgMemCtx::growing(parent, c"sift_col scan")?.into_raw();
            Ok(&mut *src)
        }
    }

    pub(crate) fn storage(&self) -> &HostRel {
        unsafe { &*self.index }
    }

    pub(crate) fn heap(&self) -> &HostRel {
        unsafe { &*self.heap }
    }
}
const _: () = {
    assert!(core::mem::size_of::<ScanKeyDataC>() == 72);
    assert!(core::mem::offset_of!(ScanKeyDataC, sk_flags) == 0);
    assert!(core::mem::offset_of!(ScanKeyDataC, sk_attno) == 4);
    assert!(core::mem::offset_of!(ScanKeyDataC, sk_strategy) == 6);
    assert!(core::mem::offset_of!(ScanKeyDataC, sk_subtype) == 8);
    assert!(core::mem::offset_of!(ScanKeyDataC, sk_collation) == 12);
    assert!(core::mem::offset_of!(ScanKeyDataC, sk_argument) == 64);
};
