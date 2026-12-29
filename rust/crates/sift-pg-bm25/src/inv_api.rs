use crate::dispatch::io::{
    pg_attr_src_try, pg_blob_max, pg_dict_max, pg_inv_pool_max, pg_inv_run_docs_limit,
    pg_seg_postings_knob,
};
#[cfg(feature = "host-pg")]
use crate::dispatch::rs_drop_handle_now;
use crate::dispatch::rs_register_drop_handle;
#[cfg(feature = "host-pg")]
use crate::host::pg_pfree;
use crate::host::{
    check_interrupts_err, host_alloc_zero_checked, pg_alloc, pg_mcxt_create, pg_mcxt_delete,
    pg_mcxt_switch, status_to_err as err_from_status,
};
#[cfg(feature = "host-pg")]
use crate::inv_driver::sift_rs_ib_admit;
use crate::inv_driver::{
    RsInvBuf, sift_rs_ib_add, sift_rs_ib_drop, sift_rs_ib_f21, sift_rs_ib_fields, sift_rs_ib_fits,
    sift_rs_ib_full, sift_rs_ib_new, sift_rs_ib_spill, sift_rs_ib_stat, sift_rs_ib_write,
};
#[cfg(feature = "host-pg")]
use crate::inv_driver::{
    sift_rs_ib_after, sift_rs_ib_attrs, sift_rs_ib_lifecycle, sift_rs_ib_write_fits,
};
use crate::query_api::{check_r3, checked_call};
use crate::runs::entry::run_new;
#[cfg(feature = "host-pg")]
use crate::runs::entry::run_new_home;
use crate::runs::{
    CBatch, CRunIO, CSiftRun, batch_pos_limit, io_put_rs, sift_rs_r3_batch_flush,
    sift_rs_r3_batch_put, sift_rs_r3_io_init_write, sift_rs_r3_run_finish, sift_rs_r3_run_sample,
};
use crate::seg_abi::{CItemPointerData, CSiftScoreRef};
use crate::writer::{
    CSiftSegmentWriter, sift_rs_r3_segw_add_docs_attrs, sift_rs_r3_segw_attrs,
    sift_rs_r3_segw_begin, sift_rs_r3_segw_begin_term, sift_rs_r3_segw_captured_attrs,
    sift_rs_r3_segw_end_term, sift_rs_r3_segw_fields, sift_rs_r3_segw_finish, sift_segw_track,
};
use crate::{SiftSegEntry, SiftTermFreq};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostWriteTarget, SiftErrBuf, SiftStatus};
use sift_bm25::inv_driver::InvHost;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;

const POOL_MAX_BLOCKS: u32 = 60_000;
#[cfg(feature = "host-pg")]
const ALLOCSET_SMALL_MAXSIZE: usize = 8 * 1024;

#[repr(C)]
#[derive(Debug)]
pub struct CSiftInvBuf {
    pub parent: *mut HostMemCtx,
    pub rs: *mut RsInvBuf,
    pub drop_handle: *mut c_void,
    pub sw: *mut CSiftSegmentWriter,
    pub bt: *mut CBatch,
    pub io: *mut CRunIO,
}

#[inline]
fn tid_to_key(tid: *const CItemPointerData) -> u64 {
    // SAFETY: caller provides a valid `CItemPointerData`.
    unsafe {
        let t = &*tid;
        let blk = t.block();
        (u64::from(blk) << 16) | u64::from(t.ip_posid)
    }
}

#[inline]
fn seg_postings_for(budget: usize) -> u64 {
    let knob = pg_seg_postings_knob();
    sift_pg_core::sys::shm::bm25_runs::sift_rs_seg_postings(budget, knob)
}

unsafe extern "C" fn ib_drop_void(p: *mut c_void) {
    // SAFETY: registered by `sift_inv_create` via `rs_register_drop_handle`.
    unsafe { sift_rs_ib_drop(p.cast::<RsInvBuf>()) };
}

