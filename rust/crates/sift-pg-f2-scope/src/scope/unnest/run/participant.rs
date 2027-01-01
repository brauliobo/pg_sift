//! The participants of a parallel unnest.
use crate::f2::scope::unnest::format1::{ScanKeys, restrict_source};
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::{count_grans, sift_f2_unnest_close};
use crate::f2::scope::unnest::run::{unnest_batch_inner, unnest_open_run_inner};
use crate::host::{
    sift_f2_pull_stats, sift_f2_staged_index, sift_r3_rs_pull_begin_units, sift_r3_rs_pull_end, sift_r3_rs_pull_unit,
    sift_rs_map_preagg_try_granule,
};
use crate::scope::leaf::call_host_init;
use crate::shared::GranuleOffer;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftAggRows, SiftAggScan, SiftAggStarRun, SiftF2GranOffer, SiftScopeRouter, SiftStoreQuals};
use sift_abi::{HostMemCtx, HostPendingIndex, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::par::{CSiftParPartHdr, CSiftParPlan};
use sift_pg_agg_exec::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_exec::abi::win_topn::{CSiftStoreParOps, ScanEmit};
use sift_pg_agg_exec::group::abi::CSiftAggGroup;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::frame::{global as pg_global, pg_result_out};
use sift_pg_base::pg::mcxt::{mcxt_current, mcxt_delete, mcxt_reset, pg_own_box};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_f1::abi::ws::SiftF1RangeC;
use sift_pg_f1::store_run::par::sift_rs_f1_par_plan;
use sift_pg_f2_storage::storage::root::scan::par::sift_f2_plan_window;
use sift_pg_sys::pg::ScanKeyData;
use std::rc::Rc;

/// The bytes of a part reference in the plan of a run that reads nothing.
const EMPTY_PLAN_REF: usize = 456;

/// One participant, which `cx` owns.
struct UnnestParticipant {
    u: CUnRun,
    heap: *mut HostRel,
    index: *mut HostRel,
    offers: Rc<GranuleOffers>,
    view: *const c_void,
    cx: *mut HostMemCtx,
    unit_cx: *mut HostMemCtx,
}
/// Where a plan goes: to `out`, or part by part to `emit`.
struct PlanRequest {
    router: *const SiftScopeRouter,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    out: *mut CSiftParPlan,
}
/// The granules that the scan of a run offers to the stored aggregates.
struct GranuleOffers {
    run: Cell<*mut CUnRun>,
    cx: *mut HostMemCtx,
    stored: Cell<Option<*mut c_void>>,
    error: Cell<Option<SiftError>>,
}

pub static FORMAT1_PARTICIPANTS: CSiftStoreParOps = CSiftStoreParOps {
    begin: Some(begin::<true>),
    plan: Some(plan),
    morsel_begin: Some(unit_begin),
    morsel: Some(unit),
    unmatched: None,
    end: Some(end),
    zones: None,
    source_plan: None,
    plan_window: None,
    plan_stream: None,
    morsel_begin_stream: None,
    morsel_set_cdview: None,
};
pub static FORMAT2_PARTICIPANTS: CSiftStoreParOps = CSiftStoreParOps {
    begin: Some(begin::<false>),
    plan_window: Some(sift_f2_plan_window),
    plan_stream: Some(plan_stream),
    morsel_begin_stream: Some(unit_begin_stream),
    ..FORMAT1_PARTICIPANTS
};

unsafe extern "C" fn begin<const FORMAT1: bool>(
    spec: *const CSiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut ScanKeyData,
    nkeys: c_int,
    _: *const SiftStoreQuals,
    snap: *mut HostSnap,
    stats: *mut CSiftAggScanStats,
    star: *mut SiftAggStarRun,
    _: *mut SiftAggRows,
    _: Option<ScanEmit>,
    _: *mut c_void,
) -> *mut SiftAggScan {
    // SAFETY: PostgreSQL passes the live relations, keys, snapshot and run of this scan.
    unsafe {
        pg_result_out(index, ptr::null_mut(), |out| {
            let cx = u_pg_mcxt_create_rs(mcxt_current(), c"sift unnest parallel scan")?;
            let _in_scan = PgMcxtGuard::switch(cx);
            let unit_cx = u_pg_mcxt_create_rs(cx, c"sift unnest parallel unit")?;
            let (u, view) = (FromZeros::new_zeroed(), ptr::null());
            let offers = Rc::new(GranuleOffers {
                run: Cell::new(ptr::null_mut()),
                cx,
                stored: Cell::default(),
                error: Cell::default(),
            });
            let raw = pg_own_box(cx, UnnestParticipant { u, heap, index, offers, view, cx, unit_cx })?.0;
            let p = &mut *raw;
            p.offers.run.set(&raw mut p.u);
            let none = ptr::null_mut();
            unnest_open_run_inner(
                &mut p.u,
                spec,
                none,
                none.cast(),
                heap,
                index,
                keys,
                nkeys,
                snap,
                stats,
                star.cast(),
                FORMAT1,
            )?;
            p.u.star = ptr::null_mut();
            if p.u.format1.is_null() {
                p.u.ps.gran_sink = Some(offer_granule);
                p.u.ps.gran_arg = Rc::as_ptr(&p.offers).cast_mut().cast();
            } else {
                restrict_source(&mut p.u, ScanKeys { first: keys, n: nkeys }, false)?;
            }
            *out = raw.cast();
            Ok(())
        })
    }
}
/// Whether the stored aggregates answer a granule. The unit that reads it raises a failure.
unsafe extern "C" fn offer_granule(arg: *mut c_void, offer: *const SiftF2GranOffer) -> bool {
    // SAFETY: `arg` is the live record of the participant whose scan offers the granule.
    unsafe {
        let offers = &*arg.cast::<GranuleOffers>();
        offers.stored_answer(&*offer.cast()).unwrap_or_else(|error| {
            offers.error.set(Some(error));
            false
        })
    }
}
unsafe extern "C" fn plan(scan: *mut SiftAggScan, router: *const SiftScopeRouter, out: *mut CSiftParPlan) {
    // SAFETY: `scan` is the participant that `begin` returned, and `out` is the plan to fill.
    unsafe {
        pg_global::result(|| {
            (*scan.cast::<UnnestParticipant>()).plan(&PlanRequest {
                router,
                bytes: 0,
                emit: ptr::null(),
                arg: ptr::null_mut(),
                out,
            })
        })
    }
}
unsafe extern "C" fn plan_stream(
    scan: *mut SiftAggScan,
    router: *const SiftScopeRouter,
    bytes: usize,
    emit: Option<unsafe extern "C" fn(*mut c_void, *const CSiftParPlan)>,
    arg: *mut c_void,
) {
    u_pg_phase_visit(0);
    let emit = emit.map_or(ptr::null(), |emit| emit as *const c_void);
    // SAFETY: `scan` is the participant that `begin` returned, and `emit` takes the parts of the plan with `arg`.
    unsafe {
        pg_global::result(|| {
            (*scan.cast::<UnnestParticipant>()).plan(&PlanRequest { router, bytes, emit, arg, out: ptr::null_mut() })
        })
    }
}
unsafe extern "C" fn unit_begin(scan: *mut SiftAggScan, view: *const u64, nview: u32) {
    // SAFETY: `scan` is the participant that `begin` returned, and `view` has `nview` words.
    unsafe {
        pg_global::result(|| {
            let p = &mut *scan.cast::<UnnestParticipant>();
            if p.u.format1.is_null() {
                return p
                    .begin_pull(sift_f2_staged_index(sift_pg_base::guard::opt_slice(view, nview as usize)).as_ref());
            }
            p.view = if nview > 0 { view.cast() } else { ptr::null() };
            Ok(())
        });
    }
}
unsafe extern "C" fn unit_begin_stream(
    scan: *mut SiftAggScan,
    lookup: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    arg: *mut c_void,
) {
    u_pg_phase_visit(1);
    // SAFETY: `scan` is the participant that `begin` returned, and `lookup` takes `arg`.
    unsafe {
        pg_global::result(|| {
            let staged = u_pg_pdel_lookup(lookup, arg)?;
            (*scan.cast::<UnnestParticipant>()).begin_pull(staged.map(|staged| staged.as_ref()))
        });
    }
}
unsafe extern "C" fn unit(
    scan: *mut SiftAggScan,
    into: *mut CSiftAggGroup,
    part: *const CSiftParPartHdr,
    first: u32,
    n: u32,
) {
    // SAFETY: `scan` is the participant that `begin` returned, and `into` is its live group table.
    unsafe {
        pg_global::result(|| {
            let p = &mut *scan.cast::<UnnestParticipant>();
            if p.u.where_empty {
                return Ok(());
            }
            (*p.u.pipe).group = into.cast();
            if p.u.format1.is_null() { p.read_part(&*part, first, n) } else { p.read_stretch(first, n) }
        });
    }
}
unsafe extern "C" fn end(scan: *mut SiftAggScan) {
    // SAFETY: `scan` is the participant that `begin` returned, and nothing uses it after its end.
    unsafe {
        pg_global::result(|| {
            let p = &mut *scan.cast::<UnnestParticipant>();
            if !p.u.pull.is_null() {
                sift_pg_base::guard::call_host(|err| sift_r3_rs_pull_end(p.u.pull, err))?;
            }
            if let Some(map) = p.offers.stored.get().filter(|map| !map.is_null()) {
                u_pg_map_end(map)?;
            }
            sift_f2_unnest_close((&raw mut p.u).cast());
            mcxt_delete(p.cx);
            Ok(())
        });
    }
}

impl UnnestParticipant {
    unsafe fn plan(&mut self, to: &PlanRequest) -> Result<(), SiftError> {
        // SAFETY: the run is open, `out` is null or a plan to fill, and the plan types of the formats have one layout.
        unsafe {
            if !self.u.format1.is_null() {
                return sift_rs_f1_par_plan(
                    self.heap.as_ref(),
                    self.index.as_ref(),
                    self.u.snap.as_ref(),
                    McxtRef::from_raw(self.cx),
                    &mut *to.out.cast(),
                );
            }
            if !self.u.where_empty {
                return u_pg_par_plan_scan(
                    self.heap,
                    self.index,
                    self.u.snap,
                    to.router.cast(),
                    to.bytes,
                    to.emit,
                    to.arg,
                    to.out,
                );
            }
            if let Some(out) = to.out.as_mut() {
                out.ref_bytes = EMPTY_PLAN_REF as _;
                out.refs = pg_alloc_slice::<u8>(ptr::null_mut(), EMPTY_PLAN_REF, false)?.cast();
            }
            Ok(())
        }
    }
    /// Opens the pull that reads the units, without the rows `staged` lists as deleted.
    fn begin_pull(&mut self, staged: Option<&HostPendingIndex>) -> Result<(), SiftError> {
        if self.u.where_empty {
            return Ok(());
        }
        let staged = staged.map_or(ptr::null(), |staged| ptr::from_ref(staged).cast());
        // SAFETY: the run is open, and its pull lives in the context of the participant.
        unsafe {
            let _in_scan = PgMcxtGuard::switch(self.cx);
            let u = &mut self.u;
            sift_pg_base::guard::call_host(|err| {
                sift_r3_rs_pull_begin_units(self.index, u.snap, &u.ps, staged, &mut u.pull, err)
            })
        }
    }
    /// Reads the granules `first..first + n` of a part of Format 2.
    unsafe fn read_part(&mut self, part: &CSiftParPartHdr, first: u32, n: u32) -> Result<(), SiftError> {
        // SAFETY: `begin_pull` opened the pull, and `part` is a part of the plan.
        unsafe {
            let since = *sift_f2_pull_stats(self.u.pull).cast::<CUnPullStats>();
            sift_pg_base::guard::call_host(|err| {
                sift_r3_rs_pull_unit(self.u.pull, ptr::from_ref(part).cast(), first, n, err)
            })?;
            self.read_batches()?;
            count_grans(&self.u, &since);
        }
        Ok(())
    }
    /// Reads the units `first..first + n` of Format 1, and frees what the read allocates.
    fn read_stretch(&mut self, first: u32, n: u32) -> Result<(), SiftError> {
        let stretch = SiftF1RangeC { view: self.view, sb_lo: first, sb_hi: first + n };
        // SAFETY: the run is open and owns its source, and `unit_begin` set the view of this unit.
        unsafe {
            {
                let _in_unit = PgMcxtGuard::switch(self.unit_cx);
                (*self.u.format1).begin(Some(&stretch))?;
                self.read_batches()?;
                self.u.end_source()?;
            }
            mcxt_reset(self.unit_cx);
        }
        count_grans(&self.u, &CUnPullStats::default());
        Ok(())
    }
    fn read_batches(&mut self) -> Result<(), SiftError> {
        loop {
            let batch = self.u.next_batch()?;
            if let Some(error) = self.offers.error.take() {
                return Err(error);
            }
            let Some(batch) = batch else { return Ok(()) };
            // SAFETY: a batch lives until the source reads again.
            unsafe { unnest_batch_inner(&mut self.u, batch.as_ref())? };
        }
    }
}

impl GranuleOffers {
    fn stored_answer(&self, offer: &GranuleOffer<'_>) -> Result<bool, SiftError> {
        // SAFETY: the run is open while its scan offers granules.
        unsafe {
            if self.stored.get().is_none() {
                let _in_scan = PgMcxtGuard::switch(self.cx);
                self.stored.set(Some(u_pg_map_begin(self.run.get())?));
            }
            match self.stored.get().filter(|map| !map.is_null()) {
                Some(map) => {
                    call_host_init(false, |hit, err| sift_rs_map_preagg_try_granule(map.cast(), offer, hit, err))
                }
                None => Ok(false),
            }
        }
    }
}
