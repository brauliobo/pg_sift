pub(crate) use crate::consts::SAGG_P_MAX;
use crate::preagg::core::abi::CSiftAggProjHost;
use crate::proj::ctx_key::{CSiftAggProjCtx, CSiftAggProjSource};
use crate::proj::heap::HeapRows;
pub(crate) use crate::proj::merge::{Merge, SortedRow, Source, Sources};
use crate::proj::sort::{PartDead, SortCursor, SortReader};
use crate::proj::top_rows::TopRows;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_agg::proj::{FirstKeyIntPred, first_key_bounds};
use sift_host::SiftError;
pub(crate) use sift_pg_agg_exec::f2_proj::{
    CSiftAggProjQuery, CSiftCell, CSiftPartDesc, CSiftProjColumns, CSiftProjKey, CSiftProjPartServe, CSiftProjPartSpec,
    CSiftProjParts, CSiftProjPred, CSiftProjSpec, SIFT_CELL_INT, SRV_END, SRV_TAKE,
};
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_storage::manifest::core_ext_vis::CSiftVisF2Guard;
pub(crate) const SPW_COL_DELTA: u8 = 4;
pub(crate) use sift_pg_f2_storage::storage::abi::consts::SIFT_MEM_INIT_BLOCK;
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct SortStats {
    pub nparts: c_int,
    pub nseeked: c_int,
    pub nbase: c_int,
    pub nrest_rows: i64,
    pub granules_skipped: u32,
    pub granules_read: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CProjHostView {
    pub(crate) derived: *mut c_void,
    pub(crate) derived_has_pred: bool,
    pub(crate) rel: *mut HostRel,
    pub(crate) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(crate) heap: *mut HostRel,
    pub(crate) preds: CountedArray<CSiftProjPred>,
    pub(crate) store_ncols: c_int,
    pub(crate) time_cols: [i16; 2],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CProjSrcView {
    pub(crate) rel: *mut HostRel,
    pub(crate) name: *const c_char,
    pub(crate) spec: *const CSiftProjSpec,
    pub(crate) parts: *const CSiftProjParts,
    pub(crate) serve: *const CSiftProjPartServe,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CProjCtxView {
    pub(crate) cols: *const CSiftProjColumns,
    pub(crate) plan: *const c_void,
    pub(crate) manifest_version: u64,
    pub(crate) base_parts: *const CSiftPartDesc,
    pub(crate) nbase: c_int,
}
/// Reads one projected part in order.
#[derive(Debug)]
pub(crate) struct PartStream {
    dead: *mut PartDead,
    part: *mut CSiftVisF2Guard,
    test_all: bool,
    cursor: SortCursor,
    columns: *const CSiftProjPartSpec,
    first: CSiftProjKey,
    preds: CountedArray<CSiftProjPred>,
    ncols: c_int,
    row: *mut CSiftCell,
    in_index: bool,
    pub(crate) stale: bool,
    pub(crate) skipped: u32,
    pub(crate) read: u32,
}

/// The parts and the rest of a scan, which a [`Merge`] reads in order.
#[derive(Debug)]
pub(crate) struct ScanSources<'a> {
    pub(crate) streams: &'a mut [PartStream],
    pub(crate) rest: Option<&'a mut TopRows>,
    pub(crate) heap: &'a mut HeapRows,
}

impl Sources for ScanSources<'_> {
    fn next_of(&mut self, source: Source) -> Result<Option<SortedRow>, SiftError> {
        match source {
            Source::Part(at) => self.streams[at].next(self.heap),
            Source::Kept => Ok(self.rest.as_mut().and_then(|rest| rest.next_row())),
        }
    }
}

/// An open scan of a projection, and of the rows that it does not hold yet.
#[derive(Debug)]
pub(crate) struct SortScan {
    pub(crate) memory: *mut HostMemCtx,
    pub(crate) ctx_storage: *mut CSiftAggProjCtx,
    pub(crate) h: *const CSiftAggProjHost,
    pub(crate) hv: CProjHostView,
    pub(crate) cv: CProjCtxView,
    pub(crate) src_ptr: *const CSiftAggProjSource,
    pub(crate) sv: CProjSrcView,
    pub(crate) pps: *mut CSiftProjPartSpec,
    pub(crate) first: CSiftProjKey,
    pub(crate) backward: bool,
    pub(crate) seek_cx: *mut HostMemCtx,
    pub(crate) last_child: *mut HostMemCtx,
    pub(crate) child_bytes: usize,
    pub(crate) streams: Vec<PartStream>,
    pub(crate) rest: Option<TopRows>,
    pub(crate) rest_over: bool,
    pub(crate) merge: Option<Merge>,
    pub(crate) test_all: bool,
    pub(crate) test_rest: bool,
    pub(crate) stats: SortStats,
    pub(crate) want: *mut bool,
}
pub(crate) mod ext {
    pub(crate) use crate::leaf::pg_context::{
        sift_r3_pg_count_index_scan, sift_r3_pg_mcxt_alloc_bytes, sift_r3_pg_mcxt_child_delta, sift_r3_pg_mcxt_create,
        sift_r3_pg_mem_work_half,
    };
    pub(crate) use crate::proj::ctx_key::sift_agg_proj_query_pred;
    pub(crate) use crate::proj::sort::{
        sift_r3_pg_phase_open_stream, sift_r3_pg_phase_open_streams, sift_r3_pg_sort_ctx_alloc_open,
        sift_r3_pg_sort_cursor_close, sift_r3_pg_sort_cursor_on_seek, sift_r3_pg_sort_cursor_step,
        sift_r3_pg_sort_host_view, sift_r3_pg_sort_open_read, sift_r3_pg_sort_part_dead_new,
        sift_r3_pg_sort_part_spec_new, sift_r3_pg_sort_pps_fill_want, sift_r3_pg_sort_row_dead,
        sift_r3_pg_sort_scan_rest, sift_r3_pg_sort_served_gens,
    };
    pub(crate) use sift_pg_agg_exec::f2_proj::sift_agg_sort_use;
    pub(crate) use sift_pg_agg_exec::f2_proj_pred::{
        ProjectionRow, sift_agg_in_seek_order, sift_agg_in_seek_pred_index, sift_agg_in_seek_preds,
        sift_agg_in_seek_values,
    };
    pub(crate) use sift_pg_f2_storage::storage::build::proj::{
        sift_proj_cursor_columns, sift_proj_cursor_progressive, sift_proj_cursor_reverse, sift_proj_cursor_stats,
        sift_proj_cursor_window,
    };
    pub(crate) use sift_pg_f2_storage::storage::derived::core::sift_proj_links;
}
use ext::*;
impl PartStream {
    pub(crate) fn close(&mut self) -> Result<(), SiftError> {
        let cursor = core::mem::replace(&mut self.cursor, SortCursor::NULL);
        if cursor.is_null() {
            return Ok(());
        }
        // SAFETY: the stream opened the cursor, and closes it once.
        sift_proj_cursor_stats(
            unsafe { cursor.as_ptr().cast::<sift_pg_f2_storage::storage::build::proj::ProjCursor>().as_ref() },
            &mut self.skipped,
            &mut self.read,
        );
        sift_r3_pg_sort_cursor_close(cursor)
    }

    /// The visibility state of the part.
    pub(crate) fn part(&mut self) -> Option<&mut CSiftVisF2Guard> {
        // SAFETY: the scan made it in its own memory, and one row is tested at a time.
        unsafe { self.part.as_mut() }
    }

    fn step(&mut self, heap: &mut HeapRows) -> Result<Option<SortedRow>, SiftError> {
        // SAFETY: the memory of the scan holds the cursor, the predicates and the row.
        unsafe {
            let preds = self.preds;
            let preds = &preds[..];
            while !self.cursor.is_null()
                && let Some(tid) = sift_r3_pg_sort_cursor_step(
                    self.cursor,
                    &*self.columns,
                    sift_pg_base::guard::opt_slice_mut(self.row, self.ncols.max(0) as usize),
                )?
            {
                let row = ProjectionRow::new(preds, self.row);
                let verdict = row.verdict(&self.first);
                if verdict == SRV_END {
                    break;
                }
                if verdict != SRV_TAKE || sift_r3_pg_sort_row_dead(&*self.dead, tid)? {
                    continue;
                }
                let filter = self.test_all || !row.decidable();
                if !(filter || self.in_index) || heap.accepts(self.part(), tid, filter)? {
                    return Ok(Some(SortedRow::new(
                        tid,
                        sift_pg_base::guard::opt_slice(self.row, self.ncols.max(0) as usize),
                    )));
                }
            }
            Ok(None)
        }
    }

    pub(crate) fn next(&mut self, heap: &mut HeapRows) -> Result<Option<SortedRow>, SiftError> {
        match self.step(heap)? {
            None => self.close().map(|()| None),
            row => Ok(row),
        }
    }
}

/// Takes the rows that the projection does not hold.
pub(crate) struct RestSink<'a> {
    pub(crate) scan: &'a mut SortScan,
    pub(crate) heap: &'a mut HeapRows,
    pub(crate) err: Option<SiftError>,
}

