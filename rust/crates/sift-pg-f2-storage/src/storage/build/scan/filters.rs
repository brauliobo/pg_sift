use super::types::{CPartPreds, CScanPgInfo, CSiftLazyGranule, SIFT_COLS_STR};
use crate::f2::manifest::col_delta_idx::CColView;
use crate::host::SiftConjunctInit;
use crate::storage::abi::granule_gp::{CCfiltPred, CR3ColDef};
use crate::storage::abi::structs::{CSiftColSchema, CSiftF2PartPin};
use crate::storage::granule::filter::cfilt_compile_impl;
use crate::storage::meta::stats::{PredicateShape, predicate_prior};
use crate::storage::store::types::pg_alloc0;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostF2Scan, HostIndexScan, HostPendingIndex, HostRel, HostSnap, SiftErrBuf, SiftStatus};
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

pub(super) fn compile(s: &HostF2Scan, schema: &CSiftColSchema) -> Result<(), SiftError> {
    unsafe {
        let scan = CScanPgInfo::load(s);
        let _context = PgMcxtGuard::switch(scan.cx);
        let count = scan.npreds as usize;
        let compiled = pg_alloc0(scan.cx, count * size_of::<CCfiltPred>())?.cast::<CCfiltPred>();
        let valid = pg_alloc0(scan.cx, count)?.cast::<bool>();
        let mut init = Vec::with_capacity(count.max(1));
        let sv = crate::f2::storage::abi::ColSchemaRef::from_ref(schema);
        for (i, pred) in crate::guard::opt_slice(scan.preds, count).iter().enumerate() {
            let def = &*sv.col_ptr(pred.col as usize).unwrap_or(ptr::null()).cast::<CR3ColDef>();
            *valid.add(i) = cfilt_compile_impl(&mut *compiled.add(i), def, pred)?;
            let (shape, pass_prior) = predicate_prior(pred.op);
            let cpu_ns_row = match shape {
                PredicateShape::IsNull | PredicateShape::NotNull => 0.1,
                PredicateShape::Substring => 15.0,
                _ if def.store == SIFT_COLS_STR => 1.5,
                _ => 0.8,
            };
            init.push(SiftConjunctInit { col: pred.col, pass_prior, cpu_ns_row, barrier_group: 0, io_bytes_row: 0.0 });
        }
        call_host(|err| sift_scan_bind_filter(s.as_ptr(), compiled, valid, init.as_ptr(), err))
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
    call_host(|err| unsafe { sift_scan_count(scan.as_ptr().cast(), err) })
}

pub(super) fn finish(s: &HostF2Scan) -> Result<(), SiftError> {
    call_host(|err| unsafe { sift_scan_finish(s.as_ptr(), err) })
}
