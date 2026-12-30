use super::types::{CPartPreds, CScanPgInfo, CSiftLazyGranule, SIFT_COLS_STR};
use crate::host::SiftConjunctInit;
use crate::storage::abi::granule_gp::{CCfiltPred, CR3ColDef};
use crate::storage::abi::structs::{CSiftColSchema, CSiftF2PartPin};
use crate::storage::granule::filter::cfilt_compile_impl;
use crate::storage::meta::stats::{PredicateShape, predicate_prior};
use crate::storage::store::types::pg_alloc0;
use core::ffi::{c_int, c_void};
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

pub(super) fn compile(s: *mut HostF2Scan, schema: *const CSiftColSchema) -> Result<(), SiftError> {
    unsafe {
        let scan = CScanPgInfo::load(s);
        let _context = PgMcxtGuard::switch(scan.cx);
        let count = scan.npreds as usize;
        let compiled = pg_alloc0(scan.cx, count * size_of::<CCfiltPred>())?.cast::<CCfiltPred>();
        let valid = pg_alloc0(scan.cx, count)?.cast::<bool>();
        let mut init = Vec::with_capacity(count.max(1));
        let sv = crate::f2::storage::abi::ColSchemaRef::from_ptr(schema);
        for (i, pred) in crate::guard::opt_slice(scan.preds, count)
            .iter()
            .enumerate()
        {
            let def = &*sv
                .and_then(|s| s.col_ptr(pred.col as usize))
                .unwrap_or(core::ptr::null())
                .cast::<CR3ColDef>();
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
        call_host(|err| sift_scan_bind_filter(s, compiled, valid, init.as_ptr(), err))
    }
}

pub(super) fn put(
    s: *mut HostF2Scan,
    schema: *const CSiftColSchema,
    tid: u64,
    maybe: bool,
    views: *const c_void,
    row: c_int,
) -> Result<(), SiftError> {
    call_host(|err| unsafe { sift_scan_put(s, schema, tid, maybe, views, row, err) })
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

#[allow(clippy::too_many_arguments)]
pub(super) fn take(
    s: *mut HostF2Scan,
    rel: *mut HostRel,
    schema: *const CSiftColSchema,
    pin: *mut CSiftF2PartPin,
    pp: *const CPartPreds,
    g: u32,
    decided: *const bool,
    px: *const HostPendingIndex,
    snap: *mut HostSnap,
) -> Result<bool, SiftError> {
    let mut taken = false;
    call_host(|err| unsafe {
        sift_scan_take(
            s, rel, schema, pin, pp, g, decided, px, snap, &mut taken, err,
        )
    })?;
    Ok(taken)
}

pub(super) fn count(scan: *mut c_void) -> Result<(), SiftError> {
    call_host(|err| unsafe { sift_scan_count(scan, err) })
}

pub(super) fn finish(s: *mut HostF2Scan) -> Result<(), SiftError> {
    call_host(|err| unsafe { sift_scan_finish(s, err) })
}
