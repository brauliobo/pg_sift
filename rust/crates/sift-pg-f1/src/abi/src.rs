use crate::abi::engine::CSiftVis;
use crate::abi::ws::{
    SIFT_AGG_MAX_COLS, SIFT_AGG_MAX_MASKS, SIFT_F1_MAX_ELEM_ARRAYS, SIFT_F1_MAX_ELEM_COLS, SIFT_F1_MAX_TYPE_TESTS,
    SiftF1ElemBatchC, SiftF1RelC, SiftF1SrcElemsC, SiftF1TypeTestC, SiftSrcUnitC, SiftSrcVecC, SiftVexprMaskInC,
};
pub use crate::consts::INDEX_MAX_KEYS;
use crate::core::SiftColBatchC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::src_zone::SiftSrcPruneC;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::scan::{ColCursor, DictionaryTest, SIFT_GORD_PIN_MAX, ScanBatch, SiftColCountersC, SiftColVisibilityC};
use crate::store_run::member::SiftF1MemberC;
use crate::table::col::api::SiftColSchema;
use crate::wbuf::{SiftCWbufKeysC, SiftCWbufTokenC, SiftSegEntryC};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr::NonNull;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel};
pub use sift_f1_store::abi_src_abi_types::{SIFT_F1_MAX_TEXT_TESTS, ScanKeyDataC, SiftColIndexStatsC, SiftRingC};
use sift_host::SiftError;
pub use sift_pg_agg_exec::shared::f1_abi_src::{SiftAggInColC, SiftAggInputC};
use sift_pg_base::pg::borrow::PgRef;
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
    pub fn segs(&self) -> &[SiftSegEntryC] {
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
#[derive(Copy, Clone, Debug, Default)]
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
#[derive(Debug)]
pub struct SiftF1SrcC<'a> {
    pub base: SiftAggSourceC,
    pub cx: McxtRef<'a>,
    unit_cx: NonNull<HostMemCtx>,
    batch_cx: NonNull<HostMemCtx>,
    pub rels: SiftF1RelC,
    snap: Option<PgRef<'a, sift_abi::HostSnap>>,
    pub delta: SiftDeltaReaderC,
    pub rd: &'static crate::leaf::reader_vtables::SiftF1ReaderOpsC,
    pub src: Option<PgRef<'a, u8>>,
    pub units_read: u64,
    pub units_search: u64,
    pub rows_bridge: u64,
    pub rows_read: u64,
    pub rows_reread: u64,
    pub reread: [u64; SIFT_VEC_WORDS],
    pub r#in: SiftAggInputC,
    lay: &'a SiftSrcLayoutC,
    col_leaf: [Option<&'a SiftSrcLeafC>; SIFT_AGG_MAX_COLS],
    pub col_read: [c_int; SIFT_AGG_MAX_COLS],
    col_mem: [Option<NonNull<SiftF1MemberC<'a>>>; SIFT_AGG_MAX_COLS],
    pub mem_att: [i16; SIFT_AGG_MAX_COLS],
    pub jkind: [u8; SIFT_AGG_MAX_COLS],
    jleaf: [Option<&'a SiftSrcLeafC>; SIFT_AGG_MAX_COLS],
    unheld: [Option<&'a [Cell<u64>; SIFT_VEC_WORDS]>; SIFT_AGG_MAX_COLS],
    pub has_unheld: [bool; SIFT_AGG_MAX_COLS],
    raises: [Option<&'a [Cell<u64>; SIFT_VEC_WORDS]>; SIFT_AGG_MAX_COLS],
    pub has_raises: bool,
    jtag: [Option<NonNull<u8>>; SIFT_AGG_MAX_COLS],
    pub jrootless: [bool; SIFT_AGG_MAX_COLS],
    pub ndocs: c_int,
    pub doc_col: [c_int; SIFT_AGG_MAX_COLS],
    pub doc_att: [i16; SIFT_AGG_MAX_COLS],
    mask_leaf: [Option<&'a SiftSrcLeafC>; SIFT_AGG_MAX_MASKS],
    pub mask_read: [c_int; SIFT_AGG_MAX_MASKS],
    pub nread: c_int,
    pub read_leaf: [c_int; SIFT_F1_MAX_READ],
    pub read_vec: [SiftSrcVecC; SIFT_F1_MAX_READ],
    pub nelem: c_int,
    pub elem: [SiftF1SrcElemsC; SIFT_F1_MAX_ELEM_ARRAYS],
    elem_batch: [Option<NonNull<SiftF1ElemBatchC>>; SIFT_F1_MAX_ELEM_ARRAYS],
    pub unit: SiftSrcUnitC,
    pub in_unit: bool,
    pub vet_unit: bool,
    pub vet_from: c_int,
    bits: Option<NonNull<u64>>,
    pub pos: c_int,
    pub quals: Option<PgRef<'a, sift_pg_agg_exec::abi::agg::CSiftAggVexpr>>,
    prune: Option<NonNull<SiftSrcPruneC>>,
    nprune: c_int,
    view: Option<PgRef<'a, c_void>>,
    bridge: Option<&'a sift_abi::handles::SiftTidBridge>,
    hot: Option<PgRef<'a, sift_abi::handles::SiftTombLog>>,
    cube: Option<PgRef<'a, sift_abi::handles::SiftF1UnitSink>>,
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
    pub vctx: Option<NonNull<sift_abi::handles::SiftVexprCtx>>,
    pub fslot: Option<PgRef<'a, sift_abi::HostSlot>>,
    pub doc_estate: Option<PgRef<'a, sift_abi::PgExecutorState>>,
    doc_expr: Option<NonNull<Option<NonNull<sift_pg_base::sys::pg::ExprState>>>>,
    pub index_fetch: Option<PgRef<'a, sift_pg_base::sys::pg::IndexFetchTableData>>,
    pub vec: [SiftVecC; SIFT_AGG_MAX_COLS],
    data: [Option<NonNull<c_void>>; SIFT_AGG_MAX_COLS],
    valid: [Option<&'a [Cell<u64>; SIFT_VEC_WORDS]>; SIFT_AGG_MAX_COLS],
    nan: [Option<&'a [Cell<u64>; SIFT_VEC_WORDS]>; SIFT_AGG_MAX_COLS],
    pub has_nan: [bool; SIFT_AGG_MAX_COLS],
    pub typlen: [i16; SIFT_AGG_MAX_COLS],
    pub typbyval: [bool; SIFT_AGG_MAX_COLS],
    pub masks: [SiftVexprMaskInC; SIFT_AGG_MAX_MASKS],
    mbits: [Option<&'a [Cell<u64>; SIFT_VEC_WORDS]>; SIFT_AGG_MAX_MASKS],
    mvalid: [Option<&'a [Cell<u64>; SIFT_VEC_WORDS]>; SIFT_AGG_MAX_MASKS],
    pub mask: [u64; SIFT_VEC_WORDS],
    pub tag: [u64; SIFT_VEC_LEN],
    pub ords: [u32; SIFT_VEC_LEN],
    pub tids: [CItemPointerData; SIFT_VEC_LEN],
}

impl<'a> SiftF1SrcC<'a> {
    #[cfg(feature = "host-pg")]
    pub(crate) unsafe fn set_src(&mut self, src: *mut c_void) {
        self.src = unsafe { PgRef::from_raw(src.cast()) };
    }
    #[cfg(feature = "host-pg")]
    pub(crate) unsafe fn delta_next_unit(&mut self) -> *const c_void {
        let Some(src) = self.src.and_then(|p| unsafe { PgRef::from_raw(p.as_ptr().cast()) }) else {
            return core::ptr::null();
        };
        if (self.rd.next)(src, &mut self.unit) { (&raw const self.unit).cast() } else { core::ptr::null() }
    }
    #[cfg(feature = "host-pg")]
    pub(crate) unsafe fn delta_live_bits(&self, unit: u32) -> *const c_void {
        debug_assert_eq!(unit, self.unit.sb);
        let nwords = (self.unit.nrow as usize).div_ceil(512) * 8;
        let bytes = nwords.saturating_mul(core::mem::size_of::<u64>());
        let bits =
            unsafe { sift_pg_sys::pg::MemoryContextAllocZero(self.unit_cx.as_ptr().cast(), bytes) }.cast::<u64>();
        if let Some(src) = self.src.and_then(|p| unsafe { PgRef::from_raw(p.as_ptr().cast()) }) {
            (self.rd.live)(src, &self.unit, unsafe { PgRef::from_raw(bits) });
        }
        bits.cast()
    }
    #[cfg(feature = "host-pg")]
    pub(crate) unsafe fn delta_close_reader(&mut self) {
        if let Some(src) = self.src.and_then(|p| unsafe { PgRef::from_raw(p.as_ptr().cast()) }) {
            (self.rd.close)(src);
        }
    }
    pub(crate) fn elem_batches(&self) -> &[Option<NonNull<SiftF1ElemBatchC>>] {
        &self.elem_batch
    }
    pub(crate) fn raised_columns(&self) -> &[Option<&'a [Cell<u64>; SIFT_VEC_WORDS]>] {
        &self.raises
    }
    pub(crate) fn set_elem_batch(&mut self, i: usize, batch: &SiftF1ElemBatchC) {
        self.elem_batch[i] = Some(NonNull::from(batch));
    }
    pub(crate) fn set_member(&mut self, i: usize, member: &'a mut SiftF1MemberC<'a>) {
        self.col_mem[i] = Some(NonNull::from(member));
    }
    pub(crate) fn set_agg_in_vec(&mut self, i: usize, n: u16) {
        let ic = &self.r#in.col[i];
        let datum = ic.r#type as u32 == sift_abi::agg::SVEC_DATUM;
        self.vec[i] = SiftVecC {
            data: self.data[i].map_or(core::ptr::null_mut(), |p| p.as_ptr().cast()),
            valid: self.valid[i].map_or(core::ptr::null_mut(), |v| v.as_ptr().cast_mut().cast()),
            sel: core::ptr::null_mut(),
            len: n,
            all_valid: false,
            dense: true,
            r#type: ic.r#type,
            scale: ic.scale,
            dict: core::ptr::null(),
            nan: if self.has_nan[i] {
                self.nan[i].map_or(core::ptr::null(), |v| v.as_ptr().cast())
            } else {
                core::ptr::null()
            },
            typid: if datum { ic.typid } else { 0 },
            typlen: if datum { self.typlen[i] } else { 0 },
            typbyval: datum && self.typbyval[i],
        };
    }
    pub(crate) fn allocate_source(
        cx: McxtRef<'a>,
        reader: crate::store_run::F1Reader,
        layout: &'a SiftSrcLayoutC,
    ) -> Result<sift_pg_base::pg::PgBox<'a, Self>, SiftError> {
        let unit = crate::common::allocset_create(Some(cx), c"sift f1 source unit")?.into_raw();
        let batch = crate::common::allocset_create(Some(cx), c"sift f1 source batch")?.into_raw();
        let source = sift_pg_base::pg::mem::alloc_typed_in::<Self>(cx.as_ptr(), 1, true)?;
        // SAFETY: initialize all mandatory references in the zeroed allocation before borrowing it.
        unsafe {
            (&raw mut (*source).cx).write(cx);
            (&raw mut (*source).unit_cx)
                .write(NonNull::new(unit).ok_or_else(|| SiftError::invariant("missing unit context"))?);
            (&raw mut (*source).batch_cx)
                .write(NonNull::new(batch).ok_or_else(|| SiftError::invariant("missing batch context"))?);
            (&raw mut (*source).rd).write(reader.ops());
            (&raw mut (*source).lay).write(layout);
            sift_pg_base::pg::PgBox::from_raw(source).ok_or_else(|| SiftError::invariant("missing scan source"))
        }
    }
    pub(crate) fn allocate_doc_exprs(&mut self) -> Result<(), sift_host::SiftError> {
        let bytes = self.layout().natts as usize * size_of::<Option<NonNull<sift_pg_base::sys::pg::ExprState>>>();
        self.doc_expr = NonNull::new(crate::root::pg_callbacks::palloc_cur(bytes, true)?.as_mut_ptr().cast());
        Ok(())
    }
    pub(crate) fn doc_exprs(&mut self) -> Result<&mut [Option<NonNull<sift_pg_base::sys::pg::ExprState>>], SiftError> {
        let expressions = self.doc_expr.ok_or_else(|| SiftError::invariant("missing document expression slots"))?;
        // SAFETY: the executor allocates one zeroed entry for each attribute in this layout.
        Ok(unsafe { sift_pg_base::guard::opt_slice_mut(expressions.as_ptr(), self.layout().natts as usize) })
    }

    pub(crate) fn layout(&self) -> &'a SiftSrcLayoutC {
        self.lay
    }
    pub(crate) fn reader(&self) -> crate::store_run::F1Reader {
        if core::ptr::eq(self.rd, &crate::leaf::reader_vtables::sift_f1_idx_reader) {
            crate::store_run::F1Reader::Index
        } else {
            crate::store_run::F1Reader::Table
        }
    }
    pub(crate) fn column_leaf(&self, i: usize) -> Option<&'a SiftSrcLeafC> {
        self.col_leaf[i]
    }
    pub(crate) fn json_leaf(&self, i: usize) -> Result<&'a SiftSrcLeafC, SiftError> {
        self.jleaf[i].ok_or_else(|| SiftError::invariant("missing json leaf"))
    }
    pub(crate) fn mask_leaf(&self, i: usize) -> Result<&'a SiftSrcLeafC, SiftError> {
        self.mask_leaf[i].ok_or_else(|| SiftError::invariant("missing mask leaf"))
    }
    pub(crate) fn clear_bitmaps(&self) {
        for slots in [&self.valid, &self.nan, &self.unheld, &self.raises] {
            for bits in slots[..self.r#in.ncols as usize].iter().flatten() {
                for word in *bits {
                    word.set(0);
                }
            }
        }
        for slots in [&self.mbits, &self.mvalid] {
            for bits in slots[..self.r#in.nmasks as usize].iter().flatten() {
                for word in *bits {
                    word.set(0);
                }
            }
        }
    }
    pub(crate) fn valid_words(&self, i: usize) -> Result<&[Cell<u64>; SIFT_VEC_WORDS], SiftError> {
        self.valid[i].ok_or_else(|| SiftError::invariant("missing valid words"))
    }
    pub(crate) fn is_unheld(&self, i: usize, row: usize) -> Result<bool, SiftError> {
        let bits = self.unheld[i].ok_or_else(|| SiftError::invariant("missing unheld bitmap"))?;
        Ok(bits[row >> 6].get() & (1 << (row & 63)) != 0)
    }
    pub(crate) fn set_valid(&self, i: usize, row: usize, valid: bool) -> Result<(), SiftError> {
        let word = &self.valid_words(i)?[row >> 6];
        let mask = 1 << (row & 63);
        word.set(if valid { word.get() | mask } else { word.get() & !mask });
        Ok(())
    }
    pub(crate) fn set_mask(&self, i: usize, row: usize, value: bool) -> Result<(), SiftError> {
        mark(self.mvalid[i], row)?;
        if value {
            mark(self.mbits[i], row)?;
        }
        Ok(())
    }
    pub(crate) fn bind_mask(
        &mut self,
        i: usize,
        leaf: &'a SiftSrcLeafC,
        bits: &'a [Cell<u64>; SIFT_VEC_WORDS],
        valid: &'a [Cell<u64>; SIFT_VEC_WORDS],
    ) {
        self.mask_leaf[i] = Some(leaf);
        self.mbits[i] = Some(bits);
        self.mvalid[i] = Some(valid);
        self.masks[i] = SiftVexprMaskInC { bits: bits.as_ptr().cast(), valid: valid.as_ptr().cast() };
    }
    pub(crate) fn bind_column(
        &mut self,
        i: usize,
        data: NonNull<c_void>,
        valid: &'a [Cell<u64>; SIFT_VEC_WORDS],
        nan: &'a [Cell<u64>; SIFT_VEC_WORDS],
    ) {
        self.data[i] = Some(data);
        self.valid[i] = Some(valid);
        self.nan[i] = Some(nan);
    }
    pub(crate) fn bind_unheld(&mut self, i: usize, bits: &'a [Cell<u64>; SIFT_VEC_WORDS]) {
        self.unheld[i] = Some(bits);
    }
    pub(crate) fn bind_raises(&mut self, i: usize, bits: &'a [Cell<u64>; SIFT_VEC_WORDS]) {
        self.raises[i] = Some(bits);
    }
    pub(crate) fn mark_unheld(&mut self, i: usize, row: usize) -> Result<(), SiftError> {
        mark(self.unheld[i], row)?;
        self.has_unheld[i] = true;
        Ok(())
    }
    pub(crate) fn mark_nan(&mut self, i: usize, row: usize) -> Result<(), SiftError> {
        mark(self.nan[i], row)?;
        self.has_nan[i] = true;
        Ok(())
    }
    pub(crate) fn mark_raises(&mut self, i: usize, row: usize) -> Result<(), SiftError> {
        mark(self.raises[i], row)?;
        self.has_raises = true;
        Ok(())
    }
    pub(crate) fn memory(&self) -> McxtRef<'a> {
        self.cx
    }
    pub(crate) fn unit_cx(&self) -> NonNull<HostMemCtx> {
        self.unit_cx
    }
    pub(crate) fn batch_cx(&self) -> NonNull<HostMemCtx> {
        self.batch_cx
    }
    pub(crate) fn snap(&self) -> Option<PgRef<'a, sift_abi::HostSnap>> {
        self.snap
    }
    pub(crate) fn set_snap(&mut self, value: Option<PgRef<'a, sift_abi::HostSnap>>) {
        self.snap = value;
    }
    pub(crate) fn reader_source(&self) -> Result<PgRef<'a, u8>, sift_host::SiftError> {
        self.src.ok_or_else(|| sift_host::SiftError::invariant("reader is not open"))
    }
    pub(crate) fn source(&self) -> Option<PgRef<'a, u8>> {
        self.src
    }
    pub(crate) fn set_source(&mut self, source: Option<PgRef<'a, u8>>) {
        self.src = source;
    }
    pub(crate) fn set_col_leaf(&mut self, i: usize, leaf: &'a SiftSrcLeafC) {
        self.col_leaf[i] = Some(leaf);
    }
    pub(crate) fn member(&self, i: usize) -> Option<NonNull<SiftF1MemberC<'a>>> {
        self.col_mem[i]
    }
    pub(crate) fn set_jleaf(&mut self, i: usize, leaf: &'a SiftSrcLeafC) {
        self.jleaf[i] = Some(leaf);
    }

    pub(crate) fn json_tags(&self, i: usize) -> Result<&[u8], SiftError> {
        let tags = self.jtag[i].ok_or_else(|| SiftError::invariant("missing JSON tags"))?;
        // SAFETY: read_types and read_presence allocate a tag for every row of the active unit.
        Ok(unsafe { sift_pg_base::guard::opt_slice(tags.as_ptr(), self.unit.nrow as usize) })
    }
    pub(crate) fn set_jtag(&mut self, i: usize, tags: NonNull<u8>) {
        self.jtag[i] = Some(tags);
    }
    pub(crate) fn unit_bits(&self) -> Option<NonNull<u64>> {
        self.bits
    }
    pub(crate) fn set_bits(&mut self, bits: Option<NonNull<u64>>) {
        self.bits = bits;
    }
    pub(crate) fn quals(&self) -> Option<PgRef<'a, sift_pg_agg_exec::abi::agg::CSiftAggVexpr>> {
        self.quals
    }
    pub(crate) fn pruning(&self) -> &[SiftSrcPruneC] {
        // SAFETY: set_prune stores a slice in source memory and its length together.
        unsafe {
            sift_pg_base::guard::opt_slice(
                self.prune.map_or(core::ptr::null(), |p| p.as_ptr().cast_const()),
                self.nprune as usize,
            )
        }
    }
    pub(crate) fn set_prune(&mut self, entries: &'a [SiftSrcPruneC]) {
        self.prune = NonNull::new(entries.as_ptr().cast_mut());
        self.nprune = entries.len() as c_int;
    }
    pub(crate) fn view(&self) -> Option<PgRef<'a, c_void>> {
        self.view
    }
    pub(crate) fn set_view(&mut self, value: Option<PgRef<'a, c_void>>) {
        self.view = value;
    }
    pub(crate) fn bridge(&self) -> Option<&'a sift_abi::handles::SiftTidBridge> {
        self.bridge
    }
    pub(crate) fn set_bridge(&mut self, bridge: Option<&'a sift_abi::handles::SiftTidBridge>) {
        self.bridge = bridge;
    }
    pub fn rd_ops(&self) -> &'static crate::leaf::reader_vtables::SiftF1ReaderOpsC {
        self.rd
    }
    pub fn src_raw(&self) -> *mut u8 {
        self.src.map_or(core::ptr::null_mut(), |p| p.as_ptr())
    }
    pub fn hot_raw(&self) -> *const sift_abi::handles::SiftTombLog {
        self.hot.map_or(core::ptr::null(), |p| p.as_ptr())
    }
    pub fn bridge_raw(&self) -> *const sift_abi::handles::SiftTidBridge {
        self.bridge.map_or(core::ptr::null(), core::ptr::from_ref)
    }
    pub(crate) fn set_hot(&mut self, value: Option<PgRef<'a, sift_abi::handles::SiftTombLog>>) {
        self.hot = value;
    }
    pub(crate) fn cube(&self) -> Option<PgRef<'a, sift_abi::handles::SiftF1UnitSink>> {
        self.cube
    }
    pub(crate) fn set_cube(&mut self, value: Option<PgRef<'a, sift_abi::handles::SiftF1UnitSink>>) {
        self.cube = value;
    }
    pub(crate) fn fslot(&self) -> Option<PgRef<'a, sift_abi::HostSlot>> {
        self.fslot
    }
    pub(crate) fn doc_estate(&self) -> Option<PgRef<'a, sift_abi::PgExecutorState>> {
        self.doc_estate
    }
    pub(crate) fn set_doc_estate(&mut self, value: Option<PgRef<'a, sift_abi::PgExecutorState>>) {
        self.doc_estate = value;
    }
    pub(crate) fn index_fetch(&self) -> Option<PgRef<'a, sift_pg_base::sys::pg::IndexFetchTableData>> {
        self.index_fetch
    }
    pub(crate) fn column_data(&self, i: usize) -> Result<NonNull<c_void>, SiftError> {
        self.data[i].ok_or_else(|| SiftError::invariant("missing column data"))
    }
}