impl InvHost for CSiftInvBuf {
    fn check_reserve(
        &mut self,
        build_limit: usize,
        bytes: usize,
        rs_live: usize,
    ) -> Result<(), SiftError> {
        #[cfg(feature = "host-pg")]
        {
            unsafe extern "C" {
                fn sift_host_postings_limit(
                    live: usize,
                    bytes: usize,
                    limit: usize,
                    eb: *mut SiftErrBuf,
                ) -> SiftStatus;
            }
            if build_limit == 0 {
                return Ok(());
            }
            // SAFETY: `self.parent` is a valid PG memory context.
            let live = unsafe { sift_pg_base::pg::mcxt::mcxt_allocated(self.parent, true) }
                .saturating_add(rs_live);
            if bytes
                .checked_add(ALLOCSET_SMALL_MAXSIZE)
                .is_some_and(|need| need <= build_limit.saturating_sub(live))
            {
                return Ok(());
            }
            let mut eb = SiftErrBuf::default();
            // SAFETY: invokes PG host postings limit check.
            let st = unsafe { sift_host_postings_limit(live, bytes, build_limit, &mut eb) };
            err_from_status(st, &eb)
        }
        #[cfg(not(feature = "host-pg"))]
        {
            let _ = (build_limit, bytes, rs_live);
            Ok(())
        }
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts_err()
    }

    fn segw_add_docs(
        &mut self,
        keys: &[u64],
        dl: &[u16],
        fdl: Option<&[u16]>,
        attrs: Option<&[i64]>,
        nulls: Option<&[u8]>,
    ) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.sw` is active during `write_segment`.
        let st = unsafe {
            sift_rs_r3_segw_add_docs_attrs(
                self.sw,
                keys.as_ptr(),
                dl.as_ptr(),
                fdl.map_or(ptr::null(), |s| s.as_ptr()),
                attrs.map_or(ptr::null(), |s| s.as_ptr()),
                nulls.map_or(ptr::null(), |s| s.as_ptr()),
                keys.len() as i32,
                &mut eb,
            )
        };
        err_from_status(st, &eb)
    }

    fn segw_begin_term(&mut self, term: &[u8], haspos: bool) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        let mut pw = ptr::null_mut();
        // SAFETY: `self.sw` and `self.bt` are active during `write_segment`.
        let st = unsafe {
            sift_rs_r3_segw_begin_term(self.sw, term.as_ptr(), term.len() as i32, &mut pw, &mut eb)
        };
        err_from_status(st, &eb)?;
        // SAFETY: `self.bt` is valid for the duration of `write_segment`.
        unsafe {
            (*self.bt).pw = pw;
            (*self.bt).n = 0;
            (*self.bt).haspos = haspos;
        }
        Ok(())
    }

    fn segw_put_postings(
        &mut self,
        keys: &[u64],
        tf: &[u8],
        dl: &[u16],
        pos: &[u8],
        plen: &[u32],
        haspos: bool,
    ) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        let mut off = 0usize;
        for i in 0..keys.len() {
            let rec = if haspos && !pos.is_empty() {
                pos[off..].as_ptr()
            } else {
                ptr::null()
            };
            let rlen = if haspos && i < plen.len() { plen[i] } else { 0 };
            // SAFETY: `self.bt` is active during `write_segment`.
            let st =
                unsafe { sift_rs_r3_batch_put(self.bt, keys[i], tf[i], dl[i], rec, rlen, &mut eb) };
            err_from_status(st, &eb)?;
            if haspos {
                off += rlen as usize;
            }
        }
        Ok(())
    }

    fn segw_end_term(&mut self) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.bt` and `self.sw` are active during `write_segment`.
        let st = unsafe { sift_rs_r3_batch_flush(self.bt, &mut eb) };
        err_from_status(st, &eb)?;
        // SAFETY: `self.sw` is active during `write_segment`.
        let st = unsafe { sift_rs_r3_segw_end_term(self.sw, &mut eb) };
        err_from_status(st, &eb)
    }

    fn run_sample(&mut self, term: &[u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.io` is active during `spill_run`.
        let st =
            unsafe { sift_rs_r3_run_sample(self.io, term.as_ptr(), term.len() as i32, &mut eb) };
        err_from_status(st, &eb)
    }

    fn run_put(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.io` is active during `spill_run`.
        match unsafe { io_put_rs(&mut *self.io, data.as_ptr(), data.len(), &mut eb) } {
            Ok(()) => Ok(()),
            Err(st) => Err(SiftError::from_err_buf(st, &eb)),
        }
    }
}

#[inline]
fn pool_max() -> u32 {
    let k = pg_inv_pool_max();
    if k > 0 { k } else { POOL_MAX_BLOCKS }
}

