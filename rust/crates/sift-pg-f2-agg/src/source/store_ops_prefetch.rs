use crate::common::call_eb;
use crate::consts::SIFT_PF_WINDOW_GRANULES;
use crate::leaf::pg::sift_f2as_pg_phase;
use crate::leaf::pg::{
    sift_f2as_pg_prefetch_cols, sift_f2as_pg_store_pf_granule_wanted, sift_f2as_pg_store_pf_remote_emit,
    sift_f2as_pg_store_pf_remote_op, sift_f2as_pg_store_pf_sel_info, sift_f2as_pg_zone_bind_quals_tramp,
    sift_f2as_pg_zone_compile_quals_tramp,
};
use crate::leaf::scan_planning::begin_index_morsel;
use crate::scan::fill::CAggScan;
use crate::scan::fill::scan::morsel::{open_scan, read_unit, release};
use crate::scan::layout::scan_state;
use crate::scan::unit_zones::sift_agg_scan_zones;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgExecutorState;
use sift_abi::format::SIFT_PART_FLAG_INLINE_STREAM;
use sift_abi::handles::SiftAggScan;
use sift_abi::handles::SiftScopeRouter;
use sift_abi::handles::{SiftAggInput, SiftParPlan};
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_agg::scan::PrefetchSpans;
use sift_host::SiftError;
use sift_pg_agg_exec::abi::par::CSiftParPlan;
use sift_pg_agg_exec::abi::win_topn::{CdViewFn, PageFn, StagedDeadFn};
use sift_pg_agg_exec::shared::f2::scan_unit_zones::CSiftUnitZone;
use sift_pg_agg_exec::shared::plan::expr_lower::CSiftAggInput;
use sift_pg_agg_exec::store_scan::{ParUnit, ScanArgs, ScanCallback, StoreScan, StoreScans, UnitZones};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::pg_try_call;
use sift_pg_f2_scope::shared::CSiftStoreQuals;
use sift_pg_f2_storage::storage::root::scan::par;
use sift_pg_f2_storage::storage::store::scan as table;
use sift_pg_f2_storage::storage::store::types_scan::{CSiftPartRead, CSiftStorePart};
const SIFT_TIER_PF_WINDOW_GRANULES: usize = 32;
use sift_pg_f2_storage::consts::SIFT_POINT_MAX_VALUES;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct F2ZoneOps {
    pub table_text: bool,
    pub table_star: bool,
    pub table_json: bool,
    pub batch_cols: c_int,
    pub in_keys_max: u32,
    pub compile_quals: unsafe extern "C" fn(*mut HostRel, *mut c_void, *mut c_void, *mut HostMemCtx) -> *mut c_void,
    pub bind_quals: unsafe extern "C" fn(*mut HostRel, *mut c_void, *mut sift_abi::PgExprContext),
    pub quals_keys: unsafe extern "C" fn(*const c_void, *mut *mut sift_pg_sys::pg::ScanKeyData, *mut c_int) -> bool,
    pub scan_table: unsafe extern "C" fn(
        *const c_void,
        *mut c_void,
        *mut HostRel,
        *const c_void,
        *mut c_void,
        *const u64,
        c_int,
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ),
    pub scan_run: unsafe extern "C" fn(
        *const sift_abi::handles::SiftAggSpec,
        *mut sift_abi::handles::SiftAggGroup,
        *mut HostRel,
        *mut HostRel,
        *mut sift_pg_sys::pg::ScanKeyData,
        c_int,
        *mut sift_abi::HostSnap,
        *const u64,
        c_int,
        *const sift_abi::handles::SiftScopeRouter,
        *mut sift_abi::handles::SiftAggScanStats,
        *mut sift_abi::handles::SiftAggStarRun,
        *const c_void,
        *mut c_void,
    ),
    pub scan_arms: unsafe extern "C" fn(
        *mut c_void,
        *const c_void,
        *mut c_void,
        *mut HostRel,
        *mut c_void,
        c_int,
        *mut sift_abi::HostSnap,
    ),
}
use sift_pg_agg_exec::abi::{
    par::CSiftParPartHdr,
    spec::{CSiftAggScanStats, CSiftAggSpec},
    win_topn::{CSiftStoreParOps, ScanEmit},
};
use sift_pg_agg_exec::group::abi::CSiftAggGroup;
unsafe extern "C" fn zone_quals_keys(
    q: *const c_void,
    keys: *mut *mut sift_pg_sys::pg::ScanKeyData,
    nkeys: *mut c_int,
) -> bool {
    unsafe {
        let q = q.cast::<CSiftStoreQuals>();
        if !(*q).possible {
            return false;
        }
        *keys = (*q).keys;
        *nkeys = (*q).nkeys;
        true
    }
}
use crate::leaf::trampolines::{sift_agg_scan_run_arms, sift_agg_scan_table};
use sift_pg_f2_storage::storage::root::scan::par::sift_f2_plan_window;
sift_pg_base::pg_extern! {
    fn sift_agg_scan_run_ext(spec: *const sift_abi::handles::SiftAggSpec, g: *mut sift_abi::handles::SiftAggGroup, heap: *mut HostRel, index: *mut HostRel, keys: *mut sift_pg_sys::pg::ScanKeyData, nkeys: c_int, snap: *mut sift_abi::HostSnap, skip: *const u64, nskip: c_int, router: *const sift_abi::handles::SiftScopeRouter, stats: *mut sift_abi::handles::SiftAggScanStats, star: *mut sift_abi::handles::SiftAggStarRun, next_chunk: *const c_void, chunk_arg: *mut c_void);
}
#[unsafe(no_mangle)]
pub static sift_f2_zone_ops: F2ZoneOps = F2ZoneOps {
    table_text: true,
    table_star: true,
    table_json: true,
    batch_cols: 0,
    in_keys_max: SIFT_POINT_MAX_VALUES as u32,
    compile_quals: sift_f2as_pg_zone_compile_quals_tramp,
    bind_quals: sift_f2as_pg_zone_bind_quals_tramp,
    quals_keys: zone_quals_keys,
    scan_table: sift_agg_scan_table,
    scan_run: sift_agg_scan_run_ext,
    scan_arms: sift_agg_scan_run_arms,
};
#[unsafe(no_mangle)]
pub static sift_f2_par_ops: CSiftStoreParOps = CSiftStoreParOps {
    begin: Some(sift_agg_scan_begin),
    plan: Some(sift_agg_scan_plan),
    morsel_begin: Some(sift_agg_scan_morsel_begin),
    morsel: Some(sift_agg_scan_morsel),
    unmatched: Some(sift_agg_scan_unmatched),
    end: Some(sift_agg_scan_end),
    zones: Some(sift_agg_scan_zones),
    source_plan: Some(sift_f2_agg_source_par_plan),
    plan_window: Some(sift_f2_plan_window),
    plan_stream: Some(sift_agg_scan_plan_stream),
    morsel_begin_stream: Some(sift_agg_scan_morsel_stream),
    morsel_set_cdview: Some(sift_agg_scan_morsel_set_cdview),
};
pub unsafe fn sift_store_prefetch_was_offered(r: *mut c_void, g: u32, answered: *mut bool) -> bool {
    if r.is_null() || answered.is_null() {
        return false;
    }
    unsafe {
        let r = &mut *r.cast::<CSiftPartRead>();
        let cur0 = r.pf_check_cur as usize;
        let n = r.pf_nchecked as usize;
        let cur = cur0 + r.pf_checked_g[cur0..n].partition_point(|&x| x < g);
        if cur < n && r.pf_checked_g[cur] == g {
            *answered = r.pf_checked_ans[cur];
            r.pf_check_cur = (cur + 1) as u8;
            return true;
        }
        r.pf_check_cur = cur as u8;
        false
    }
}
unsafe fn emit_prefetch_spans(p: &mut CSiftStorePart, spans: &[[u32; 2]]) -> Result<(), SiftError> {
    unsafe {
        let o = &*(*p.s).o;
        let r = &mut *p.r;
        let pin = &*p.pin;
        let (part, dir) = (pin.part_ptr(), pin.granules());
        let flags: u32 = (*part).hdr().flags;
        if !spans.is_empty()
            && !dir.is_empty()
            && o.pinwin.is_null()
            && (flags & SIFT_PART_FLAG_INLINE_STREAM) == 0
            && !r.has_cands
        {
            let remote = (*part).remote;
            let grans = o.grans;
            if !remote.is_null() {
                let enq = call_eb(|eb| sift_f2as_pg_store_pf_remote_emit(p, spans, eb))?;
                if enq && !grans.is_null() {
                    (*grans).aio_batches += 1;
                }
            } else {
                let (mut dense, mut selective) = (false, false);
                sift_f2as_pg_store_pf_sel_info(p, &mut dense, &mut selective);
                if r.pf_win == 0 || dense {
                    let sel = o.npreds > 0 && selective;
                    let want: *const bool = if sel {
                        r.phys_pred_want
                    } else if r.all_phys_want {
                        ptr::null()
                    } else {
                        r.phys_want
                    };
                    let pf = call_eb(|eb| {
                        sift_f2as_pg_prefetch_cols(
                            o.rel,
                            part,
                            dir.as_ptr(),
                            spans,
                            spans.len() as i32,
                            want,
                            !sel && !o.tids_unneeded,
                            eb,
                        )
                    })?;
                    if pf > 0 && !grans.is_null() {
                        (*grans).aio_batches += 1;
                        (*grans).aio_blocks += pf;
                    }
                }
            }
        }
        r.pf_win += 1;
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_rs_store_prefetch_window(p: *mut CSiftStorePart, cur_g: u32) -> Result<(), SiftError> {
    unsafe {
        let Some(sp) = p.as_ref() else {
            return Ok(());
        };
        if sp.r.is_null() || sp.pin.is_null() {
            return Ok(());
        }
        let r = &mut *sp.r;
        let s = &*sp.s;
        if !r.order.is_null() || s.replaying || r.has_cands {
            return Ok(());
        }
        let is_remote = !(*(*sp.pin).part_ptr()).remote.is_null();
        let span = r.span;
        let nspans = r.nspans;
        let spans_items = r.spans.items;
        let mut pf_span = r.pf_span;
        let mut pf_g = r.pf_g;
        let win = if is_remote { SIFT_TIER_PF_WINDOW_GRANULES } else { SIFT_PF_WINDOW_GRANULES };
        if pf_span < span {
            pf_span = span;
            pf_g = cur_g;
        }
        if pf_span >= nspans {
            return Ok(());
        }
        r.pf_nchecked = 0u8;
        r.pf_check_cur = 0u8;
        let mut spans = PrefetchSpans::<SIFT_TIER_PF_WINDOW_GRANULES>::new();
        let mut taken = 0usize;
        for cur_span in pf_span..nspans {
            if taken >= win {
                break;
            }
            let item = *spans_items.add(cur_span as usize);
            let mut lo = if cur_span == span { pf_g.max(cur_g) } else { pf_g };
            let hi = item[1];
            if lo < item[0] {
                lo = item[0];
            }
            let take = (hi.saturating_sub(lo) as usize).min(win.saturating_sub(taken)) as u32;
            for g in lo..lo + take {
                if call_eb(|eb| sift_f2as_pg_store_pf_granule_wanted(p, g, eb))? {
                    spans.push(g);
                }
            }
            lo += take;
            taken += take as usize;
            pf_g = lo;
            if pf_g >= hi {
                pf_span = cur_span + 1;
                pf_g = if pf_span < nspans { (*spans_items.add(pf_span as usize))[0] } else { 0 };
            }
        }
        r.pf_span = pf_span;
        r.pf_g = pf_g;
        emit_prefetch_spans(&mut *p, &spans.spans[..spans.len])
    }
}
pub(crate) unsafe fn sift_r3_rs_store_prefetch_morsel(
    p: *mut CSiftStorePart,
    g_lo: u32,
    g_hi: u32,
) -> Result<(), SiftError> {
    unsafe {
        let Some(sp) = p.as_ref() else {
            return Ok(());
        };
        if g_lo >= g_hi || sp.pin.is_null() || sp.r.is_null() {
            return Ok(());
        }
        let r = &mut *sp.r;
        if (*sp.s).replaying || r.has_cands {
            return Ok(());
        }
        let is_remote = !(*(*sp.pin).part_ptr()).remote.is_null();
        let win = if is_remote { SIFT_TIER_PF_WINDOW_GRANULES } else { SIFT_PF_WINDOW_GRANULES };
        r.pf_nchecked = 0u8;
        r.pf_check_cur = 0u8;
        let mut spans = PrefetchSpans::<SIFT_TIER_PF_WINDOW_GRANULES>::new();
        for g in g_lo..g_hi.min(g_lo.saturating_add(win as u32)) {
            if call_eb(|eb| sift_f2as_pg_store_pf_granule_wanted(p, g, eb))? {
                spans.push(g);
            }
        }
        emit_prefetch_spans(&mut *p, &spans.spans[..spans.len])
    }
}
pub(crate) unsafe fn sift_r3_rs_store_prefetch_advance(p: *mut CSiftStorePart, cur_g: u32) -> Result<(), SiftError> {
    let store_part = p;
    unsafe {
        if !p.is_null() && !(*store_part).remote_pf.is_null() && !(*store_part).pin.is_null() {
            call_eb(|eb| sift_f2as_pg_store_pf_remote_op(p, cur_g, false, eb))?;
        }
    }
    Ok(())
}
pub(crate) unsafe fn sift_r3_rs_store_prefetch_close(p: *mut CSiftStorePart) -> Result<(), SiftError> {
    let store_part = p;
    unsafe {
        if !p.is_null() && !(*store_part).remote_pf.is_null() {
            call_eb(|eb| sift_f2as_pg_store_pf_remote_op(p, 0, true, eb))?;
        }
    }
    Ok(())
}

struct F2Scans;
impl StoreScans for F2Scans {
    fn begin<'a>(&self, args: ScanArgs<'a>) -> Result<&'a mut dyn StoreScan<'a>, SiftError> {
        let scan = unsafe { open_scan(args) }?;
        Ok(scan)
    }

    fn has_zones(&self) -> bool {
        true
    }

    fn window_bytes(&self) -> Option<Result<usize, SiftError>> {
        Some(unsafe { pg_try_call(|| sift_f2_plan_window()) })
    }

    fn has_source_plan(&self) -> bool {
        true
    }

    fn source_plan(
        &self,
        estate: &PgExecutorState,
        input: &CSiftAggInput,
        out: &mut CSiftParPlan,
    ) -> Result<(), SiftError> {
        crate::scan::batch::source::source_plan(estate, input, out)
    }
}

impl UnitZones for CAggScan<'_> {
    fn has_zones(&self) -> bool {
        true
    }

    unsafe fn zones(&self, plan: &CSiftParPlan, attno: i16, out: &mut [CSiftUnitZone]) -> Result<bool, SiftError> {
        unsafe { crate::scan::unit_zones::sift_f2e_pg_unit_zones_run(self, plan, attno, out.as_mut_ptr()) }
    }
}

