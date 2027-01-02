//! What one compaction reads and writes. The records come from PostgreSQL memory; their pointers stay private here, and
//! only an unsafe constructor sets them, so that the steps of a compaction can rely on them.

use core::ffi::c_int;

use core::ptr;

use sift_abi::{HostMemCtx, HostRel};
use sift_f2_compact::epoch::EpochTable;
use sift_f2_compact::merge_order::MergeOrder;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::zero::FromZeros;

use crate::f2::storage::abi::SIFT_BOUND_BYTES;
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::structs::{CSiftColRemap, CSiftCompactCut, CSiftPartDesc, CSiftPartSpec};
use crate::f2::storage::compact::corr_row::CorrRows;
use crate::f2::storage::compact::dict::DictMerge;
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::runner::part_io::sift_compact_open_input;
use crate::f2::storage::compact::runner::pg_try::{CSiftCompactDead, CSiftCompactIn};
use crate::f2::storage::compact::sink::CSiftGranuleView;
use crate::f2::storage::compact::xform::draft::CSiftTransformDraft;
use crate::f2::storage::lookup::route::CDerivedListBuildView;
use crate::host::{CSiftLineageFoldBuf, CXidHorizonCache, SiftPreaggShare};
use crate::storage::granule::part::write_abi::CGranuleSource;

pub(crate) enum DeadRows {
    Settled,
    Committed,
    All,
}

/// The parts that a compaction reads.
#[derive(Debug)]
pub(crate) struct Inputs<'a>(&'a mut [CSiftCompactIn]);

impl<'a> Inputs<'a> {
    pub(crate) fn empty() -> Self {
        Self(&mut [])
    }

    /// # Safety
    /// The open parts, directories and bitmaps in the records stay live until their last use.
    pub(crate) fn new(records: &'a mut [CSiftCompactIn]) -> Self {
        Self(records)
    }

    pub(crate) fn all(&self) -> &[CSiftCompactIn] {
        self.0
    }

    pub(crate) const fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn granule_ends(&self, nrows: u64) -> Vec<u32> {
        let counts: Vec<_> = self.descs().map(|d| d.nrows).collect();
        sift_f2_compact::compact_exec::compute_granule_ends(&counts, nrows)
    }
    pub(crate) fn descs(&self) -> impl Iterator<Item = &CSiftPartDesc> {
        self.0.iter().map(|i| &i.d)
    }

    pub(crate) fn desc(&self, i: usize) -> &CSiftPartDesc {
        &self.0[i].d
    }

    pub(crate) fn set_desc(&mut self, i: usize, desc: CSiftPartDesc) {
        self.0[i].d = desc;
    }

    pub(crate) fn dead(&self, i: usize) -> &CSiftCompactDead {
        &self.0[i].dead
    }

    pub(crate) fn any_unsettled(&self) -> bool {
        self.0.iter().any(|i| i.dead.unsettled)
    }

    pub(crate) fn ngranules(&self, i: usize) -> u32 {
        self.0[i].ngranules
    }

    /// The first granule still to be read, and the end.
    pub(crate) fn span(&self, i: usize) -> (u32, u32) {
        (self.0[i].g_lo, self.0[i].g_hi)
    }

    pub(crate) fn set_read_up_to(&mut self, i: usize, granule: u32) {
        self.0[i].g_lo = granule;
    }

    /// The rows of each granule.
    pub(crate) fn granule_rows(&self, i: usize) -> &[u16] {
        let input = &self.0[i];
        unsafe { opt_slice(input.grows, input.ngranules as usize) }
    }

    pub(crate) fn bitmaps(&self, i: usize, kind: DeadRows) -> Vec<Option<&[u64]>> {
        let dead = self.dead(i);
        let table = match kind {
            DeadRows::Settled => dead.settled,
            DeadRows::Committed => dead.committed,
            DeadRows::All => dead.all,
        };
        let rows = self.granule_rows(i);
        unsafe {
            let bits = opt_slice(table, rows.len());
            rows.iter()
                .enumerate()
                .map(|(g, &n)| {
                    bits.get(g).and_then(|&p| sift_pg_base::guard::some_slice(p, usize::from(n).div_ceil(64)))
                })
                .collect()
        }
    }

