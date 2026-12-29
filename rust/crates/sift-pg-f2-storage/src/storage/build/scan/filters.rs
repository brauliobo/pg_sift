use super::types::{CPartPreds, CScanOp, CScanPgInfo, CSiftLazyGranule, SIFT_COLS_STR};
use crate::host::SiftConjunctInit;
use crate::storage::abi::granule_gp::{CCfiltPred, CR3ColDef};
use crate::storage::abi::structs::{CSiftColSchema, CSiftF2PartPin};
use crate::storage::granule::filter::cfilt_compile_impl;
use crate::storage::meta::stats::{PredicateShape, predicate_prior};
use crate::storage::store::types::pg_alloc0;
use core::ffi::c_void;
use sift_abi::{HostF2Scan, HostPendingIndex, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::mcxt::PgMcxtGuard;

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
        init: *const SiftConjunctInit,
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
    fn sift_scan_count(scan: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_scan_finish(scan: *mut HostF2Scan, err: *mut SiftErrBuf) -> SiftStatus;
}

pub(super) fn compile(a: &CScanOp) -> Result<(), SiftError> {
    unsafe {
        let scan = CScanPgInfo::load(a.s);
        let _context = PgMcxtGuard::switch(scan.cx);
        let count = scan.npreds as usize;
        let compiled = pg_alloc0(scan.cx, count * size_of::<CCfiltPred>())?.cast::<CCfiltPred>();
        let valid = pg_alloc0(scan.cx, count)?.cast::<bool>();
        let mut init = Vec::with_capacity(count.max(1));
        for (i, pred) in crate::guard::opt_slice(scan.preds, count)
            .iter()
            .enumerate()
        {
            let def = &*(*a.schema).cols.add(pred.col as usize).cast::<CR3ColDef>();
            *valid.add(i) = cfilt_compile_impl(&mut *compiled.add(i), def, pred)?;
            let (shape, pass_prior) = predicate_prior(pred.op);
            let cpu_ns_row = match shape {
                PredicateShape::IsNull | PredicateShape::NotNull => 0.1,
                PredicateShape::Substring => 15.0,
                _ if def.store == SIFT_COLS_STR => 1.5,
                _ => 0.8,
            };
            init.push(SiftConjunctInit {
                col: pred.col,
                pass_prior,
                cpu_ns_row,
                barrier_group: 0,
                io_bytes_row: 0.0,
            });
        }
        call_host(|err| sift_scan_bind_filter(a.s, compiled, valid, init.as_ptr(), err))
    }
}

pub(super) fn put(a: &CScanOp) -> Result<(), SiftError> {
    call_host(|err| unsafe { sift_scan_put(a.s, a.schema, a.u0, a.b0, a.p0, a.k, err) })
}

pub(super) fn load_framed(
    scan: *mut HostF2Scan,
    rel: *mut HostRel,
    lg: *mut CSiftLazyGranule,
    chunks: &[i32],
    rows: *const u16,
    nrows: i32,
) -> Result<(), SiftError> {
    call_host(|err| unsafe {
        sift_scan_load(
            scan,
            rel,
            lg,
            chunks.as_ptr(),
            chunks.len() as i32,
            rows,
            nrows,
            err,
        )
    })
}

pub(super) fn take(a: &mut CScanOp) -> Result<(), SiftError> {
    call_host(|err| unsafe {
        sift_scan_take(
            a.s,
            a.rel,
            a.schema,
            a.pin,
            a.pp,
            a.g,
            a.p0.cast(),
            a.px,
            a.snap,
            &mut a.b0,
            err,
        )
    })
}

pub(super) fn count(a: &CScanOp) -> Result<(), SiftError> {
    call_host(|err| unsafe { sift_scan_count(a.p0, err) })
}

pub(super) fn finish(a: &CScanOp) -> Result<(), SiftError> {
    call_host(|err| unsafe { sift_scan_finish(a.s, err) })
}