impl CAggScan<'_> {
    fn prepare_index_plan(&mut self, router: Option<&SiftScopeRouter>) {
        let raw = router.map_or(core::ptr::null_mut(), |h| h.as_ptr());
        unsafe {
            crate::scan::fill::scan::run::set_router_visibility(
                self,
                raw.cast::<sift_pg_f2_storage::storage::cube::scope::SiftScopeRouter>().as_ref(),
            );
            if let Some(scan) = self.scan {
                scan_state(scan).router.set(raw.cast());
            }
        }
    }
}

impl<'a> StoreScan<'a> for CAggScan<'a> {
    fn plan(&mut self, router: Option<&SiftScopeRouter>, out: &mut CSiftParPlan) -> Result<(), SiftError> {
        unsafe {
            sift_f2as_pg_phase(3);
            if let Some(index) = self.scan {
                self.prepare_index_plan(router);
                pg_try_call(|| par::sift_f2_par_plan_build(index.as_ptr(), ptr::from_mut(out).cast()))
            } else if self.unsatisfiable {
                let ref_bytes = size_of::<crate::scan::fill::scan::CSiftParPartRef>();
                let refs = call_eb(|eb| crate::leaf::pg_req::f2_palloc_in(ptr::null_mut(), ref_bytes, false, eb))?;
                *out = CSiftParPlan {
                    refs,
                    ref_bytes,
                    nrefs: 0,
                    _pad0: 0,
                    staged_dead: ptr::null_mut(),
                    nstaged: 0,
                    _pad1: 0,
                    cdview: ptr::null_mut(),
                    cdview_bytes: 0,
                };
                Ok(())
            } else {
                crate::source::store_plan::sift_r3_pg_store_par_plan(
                    &mut *self.store_scan.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                    ptr::from_mut(out).cast(),
                )
            }
        }
    }
    fn plan_stream(
        &mut self,
        router: Option<&SiftScopeRouter>,
        window: usize,
        page: ScanCallback<'_, PageFn>,
    ) -> Result<(), SiftError> {
        unsafe {
            sift_f2as_pg_phase(0);
            if self.scan.is_some() {
                self.prepare_index_plan(router);
            }
            let index = self.scan;

            let (emit, arg) = page.parts();
            let emit = (emit as *const ()).cast();
            if let Some(index) = index {
                pg_try_call(|| par::sift_f2_par_plan_stream(index.as_ptr(), window, emit, arg))?;
            } else if !self.unsatisfiable {
                let store =
                    self.store_scan.ok_or_else(|| SiftError::invariant("missing store for aggregate stream"))?;
                crate::source::store_plan::sift_r3_pg_store_par_stream(&mut *store.as_ptr().cast(), window, emit, arg)?;
            }
            Ok(())
        }
    }
    fn unit_begin(&mut self, staged: &'a [u64]) -> Result<(), SiftError> {
        unsafe {
            sift_f2as_pg_phase(4);
            if self.scan.is_some() {
                let n = u32::try_from(staged.len()).map_err(|_| SiftError::invariant("too many staged rows"))?;
                let dead = if staged.is_empty() { ptr::null() } else { staged.as_ptr() };
                call_eb(|eb| begin_index_morsel(self, dead, n, ptr::null(), ptr::null_mut(), eb))
            } else {
                let count = staged.first().ok_or_else(|| SiftError::invariant("missing staged row count"))?;
                if *count >= staged.len() as u64 {
                    return Err(SiftError::invariant("invalid staged row count"));
                }
                pg_try_call(|| {
                    table::sift_f2_store_scan_morsel_begin(
                        self.store_scan.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                        staged.as_ptr(),
                    )
                })
            }
        }
    }
    fn unit_begin_stream(&mut self, dead: Option<ScanCallback<'a, StagedDeadFn>>) -> Result<(), SiftError> {
        let (lookup, arg) = dead.map_or((ptr::null(), ptr::null_mut()), |cb| {
            let (lookup, arg) = cb.parts();
            ((lookup as *const ()).cast(), arg)
        });
        unsafe {
            sift_f2as_pg_phase(1);
            if self.scan.is_some() {
                call_eb(|eb| begin_index_morsel(self, ptr::null(), 0, lookup, arg, eb))
            } else {
                let store =
                    self.store_scan.ok_or_else(|| SiftError::invariant("missing store for aggregate stream"))?;
                pg_try_call(|| {
                    table::sift_f2_store_morsel_stream(
                        &mut *store.as_ptr().cast(),
                        sift_pg_f2_storage::storage::store::types_scan::PendingLookup::from_raw(lookup.cast_mut(), arg),
                    )
                })
            }
        }
    }
    fn set_cdview(&mut self, read: ScanCallback<'a, CdViewFn>) -> Result<(), SiftError> {
        let (read, arg) = read.parts();
        let function = (read as *const ()).cast();
        unsafe {
            sift_f2as_pg_phase(2);
            if let Some(index) = self.scan {
                par::sift_f2_scan_morsel_set_cdview(
                    index,
                    sift_pg_f2_storage::storage::root::HostCallback::from_raw(function, arg),
                );
            } else {
                let store =
                    self.store_scan.ok_or_else(|| SiftError::invariant("missing store for aggregate stream"))?;
                table::sift_f2_store_morsel_set_cdview(
                    &mut *store.as_ptr().cast(),
                    sift_pg_f2_storage::storage::store::types_scan::DeltaReader::from_raw(function, arg),
                );
            }
        }
        Ok(())
    }
    fn unit(
        &mut self,
        into: Option<&mut CSiftAggGroup>,
        unit: ParUnit<'_>,
        first: u32,
        n: u32,
    ) -> Result<(), SiftError> {
        unsafe { read_unit(self, into, unit, first, n) }
    }

    fn unmatched(&mut self) -> Result<(), SiftError> {
        unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                sift_pg_agg_exec::pipe::exec::sift_agg_pipe_finish(
                    self.pipe.map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr),
                )
            })
        }
    }

    fn end(&'a mut self) -> Result<(), SiftError> {
        unsafe { release(self) }
    }
}

