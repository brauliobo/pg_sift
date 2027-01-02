use super::op_dispatch::{scan_pg_gran_stat, scan_pg_stat};
use super::op_dispatch_ops::scan_lazy_granule_load;
use super::types::{CPartPreds, CScanPgInfo, CSiftLazyGranule, SIFT_COLS_STR};
use super::types::{CSiftCfiltPred, GSTAT_BYTES_COMP, STAT_COMPRESSED};
use crate::f2::manifest::col_delta_idx::CColView;
use crate::host::SiftConjunctInit;
use crate::storage::abi::base::CColPred;
use crate::storage::abi::granule::{CChunkRef, CGranuleView};
use crate::storage::abi::granule_gp::{CCfiltPred, CR3ColDef};
use crate::storage::abi::structs::{CSiftColSchema, CSiftF2PartPin};
use crate::storage::granule::filter::cfilt_compile_impl;
use crate::storage::meta::adaptive::SiftAdaptiveFilter;
use crate::storage::meta::lazy::{GranuleConjuncts, filter_granule};
use crate::storage::meta::stats::{PredicateShape, predicate_prior};

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostF2Scan, HostIndexScan, HostPendingIndex, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_part::store::state::PredChunk;
use sift_host::SiftError;
use sift_pg_base::guard::{call_host, opt_slice, opt_slice_mut};
use sift_pg_base::pg::mcxt::PgMcxtGuard;

/// The bytes of a stored granule before its chunk references.
const GRANULE_HDR_LEN: usize = 16;

