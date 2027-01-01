//! What one compaction reads and writes. The records come from PostgreSQL memory; their pointers stay private here, and
//! only an unsafe constructor sets them, so that the steps of a compaction can rely on them.

use core::ffi::{c_int, c_void};
use core::marker::PhantomData;
use core::ptr;

use sift_abi::{HostMemCtx, HostRel};
use sift_f2_compact::epoch::EpochTable;
use sift_f2_compact::merge_order::MergeOrder;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::zero::FromZeros;

use crate::f2::storage::abi::SIFT_BOUND_BYTES;
use crate::f2::storage::abi::base::{
    CExtent, CGranuleDesc, pg_alloc, sift_f2d_repalloc_huge, sift_f2d_xid_horizon_value,
};
use crate::f2::storage::abi::structs::{CSiftColRemap, CSiftCompactCut, CSiftPart, CSiftPartDesc, CSiftPartSpec};
use crate::f2::storage::compact::corr_row::CCorrRowBuf;
use crate::f2::storage::compact::dict::DictMerge;
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::runner::part_io::sift_compact_open_input;
use crate::f2::storage::compact::runner::pg_try::{CSiftCompactDead, CSiftCompactIn, pg_try};
use crate::f2::storage::compact::sink::CSiftGranuleView;
use crate::f2::storage::compact::xform::draft::CSiftTransformDraft;
use crate::f2::storage::lookup::route::CDerivedListBuildView;
use crate::host::{CSiftLineageFoldBuf, CXidHorizonCache, SiftPreaggShare};
use crate::storage::granule::part::write_abi::CGranuleSource;

/// The parts that a compaction reads.
#[derive(Debug)]
pub(crate) struct Inputs<'a> {
    first: *mut CSiftCompactIn,
    len: usize,
    records: PhantomData<&'a mut CSiftCompactIn>,
}