pub unsafe extern "C" fn sift_inv_create(
    budget: usize,
    mcxt: *mut HostMemCtx,
    positions: bool,
) -> *mut CSiftInvBuf {
    // SAFETY: allocates `CSiftInvBuf` in `mcxt` and registers drop handle for `RsInvBuf`.
    unsafe {
        let b = host_alloc_zero_checked::<CSiftInvBuf>(mcxt);
        (*b).parent = mcxt;
        (*b).rs = sift_rs_ib_new(
            budget,
            positions,
            seg_postings_for(budget.min(2usize << 30)),
            pg_blob_max(false),
            pool_max(),
        );
        (*b).drop_handle = rs_register_drop_handle(mcxt, (*b).rs.cast(), ib_drop_void);
        b
    }
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_free(b: *mut CSiftInvBuf) {
    // SAFETY: drops `RsInvBuf` via handle and frees `b`.
    unsafe {
        rs_drop_handle_now((*b).drop_handle);
        (*b).rs = ptr::null_mut();
        pg_pfree(b);
    }
}

pub unsafe fn sift_inv_f21(b: *mut CSiftInvBuf, f21: bool) {
    // SAFETY: `b` and `(*b).rs` are valid.
    unsafe {
        let budget = sift_rs_ib_stat(&*(*b).rs, 2);
        sift_rs_ib_f21(
            &mut *(*b).rs,
            f21,
            seg_postings_for(budget),
            pg_blob_max(f21),
        );
    }
}

pub unsafe fn sift_inv_fields(b: *mut CSiftInvBuf, nfields: c_int) {
    // SAFETY: `b` and `(*b).rs` are valid.
    unsafe { crate::query_api::checked_result(|| sift_rs_ib_fields((*b).rs, nfields)) };
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_attrs(b: *mut CSiftInvBuf, layout: u16) {
    // SAFETY: `b` and `(*b).rs` are valid.
    unsafe { crate::query_api::checked_result(|| sift_rs_ib_attrs((*b).rs, layout)) };
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_park(b: *mut CSiftInvBuf) {
    // SAFETY: `b` and `(*b).rs` are valid.
    unsafe { sift_rs_ib_lifecycle((*b).rs, 0, 0, 0) };
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_unpark(b: *mut CSiftInvBuf) {
    // SAFETY: `b` and `(*b).rs` are valid.
    unsafe { sift_rs_ib_lifecycle((*b).rs, 1, 0, 0) };
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_set_build_limit(b: *mut CSiftInvBuf, bytes: usize, fill: usize) {
    // SAFETY: `b` and `(*b).rs` are valid.
    unsafe { sift_rs_ib_lifecycle((*b).rs, 2, bytes, fill) };
}

pub unsafe extern "C" fn sift_inv_full(b: *const CSiftInvBuf) -> bool {
    // SAFETY: `b` and `(*b).rs` are valid.
    unsafe {
        let f21 = sift_rs_ib_stat(&*(*b).rs, 6) != 0;
        sift_rs_ib_full(
            (*b).rs,
            pool_max(),
            pg_inv_run_docs_limit(),
            pg_dict_max(f21),
        )
    }
}

pub unsafe fn sift_inv_fits(b: *const CSiftInvBuf, nterms: c_int, textlen: usize) -> bool {
    // SAFETY: `b` and `(*b).rs` are valid.
    unsafe { sift_rs_ib_fits((*b).rs, nterms, textlen, pool_max()) }
}

pub unsafe fn sift_inv_small_doc(b: &CSiftInvBuf) -> usize {
    // SAFETY: `b.rs` is valid.
    unsafe { sift_rs_ib_stat(&*b.rs, 0) }
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_after(b: *const CSiftInvBuf, tid: *const CItemPointerData) -> bool {
    // SAFETY: `b` and `(*b).rs` are valid.
    unsafe { sift_rs_ib_after(&*(*b).rs, tid_to_key(tid)) }
}

pub unsafe extern "C" fn sift_inv_empty(b: *const CSiftInvBuf) -> bool {
    // SAFETY: `b` and `(*b).rs` are valid.
    unsafe { sift_rs_ib_stat(&*(*b).rs, 7) != 0 }
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_mem_bytes(b: &CSiftInvBuf) -> usize {
    // SAFETY: `b.rs` is valid.
    unsafe { sift_rs_ib_stat(&*b.rs, 8) }
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_write_fits(b: &CSiftInvBuf, available: usize) -> bool {
    // SAFETY: `b.rs` is valid.
    unsafe { sift_rs_ib_write_fits(b.rs, available) }
}

#[cfg(feature = "host-pg")]
pub(crate) fn sift_inv_build_space(fields: c_int, attrs: u16) -> usize {
    sift_bm25::inv_buf::build_space(fields, c_int::from(attrs & 0xff))
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_spill_space(b: &CSiftInvBuf) -> usize {
    // SAFETY: `b.rs` is valid.
    unsafe { sift_rs_ib_stat(&*b.rs, 1) }
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_admit(
    b: *const CSiftInvBuf,
    terms: *mut SiftTermFreq,
    nterms: c_int,
    available: usize,
) -> bool {
    // SAFETY: `b`, `(*b).rs`, and `terms[..nterms]` are valid.
    unsafe {
        sift_rs_ib_admit(
            (*b).rs,
            opt_slice_mut(terms, nterms.max(0) as usize),
            nterms,
            pool_max(),
            ALLOCSET_SMALL_MAXSIZE,
            available,
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn inv_add_common(
    b: *mut CSiftInvBuf,
    tid: *const CItemPointerData,
    terms: *mut SiftTermFreq,
    nterms: c_int,
    dl: u32,
    attrs: *const i64,
    nulls: u8,
    resolve_first: bool,
) -> bool {
    let mut full = false;
    let mut eb = SiftErrBuf::default();
    // SAFETY: `b` and `(*b).rs` are disjoint allocations; `terms` has `nterms` elements.
    let st = unsafe {
        let rs = (*b).rs;
        let f21 = sift_rs_ib_stat(&*rs, 6) != 0;
        crate::guard::run_ffi(&mut eb, || {
            full = sift_rs_ib_add(
                &mut *rs,
                &mut *b,
                tid_to_key(tid),
                opt_slice_mut(terms, nterms.max(0) as usize),
                nterms,
                dl,
                attrs,
                nulls,
                resolve_first,
                pool_max(),
                pg_inv_run_docs_limit(),
                pg_dict_max(f21),
            )?;
            Ok(())
        })
    };
    check_r3(st, &eb);
    full
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_add_attrs(
    b: *mut CSiftInvBuf,
    tid: *const CItemPointerData,
    terms: *mut SiftTermFreq,
    nterms: c_int,
    dl: u32,
    attrs: *const i64,
    nulls: u8,
) -> bool {
    // SAFETY: delegates to `inv_add_common`.
    unsafe { inv_add_common(b, tid, terms, nterms, dl, attrs, nulls, false) }
}

pub unsafe extern "C" fn sift_inv_add(
    b: *mut CSiftInvBuf,
    tid: *const CItemPointerData,
    terms: *mut SiftTermFreq,
    nterms: c_int,
    dl: u32,
) -> bool {
    // SAFETY: delegates to `inv_add_common`.
    unsafe { inv_add_common(b, tid, terms, nterms, dl, ptr::null(), 0, true) }
}

unsafe fn with_temp_mcxt(
    parent: *mut HostMemCtx,
    name: &'static core::ffi::CStr,
    eb: &mut SiftErrBuf,
    body: impl FnOnce(*mut HostMemCtx, &mut SiftErrBuf) -> SiftStatus,
) -> SiftStatus {
    let mut cx = ptr::null_mut();
    // SAFETY: creates a temporary child memory context, switches to it, runs `body`, and restores/deletes it.
    unsafe {
        crate::try_status!(pg_mcxt_create(parent, name.as_ptr(), false, &mut cx, eb));
        let old = pg_mcxt_switch(cx);
        let res = body(cx, eb);
        pg_mcxt_switch(old);
        pg_mcxt_delete(cx);
        res
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn inv_write_tracked_inner(
    b: *mut CSiftInvBuf,
    wt: *mut HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
    progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    arg: *mut c_void,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs segment emission inside a scratch child memory context.
    unsafe {
        with_temp_mcxt((*b).parent, c"sift segment write", eb, |cxt, eb| {
            let rs = (*b).rs;
            let budget = sift_rs_ib_stat(&*rs, 2);
            let nf = sift_rs_ib_stat(&*rs, 3) as i32;
            let layout = sift_rs_ib_stat(&*rs, 4) as u16;
            let positions = sift_rs_ib_stat(&*rs, 5) != 0;
            let mut sw = ptr::null_mut();
            crate::try_status!(sift_rs_r3_segw_begin(
                wt, seg_gen, ref_p, cxt, positions, budget, &mut sw, eb
            ));
            let mut attr_src = ptr::null_mut();
            if layout == 0 {
                crate::try_status!(pg_attr_src_try(wt, cxt, &mut attr_src, eb));
            }
            let mut bt_raw = ptr::null_mut();
            crate::try_status!(pg_alloc(
                cxt,
                core::mem::size_of::<CBatch>(),
                true,
                false,
                &mut bt_raw,
                eb,
            ));
            let bt = bt_raw.cast::<CBatch>();
            (*bt).pos_limit = batch_pos_limit(budget);
            if !attr_src.is_null() {
                crate::try_status!(sift_rs_r3_segw_attrs(sw, attr_src.cast(), eb));
            } else if layout != 0 {
                crate::try_status!(sift_rs_r3_segw_captured_attrs(sw, layout, eb));
            }
            if nf != 0 {
                crate::try_status!(sift_rs_r3_segw_fields(sw, nf, eb));
            }
            sift_segw_track(&mut *sw, progress, arg);
            (*b).sw = sw;
            (*b).bt = bt;
            let st4 = crate::guard::run_ffi(eb, || sift_rs_ib_write(&mut *rs, &mut *b));
            (*b).sw = ptr::null_mut();
            (*b).bt = ptr::null_mut();
            crate::try_status!(st4);
            sift_rs_r3_segw_finish(sw, entry, eb)
        })
    }
}

pub(crate) unsafe fn sift_inv_write_tracked(
    b: *mut CSiftInvBuf,
    wt: *mut HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
    progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    arg: *mut c_void,
) {
    let mut eb = SiftErrBuf::default();
    // SAFETY: delegates to `inv_write_tracked_inner`.
    let st =
        unsafe { inv_write_tracked_inner(b, wt, seg_gen, ref_p, entry, progress, arg, &mut eb) };
    check_r3(st, &eb);
}

pub unsafe extern "C" fn sift_inv_write(
    b: *mut CSiftInvBuf,
    wt: *mut HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
) {
    // SAFETY: delegates to `sift_inv_write_tracked`.
    unsafe { sift_inv_write_tracked(b, wt, seg_gen, ref_p, entry, None, ptr::null_mut()) };
}

unsafe fn spill_to_inner(
    b: *mut CSiftInvBuf,
    run: *mut CSiftRun,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs spill inside a scratch child memory context.
    unsafe {
        with_temp_mcxt((*b).parent, c"sift inv spill", eb, |_cx, eb| {
            let rs = (*b).rs;
            let mut io = CRunIO::default();
            let budget = sift_rs_ib_stat(&*rs, 2);
            crate::try_status!(sift_rs_r3_io_init_write(&mut io, run, budget, eb));
            (*b).io = &mut io;
            let mut meta = Default::default();
            let st2 = crate::guard::run_ffi(eb, || {
                meta = sift_rs_ib_spill(&mut *rs, &mut *b)?;
                Ok(())
            });
            (*b).io = ptr::null_mut();
            crate::try_status!(st2);
            (*run).ndocs = u64::from(meta.ndocs);
            (*run).sum_dl = meta.sum_dl;
            if (*run).nfields > 0 {
                let fdl_dst = run.add(1).cast::<u64>();
                ptr::copy_nonoverlapping(meta.sum_fdl.as_ptr(), fdl_dst, (*run).nfields as usize);
            }
            crate::try_status!(sift_rs_r3_run_finish(run, &mut io, eb));
            (*run).maxdf = meta.maxdf;
            (*run).maxblob = meta.maxblob;
            (*run).dict = meta.dict_bytes;
            SiftStatus::Ok
        })
    }
}

pub unsafe extern "C" fn sift_inv_spill(b: *mut CSiftInvBuf) -> *mut CSiftRun {
    // SAFETY: allocates run in `(*b).parent` and spills inverted buffer to it.
    unsafe {
        let nf = sift_rs_ib_stat(&*(*b).rs, 3) as i32;
        let run = run_new((*b).parent, ptr::null_mut(), ptr::null_mut(), 0, 0, nf);
        checked_call(|eb| spill_to_inner(b, run, eb));
        run
    }
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_spill_fileset(
    b: *mut CSiftInvBuf,
    home: *mut c_void,
) -> *mut CSiftRun {
    // SAFETY: allocates fileset-backed run in `(*b).parent` and spills inverted buffer to it.
    unsafe {
        let nf = sift_rs_ib_stat(&*(*b).rs, 3) as i32;
        let run = run_new_home((*b).parent, home.cast(), nf);
        checked_call(|eb| spill_to_inner(b, run, eb));
        run
    }
}
