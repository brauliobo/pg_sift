use super::Request;
use super::stats::{self, Stat};
use crate::bm25::sift_mem_sort_kb;
use crate::host::{pg_spool_close, spool_budget, spool_read, spool_rewind, spool_write, unwrap_or_raise};
use crate::index_access::byte_sort::{ByteSort, Reads, SortedBytes};
use crate::index_access::check_interrupts;
use crate::index_access::host::system::{bm25a_limit, bm25a_phase_visit};
use core::ffi::{c_int, c_void};
use core::marker::PhantomData;
use core::ptr;
use sift_abi::HostCallInfo;
use sift_bm25::facet_records::{pack_partial, pack_ranked, unpack_partial, unpack_ranked};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, guard};
use sift_pg_base::sys::pg::{self, ReturnSetInfo};

const LIMIT_FACET_SORT_KB: c_int = 10;
const VISIT_LOAD_PENDING: c_int = 11;
const VISIT_BEGIN_SORT: c_int = 12;
const VISIT_FACET_BEGIN: c_int = 13;
const VISIT_FOLD: c_int = 14;
const VISIT_FACET_FINISH: c_int = 15;
const FOLDED_BYTES: usize = 4096;
const SPOOL_HEADER: usize = size_of::<i64>() + size_of::<u32>();

/// Values with their counts, in the order in which they came, on disk when they need more memory.
struct CountSpool {
    spool: *mut c_void,
    bytes: u64,
    record: Vec<u8>,
}

#[derive(Clone, Copy)]
enum Order {
    /// The counts of one value next to each other.
    Grouped,
    /// The order of the result.
    Ranked,
}

enum Stage<'a> {
    /// Another sort holds the memory.
    Waiting(CountSpool),
    Sorting(ByteSort<'a>),
}

#[derive(Clone, Copy)]
struct Sorter<'a> {
    cx: McxtRef<'a>,
    limit: Option<i64>,
    kb: i32,
}

struct Counts<'a> {
    sorter: Sorter<'a>,
    order: Order,
    stage: Stage<'a>,
    record: Vec<u8>,
}

/// The rows that a call returns.
pub(super) struct Output<'a> {
    result: *mut ReturnSetInfo,
    call: PhantomData<&'a HostCallInfo>,
}

/// Sums the counts of the values, and writes the result of the request.
pub(super) struct Sums<'a> {
    request: &'a Request<'a>,
    cx: McxtRef<'a>,
    counts: Option<Counts<'a>>,
    counted: i64,
}

impl CountSpool {
    fn new(memory: usize, cx: McxtRef<'_>) -> Result<Self, SiftError> {
        // SAFETY: the spool lives in the context, which outlives this value.
        let spool = cx.switch(|| unsafe { spool_budget(memory) })?;
        Ok(Self { spool, bytes: 0, record: Vec::new() })
    }

    fn put(&mut self, value: &[u8], count: i64) -> Result<(), SiftError> {
        self.record.clear();
        self.record.extend_from_slice(&count.to_ne_bytes());
        self.record.extend_from_slice(&(value.len() as u32).to_ne_bytes());
        self.record.extend_from_slice(value);
        self.bytes += self.record.len() as u64;
        // SAFETY: this value owns the spool.
        unsafe { spool_write(self.spool, self.record.as_ptr(), self.record.len()) }
    }

    fn read(&mut self, bytes: usize) -> Result<&[u8], SiftError> {
        self.record.resize(bytes, 0);
        // SAFETY: this value owns the spool, and the record has room for `bytes`.
        unsafe { spool_read(self.spool, self.record.as_mut_ptr(), bytes) }?;
        Ok(&self.record)
    }

    /// Passes each value and its count to `visit`.
    fn drain(mut self, mut visit: impl FnMut(&[u8], i64) -> Result<(), SiftError>) -> Result<(), SiftError> {
        stats::add(Stat::HandoffBytes, self.bytes);
        // SAFETY: this value owns the spool.
        unsafe { spool_rewind(self.spool) }?;
        let mut left = self.bytes;
        while left > 0 {
            check_interrupts()?;
            let header = self.read(SPOOL_HEADER)?;
            let Some((count, length)) = header.split_first_chunk() else { break };
            let count = i64::from_ne_bytes(*count);
            let length = length.first_chunk().map_or(0, |length| u32::from_ne_bytes(*length)) as usize;
            visit(self.read(length)?, count)?;
            left -= (SPOOL_HEADER + length) as u64;
        }
        Ok(())
    }
}