impl Inputs<'_> {
    pub(crate) const NONE: Self = Self { first: ptr::null_mut(), len: 0, records: PhantomData };

    /// # Safety
    /// `first` begins `len` records that nobody else uses during `'a`. What they point to stays as long: a row count
    /// and a bitmap or null of each granule, a descriptor of each granule once `dir` is set, an open part or null.
    pub(crate) unsafe fn new(first: *mut CSiftCompactIn, len: c_int) -> Self {
        Self { first, len: len.max(0) as usize, records: PhantomData }
    }

    fn all(&self) -> &[CSiftCompactIn] {
        // SAFETY: the constructor's caller promises the records.
        unsafe { opt_slice(self.first, self.len) }
    }

    fn at_mut(&mut self, i: usize) -> &mut CSiftCompactIn {
        // SAFETY: the constructor's caller promises the records.
        let all = unsafe { opt_slice_mut(self.first, self.len) };
        &mut all[i]
    }

    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    /// The records for a function that wants an array of them.
    pub(crate) const fn as_ptr(&self) -> *mut CSiftCompactIn {
        self.first
    }

    pub(crate) fn descs(&self) -> impl Iterator<Item = &CSiftPartDesc> {
        self.all().iter().map(|i| &i.d)
    }

    /// The addresses of the descriptors, for a function that wants an array of them.
    pub(crate) fn desc_ptrs(&self) -> Vec<*const CSiftPartDesc> {
        self.descs().map(ptr::from_ref).collect()
    }

    pub(crate) fn desc(&self, i: usize) -> &CSiftPartDesc {
        &self.all()[i].d
    }

    pub(crate) fn set_desc(&mut self, i: usize, desc: CSiftPartDesc) {
        self.at_mut(i).d = desc;
    }

    pub(crate) fn dead(&self, i: usize) -> &CSiftCompactDead {
        &self.all()[i].dead
    }

    pub(crate) fn any_unsettled(&self) -> bool {
        self.all().iter().any(|i| i.dead.unsettled)
    }

    pub(crate) fn ngranules(&self, i: usize) -> u32 {
        self.all()[i].ngranules
    }

    /// The first granule still to be read, and the end.
    pub(crate) fn span(&self, i: usize) -> (u32, u32) {
        (self.all()[i].g_lo, self.all()[i].g_hi)
    }

    pub(crate) fn set_read_up_to(&mut self, i: usize, granule: u32) {
        self.at_mut(i).g_lo = granule;
    }

    /// The rows of each granule.
    pub(crate) fn granule_rows(&self, i: usize) -> *const u16 {
        self.all()[i].grows
    }

    /// The bitmaps of the settled dead rows, one or null for each granule; empty when the part has none.
    pub(crate) fn settled(&self, i: usize) -> &[*const u64] {
        let input = &self.all()[i];
        // SAFETY: the constructor's caller promises an entry for each granule.
        unsafe { opt_slice(input.dead.settled.cast::<*const u64>(), input.ngranules as usize) }
    }

    /// The same as an array for a function that wants one, null when the part has none.
    pub(crate) fn settled_table(&self, i: usize) -> *const *const u64 {
        self.all()[i].dead.settled.cast_const().cast()
    }

    /// The settled dead rows of a granule; empty when it has none.
    pub(crate) fn settled_rows(&self, i: usize, granule: u32, nrows: u16) -> &[u64] {
        let words = self.settled(i).get(granule as usize).copied().unwrap_or(ptr::null());
        // SAFETY: the bitmap has a bit for each row of the granule.
        unsafe { opt_slice(words, usize::from(nrows).div_ceil(64)) }
    }

    /// The columns of the part by those of the table, or null when they are the same.
    pub(crate) fn remap(&self, i: usize) -> *const CSiftColRemap {
        self.all()[i].remap.cast()
    }

    pub(crate) fn remaps(&self) -> Vec<*const CSiftColRemap> {
        self.all().iter().map(|i| i.remap.cast_const().cast()).collect()
    }

    /// Whether another compaction reads the part too and releases it.
    pub(crate) fn shared(&self, i: usize) -> bool {
        self.all()[i].share
    }

    /// The part and its memory context; both null until it is opened.
    pub(crate) fn part(&self, i: usize) -> (*mut CSiftPart, *mut HostMemCtx) {
        (self.all()[i].part, self.all()[i].cx)
    }

    pub(crate) fn parts(&self) -> Vec<*mut CSiftPart> {
        self.all().iter().map(|i| i.part).collect()
    }

    /// # Safety
    /// `part` is open and lives in `cx` until the compaction ends.
    pub(crate) unsafe fn set_part(&mut self, i: usize, part: *mut CSiftPart, cx: *mut HostMemCtx) {
        let input = self.at_mut(i);
        (input.part, input.cx) = (part, cx);
    }

    /// The granule directory; empty until it is read.
    pub(crate) fn dir(&self, i: usize) -> &[CGranuleDesc] {
        let input = &self.all()[i];
        // SAFETY: the constructor's or `set_dir`'s caller promises a descriptor for each granule.
        unsafe { opt_slice(input.dir, input.ngranules as usize) }
    }

    /// # Safety
    /// `dir` has a descriptor for each granule and stays until the compaction ends.
    pub(crate) unsafe fn set_dir(&mut self, i: usize, dir: *mut CGranuleDesc) {
        self.at_mut(i).dir = dir;
    }

    pub(crate) fn source(&self, i: usize) -> CGranuleSource {
        let input = &self.all()[i];
        CGranuleSource { part_gen: input.d.part_gen, count: input.ngranules, _pad: 0, rows: input.grows }
    }
}

/// A list that grows in PostgreSQL memory. Its address and length stand in two variables of the caller, which still
/// finds them there after an error.
#[derive(Debug)]
pub(crate) struct HostList<'a, T> {
    first: *mut *mut T,
    len: *mut c_int,
    variables: PhantomData<&'a mut T>,
}