impl RestSink<'_> {
    fn take(&mut self, tid: u64, row: &[CSiftCell]) -> Result<(), SiftError> {
        let scan = &mut *self.scan;
        // SAFETY: `row` holds the cells of all store columns.
        unsafe {
            let filter = scan.test_rest || !ProjectionRow::new(&scan.hv.preds, row.as_ptr()).decidable();
            if (filter || !scan.hv.heap.is_null()) && !self.heap.accepts(None, tid, filter)? {
                return Ok(());
            }
            let row = SortedRow::new(tid, row);
            scan.rest_over |= !scan.rest.as_mut().map_or(Ok(false), |rest| rest.add(row, false))?;
        }
        scan.stats.nrest_rows += 1;
        Ok(())
    }
}

pub(crate) unsafe extern "C" fn take_rest_row(sink: *mut c_void, tid: u64, row: *const CSiftCell) {
    // SAFETY: `scan_rest_into_topk` passes its sink and a row with all store columns.
    unsafe {
        let sink = &mut *sink.cast::<RestSink<'_>>();
        if sink.err.is_none() {
            let ncols = sink.scan.hv.store_ncols.max(0) as usize;
            let row = sift_pg_base::guard::opt_slice(row, ncols);
            sink.err = sink.take(tid, row).err();
        }
    }
}
fn query_with_preds(hv: &CProjHostView, rq: &CSiftAggProjQuery) -> CSiftAggProjQuery {
    let mut q = *rq;
    q.npred = 0;
    for pred in hv.preds.iter() {
        q.pred[q.npred as usize] = sift_agg_proj_query_pred(pred);
        q.npred += 1;
        let nread = q.nread.max(0) as usize;
        if nread < q.read.len() && !q.read[..nread].contains(&pred.leaf) {
            q.read[nread] = pred.leaf;
            q.nread += 1;
        }
    }
    q
}
crate::scan::pg_safe_fns! {
    compute_first_key_bounds(first_kind: u32, spec: &CSiftProjSpec, preds: &[CSiftProjPred]) -> Option<(i64, i64)> => {
    {
        if first_kind != SIFT_CELL_INT || preds.is_empty() {
            return None;
        }
        let mut vals_storage: Vec<Vec<i64>> = Vec::new();
        let mut meta: Vec<(i32, u32)> = Vec::new();
        let lead_leaf = i32::from(spec.key[0].leaf);
        for p in preds {
            if i32::from(p.leaf) != lead_leaf || p.kind != SIFT_CELL_INT || p.nvals < 1 || p.vals.is_null() {
                continue;
            }
            let raw = sift_pg_base::guard::opt_slice(p.vals, p.nvals as usize);
            let mut vs = Vec::with_capacity(raw.len());
            for c in raw {
                vs.push(c.i);
            }
            vals_storage.push(vs);
            meta.push((i32::from(p.leaf), u32::from(p.op)));
        }
        let adapted: Vec<FirstKeyIntPred<'_>> = meta
            .iter()
            .zip(vals_storage.iter())
            .map(|(&(leaf, op), vs)| FirstKeyIntPred { leaf, op, vals: vs.as_slice() })
            .collect();
        first_key_bounds(lead_leaf, &adapted)
    }
    };
}
impl SortScan {
    pub(crate) fn open_stream(
        &mut self,
        read: SortReader,
        dead: &mut PartDead,
        part: &mut CSiftVisF2Guard,
        preds: CountedArray<CSiftProjPred>,
        row: &mut [CSiftCell],
        stale: bool,
        first_kind: u32,
    ) -> Result<PartStream, SiftError> {
        let (dead, part, row) = (ptr::from_mut(dead), ptr::from_mut(part), row.as_mut_ptr());
        // SAFETY: the caller passes what the scan opened for this part.
        unsafe {
            let spec = &*self.sv.spec;
            let mut own_preds = preds;
            if stale && !preds.is_empty() {
                let on_key = |pred: &&CSiftProjPred| {
                    spec.key[..spec.nkeys.max(0) as usize].iter().any(|key| key.leaf == pred.leaf)
                };
                let kept = preds.iter().filter(on_key);
                let kept = kept.copied().collect::<Vec<_>>();
                let kept = McxtRef::from_raw(ptr::null_mut()).alloc_slice(&kept)?;
                own_preds = CountedArray::from_raw(kept.as_ptr(), kept.len())?;
            }
            let (cursor, seeked) =
                sift_r3_pg_sort_cursor_on_seek(read, &*self.pps, spec, &preds, self.seek_cx.as_ref())?;
            self.stats.nseeked += c_int::from(seeked);
            if self.backward {
                sift_proj_cursor_reverse(
                    cursor.as_ptr().cast::<sift_pg_f2_storage::storage::build::proj::ProjCursor>().as_mut(),
                );
            }
            sift_proj_cursor_columns(cursor.as_ptr().cast(), self.want);
            sift_proj_cursor_progressive(cursor.as_ptr().cast());
            if let Some((lo, hi)) = compute_first_key_bounds(first_kind, spec, &preds) {
                sift_proj_cursor_window(
                    cursor.as_ptr().cast::<sift_pg_f2_storage::storage::build::proj::ProjCursor>().as_mut(),
                    lo,
                    hi,
                );
            }
            Ok(PartStream {
                dead,
                part,
                test_all: self.test_all || (stale && !preds.is_empty()),
                cursor,
                columns: self.pps,
                first: self.first,
                preds: own_preds,
                ncols: self.hv.store_ncols,
                row,
                in_index: !self.hv.heap.is_null(),
                stale,
                skipped: 0,
                read: 0,
            })
        }
    }