    pub(crate) fn settled_rows(&self, i: usize, granule: u32, nrows: u16) -> &[u64] {
        let input = &self.0[i];
        unsafe {
            let table = opt_slice(input.dead.settled, input.ngranules as usize);
            table.get(granule as usize).map_or(&[], |&ptr| opt_slice(ptr, usize::from(nrows).div_ceil(64)))
        }
    }

    pub(crate) fn remap(&self, i: usize) -> Option<&CSiftColRemap> {
        unsafe { self.0[i].remap.cast::<CSiftColRemap>().as_ref() }
    }

    /// Whether another compaction reads the part too and releases it.
    pub(crate) fn shared(&self, i: usize) -> bool {
        self.0[i].share
    }

    pub(crate) fn part(&self, i: usize) -> Option<crate::storage::abi::PartViewRef<'a>> {
        core::ptr::NonNull::new(self.0[i].part)
            .map(sift_pg_col::host::types::OpenPart::from_non_null)
            .map(crate::storage::abi::PartViewRef::from)
    }

    pub(crate) fn opened_part(&self, i: usize) -> Result<crate::storage::abi::PartViewRef<'a>, SiftError> {
        self.part(i).ok_or_else(|| SiftError::invariant("compaction input is not open"))
    }

    pub(crate) fn close(&mut self, i: usize) {
        let input = &mut self.0[i];
        input.part = ptr::null_mut();
        input.dir = ptr::null_mut();
        unsafe { (crate::host::bindings().crt.sift_mem_delete_release)(core::mem::take(&mut input.cx)) };
    }

    pub(crate) fn read_directory(&mut self, i: usize, rel: &HostRel) -> Result<(), SiftError> {
        if self.dir(i).is_empty() {
            let part = self.opened_part(i)?.open();
            let _cx = unsafe { PgMcxtGuard::switch(self.0[i].cx) };
            let dir = crate::storage::granule::part::read_exports::sift_r3_part_granule_dir(
                sift_pg_col::host::types::PartReader { rel, part },
            )?;
            self.0[i].dir = dir.into_raw().cast();
        }
        Ok(())
    }

    /// The granule directory; empty until it is read.
    pub(crate) fn dir(&self, i: usize) -> &[CGranuleDesc] {
        let input = &self.0[i];
        // SAFETY: the constructor's or `set_dir`'s caller promises a descriptor for each granule.
        unsafe { opt_slice(input.dir, input.ngranules as usize) }
    }

    pub(crate) fn source(&self, i: usize) -> CGranuleSource {
        let input = &self.0[i];
        CGranuleSource { part_gen: input.d.part_gen, count: input.ngranules, _pad: 0, rows: input.grows }
    }
}

pub(crate) type Outputs = Vec<CSiftPartDesc>;
pub(crate) use sift_pg_core::sys::root::extent::SiftExtVec as Released;

#[derive(Copy, Clone, Debug)]
pub struct CompactFold(pub(crate) Option<core::ptr::NonNull<sift_pg_table::cd::fold_orch::FoldState>>);
impl CompactFold {
    pub const NONE: Self = Self(None);
    pub(crate) const fn is_none(self) -> bool {
        self.0.is_none()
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
    pub outputs: &'a mut Outputs,
    pub released: &'a mut Released,
    pub res: &'a mut CSiftCompactResult,
    pub mem: &'a mut CMemTracker,
    pub horizon: &'a mut CXidHorizonCache,
    pub fold: CompactFold,
    pub derived: Option<&'a mut CDerivedListBuildView>,
    pub fold_buf: Option<&'a mut CSiftLineageFoldBuf>,
    pub draft: Option<&'a mut CSiftTransformDraft>,
    pub plan: InputPlan,
    pub corr_buf: CorrRows,
    pub granules_preserved: bool,
    pub merging: Option<Merging<'a>>,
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
pub(crate) struct Merging<'a> {
    /// The dictionaries that `spec` and the rows refer to.
    pub dicts: DictMerge,
    pub spec: CSiftPartSpec,
    /// Whether the cut puts the rows into different parts.
    pub split: bool,
    pub order: MergeOrder<[u8; SIFT_BOUND_BYTES]>,
    pub sources: Vec<CGranuleSource>,
    pub adopted: AdoptedDicts<'a>,
    /// The plan of the pre-aggregates that the parts of an epoch share.
    pub preaggs: EpochTable<Option<Box<SiftPreaggShare>>>,
    /// The part written last, not yet in the outputs.
    pub pending: CSiftPartDesc,

    pub contexts: MergeContexts<'a>,
    pub granule: ReadGranule<'a>,
}

/// The dictionaries of an earlier part that the next ones take over, and their memory context when they own one.
#[derive(Copy, Clone, Debug)]
pub(crate) struct AdoptedDicts<'a> {
    pub dicts: Option<crate::storage::granule::part::read::Dicts<'a>>,
    pub cx: Option<&'a HostMemCtx>,
}
impl AdoptedDicts<'_> {
    pub(crate) const fn is_none(self) -> bool {
        self.dicts.is_none() && self.cx.is_none()
    }
}