unsafe extern "C" fn sift_agg_scan_begin(
    spec: *const CSiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_pg_sys::pg::ScanKeyData,
    nkeys: c_int,
    quals: *const sift_abi::handles::SiftStoreQuals,
    snap: *mut sift_abi::HostSnap,
    stats: *mut CSiftAggScanStats,
    star: *mut sift_abi::handles::SiftAggStarRun,
    rows: *mut sift_abi::handles::SiftAggRows,
    emit: Option<ScanEmit>,
    emit_arg: *mut c_void,
) -> *mut SiftAggScan {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let scan = F2Scans.begin(ScanArgs {
                spec: &*spec,
                heap: heap.as_ref(),
                index: index.as_ref(),
                keys: sift_pg_base::guard::opt_slice(keys, nkeys.max(0) as usize),
                quals: quals.as_ref(),
                snap: snap.as_ref(),
                stats,
                star: star.as_ref(),
                rows: rows.as_ref(),
                emit: emit.map(|f| (f, emit_arg)),
            })?;
            *out = ptr::from_mut(scan).cast();
            Ok(())
        })
    }
}
unsafe extern "C" fn sift_agg_scan_morsel(
    s: *mut SiftAggScan,
    into: *mut CSiftAggGroup,
    hdr: *const CSiftParPartHdr,
    first: u32,
    n: u32,
) {
    unsafe {
        pg_global::result(|| {
            (*s.cast::<CAggScan<'_>>()).unit(
                into.as_mut(),
                ParUnit::new(
                    ptr::NonNull::new(hdr.cast_mut()).ok_or_else(|| SiftError::invariant("missing scan unit"))?,
                ),
                first,
                n,
            )
        })
    }
}
unsafe extern "C" fn sift_agg_scan_end(s: *mut SiftAggScan) {
    unsafe {
        pg_global::result(|| {
            (*s.cast::<CAggScan<'_>>()).end()?;
            crate::common::host_free_ptr(s);
            Ok(())
        })
    }
}
unsafe extern "C" fn sift_agg_scan_unmatched(s: *mut SiftAggScan) {
    unsafe { pg_global::result(|| (*s.cast::<CAggScan<'_>>()).unmatched()) }
}
unsafe extern "C" fn sift_f2_agg_source_par_plan(
    estate: *mut PgExecutorState,
    input: *const SiftAggInput,
    out: *mut SiftParPlan,
) {
    unsafe { pg_global::result(|| F2Scans.source_plan(&*estate, &*input.cast(), &mut *out.cast())) }
}

unsafe extern "C" fn sift_agg_scan_plan(s: *mut SiftAggScan, router: *const SiftScopeRouter, out: *mut CSiftParPlan) {
    unsafe { pg_global::result(|| (*s.cast::<CAggScan<'_>>()).plan(router.as_ref(), &mut *out)) }
}
unsafe extern "C" fn sift_agg_scan_plan_stream(
    s: *mut SiftAggScan,
    router: *const SiftScopeRouter,
    window: usize,
    emit: Option<PageFn>,
    arg: *mut c_void,
) {
    unsafe {
        pg_global::result(|| {
            let emit = sift_pg_base::guard::require_cb(emit, "plan_stream")?;
            (*s.cast::<CAggScan<'_>>()).plan_stream(router.as_ref(), window, ScanCallback::new(emit, arg))
        })
    }
}
unsafe extern "C" fn sift_agg_scan_morsel_begin(s: *mut SiftAggScan, ids: *const u64, n: u32) {
    unsafe {
        pg_global::result(|| (*s.cast::<CAggScan<'_>>()).unit_begin(sift_pg_base::guard::opt_slice(ids, n as usize)))
    }
}
unsafe extern "C" fn sift_agg_scan_morsel_stream(s: *mut SiftAggScan, lookup: Option<StagedDeadFn>, arg: *mut c_void) {
    unsafe {
        pg_global::result(|| (*s.cast::<CAggScan<'_>>()).unit_begin_stream(lookup.map(|f| ScanCallback::new(f, arg))))
    }
}
unsafe extern "C" fn sift_agg_scan_morsel_set_cdview(s: *mut SiftAggScan, read: Option<CdViewFn>, arg: *mut c_void) {
    unsafe {
        pg_global::result(|| {
            let read = sift_pg_base::guard::require_cb(read, "morsel_set_cdview")?;
            (*s.cast::<CAggScan<'_>>()).set_cdview(ScanCallback::new(read, arg))
        })
    }
}