/// The parts that a compaction wrote.
pub(crate) type Outputs<'a> = HostList<'a, CSiftPartDesc>;
/// The extents that the replaced parts leave free.
pub(crate) type Released<'a> = HostList<'a, CExtent>;

impl<T: Copy> HostList<'_, T> {
    /// # Safety
    /// During `'a` only this value uses the variables. The first is null or a chunk with `*len` elements.
    pub(crate) unsafe fn new(first: *mut *mut T, len: *mut c_int) -> Self {
        Self { first, len, variables: PhantomData }
    }

    pub(crate) fn len(&self) -> usize {
        // SAFETY: the constructor's caller promises the variables.
        unsafe { (*self.len).max(0) as usize }
    }

    pub(crate) fn as_slice(&self) -> &[T] {
        // SAFETY: the constructor's caller promises the elements.
        unsafe { opt_slice(*self.first, self.len()) }
    }

    pub(crate) fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: the constructor's caller promises the elements.
        unsafe { opt_slice_mut(*self.first, self.len()) }
    }

    /// The variables, for a function that adds to the list.
    pub(crate) const fn variables(&mut self) -> (*mut *mut T, *mut c_int) {
        (self.first, self.len)
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        // SAFETY: the constructor's caller promises the variables.
        unsafe { *self.len = len.min(self.len()) as c_int };
    }

    /// Adds an element. A list that has none is made in `cx`; `cap` is how many the chunk holds.
    ///
    /// # Safety
    /// `cx` is a live memory context, and `cap` is what this function left there, or 0 for an empty list.
    pub(crate) unsafe fn push(&mut self, cx: *mut HostMemCtx, cap: &mut usize, value: T) -> Result<(), SiftError> {
        let len = self.len();
        // SAFETY: the caller and the one of the constructor promise the context, the variables and the chunk.
        unsafe {
            if len == *cap {
                let grown = (*cap * 2).max(8);
                let bytes = grown * size_of::<T>();
                *self.first = match *self.first {
                    old if old.is_null() => pg_alloc(cx, bytes, false).cast(),
                    old => sift_f2d_repalloc_huge(old.cast(), bytes)?.cast(),
                };
                *cap = grown;
            }
            (*self.first).add(len).write(value);
            *self.len += 1;
        }
        Ok(())
    }
}

/// The column deltas that a compaction folds into the rows; null when there are none.
#[derive(Copy, Clone, Debug)]
pub(crate) struct CompactFold(*mut c_void);

impl CompactFold {
    pub(crate) const NONE: Self = Self(ptr::null_mut());

    /// # Safety
    /// `fold` is null or came from `sift_f2c_fold_open` and is not finished before the last use of the value.
    pub(crate) const unsafe fn new(fold: *mut c_void) -> Self {
        Self(fold)
    }

    pub(crate) const fn as_ptr(self) -> *mut c_void {
        self.0
    }

    pub(crate) const fn is_none(self) -> bool {
        self.0.is_null()
    }
}

/// What the caller of a compaction asks for.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Asked {
    pub action: c_int,
    pub bounds_hold: bool,
    pub keep_level: bool,
    pub keep_dead: bool,
    /// The granules of a parallel participant, not whole parts.
    pub slice: bool,
    /// The bytes that the pre-aggregates of the outputs may take more than their share.
    pub slack: u64,
}

pub(crate) struct CompactJob<'a> {
    pub rel: &'a HostRel,
    pub part_id: u64,
    pub spec: &'a CSiftPartSpec,
    pub cut: &'a CSiftCompactCut,
    pub asked: Asked,
    pub inputs: Inputs<'a>,
    pub outputs: Outputs<'a>,
    pub released: Released<'a>,
    pub res: &'a mut CSiftCompactResult,
    pub mem: &'a mut CMemTracker,
    pub horizon: &'a mut CXidHorizonCache,
    pub fold: CompactFold,
    pub derived: Option<&'a mut CDerivedListBuildView>,
    pub fold_buf: Option<&'a mut CSiftLineageFoldBuf>,
    pub draft: Option<&'a mut CSiftTransformDraft>,
    pub plan: InputPlan,
    pub corr_buf: CCorrRowBuf,
    pub granules_preserved: bool,
    pub merging: Option<Merging>,
}