/// The memory contexts of a merge: of the compaction, and of the granule being read.
#[derive(Debug)]
pub(crate) struct MergeContexts<'a> {
    all: &'a HostMemCtx,
    granule: &'a HostMemCtx,
    /// The context to return to after the granule.
    outer: Option<PgMcxtGuard>,
}

impl<'a> MergeContexts<'a> {
    /// # Safety
    /// Both are live until the merge ends.
    pub(crate) const fn new(all: &'a HostMemCtx, granule: &'a HostMemCtx) -> Self {
        Self { all, granule, outer: None }
    }

    pub(crate) const fn all(&self) -> &'a HostMemCtx {
        self.all
    }

    pub(crate) const fn granule(&self) -> &'a HostMemCtx {
        self.granule
    }

    pub(crate) fn enter_granule(&mut self) {
        // SAFETY: the constructor's caller promises that the context is live.
        self.outer = Some(crate::storage::compact::runner::pg_try::switch_mcxt(self.granule));
    }

    pub(crate) fn leave_granule(&mut self) {
        self.outer = None;
    }

    pub(crate) fn switch_to_all(&self) -> PgMcxtGuard {
        // SAFETY: the constructor's caller promises that the context is live.
        crate::storage::compact::runner::pg_try::switch_mcxt(self.all)
    }
}

/// The granule being read and the versions of its rows, in the memory context of the granule.
#[derive(Debug)]
pub(crate) struct ReadGranule<'a> {
    view: CSiftGranuleView,
    versions: &'a [crate::storage::l0::rowbuf::CRowVer],
    nrows: u16,
}

impl<'a> ReadGranule<'a> {
    pub(crate) fn none() -> Self {
        Self { view: FromZeros::new_zeroed(), versions: &[], nrows: 0 }
    }

    /// # Safety
    /// `view` is an open granule and `versions` are those of its rows; both stay until the next granule is read.
    pub(crate) fn new(view: CSiftGranuleView, versions: &'a [crate::storage::l0::rowbuf::CRowVer]) -> Self {
        // SAFETY: an open granule has a header.
        let nrows = unsafe { (*view.hdr).nrows };
        Self { view, versions, nrows }
    }

    pub(crate) const fn view(&self) -> &CSiftGranuleView {
        &self.view
    }

    pub(crate) const fn versions(&self) -> &[crate::storage::l0::rowbuf::CRowVer] {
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
        outputs: &'a mut Outputs,
        released: &'a mut Released,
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
            corr_buf: CorrRows::default(),
            granules_preserved: false,
            merging: None,
        }
    }

    pub(crate) fn horizon_value(&self) -> u64 {
        self.horizon.horizon.value
    }

    /// Whether the table has derived data that the outputs carry on.
    pub(crate) fn derived_has_snapshot(&self) -> bool {
        self.derived.as_ref().is_some_and(|view| !view.snapshot.is_null())
    }

    pub(crate) fn open_part(&mut self, input: usize) -> Result<(), SiftError> {
        if self.inputs.part(input).is_some() {
            return Ok(());
        }
        let (rel, part_id, desc) = (self.rel, self.part_id as u32, self.inputs.desc(input));
        let (part, cx) = { sift_compact_open_input(rel, desc, part_id)? };
        let record = &mut self.inputs.0[input];
        (record.part, record.cx) = (part.open().raw().as_ptr(), cx.into_raw());
        Ok(())
    }
}

/// The merge of a compaction whose inputs are open.
pub(crate) fn opened<'m, 'a>(merging: &'m mut Option<Merging<'a>>) -> Result<&'m mut Merging<'a>, SiftError> {
    merging.as_mut().ok_or_else(|| SiftError::invariant("a compaction merges before its inputs are open"))
}

impl Merging<'_> {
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
