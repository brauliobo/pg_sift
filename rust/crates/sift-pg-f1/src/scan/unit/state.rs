use crate::core::unit_view::UnitView;
use crate::core::{SIFT_PAGEMASK_WORDS, SiftCZoneC, SiftColBatchC};
use crate::seg::segment::Segment;
use crate::table::col::dict::SiftCDictC;
use crate::table::col::runs::SiftCRunC;
use core::ffi::c_int;
use sift_abi::bits::RowMask;
use sift_pg_base::pg::borrow::PgRef;

/// An open unit: one or more units of a segment, or a batch of the write buffer.
#[derive(Default)]
pub(crate) struct ColUnit<'u> {
    /// The segment of a stored unit.
    pub seg: Option<Segment<'u>>,
    /// The batch of a unit of the write buffer.
    pub batch: Option<&'u SiftColBatchC>,
    pub u: u32,
    /// How many units a super unit spans, zero for one unit.
    pub nsu: u32,
    pub sb: u32,
    pub memid: u32,
    /// Which leaves are read into the unit buffer; empty when nothing is read on demand.
    pub loaded: &'u mut [u8],
    /// The inline texts of each leaf as codes, empty until one leaf is read that way.
    pub inline: &'u mut [ColInline<'u>],
    pub v: UnitView<'u>,
    /// The zone of each leaf of a batch.
    pub zones: &'u [SiftCZoneC],
    pub dict_lazy: bool,
    pub lane: bool,
    pub xstamp: u32,
    /// Of a stored unit with a filter: 0 until asked, 1 when no page has sparse rows, 2 when one has.
    pub sparse: u8,
    /// Whether no row of the unit is deleted, once asked.
    pub clean: Option<bool>,
    pub net_dead: u32,
    /// A bit for each row that is not deleted.
    pub live: Option<RowMask<'u>>,
    pub keys: Option<&'u [u64]>,
    pub av_ready: bool,
    pub av: [u64; SIFT_PAGEMASK_WORDS],
    pub avvm_ready: bool,
    pub avvm: [u64; SIFT_PAGEMASK_WORDS],
    /// A bit for each page of a keyed unit that all transactions see; none when all do.
    pub avk: Option<&'u mut [u64]>,
    pub marked: bool,
    pub groups: &'u mut [ColGroup<'u>],
    pub selc: ColSelCache<'u>,
    /// The sorted run of the last leaf that a range filter asked for.
    pub run: Option<ColRun>,
}

/// The inline texts of a leaf as codes in a dictionary, of all rows or of those in `have`.
#[derive(Copy, Clone, Default)]
pub(crate) struct ColInline<'u> {
    pub dict: Option<PgRef<'u, SiftCDictC>>,
    pub codes: &'u [u32],
    pub id: u64,
    pub have: Option<&'u [u64]>,
}

#[derive(Copy, Clone)]
pub(crate) struct ColRun {
    pub col: c_int,
    /// The run of the leaf and where it starts, when the leaf has one.
    pub found: Option<(SiftCRunC, u64)>,
}

/// The elements of a repeated group, read on first use, and those of the last selection.
#[derive(Copy, Clone, Default)]
pub(crate) struct ColGroup<'u> {
    pub elements: Option<GroupElements<'u>>,
    pub selected: Option<GroupRows<'u>>,
}

#[derive(Copy, Clone)]
pub(crate) struct GroupElements<'u> {
    /// The number of elements of each row.
    pub counts: &'u [u32],
    /// Where the elements of each row start, and after the last row, where they end.
    pub starts: &'u [u32],
    pub nelems: u32,
    pub nulls: Option<&'u [u64]>,
    pub ovf: Option<&'u [u64]>,
}

/// The elements of the rows of one selection.
#[derive(Copy, Clone)]
pub(crate) struct GroupRows<'u> {
    pub generation: u32,
    pub starts: &'u [u32],
    pub positions: &'u [u32],
}

/// The last selection of a unit as row numbers.
#[derive(Default)]
pub(crate) struct ColSelCache<'u> {
    pub generation: u32,
    pub n: u32,
    pub bits: &'u [u64],
    pub rows: Option<&'u [u32]>,
}