/// What the inputs say about the way they are written.
#[derive(Debug, Default)]
pub(crate) struct InputPlan {
    /// The input whose dictionaries the outputs take over.
    pub dominant: Option<usize>,
    /// The rows that one output holds when it keeps all of them, else 0.
    pub total_rows: u64,
    pub input_bytes: u64,
    pub out_level: u16,
    pub mapped: bool,
    pub any_unsettled: bool,
    pub any_dead: bool,
    pub all_l2: bool,
    pub defer_preagg: bool,
    pub folding: bool,
}

/// The state while granules are read, merged and written again.
pub(crate) struct Merging {
    /// The dictionaries that `spec` and the rows refer to.
    pub dicts: DictMerge,
    pub spec: CSiftPartSpec,
    /// Whether the cut puts the rows into different parts.
    pub split: bool,
    pub order: MergeOrder<[u8; SIFT_BOUND_BYTES]>,
    pub sources: Vec<CGranuleSource>,
    pub adopted: AdoptedDicts,
    /// The plan of the pre-aggregates that the parts of an epoch share.
    pub preaggs: EpochTable<Option<Box<SiftPreaggShare>>>,
    /// The part written last, not yet in the outputs.
    pub pending: CSiftPartDesc,
    pub outputs_cap: usize,
    pub contexts: MergeContexts,
    pub granule: ReadGranule,
}

/// The dictionaries of an earlier part that the next ones take over, and their memory context when they own one.
#[derive(Copy, Clone, Debug)]
pub(crate) struct AdoptedDicts {
    dicts: *const c_void,
    cx: *mut HostMemCtx,
}

impl AdoptedDicts {
    pub(crate) const NONE: Self = Self { dicts: ptr::null(), cx: ptr::null_mut() };

    /// # Safety
    /// `dicts` stays until the merge ends, in `cx` when that is not null.
    pub(crate) const unsafe fn new(dicts: *const c_void, cx: *mut HostMemCtx) -> Self {
        Self { dicts, cx }
    }

    pub(crate) const fn is_none(self) -> bool {
        self.dicts.is_null() && self.cx.is_null()
    }

    pub(crate) const fn dicts(self) -> *const c_void {
        self.dicts
    }

    pub(crate) const fn context(self) -> *mut HostMemCtx {
        self.cx
    }
}

/// The memory contexts of a merge: of the compaction, and of the granule being read.
#[derive(Debug)]
pub(crate) struct MergeContexts {
    all: *mut HostMemCtx,
    granule: *mut HostMemCtx,
    /// The context to return to after the granule.
    outer: Option<PgMcxtGuard>,
}

impl MergeContexts {
    /// # Safety
    /// Both are live until the merge ends.
    pub(crate) const unsafe fn new(all: *mut HostMemCtx, granule: *mut HostMemCtx) -> Self {
        Self { all, granule, outer: None }
    }

    pub(crate) const fn all(&self) -> *mut HostMemCtx {
        self.all
    }

    pub(crate) const fn granule(&self) -> *mut HostMemCtx {
        self.granule
    }

    pub(crate) fn enter_granule(&mut self) {
        // SAFETY: the constructor's caller promises that the context is live.
        self.outer = Some(unsafe { PgMcxtGuard::switch(self.granule) });
    }

    pub(crate) fn leave_granule(&mut self) {
        self.outer = None;
    }

    pub(crate) fn switch_to_all(&self) -> PgMcxtGuard {
        // SAFETY: the constructor's caller promises that the context is live.
        unsafe { PgMcxtGuard::switch(self.all) }
    }
}

/// The granule being read and the versions of its rows, in the memory context of the granule.
#[derive(Debug)]
pub(crate) struct ReadGranule {
    view: CSiftGranuleView,
    versions: *const c_void,
    nrows: u16,
}

