use super::INVALID_BLOCK_NUMBER;
use super::input_parts::InputWriter;
use super::pg_leaf::{create_temp_mcxt, sift_pg_part_open_desc};
#[cfg(feature = "testing")]
use super::pg_leaf::{debug1_str, sift_pg_mcxt_allocated};
use super::structs::CScopeSlot;
use crate::cube::abi::pg::PartSource;
use crate::cube::out::ScopeOut;
use crate::scope::store::Phase;
use crate::scope::store::types::{
    CManifestRead, CScopeCursor, CScopeInputPart, CScopePartMapEntry, CScopePartSource, CSourcePage,
    sift_pg_limit_exceeded_err, sift_pg_maint_step_lock_waiter, sift_pg_mcxt_create_exact,
    sift_pg_scan_build_on_granule, sift_pg_scan_build_reports, sift_pg_scan_build_try_preagg,
    sift_pg_scan_granule_done, sift_pg_scan_sibling_preagg_close, sift_pg_scan_sibling_preagg_open,
    sift_pg_source_begin, sift_pg_source_next, sift_pg_struct_walk_partitions,
};
#[cfg(feature = "testing")]
use crate::scope::store::types::{gate_scope_lookup, sift_pg_scan_pair_fold};
use crate::shared::{CSiftPartTailView, CSiftPartitionEntry};
use core::cell::Cell;
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
const SIFT_SOURCE_CURSOR_BYTES: usize = 2824;
/* ---- 2. Build-scan cursor hooks (replaces f2_scope_pg_storage.c part 1) ---- */
use crate::f2::scope::store::absorb_rt::part_at_wm as part_at_watermark;
fn input_add(
    scan: &CScopeCursor,
    out: &mut InputWriter<'_>,
    d: &CSiftPartDesc,
    part_id: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut d = *d;
        Phase::InputAdd.visit();
        if d.ngranules == 0 {
            {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scan.cx);
                let st = sift_pg_part_open_desc(scan.rel.as_ref(), &d, part_id as u32)
                    .map(|pt| d.ngranules = pt.as_ref().hdr().ngranules);
                drop(_mcxt);
                sift_pg_base::pg::mcxt::pg_mcxt_reset((scan.cx).cast());
                st?;
            }
            if d.ngranules == 0 {
                return Ok(());
            }
        }
        if out.nparts() == u32::MAX || d.ngranules > u32::MAX - out.sums.granules {
            return {
                sift_pg_limit_exceeded_err(
                    c"too many granules for a scope summary".as_ptr(),
                    c"A scope summary can address at most 4294967295 granules.".as_ptr(),
                )
            };
        }
        out.put(d, part_id)
    }
}
fn capture_entry(
    scan: &mut CScopeCursor,
    out: &mut InputWriter<'_>,
    entry: &CSiftPartitionEntry,
    flags: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c_buf = [0u64; SIFT_SOURCE_CURSOR_BYTES / 8];
        let mut pg: CSourcePage = sift_pg_base::zero::FromZeros::new_zeroed();
        Phase::CaptureEntry.visit();
        sift_pg_source_begin(c_buf.as_mut_ptr().cast(), entry);
        loop {
            let has = sift_pg_source_next(scan.rel.cast::<sift_abi::HostRel>().as_ref(), entry, &mut c_buf, &mut pg)?;
            if !has {
                break;
            }
            #[cfg(feature = "testing")]
            {
                scan.descriptors += pg.n;
                scan.max_parts = scan.max_parts.max(pg.n);
            }
            for i in 0..(pg.n as usize) {
                if part_at_watermark(&pg.parts[i], flags) {
                    input_add(scan, out, &pg.parts[i], entry.part_id)?;
                }
            }
        }
        Ok(())
    }
}
struct Snapshot<'m> {
    scan: CScopeCursor,
    out: InputWriter<'m>,
}
extern "C" fn capture_part_cb(
    _rel: *mut c_void,
    e: Option<&CSiftPartitionEntry>,
    t: Option<&CSiftPartTailView>,
    _v: u64,
    arg: Option<&mut c_void>,
) -> bool {
    let (Some(e), Some(t), Some(arg)) = (e, t, arg) else {
        return false;
    };
    unsafe {
        let Snapshot { scan, out } = &mut *ptr::from_mut(arg).cast::<Snapshot<'_>>();
        out.note(t.l0_head != INVALID_BLOCK_NUMBER, ptr::null());
        crate::pg_try_fn(scan.rel, || capture_entry(scan, out, e, 0));
        false
    }
}
impl CScopeCursor {
    fn input_at(&mut self, i: u32) -> Result<CScopeInputPart, sift_host::SiftError> {
        Phase::InputAt.visit();
        unsafe { &*self.input }.part_at(i, &mut self.file, &mut self.next)
    }
    fn for_each_input(
        &self,
        write: impl FnMut(&CScopeInputPart) -> Result<(), sift_host::SiftError>,
    ) -> Result<(), sift_host::SiftError> {
        let input = unsafe { &*self.input };
        input.each_part(input.nparts(), write)
    }
}
impl PartSource for CScopeCursor {
    fn write_parts(&mut self, out: &mut dyn ScopeOut) -> Result<(), sift_host::SiftError> {
        Phase::WriteParts.visit();
        self.for_each_input(|p| {
            out.put(&CScopePartMapEntry { part_gen: p.d.part_gen, base_granule_idx: p.base, ngranules: p.d.ngranules })
        })
    }
    fn write_owners(&mut self, out: &mut dyn ScopeOut) -> Result<(), sift_host::SiftError> {
        Phase::WriteOwners.visit();
        self.for_each_input(|p| out.put(&p.part_id))
    }
}
pub(crate) fn sift_f2b_hook_snapshot_run(
    rel: Option<&HostRel>,
    version: &mut u64,
    out_ptr: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        Phase::Snapshot.visit();
        let out = InputWriter::new()?;
        let cx = create_temp_mcxt(c"sift scope manifest".as_ptr())?;
        let mut snapshot = Snapshot { scan: sift_pg_base::zero::FromZeros::new_zeroed(), out };
        snapshot.scan.rel = rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr());
        snapshot.scan.cx = cx;
        let st = sift_pg_struct_walk_partitions(rel, capture_part_cb, &mut snapshot, version);
        sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
        st?;
        #[cfg(feature = "testing")]
        debug1_str(&format!(
            "scope summary manifest parts={} max={}",
            snapshot.scan.descriptors, snapshot.scan.max_parts
        ));
        *out_ptr = snapshot.out.finish()?.cast();
        Ok(())
    }
}
impl CScopeCursor {
    pub(crate) fn capture(&mut self, mr: &CManifestRead, flags: u32) -> Result<(), sift_host::SiftError> {
        {
            Phase::Capture.visit();
            let scan = self;
            let mut out = InputWriter::new()?;
            for entry in mr.entries() {
                capture_entry(scan, &mut out, entry, flags)?;
            }
            scan.input = out.finish()?;
            Ok(())
        }
    }
    pub(crate) fn bind_source(&mut self) {
        let scan = self;
        let inp = unsafe { &*scan.input };
        let pa =
            inp.sums.ndistinct_parts <= 8 || u64::from(inp.sums.granules) >= u64::from(inp.sums.ndistinct_parts) * 6;
        scan.source = CScopePartSource {
            nparts: inp.nparts(),
            granules: inp.sums.granules,
            max_gen: inp.sums.max_gen,
            active_gen: 0,
            active_part_id: 0,
            multi_part_ids: pa && inp.sums.multi_part_ids,
            pad0: [0; 7],
            parts: ptr::NonNull::new(scan as *mut dyn PartSource),
            has_owners: pa,
            pad1: [0; 7],
        };
    }
    fn release_part(&mut self) -> Result<(), sift_host::SiftError> {
        unsafe {
            if self.part.is_null() {
                return Ok(());
            }
            #[cfg(feature = "testing")]
            {
                let used = { sift_pg_mcxt_allocated(self.cx) } as usize;
                self.peak = self.peak.max(used);
            }
            let result = { sift_pg_base::pg::mcxt::host_mcxt_reset(self.cx) };
            self.part = ptr::null_mut();
            result
        }
    }
    pub(crate) fn close(&mut self) -> Result<(), sift_host::SiftError> {
        {
            self.release_part()?;
            self.file = None;
            Ok(())
        }
    }
    pub(crate) fn begin_pass(&mut self) -> Result<(), sift_host::SiftError> {
        {
            self.close()?
        };
        self.opened = 0;
        self.windows = 0;
        self.max_window = 0;
        self.directory_bytes = 0;
        self.zone_bytes = 0;
        self.peak = 0;
        Ok(())
    }
    pub(crate) fn part_at(&mut self, i: u32) -> Result<*mut super::structs::CScopeParts, sift_host::SiftError> {
        if !self.part.is_null() && self.index == i {
            return Ok(self.part);
        }
        sift_pg_base::pg::check_interrupts()?;
        unsafe {
            self.release_part()?;
            let pt = self.input_at(i)?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(self.cx);
            self.index = i;
            let part = crate::scope::store::structs::CScopeParts::allocate(
                sift_pg_base::pg::held(self.rel),
                &mut *self.store,
                sift_pg_base::pg::held(self.heap),
                &*self.cfg,
                sift_pg_base::pg::held(self.snap),
                self.pm,
                1,
            )?;
            self.part = part;
            self.source.active_gen = pt.d.part_gen;
            self.source.active_part_id = pt.part_id;
            self.opened += 1;
            let mut window = ptr::null_mut();
            sift_pg_mcxt_create_exact(
                sift_pg_base::pg::context(self.cx),
                c"sift scope metadata window".as_ptr(),
                &mut window,
            )?;
            let slot = CScopeSlot::new(&pt.d, pt.part_id, pt.base, pt.d.ngranules, 0);
            let slot = CScopeSlot { scan: ptr::from_mut(self).cast(), window, end: Cell::new(pt.d.ngranules), ..slot };
            (*part).add_slot(slot)?;
            Ok(part)
        }
    }
    pub(crate) fn find(&mut self, g: u32) -> Result<u32, sift_host::SiftError> {
        unsafe {
            let s = self;
            Phase::CursorFind.visit();
            let (mut lo, mut hi) = (0u32, (*s.input).nparts());
            while lo + 1 < hi {
                let mid = lo + (hi - lo) / 2;
                let part = s.input_at(mid)?;
                if part.base <= g {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            Ok(lo)
        }
    }
    pub(crate) unsafe fn scan(
        &mut self,
        b: *mut crate::cube::abi::RustScopeBuild,
        excl_leaf: i32,
        dims: &super::abi::CScopeDimPlan,
        first: u32,
        end: u32,
        mem: &mut CMemTracker,
    ) -> Result<(), sift_host::SiftError> {
        unsafe {
            let scan = self;
            Phase::Scan.visit();
            { scan.begin_pass() }?;
            let mut i = 0u32;
            if first != 0 {
                i = scan.find(first)?;
            }
            let mut sp = ptr::null_mut();
            {
                sift_pg_scan_sibling_preagg_open(
                    sift_pg_base::pg::held(scan.heap),
                    sift_pg_base::pg::held(scan.rel),
                    &mut *scan.store,
                    &*scan.cfg,
                    excl_leaf,
                    &mut sp,
                )
            }?;
            #[cfg(feature = "testing")]
            {
                scan.granule_visits = 0;
                {
                    sift_pg_scan_pair_fold(scan.pm.as_ref(), true)
                };
            }
            let mut status: Result<(), sift_host::SiftError> = Ok(());
            let mut g = first;
            loop {
                if g >= end || status.is_err() {
                    break;
                }
                let p_ptr = match { scan.part_at(i) } {
                    Ok(part) => part,
                    Err(error) => {
                        status = Err(error);
                        break;
                    }
                };
                let s = { &(&(*p_ptr).slots())[0] };
                let src = { crate::scope::store::ent_cb_rt::sift_f2s_source(&*p_ptr) };
                let lim = end.min(s.base + s.ng);
                s.end.set(lim - s.base);
                #[cfg(feature = "testing")]
                super::pg_leaf::span(&format!(
                    "claim {} {} {} {}",
                    { sift_pg_base::pg::externs::MyProcPid },
                    s.part_gen,
                    g - s.base,
                    s.end.get()
                ));
                (*p_ptr).batch_mem = mem;
                (*p_ptr).build = b;
                (*p_ptr).sibling_preagg = sp;
                (*p_ptr).dim_plan.set(dims);
                (*p_ptr).excl_leaf = excl_leaf;
                let mut did_preagg = false;
                if !sp.is_null() && lim > g && !sift_pg_maint_step_lock_waiter() {
                    status = sift_pg_scan_build_try_preagg(&mut *b, &src, g, lim - g, &mut did_preagg);
                    if status.is_err() {
                        break;
                    }
                }
                if did_preagg {
                    for gi in (g - s.base)..(lim - s.base) {
                        #[cfg(feature = "testing")]
                        {
                            scan.granule_visits += 1;
                        }
                        if sift_pg_scan_build_reports(&*b, s.base + gi) {
                            status = sift_pg_scan_granule_done(&*p_ptr, s, gi);
                            if status.is_err() {
                                break;
                            }
                        }
                    }
                    if status.is_err() {
                        break;
                    }
                    {
                        crate::host::sift_mem_used(mem)
                    };
                    #[cfg(feature = "testing")]
                    if g == first && { (*p_ptr).cfg().report_progress } {
                        status = gate_scope_lookup();
                        if status.is_err() {
                            break;
                        }
                    }
                    g = lim;
                    i += 1;
                    continue;
                }
                for cur in g..lim {
                    g = cur;
                    status = sift_pg_base::pg::check_interrupts();
                    if status.is_err() || sift_pg_maint_step_lock_waiter() {
                        break;
                    }
                    status = sift_pg_scan_build_on_granule(&mut *b, &src, cur);
                    if status.is_err() {
                        break;
                    }
                    #[cfg(feature = "testing")]
                    {
                        scan.granule_visits += 1;
                    }
                    if sift_pg_scan_build_reports(&*b, cur) {
                        status = sift_pg_scan_granule_done(&*p_ptr, s, cur - s.base);
                        if status.is_err() {
                            break;
                        }
                    }
                    {
                        crate::host::sift_mem_used(mem)
                    };
                    #[cfg(feature = "testing")]
                    if cur == first && { (*p_ptr).cfg().report_progress } {
                        status = gate_scope_lookup();
                        if status.is_err() {
                            break;
                        }
                    }
                    g = cur + 1;
                }
                if sift_pg_maint_step_lock_waiter() {
                    break;
                }
                i += 1;
            }
            sift_pg_scan_sibling_preagg_close(
                sp.cast::<crate::scope::store::sibling_preagg_rt::CSiblingPreagg>().as_mut(),
            );
            if status.is_err() {
                return status;
            }
            #[cfg(feature = "testing")]
            {
                sift_pg_scan_pair_fold(scan.pm.as_ref(), false);
            }
            { scan.close() }?;
            #[cfg(feature = "testing")]
            if (*scan.cfg).report_progress {
                let pid = { sift_pg_base::pg::externs::MyProcPid };
                debug1_str(&format!(
                    "scope summary fold pid={pid} first={first} end={end} spans={} windows={} max={} peak={} dir={} zones={}",
                    scan.opened, scan.windows, scan.max_window, scan.peak, scan.directory_bytes, scan.zone_bytes
                ));
            }
            Ok(())
        }
    }
}
