//! What PostgreSQL gives to the writer of segments: pages of the index, temporary files and rows of the table.
mod columns;
mod pages;
mod spill;

use crate::dict_api::dict_block_bytes_limit;
use crate::dispatch::io::{pg_blob_max, pg_dict_max};
use crate::index_access::check_interrupts;
use crate::postw_api::grouped_min_df;
use crate::seg_abi::{
    SIFT_SEGFMT_ATTR, SIFT_SEGFMT_F21, SIFT_SEGFMT_FIELDDL, SIFT_SEGFMT_FIELDLIVE, SIFT_SEGFMT_FMT11,
};
use crate::seg_abi::{SIFT_WRITE_SEGFMT, seg_test_segfmt};
use sift_bm25::segment::attributes::{AttributeLayout, AttributeState};
use sift_bm25::write::{SegmentSpec, Workspace, WriteLimits};
use sift_host::SiftError;

pub(crate) use columns::TableColumns;
pub(crate) use pages::TargetPages;
pub(crate) use spill::BuildSpool;

/// The memory of a write, and the table that has the stored columns of its documents.
pub(crate) struct IndexWorkspace<'t> {
    pub budget: usize,
    pub arena: Option<&'t sift_abi::handles::SiftSpoolArena>,
    pub columns: Option<TableColumns<'t>>,
    pub progress: Option<crate::index_access::build::WriteProgress>,
}

impl IndexWorkspace<'_> {
    pub(crate) fn layout(&self) -> AttributeLayout {
        self.columns.as_ref().map(TableColumns::layout).unwrap_or_default()
    }
}

impl<'t> Workspace for IndexWorkspace<'t> {
    type Spool = BuildSpool<'t>;

    fn budget(&self) -> usize {
        self.budget
    }

    fn spool(&self, memory: usize) -> Result<Self::Spool, SiftError> {
        Ok(BuildSpool::new(memory, self.arena))
    }

    fn check(&self) -> Result<(), SiftError> {
        check_interrupts()
    }

    fn docs_written(&self, done: u64) -> Result<(), SiftError> {
        self.progress.map_or(Ok(()), |progress| progress.report(done))
    }

    fn read_attributes(
        &self,
        block: u32,
        offsets: &[u16],
        values: &mut [i64],
        states: &mut [AttributeState],
    ) -> Result<(), SiftError> {
        let columns = self.columns.as_ref().ok_or_else(|| SiftError::invariant("sift: no table to read columns of"))?;
        columns.read(block, offsets, values, states)
    }
}

/// The format of a new segment, and how many fields it stores the lengths of. A test can ask for an older format.
pub(crate) fn segment_format(large: bool, fields: usize, attributes: AttributeLayout) -> (u8, usize) {
    let newest = if large { SIFT_SEGFMT_FMT11 } else { SIFT_WRITE_SEGFMT };
    let limit = u8::try_from(seg_test_segfmt()).ok().filter(|&format| format > 0).unwrap_or(u8::MAX);
    let format = newest.min(limit).max(if attributes.is_empty() { 0 } else { SIFT_SEGFMT_ATTR });
    if fields == 0 || limit < SIFT_SEGFMT_FIELDDL {
        return (format, 0);
    }
    (format.max(SIFT_SEGFMT_FIELDLIVE).min(limit), fields)
}

/// Reads all host write limits once and builds the `SegmentSpec` for a segment write.
pub(crate) fn segment_spec(
    generation: u64,
    large: bool,
    fields: usize,
    attributes: AttributeLayout,
    positions: bool,
    k1: f32,
    b: f32,
) -> SegmentSpec {
    let (format, fields) = segment_format(large, fields, attributes);
    let fmt64 = format >= SIFT_SEGFMT_F21;
    let limits = WriteLimits {
        grouped_min_df: grouped_min_df(),
        dict_block_bytes: dict_block_bytes_limit(),
        blob_max: pg_blob_max(fmt64),
        dict_max: pg_dict_max(fmt64),
    };
    let superblock = sift_bm25::write::SuperblockSize::<{ crate::seg_abi::SIFT_SB_SHIFT }>;
    SegmentSpec { superblock, generation, format, positions, k1, b, fields, attributes, limits }
}
