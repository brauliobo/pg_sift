use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::pg_alloc_res;
use crate::index_access::host::build::Bm25aRunMeta;
use crate::index_access::requests;
use crate::index_access::requests::Request;
use crate::index_access::shared_build::{BuildShare, TestStep};
use crate::runs::entry::sift_run_file;
use crate::runs::{CRunHome, CSiftRun, CSiftSpoolRef, RunSpool};
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use sift_abi::HostRel;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_host::SiftError;
#[repr(C)]
#[derive(Copy, Clone)]
struct KeyRow {
    key: u64,
    blk: u32,
    off: u16,
    _pad: u16,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct CBuildRun {
    storage: CSiftSpoolRef,
    id: c_int,
    nfields: c_int,
    ndocs: u64,
    sum_dl: u64,
    trailer: u64,
    maxdf: u64,
    maxblob: u64,
    dict: u64,
    sum_fdl: [u64; SIFT_MAX_FIELDS],
}
sift_pg_base::from_zeros!(CBuildRun);
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CBuildPart {
    nruns: c_int,
    runs: CSiftSpoolRef,
}
#[inline]
pub(crate) fn fmt_cstr_buf<'a>(buf: &'a mut [u8], args: core::fmt::Arguments<'_>) -> &'a CStr {
    use core::fmt::Write;
    struct CStrWriter<'a>(&'a mut [u8], usize);
    impl Write for CStrWriter<'_> {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let b = s.as_bytes();
            let n = b.len().min(self.0.len().saturating_sub(self.1 + 1));
            self.0[self.1..self.1 + n].copy_from_slice(&b[..n]);
            self.1 += n;
            Ok(())
        }
    }
    let mut w = CStrWriter(buf, 0);
    let _ = w.write_fmt(args);
    let len = w.1;
    buf[len] = 0;
    CStr::from_bytes_until_nul(buf).unwrap_or_default()
}
#[inline]
fn fmt_ufile(buf: &mut [u8; 40], s: c_int, p: c_int) -> &CStr {
    fmt_cstr_buf(buf, format_args!("sift-unique-{s}-{p}"))
}
pub(crate) unsafe fn build_run_meta_rs(run: *const CSiftRun, out: &mut Bm25aRunMeta) {
    unsafe {
        let r = &*run;
        let m = &mut *out;
        *m = Bm25aRunMeta::default();
        m.ndocs = r.ndocs;
        m.sum_dl = r.sum_dl;
        m.trailer = r.trailer;
        m.maxdf = r.maxdf;
        m.maxblob = r.maxblob;
        m.dict = r.dict;
        m.level = r.level;
        m.id = r.id;
        m.worker = r.worker;
        m.nfields = r.nfields;
        m.is_spilled = r.storage.mem < r.storage.len;
        m.resident_bytes = sift_pg_core::sys::runtime::spool::sift_spool_resident(r.storage);
        m.sum_fdl = r.sum_fdl;
    }
}
pub(crate) unsafe fn build_run_set_level_rs(run: *mut CSiftRun, level: i32) {
    unsafe { (*run).level = level };
}
pub(crate) unsafe fn build_home_merge_progress_rs(
    home: *mut CRunHome,
    set_cb: bool,
    cb: Option<unsafe extern "C" fn(u64, u64)>,
    done_out: &mut u64,
    total_out: &mut u64,
    add_total: u64,
) {
    unsafe {
        let h = &mut *home;
        if set_cb {
            h.merge_done = 0;
            h.merge_total = add_total;
            h.progress = cb;
        }
        *done_out = h.merge_done;
        *total_out = h.merge_total;
    }
}
pub(crate) fn build_forget_file_rs(index: &HostRel) {
    unsafe {
        let loc = crate::dispatch::live::pg_rel_locator(&*index.as_ptr());
        if !loc.is_null() {
            crate::entry::cache_api::sift_segcache_drop_file(loc);
            crate::prefix_cache::sift_prefix_drop_file(&*loc);
            crate::deadkeys::sift_deadkeys_drop_file(&*loc);
            crate::wmemo::sift_wide_memo_drop_file(&*loc);
            crate::entry::misc_api::sift_estimate_drop_file(loc);
        }
    }
}
pub(crate) unsafe fn build_par_hand_over_rs(
    shared: &BuildShare,
    part: *mut CBuildPart,
    worker: c_int,
    runs: *mut *mut c_void,
    nruns: c_int,
) -> Result<(), SiftError> {
    // SAFETY: the caller's.
    unsafe {
        let spool = RunSpool::shared(shared.files(), &sift_run_file(worker, -1))?;
        for &run in opt_slice(runs.cast::<*mut CSiftRun>(), nruns.max(0) as usize) {
            let r = &*run;
            let m = CBuildRun {
                storage: r.storage,
                id: r.id,
                nfields: r.nfields,
                ndocs: r.ndocs,
                sum_dl: r.sum_dl,
                trailer: r.trailer,
                maxdf: r.maxdf,
                maxblob: r.maxblob,
                dict: r.dict,
                sum_fdl: r.sum_fdl,
            };
            spool.write(opt_slice((&raw const m).cast(), size_of::<CBuildRun>()))?;
        }
        *part = CBuildPart { nruns, runs: spool.export()? };
        Ok(())
    }
}
pub(crate) unsafe fn build_par_adopt_runs_rs(
    ldr: *mut sift_abi::HostParallelLeader,
    cxt: Option<&sift_abi::HostMemCtx>,
    runs: &mut Vec<*mut c_void>,
) -> Result<(), SiftError> {
    unsafe {
        let a = requests::AdoptRuns { leader: ldr.cast(), ..Default::default() }.invoke()?;
        let sh = BuildShare::joined(a.home)?;
        let parts = a.runs.cast::<CBuildPart>();
        let nw = a.workers as c_int;
        for (worker, &pt) in opt_slice(parts, nw.max(0) as usize).iter().enumerate() {
            let w = worker as c_int;
            let name = sift_run_file(w, -1);
            let spool = RunSpool::open(sh.files(), &name, pt.runs)?;
            for _ in 0..pt.nruns {
                let mut m = <CBuildRun as sift_pg_base::zero::FromZeros>::new_zeroed();
                spool.read(opt_slice_mut((&raw mut m).cast(), size_of::<CBuildRun>()))?;
                let r = pg_alloc_res::<CSiftRun>(cxt, size_of::<CSiftRun>(), true, false)?;
                *r = CSiftRun {
                    spool: None,
                    files: sh.files(),
                    storage: m.storage,
                    resident_limit: 0,
                    ndocs: m.ndocs,
                    maxdf: m.maxdf,
                    maxblob: m.maxblob,
                    dict: m.dict,
                    sum_dl: m.sum_dl,
                    trailer: m.trailer,
                    level: 0,
                    worker: w,
                    id: m.id,
                    nfields: m.nfields,
                    sum_fdl: m.sum_fdl,
                };
                runs.push(r.cast());
            }
            drop(spool);
            sh.files().delete(&name, pt.runs)?;
        }
        sh.test_step(TestStep::MemoryPeak)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn build_unique_spool_write_rs(
    shared: &BuildShare,
    cxt: &sift_abi::HostMemCtx,
    worker: c_int,
    part: c_int,
    slot: &mut Option<RunSpool>,
    key: u64,
    blk: u32,
    off: u16,
) -> Result<(), SiftError> {
    // SAFETY: the caller's; the spool lives in `cxt`, and its owner drops it before the context is deleted.
    unsafe {
        let spool = match slot {
            Some(spool) => spool,
            None => {
                let mut name = [0u8; 40];
                let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cxt.as_ptr());
                slot.insert(RunSpool::shared(shared.files(), fmt_ufile(&mut name, worker, part))?)
            }
        };
        let row = KeyRow { key, blk, off, _pad: 0 };
        spool.write(opt_slice((&raw const row).cast(), size_of::<KeyRow>()))
    }
}
pub(crate) fn build_unique_spool_export_rs(
    shared: &BuildShare,
    worker: c_int,
    part: c_int,
    spool: RunSpool,
) -> Result<(), SiftError> {
    shared.set_unique_keys(worker, part, spool.export()?)
}
/// Passes the keys that `source` wrote for a partition to `add` and deletes them.
///
/// # Safety
/// `shared` must be the live state of a parallel build, whose workers have written their keys.
pub(crate) unsafe fn read_unique_part(
    shared: &BuildShare,
    source: c_int,
    part: c_int,
    mut add: impl FnMut(u64, u32, u16) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    // SAFETY: the caller's, and every row was written from a `KeyRow`.
    unsafe {
        let href = shared.unique_keys(source, part)?;
        let mut name = [0u8; 40];
        let name = fmt_ufile(&mut name, source, part);
        let spool = RunSpool::open(shared.files(), name, href)?;
        for _ in (0..href.len).step_by(size_of::<KeyRow>()) {
            let mut row = KeyRow { key: 0, blk: 0, off: 0, _pad: 0 };
            spool.read(opt_slice_mut((&raw mut row).cast(), size_of::<KeyRow>()))?;
            add(row.key, row.blk, row.off)?;
        }
        drop(spool);
        #[cfg(feature = "testing")]
        hold_at_unique_gate(UniqueGate::KeysRead)?;
        shared.files().delete(name, href)
    }
}
/// Where a test holds a participant of a parallel build that checks keys, by the number of the phase.
#[cfg(feature = "testing")]
#[derive(Copy, Clone, PartialEq)]
pub(crate) enum UniqueGate {
    /// A worker is about to take a partition.
    Take = 149,
    /// The leader read the keys of a partition and has not deleted them. It takes no messages while it waits.
    KeysRead = 150,
}
#[cfg(feature = "testing")]
pub(crate) fn hold_at_unique_gate(gate: UniqueGate) -> Result<(), SiftError> {
    use sift_pg_base::pg::externs::{ParallelWorkerNumber, sift_test_phase_wait};
    use sift_pg_sys::pg::InterruptHoldoffCount;
    // SAFETY: the counter returns to its value, and an error of the wait resets it.
    let wait = || unsafe {
        let is_leader = ParallelWorkerNumber < 0;
        if is_leader == (gate == UniqueGate::KeysRead) {
            InterruptHoldoffCount += u32::from(is_leader);
            sift_test_phase_wait(gate as c_int);
            InterruptHoldoffCount -= u32::from(is_leader);
        }
    };
    Ok(sift_pg_base::pg::guard(wait)?)
}