impl ReadGranule {
    pub(crate) fn none() -> Self {
        Self { view: FromZeros::new_zeroed(), versions: ptr::null(), nrows: 0 }
    }

    /// # Safety
    /// `view` is an open granule and `versions` are those of its rows; both stay until the next granule is read.
    pub(crate) unsafe fn new(view: CSiftGranuleView, versions: *const c_void) -> Self {
        // SAFETY: an open granule has a header.
        let nrows = unsafe { (*view.hdr).nrows };
        Self { view, versions, nrows }
    }

    pub(crate) const fn view(&self) -> &CSiftGranuleView {
        &self.view
    }

    pub(crate) const fn versions(&self) -> *const c_void {
        self.versions
    }

    pub(crate) const fn nrows(&self) -> u16 {
        self.nrows
    }
}

impl<'a> CompactJob<'a> {
    pub(crate) fn new(
        rel: &'a HostRel,
        part_id: u64,
        spec: &'a CSiftPartSpec,
        cut: &'a CSiftCompactCut,
        asked: Asked,
        inputs: Inputs<'a>,
        outputs: Outputs<'a>,
        released: Released<'a>,
        res: &'a mut CSiftCompactResult,
        mem: &'a mut CMemTracker,
        horizon: &'a mut CXidHorizonCache,
    ) -> Self {
        Self {
            rel,
            part_id,
            spec,
            cut,
            asked,
            inputs,
            outputs,
            released,
            res,
            mem,
            horizon,
            fold: CompactFold::NONE,
            derived: None,
            fold_buf: None,
            draft: None,
            plan: InputPlan::default(),
            corr_buf: FromZeros::new_zeroed(),
            granules_preserved: false,
            merging: None,
        }
    }

    pub(crate) fn horizon_value(&mut self) -> u64 {
        // SAFETY: the cache is a live one.
        unsafe { sift_f2d_xid_horizon_value(ptr::from_mut(self.horizon).cast()) }
    }

    /// Whether the table has derived data that the outputs carry on.
    pub(crate) fn derived_has_snapshot(&self) -> bool {
        self.derived.as_ref().is_some_and(|view| !view.snapshot.is_null())
    }

    pub(crate) fn derived_ptr(&mut self) -> *mut c_void {
        self.derived.as_deref_mut().map_or(ptr::null_mut(), ptr::from_mut).cast()
    }

    pub(crate) fn open_part(&mut self, input: usize) -> Result<(), SiftError> {
        if !self.inputs.part(input).0.is_null() {
            return Ok(());
        }
        let (rel, part_id, desc) = (self.rel, self.part_id as u32, ptr::from_ref(self.inputs.desc(input)));
        let (part, cx) = pg_try(|| {
            let mut cx = ptr::null_mut();
            // SAFETY: the descriptor is one of a live part.
            let part = unsafe { sift_compact_open_input(rel, desc.cast(), part_id, &mut cx) };
            (part, cx)
        })?;
        // SAFETY: the part was opened into its own context, which `close_input` and `end_sink` delete.
        unsafe { self.inputs.set_part(input, part, cx) };
        Ok(())
    }
}

/// The merge of a compaction whose inputs are open.
pub(crate) fn opened(merging: &mut Option<Merging>) -> Result<&mut Merging, SiftError> {
    merging.as_mut().ok_or_else(|| SiftError::invariant("a compaction merges before its inputs are open"))
}

impl Merging {
    /// The share of an epoch, whose first part plans its pre-aggregates for the others.
    pub(crate) fn preagg_share(&mut self, epoch: i64, slack: u64) -> Option<&mut SiftPreaggShare> {
        if !self.spec.preagg {
            return None;
        }
        Some(self.preaggs.ensure(epoch).get_or_insert_with(|| {
            let mut share: Box<SiftPreaggShare> = Box::new(FromZeros::new_zeroed());
            share.budget.slack = slack;
            share
        }))
    }
}