unsafe extern "C" {
    fn sift_scan_put(
        scan: *mut HostF2Scan,
        schema: *const CSiftColSchema,
        tid: u64,
        maybe: bool,
        views: *const c_void,
        row: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_scan_bind_filter(
        scan: *mut HostF2Scan,
        preds: *mut CCfiltPred,
        valid: *mut bool,
        order: *const SiftAdaptiveFilter,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_scan_load(
        scan: *mut HostF2Scan,
        rel: *mut HostRel,
        granule: *mut CSiftLazyGranule,
        chunks: *const i32,
        n: i32,
        rows: *const u16,
        nrows: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_scan_take(
        scan: *mut HostF2Scan,
        rel: *mut HostRel,
        schema: *const CSiftColSchema,
        pin: *mut CSiftF2PartPin,
        preds: *const CPartPreds,
        granule: u32,
        decided: *const bool,
        pending: *const HostPendingIndex,
        snap: *mut HostSnap,
        taken: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_scan_finish(scan: *mut HostF2Scan, err: *mut SiftErrBuf) -> SiftStatus;
}

pub(super) fn compile(s: &HostF2Scan, schema: &CSiftColSchema) -> Result<(), SiftError> {
    unsafe {
        let scan = CScanPgInfo::load(s);
        let _context = PgMcxtGuard::switch(scan.cx);
        let count = scan.npreds as usize;
        let compiled = sift_pg_base::pg::mem::alloc_typed_in::<CCfiltPred>(scan.cx, count, true)?;
        let valid = sift_pg_base::pg::mem::alloc_typed_in::<bool>(scan.cx, count, true)?;
        let compiled_sl = opt_slice_mut(compiled, count);
        let valid_sl = opt_slice_mut(valid, count);
        let mut init = Vec::with_capacity(count.max(1));
        let sv = crate::f2::storage::abi::ColSchemaRef::from_ref(schema);
        for (i, pred) in opt_slice(scan.preds, count).iter().enumerate() {
            let def = &*ptr::from_ref(
                sv.col(pred.col as usize).ok_or_else(|| sift_host::SiftError::invariant("missing predicate column"))?,
            )
            .cast::<CR3ColDef>();
            valid_sl[i] = cfilt_compile_impl(&mut compiled_sl[i], def, pred)?;
            let (shape, pass_prior) = predicate_prior(pred.op);
            let cpu_ns_row = match shape {
                PredicateShape::IsNull | PredicateShape::NotNull => 0.1,
                PredicateShape::Substring => 15.0,
                _ if def.store == SIFT_COLS_STR => 1.5,
                _ => 0.8,
            };
            init.push(SiftConjunctInit { col: pred.col, pass_prior, cpu_ns_row, barrier_group: 0, io_bytes_row: 0.0 });
        }
        let order = SiftAdaptiveFilter::new(scan.cx.as_ref(), &init)?;
        call_host(|err| sift_scan_bind_filter(s.as_ptr(), compiled, valid, &order, err))
    }
}

/// The predicates of an index scan on one granule of a part.
struct ScanConjuncts<'a> {
    rel: &'a HostRel,
    scan: &'a HostF2Scan,
    granule: &'a mut CSiftLazyGranule,
    view: &'a CGranuleView,
    preds: &'a [CColPred],
    compiled: &'a [CSiftCfiltPred],
    usable: &'a [bool],
    exceptions: &'a [bool],
    decided: &'a mut [bool],
}

impl GranuleConjuncts for ScanConjuncts<'_> {
    fn runnable(&self, slot: usize) -> bool {
        !self.decided[slot] && !self.exceptions[slot] && self.usable[slot]
    }
    fn missing_chunk(&self, slot: usize) -> Option<PredChunk> {
        let chunk_idx = self.preds[slot].col + 1;
        let at = chunk_idx as usize;
        // SAFETY: the granule has a flag and a chunk reference, not aligned, for each column and for the row addresses.
        unsafe {
            if opt_slice(self.granule.loaded, at + 1)[at] {
                return None;
            }
            let off = GRANULE_HDR_LEN + at * core::mem::size_of::<CChunkRef>();
            let raw = opt_slice(self.granule.rec, off + core::mem::size_of::<CChunkRef>());
            let chunk = raw[off..].as_ptr().cast::<CChunkRef>().read_unaligned();
            Some(PredChunk { chunk_idx, off: chunk.off, len: chunk.len })
        }
    }
    fn placement(&self) -> (u64, u32) {
        (self.granule.base, self.granule.prefix_len)
    }
    fn load(&mut self, chunks: &[c_int]) -> Result<u64, SiftError> {
        let bytes = scan_lazy_granule_load(self.rel, self.granule, chunks)?;
        // SAFETY: the scan is live.
        scan_pg_gran_stat(self.scan, GSTAT_BYTES_COMP, bytes);
        Ok(bytes)
    }
    fn view(&self) -> &CGranuleView {
        self.view
    }
    fn compiled(&self, slot: usize) -> &CCfiltPred {
        self.compiled[slot].kernel()
    }
    fn ran(&mut self, slot: usize, decided: bool) {
        self.decided[slot] = decided;
        scan_pg_stat(STAT_COMPRESSED, 1);
    }
}

/// Clears the rows of `active` that fail a predicate a chunk can answer as it is stored, and returns how many are left.
///
/// # Safety
/// `s` is a compiled scan with `pp` as its predicates on the part of `lg`, which `view` shows. `exceptions` and
/// `decided` have an entry for each predicate, and `active` a bit for each row of a granule.
#[allow(clippy::too_many_arguments)]
pub(super) fn filter_chunks(
    rel: &HostRel,
    s: &HostF2Scan,
    lg: &mut CSiftLazyGranule,
    view: &CGranuleView,
    pp: &CPartPreds,
    exceptions: &[bool],
    decided: &mut [bool],
    active: &mut [u64],
) -> Result<u32, SiftError> {
    unsafe {
        let info = CScanPgInfo::load(s);
        let order = &mut *info.order;
        let np = order.order().len();
        let mut granule = ScanConjuncts {
            rel,
            scan: s,
            granule: lg,
            view,
            preds: opt_slice(info.preds, np),
            compiled: opt_slice(pp.cf, np),
            usable: opt_slice(info.cf_ok, np),
            exceptions,
            decided,
        };
        let nrows = u32::from(granule.granule.gd.nrows);
        filter_granule(order, &mut granule, nrows, active)
    }
}

pub(super) fn put(
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    tid: u64,
    maybe: bool,
    views: Option<&[CColView]>,
    row: c_int,
) -> Result<(), SiftError> {
    let vp = views.map_or(ptr::null(), |v| v.as_ptr().cast());
    call_host(|err| unsafe { sift_scan_put(s.as_ptr(), schema, tid, maybe, vp, row, err) })
}

pub(super) fn load_framed(
    scan: &HostF2Scan,
    rel: &HostRel,
    lg: &mut CSiftLazyGranule,
    chunks: &[i32],
    rows: Option<&[u16]>,
) -> Result<(), SiftError> {
    let (rp, nr) = rows.map_or((ptr::null(), 0), |r| (r.as_ptr(), r.len() as i32));
    call_host(|err| unsafe {
        sift_scan_load(scan.as_ptr(), rel.as_ptr(), lg, chunks.as_ptr(), chunks.len() as i32, rp, nr, err)
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn take(
    s: &HostF2Scan,
    rel: &HostRel,
    schema: &CSiftColSchema,
    pin: &mut CSiftF2PartPin,
    pp: &CPartPreds,
    g: u32,
    decided: &[bool],
    px: Option<&HostPendingIndex>,
    snap: Option<&HostSnap>,
) -> Result<bool, SiftError> {
    let mut taken = false;
    call_host(|err| unsafe {
        sift_scan_take(
            s.as_ptr(),
            rel.as_ptr(),
            schema,
            pin,
            pp,
            g,
            decided.as_ptr(),
            px.map_or(ptr::null_mut(), HostPendingIndex::as_ptr).cast_const(),
            snap.map_or(ptr::null_mut(), HostSnap::as_ptr),
            &mut taken,
            err,
        )
    })?;
    Ok(taken)
}

pub(super) fn count(scan: &HostIndexScan) -> Result<(), SiftError> {
    let sd = scan.as_ptr().cast::<sift_pg_sys::pg::IndexScanDescData>();
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            sift_pg_sys::pg::pgstat_count_index_scan((*sd).indexRelation);
            sift_pg_sys::pg::index_scan_count_search(sd);
        })
    }
}

pub(super) fn finish(s: &HostF2Scan) -> Result<(), SiftError> {
    call_host(|err| unsafe { sift_scan_finish(s.as_ptr(), err) })
}