impl Drop for CountSpool {
    fn drop(&mut self) {
        // SAFETY: this value owns the spool.
        unsafe { pg_spool_close(self.spool) };
    }
}

impl Order {
    fn pack(self, value: &[u8], count: i64, record: &mut Vec<u8>) {
        match self {
            Self::Grouped => pack_partial(value, count, record),
            Self::Ranked => pack_ranked(Some(value), count, record),
        }
    }
}

fn note_disk(sorted: &SortedBytes<'_>, stat: Stat) -> bool {
    let space = sorted.space();
    if space.on_disk {
        stats::add(stat, space.kb);
    }
    space.on_disk
}

#[cfg(feature = "testing")]
fn wait_at_test_gate() -> Result<(), PgError> {
    const FACET_SPILL: c_int = 93;
    unsafe extern "C-unwind" {
        fn sift_test_phase_wait(phase: c_int);
    }
    // SAFETY: the guard catches a canceled wait.
    guard(|| unsafe { sift_test_phase_wait(FACET_SPILL) })
}

impl<'a> Sorter<'a> {
    fn begin(self, order: Order) -> Result<ByteSort<'a>, PgError> {
        let reads = match (order, self.limit) {
            (Order::Ranked, Some(limit)) => Reads::First(limit),
            _ => Reads::Once,
        };
        ByteSort::begin(self.kb, reads, self.cx)
    }

    fn sort(self, order: Order, spool: CountSpool) -> Result<ByteSort<'a>, SiftError> {
        bm25a_phase_visit(VISIT_BEGIN_SORT);
        let (mut sort, mut record) = (self.begin(order)?, Vec::new());
        bm25a_phase_visit(VISIT_LOAD_PENDING);
        spool.drain(|value, count| {
            order.pack(value, count, &mut record);
            Ok(sort.put(&record)?)
        })?;
        stats::raise_to(Stat::SortKb, self.kb as u64);
        Ok(sort)
    }

    /// Adds the counts of each value.
    fn fold(self, partials: ByteSort<'_>) -> Result<CountSpool, SiftError> {
        bm25a_phase_visit(VISIT_FOLD);
        let mut partials = partials.finish()?;
        let on_disk = note_disk(&partials, Stat::PartialDiskKb);
        #[cfg(feature = "testing")]
        if on_disk {
            wait_at_test_gate()?;
        }
        #[cfg(not(feature = "testing"))]
        let _ = on_disk;
        let mut totals = CountSpool::new(FOLDED_BYTES, self.cx)?;
        let mut current: Option<(Vec<u8>, i64)> = None;
        partials.visit(usize::MAX, |record| {
            let Some((value, count)) = unpack_partial(record) else { return };
            stats::add(Stat::Visits, 1);
            if let Some((last, sum)) = &mut current {
                stats::add(Stat::Comparisons, 1);
                if last == value {
                    *sum += count;
                    return;
                }
                unwrap_or_raise(totals.put(last, *sum));
            }
            stats::add(Stat::Emitted, 1);
            current = Some((value.to_vec(), count));
        })?;
        if let Some((last, sum)) = current {
            totals.put(&last, sum)?;
        }
        Ok(totals)
    }
}

impl<'a> Counts<'a> {
    /// `partial` tells that a value can come more than once.
    fn begin(request: &Request<'_>, cx: McxtRef<'a>, partial: bool, other_kb: i32) -> Result<Self, SiftError> {
        bm25a_phase_visit(VISIT_FACET_BEGIN);
        let quarter = request.work_mem_kb / 4;
        let limit_kb = bm25a_limit(LIMIT_FACET_SORT_KB, quarter as u64) as i32;
        let sorter = Sorter { cx, limit: request.limit, kb: sift_mem_sort_kb(quarter.min(limit_kb)) };
        let order = if partial { Order::Grouped } else { Order::Ranked };
        bm25a_phase_visit(VISIT_BEGIN_SORT);
        let stage = if other_kb + sorter.kb > request.work_mem_kb {
            Stage::Waiting(CountSpool::new(0, cx)?)
        } else {
            stats::raise_to(Stat::SortKb, (sorter.kb + other_kb) as u64);
            Stage::Sorting(sorter.begin(order)?)
        };
        Ok(Self { sorter, order, stage, record: Vec::new() })
    }

