use super::search::IndexState;
use super::stats::{self, Stat};
use crate::index_access::byte_sort::{ByteSort, Reads, SortedBytes};
use crate::index_access::check_interrupts;
use crate::index_access::host::system::bm25a_phase_visit;
use crate::planner_maintenance::wread::WbufReader;
use crate::text_index::TextIndex;
use core::ffi::c_int;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::facet_records::{pack_row_value, row_superblock, unpack_row_value};
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;

const VISIT_READ_BUFFER: c_int = 9;
const VISIT_BUFFER_COUNT: c_int = 10;
const LARGEST_SORT_KB: i32 = 256;

/// The values in the write buffers of a keyword index, which are read once and in the order of the rows.
#[derive(Default)]
pub(super) struct BufferedValues<'a> {
    later: Option<Later<'a>>,
}

struct Later<'a> {
    values: SortedBytes<'a>,
    next: Option<(u64, Vec<u8>)>,
}

/// Passes the value of each live document in the write buffers to `visit`, with its row.
fn scan(state: &IndexState<'_>, mut visit: impl FnMut(u64, &[u8]) -> Result<(), SiftError>) -> Result<(), SiftError> {
    for entry in state.segments().iter().filter(|entry| entry.kind != SIFT_SEG_IMMUTABLE) {
        // SAFETY: the state keeps its index open.
        let index = unsafe { TextIndex::from_raw(state.get().index) };
        let mut docs = WbufReader::open(index, entry, false)?;
        while let Some(doc) = docs.next()? {
            check_interrupts()?;
            if let Some(value) = doc.terms().next().filter(|_| !doc.deleted) {
                visit(doc.key, value.term)?;
            }
        }
    }
    Ok(())
}

impl Later<'_> {
    fn visit_before(
        &mut self,
        end: u32,
        visit: &mut dyn FnMut(u64, &[u8]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        loop {
            check_interrupts()?;
            if self.next.is_none() {
                let next = self.values.next()?.and_then(unpack_row_value);
                self.next = next.map(|(row, value)| (row, value.to_vec()));
                stats::add(Stat::Consumed, u64::from(self.next.is_some()));
            }
            let Some((row, value)) = self.next.take_if(|(row, _)| row_superblock(*row) < end) else {
                return Ok(());
            };
            visit(row, &value)?;
        }
    }
}

impl<'a> BufferedValues<'a> {
    /// Passes the values of the rows before the superblock `end`, and after those of the last call, to
    /// `visit`. The rest waits in a sort of at most `sort_kb`.
    pub(super) fn visit_before(
        &mut self,
        state: &IndexState<'_>,
        end: u32,
        sort_kb: i32,
        cx: McxtRef<'a>,
        visit: &mut dyn FnMut(u64, &[u8]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        bm25a_phase_visit(VISIT_BUFFER_COUNT);
        if let Some(later) = &mut self.later {
            return later.visit_before(end, visit);
        }
        let begin = || ByteSort::begin(sort_kb.min(LARGEST_SORT_KB), Reads::Once, cx);
        let mut later = (end != u32::MAX).then(begin).transpose()?;
        bm25a_phase_visit(VISIT_READ_BUFFER);
        stats::add(Stat::BufferOpens, 1);
        let mut record = Vec::new();
        scan(state, |row, value| {
            stats::add(Stat::BufferDocs, 1);
            let Some(later) = later.as_mut().filter(|_| row_superblock(row) >= end) else {
                return visit(row, value);
            };
            stats::add(Stat::Ordered, 1);
            pack_row_value(row, value, &mut record);
            Ok(later.put(&record)?)
        })?;
        if let Some(later) = later {
            let values = later.finish()?;
            let space = values.space();
            stats::add(if space.on_disk { Stat::OrderDiskKb } else { Stat::OrderMemoryKb }, space.kb);
            self.later = Some(Later { values, next: None });
        }
        Ok(())
    }
}