fn mark(bits: Option<&[Cell<u64>; SIFT_VEC_WORDS]>, row: usize) -> Result<(), SiftError> {
    let bits = bits.ok_or_else(|| SiftError::invariant("missing column bitmap"))?;
    let word = &bits[row >> 6];
    word.set(word.get() | (1 << (row & 63)));
    Ok(())
}
/// C-ABI mirror of `SiftTombMemo` (`src/core/f1/tomb/tomb.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftTombMemoC {
    pub xid: [u32; SIFT_TOMB_MEMO],
    pub verdict: [u8; SIFT_TOMB_MEMO],
    pub ring: SiftRingC,
}
#[derive(Debug)]
pub struct SiftColSourceC {
    heap: *mut HostRel,
    index: *mut HostRel,
    pub mcxt: *mut HostMemCtx,
    pub(crate) unit: crate::scan::unit::OpenUnit,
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
    hflog: *mut sift_abi::HostF1Log,
    pub hfmemo: SiftTombMemoC,
    pub hfgen: u64,
    pub(crate) hfblocks: sift_f1_store::scan_cache::HeapBlocks,
    dvov: *mut c_void,
    pub hf: c_int,
    pub begun: bool,
    pub super_flag: bool,
    gxcx: *mut HostMemCtx,
    gcx: *mut HostMemCtx,
    pub(crate) chunk_units: Vec<u32>,
    pub units_loaded: u32,
    pub(crate) plan_want: Vec<u8>,
    pub plan_cold: bool,
    pub(crate) cursors: Vec<ColCursor>,
    pub(crate) chead: Vec<u64>,
    pub hvalid: bool,
    pub hstale: bool,
    pub(crate) bound: Option<(c_int, NonNull<crate::scan::source::SiftF2BoundC>)>,
    pub back: bool,
    pub(crate) mem: Vec<ScanBatch>,
    pub memseq: u32,
    pub mem_loaded: bool,
    pub mem_partial: bool,
    pub mem_keys: SiftCWbufKeysC,
    pub(crate) gb: Vec<NonNull<SiftColBatchC>>,
    pub gb_leaf: c_int,
    pub gb_gleaf: c_int,
    pub gfsrc: bool,
    pub gf_leaf: c_int,
    pub gf_gleaf: c_int,
    pub gf_n: c_int,
    pub gf_vals: [i64; SIFT_GORD_PIN_MAX],
    pub(crate) gfmem: [Option<crate::scan::gmem::OrderPin>; SIFT_GORD_PIN_MAX],
    pub(crate) wtok: Option<Vec<SiftCWbufTokenC>>,
    pub(crate) order: Vec<usize>,
    pub ocur: usize,
    pub heap_sbs: u32,
    pub inl_seq: u64,
    sigcx: *mut HostMemCtx,
    pub(crate) sig: crate::scan::prune::ZoneKey,
    pub sig_gen: u32,
    pub(crate) next_test: usize,
    pub cnt: SiftColCountersC,
    pub(crate) ptid: Vec<u64>,
    pub ptid_unsorted: bool,
    pub pstream: c_int,
    pub gpin_leaf: c_int,
    pub galeaf1: c_int,
    pub gpin_n: c_int,
    pub gpin_vals: [i64; SIFT_GORD_PIN_MAX],
    pub dir: *mut SiftDirSnapshotC,
    pub gper: c_int,
    pub(crate) gmem: [Option<crate::scan::gmem::OrderPin>; SIFT_GORD_PIN_MAX],
    pub(crate) tests: Vec<DictionaryTest>,
}
impl SiftColSourceC {
    /// # Safety
    /// The context, schema and both open relations must outlive the source.
    /// A table scan supplies its heap as the storage relation.
    pub(crate) fn allocate<'a>(
        heap: &HostRel,
        index: &HostRel,
        schema: &SiftColSchema,
        mcxt: &HostMemCtx,
        flags: u32,
    ) -> Result<&'a mut Self, sift_host::SiftError> {
        use sift_pg_base::zero::FromZeros;
        let parent = unsafe { McxtRef::from_raw(mcxt.as_ptr()) };
        parent.hold(Self {
            heap: heap.as_ptr(),
            index: index.as_ptr(),
            mcxt: mcxt.as_ptr(),
            unit: { crate::scan::unit::OpenUnit::new(parent)? },
            scan: PgMemCtx::growing(parent, c"sift_col scan")?.into_raw(),
            snap: core::ptr::null_mut(),
            flags,
            schema,
            dir_checked: 0,
            dir_current: false,
            keys: SiftKeyRangeC::new_zeroed(),
            dirbuf: 0,
            vis: CSiftVis::new_zeroed(),
            visibility: Default::default(),
            hflog: core::ptr::null_mut(),
            hfmemo: Default::default(),
            hfgen: 0,
            hfblocks: Default::default(),
            dvov: core::ptr::null_mut(),
            hf: 0,
            begun: false,
            super_flag: false,
            gxcx: core::ptr::null_mut(),
            gcx: core::ptr::null_mut(),
            chunk_units: Vec::new(),
            units_loaded: 0,
            plan_want: Vec::new(),
            plan_cold: false,
            cursors: Vec::new(),
            chead: Vec::new(),
            hvalid: false,
            hstale: false,
            bound: None,
            back: false,
            mem: Vec::new(),
            memseq: 0,
            mem_loaded: false,
            mem_partial: false,
            mem_keys: SiftCWbufKeysC { leaf: 0, lo: 0, hi: 0 },
            gb: Vec::new(),
            gb_leaf: 0,
            gb_gleaf: 0,
            gfsrc: false,
            gf_leaf: 0,
            gf_gleaf: 0,
            gf_n: 0,
            gf_vals: Default::default(),
            gfmem: Default::default(),
            wtok: Some(Vec::new()),
            order: Vec::new(),
            ocur: 0,
            heap_sbs: 0,
            inl_seq: 0,
            sigcx: core::ptr::null_mut(),
            sig: Default::default(),
            sig_gen: 0,
            next_test: 0,
            cnt: Default::default(),
            ptid: Vec::new(),
            ptid_unsorted: false,
            pstream: 0,
            gpin_leaf: 0,
            galeaf1: 0,
            gpin_n: 0,
            gpin_vals: Default::default(),
            dir: core::ptr::null_mut(),
            gper: 0,
            gmem: Default::default(),
            tests: Vec::new(),
        })
    }

    pub(crate) fn directory(&self) -> &SiftDirSnapshotC {
        // SAFETY: scan open attaches the snapshot before publishing the source.
        unsafe { &*self.dir }
    }

    pub(crate) fn entries(&self) -> &[SiftSegEntryC] {
        // SAFETY: the scan attaches a whole snapshot with trailing entries.
        self.directory().segs()
    }

    pub(crate) fn schema(&self) -> &SiftColSchema {
        // SAFETY: the schema outlives the source.
        unsafe { &*self.schema }
    }

    pub(crate) fn storage(&self) -> &HostRel {
        unsafe { &*self.index }
    }

    pub(crate) fn heap(&self) -> &HostRel {
        unsafe { &*self.heap }
    }

    pub(crate) fn snapshot(&self) -> Option<&sift_abi::HostSnap> {
        unsafe { self.snap.as_ref() }
    }
    pub(crate) fn hf_log(&self) -> Option<PgRef<'_, sift_abi::HostF1Log>> {
        unsafe { PgRef::from_raw(self.hflog) }
    }
    pub(crate) fn set_hf_log(&mut self, log: Option<PgRef<'_, sift_abi::HostF1Log>>) {
        self.hflog = log.map_or(core::ptr::null_mut(), PgRef::as_ptr);
    }
    pub(crate) fn has_dvov(&self) -> bool {
        !self.dvov.is_null()
    }
    pub(crate) fn dvov_ref(&self) -> Option<&crate::leaf::scan_visibility::ColDvOvC<'_>> {
        unsafe { self.dvov.cast::<crate::leaf::scan_visibility::ColDvOvC<'_>>().as_ref() }
    }
    pub(crate) fn set_dvov(&mut self, dvov: PgRef<'_, c_void>) {
        self.dvov = dvov.as_ptr();
    }
    fn ensure_sub_cx(
        &mut self,
        which: u8,
        name: &'static core::ffi::CStr,
        reset: bool,
    ) -> Result<McxtRef<'_>, SiftError> {
        let parent = self.mcxt;
        let slot = match which {
            0 => &mut self.sigcx,
            1 => &mut self.gcx,
            _ => &mut self.gxcx,
        };
        unsafe {
            if slot.is_null() {
                *slot = crate::common::allocset_create(parent.as_ref(), name)?.into_raw();
            } else if reset {
                crate::abi::ws::sift_r3_mcxt_reset(*slot);
            }
            Ok(McxtRef::from_raw(*slot))
        }
    }
    fn sub_cx_ref(&self, which: u8) -> Option<McxtRef<'_>> {
        let cx = if which == 0 { self.sigcx } else { self.gcx };
        (!cx.is_null()).then(|| unsafe { McxtRef::from_raw(cx) })
    }
    pub(crate) fn ensure_sigcx(&mut self) -> Result<McxtRef<'_>, SiftError> {
        self.ensure_sub_cx(0, c"sift column keep cache", true)
    }
    pub(crate) fn sigcx_ref(&self) -> Option<McxtRef<'_>> {
        self.sub_cx_ref(0)
    }
    pub(crate) fn ensure_gcx(&mut self) -> Result<McxtRef<'_>, SiftError> {
        self.ensure_sub_cx(1, c"sift col global order", false)
    }
    pub(crate) fn gcx_ref(&self) -> Option<McxtRef<'_>> {
        self.sub_cx_ref(1)
    }
    pub(crate) fn ensure_gxcx(&mut self) -> Result<McxtRef<'_>, SiftError> {
        self.ensure_sub_cx(2, c"sift col unit exactness", false)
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