    fn put(&mut self, value: &[u8], count: i64) -> Result<(), SiftError> {
        stats::add(if matches!(self.order, Order::Grouped) { Stat::Partials } else { Stat::Emitted }, 1);
        match &mut self.stage {
            Stage::Waiting(spool) => spool.put(value, count),
            Stage::Sorting(sort) => {
                self.order.pack(value, count, &mut self.record);
                Ok(sort.put(&self.record)?)
            }
        }
    }

    fn finish(self, missing: i64) -> Result<SortedBytes<'a>, SiftError> {
        bm25a_phase_visit(VISIT_FACET_FINISH);
        let Self { sorter, order, stage, mut record } = self;
        let mut sort = match stage {
            Stage::Waiting(spool) => sorter.sort(order, spool)?,
            Stage::Sorting(sort) => sort,
        };
        if matches!(order, Order::Grouped) {
            sort = sorter.sort(Order::Ranked, sorter.fold(sort)?)?;
        }
        if missing > 0 {
            stats::add(Stat::Nulls, 1);
            pack_ranked(None, missing, &mut record);
            sort.put(&record)?;
        }
        let ranked = sort.finish()?;
        note_disk(&ranked, Stat::FinalDiskKb);
        Ok(ranked)
    }
}

impl Output<'_> {
    /// # Safety
    /// `call` must be a call of `sift.facets` that lives for the lifetime of the result.
    pub(super) unsafe fn begin(call: *mut HostCallInfo) -> Result<Self, PgError> {
        // SAFETY: the caller passes a call whose rows are a text and a count.
        let result = guard(|| unsafe {
            pg::InitMaterializedSRF(call.cast(), 0);
            (*call.cast::<pg::FunctionCallInfoBaseData>()).resultinfo.cast()
        })?;
        Ok(Self { result, call: PhantomData })
    }

    fn write(&self, mut ranked: SortedBytes<'_>, limit: Option<i64>) -> Result<(), PgError> {
        let limit = limit.map_or(usize::MAX, |limit| limit as usize);
        // SAFETY: `begin` prepared the result, with a text and a count in each row.
        ranked.visit(limit, |record| unsafe {
            let Some((value, count)) = unpack_ranked(record) else { return };
            let text = value.map_or(ptr::null_mut(), |value| {
                pg::cstring_to_text_with_len(value.as_ptr().cast(), value.len() as c_int)
            });
            let (values, nulls) = ([pg::PointerGetDatum(text), count as pg::Datum], [value.is_none(), false]);
            let (rows, columns) = ((*self.result).setResult, (*self.result).setDesc);
            pg::tuplestore_putvalues(rows, columns, values.as_ptr(), nulls.as_ptr());
            if !text.is_null() {
                pg::pfree(text.cast());
            }
        })
    }
}

impl<'a> Sums<'a> {
    pub(super) const fn new(request: &'a Request<'a>, cx: McxtRef<'a>) -> Self {
        Self { request, cx, counts: None, counted: 0 }
    }

    /// Makes ready for values that come once, or more than once with `partial`, while another sort uses
    /// `other_kb`. Only the first call decides.
    pub(super) fn start(&mut self, partial: bool, other_kb: i32) -> Result<(), SiftError> {
        if self.counts.is_none() {
            self.counts = Some(Counts::begin(self.request, self.cx, partial, other_kb)?);
        }
        Ok(())
    }

    pub(super) fn add(&mut self, value: &[u8], count: i64) -> Result<(), SiftError> {
        self.counted += count;
        self.counts.as_mut().map_or(Ok(()), |counts| counts.put(value, count))
    }

    /// Writes the result for `total` matches.
    pub(super) fn finish(self, total: i64) -> Result<(), SiftError> {
        let missing = if self.request.counts_missing { total - self.counted } else { 0 };
        let Some(counts) = self.counts else {
            return Ok(());
        };
        Ok(self.request.output.write(counts.finish(missing)?, self.request.limit)?)
    }
}