    fn prepare(
        host: &CSiftAggProjHost,
        wanted: &CSiftAggProjQuery,
        test_all: bool,
        memory: McxtRef<'_>,
    ) -> Result<Option<(Self, CSiftAggProjQuery)>, SiftError> {
        // SAFETY: the caller passes a host that outlives the scan.
        unsafe {
            let hv = sift_r3_pg_sort_host_view(&*host)?;
            let query = query_with_preds(&hv, wanted);
            let Some((ctx_storage, cv, src_ptr, sv)) = sift_r3_pg_sort_ctx_alloc_open(&*host, &query)? else {
                return Ok(None);
            };
            if query.norder > 0 && !sift_agg_sort_use(sv.spec, &query).order {
                return Ok(None);
            }
            let scan = Self {
                memory: memory.as_ptr(),
                ctx_storage,
                h: host,
                hv,
                cv,
                src_ptr,
                sv,
                pps: ptr::null_mut(),
                first: (*sv.spec).key[0],
                backward: false,
                seek_cx: ptr::null_mut(),
                last_child: ptr::null_mut(),
                child_bytes: 0,
                streams: Vec::new(),
                rest: None,
                rest_over: false,
                merge: None,
                test_all,
                test_rest: test_all || hv.derived_has_pred,
                stats: SortStats::default(),
                want: ptr::null_mut(),
            };
            Ok(Some((scan, query)))
        }
    }

    /// Opens the scan, or returns nothing when the projection cannot answer within the memory of a query.
    ///
    /// # Safety
    /// `host` must be complete and outlive the scan.
    pub(crate) fn open(
        host: &CSiftAggProjHost,
        wanted: &CSiftAggProjQuery,
        test_all: bool,
        heap: &mut HeapRows,
        memory: McxtRef<'_>,
    ) -> Result<Option<Self>, SiftError> {
        let memory = memory.child(c"sift projection streams")?;
        let opened = memory.switch(|| {
            let Some((mut scan, query)) = Self::prepare(host, wanted, test_all, memory)? else {
                return Ok(None);
            };
            if scan.open_streams(&query, heap)? {
                return Ok(Some(scan));
            }
            scan.close().map(|()| None)
        })?;
        // SAFETY: the relation is open, and nothing uses the memory of a scan that did not open.
        unsafe {
            match &opened {
                Some(scan) if !scan.hv.derived.is_null() => sift_r3_pg_count_index_scan(scan.hv.derived.cast()),
                Some(_) => {}
                None => host_mcxt_delete(memory.as_ptr())?,
            }
        }
        Ok(opened)
    }

    pub(crate) fn next(&mut self, heap: &mut HeapRows) -> Result<Option<SortedRow>, SiftError> {
        let Some(merge) = &mut self.merge else {
            return Ok(None);
        };
        merge.next(&mut ScanSources { streams: &mut self.streams, rest: self.rest.as_mut(), heap })
    }

    /// Whether the cells of the row that `next` returned last are the current ones of the table row. The
    /// part is that of the row, if it came from one.
    pub(crate) fn last_row(&mut self) -> (bool, Option<&mut CSiftVisF2Guard>) {
        match self.merge.as_ref().and_then(Merge::source) {
            Some(Source::Part(at)) => (!self.streams[at].stale, self.streams[at].part()),
            Some(Source::Kept) => (!self.rest.as_ref().is_some_and(TopRows::is_stale), None),
            None => (true, None),
        }
    }

    pub(crate) fn stats(&self) -> SortStats {
        let mut stats = self.stats;
        for stream in &self.streams {
            let (mut skipped, mut read) = (stream.skipped, stream.read);
            if !stream.cursor.is_null() {
                // SAFETY: the stream holds the cursor open.
                sift_proj_cursor_stats(
                    unsafe {
                        stream.cursor.as_ptr().cast::<sift_pg_f2_storage::storage::build::proj::ProjCursor>().as_ref()
                    },
                    &mut skipped,
                    &mut read,
                );
            }
            stats.granules_skipped += skipped;
            stats.granules_read += read;
        }
        stats
    }

    /// Closes what the scan opened. The caller deletes its memory.
    fn close(mut self) -> Result<(), SiftError> {
        self.streams.iter_mut().try_for_each(PartStream::close)?;
        if let Some(rest) = self.rest {
            rest.end();
        }
        Ok(())
    }

    pub(crate) fn end(self) -> Result<(), SiftError> {
        let memory = self.memory;
        self.close()?;
        // SAFETY: the scan was the only user of its memory.
        unsafe { host_mcxt_delete(memory) }
    }
}
