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
    alloc_typed, check_interrupts_err, host_alloc_zero_checked, mcxt_create, pg_mcxt_delete,
    unwrap_or_raise,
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
use sift_abi::{HostMemCtx, HostWriteTarget};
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
                    eb: *mut sift_abi::SiftErrBuf,
                ) -> sift_abi::SiftStatus;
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
            crate::host::call_host(|eb| unsafe {
                sift_host_postings_limit(live, bytes, build_limit, eb)
            })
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
        unsafe {
            sift_rs_r3_segw_add_docs_attrs(
                self.sw,
                keys.as_ptr(),
                dl.as_ptr(),
                fdl.map_or(ptr::null(), <[u16]>::as_ptr),
                attrs.map_or(ptr::null(), <[i64]>::as_ptr),
                nulls.map_or(ptr::null(), <[u8]>::as_ptr),
                keys.len() as i32,
            )
        }
    }

    fn segw_begin_term(&mut self, term: &[u8], haspos: bool) -> Result<(), SiftError> {
        let pw = unsafe { sift_rs_r3_segw_begin_term(self.sw, term.as_ptr(), term.len() as i32)? };
        // SAFETY: `self.bt` is valid for the duration of `write_segment`.
        unsafe {
            let bt = &mut *self.bt;
            bt.pw = pw;
            bt.n = 0;
            bt.haspos = haspos;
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
        let mut off = 0usize;
        for i in 0..keys.len() {
            let rec = if haspos && !pos.is_empty() {
                pos[off..].as_ptr()
            } else {
                ptr::null()
            };
            let rlen = if haspos && i < plen.len() { plen[i] } else { 0 };
            unsafe { sift_rs_r3_batch_put(self.bt, keys[i], tf[i], dl[i], rec, rlen)? };
            if haspos {
                off += rlen as usize;
            }
        }
        Ok(())
    }

    fn segw_end_term(&mut self) -> Result<(), SiftError> {
        unsafe {
            sift_rs_r3_batch_flush(self.bt)?;
            sift_rs_r3_segw_end_term(self.sw)
        }
    }

    fn run_sample(&mut self, term: &[u8]) -> Result<(), SiftError> {
        unsafe { sift_rs_r3_run_sample(self.io, term.as_ptr(), term.len() as i32) }
    }

    fn run_put(&mut self, data: &[u8]) -> Result<(), SiftError> {
        unsafe { io_put_rs(&mut *self.io, data.as_ptr(), data.len()) }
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
        let b_ptr = host_alloc_zero_checked::<CSiftInvBuf>(mcxt);
        let b = &mut *b_ptr;
        b.parent = mcxt;
        b.rs = sift_rs_ib_new(
            budget,
            positions,
            seg_postings_for(budget.min(2usize << 30)),
            pg_blob_max(false),
            pool_max(),
        );
        b.drop_handle = rs_register_drop_handle(mcxt, b.rs.cast(), ib_drop_void);
        b_ptr
    }
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_free(b: *mut CSiftInvBuf) {
    // SAFETY: drops `RsInvBuf` via handle and frees `b`.
    unsafe {
        let bm = &mut *b;
        rs_drop_handle_now(bm.drop_handle);
        bm.rs = ptr::null_mut();
        pg_pfree(b);
    }
}

pub unsafe fn sift_inv_f21(b: *mut CSiftInvBuf, f21: bool) {
    // SAFETY: `b` and `b.rs` are valid.
    unsafe {
        let rs = (&*b).rs;
        let budget = sift_rs_ib_stat(&*rs, 2);
        sift_rs_ib_f21(&mut *rs, f21, seg_postings_for(budget), pg_blob_max(f21));
    }
}

pub unsafe fn sift_inv_fields(b: *mut CSiftInvBuf, nfields: c_int) {
    // SAFETY: `b` and `b.rs` are valid.
    unsafe { crate::query_api::checked_result(|| sift_rs_ib_fields((&*b).rs, nfields)) };
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_attrs(b: *mut CSiftInvBuf, layout: u16) {
    // SAFETY: `b` and `b.rs` are valid.
    unsafe { crate::query_api::checked_result(|| sift_rs_ib_attrs((&*b).rs, layout)) };
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_park(b: *mut CSiftInvBuf) {
    // SAFETY: `b` and `b.rs` are valid.
    unsafe { sift_rs_ib_lifecycle((&*b).rs, 0, 0, 0) };
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_unpark(b: *mut CSiftInvBuf) {
    // SAFETY: `b` and `b.rs` are valid.
    unsafe { sift_rs_ib_lifecycle((&*b).rs, 1, 0, 0) };
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_set_build_limit(b: *mut CSiftInvBuf, bytes: usize, fill: usize) {
    // SAFETY: `b` and `b.rs` are valid.
    unsafe { sift_rs_ib_lifecycle((&*b).rs, 2, bytes, fill) };
}

pub unsafe extern "C" fn sift_inv_full(b: *const CSiftInvBuf) -> bool {
    // SAFETY: `b` and `b.rs` are valid.
    unsafe {
        let rs = (&*b).rs;
        let f21 = sift_rs_ib_stat(&*rs, 6) != 0;
        sift_rs_ib_full(rs, pool_max(), pg_inv_run_docs_limit(), pg_dict_max(f21))
    }
}

pub unsafe fn sift_inv_fits(b: *const CSiftInvBuf, nterms: c_int, textlen: usize) -> bool {
    // SAFETY: `b` and `b.rs` are valid.
    unsafe { sift_rs_ib_fits((&*b).rs, nterms, textlen, pool_max()) }
}

pub unsafe fn sift_inv_small_doc(b: &CSiftInvBuf) -> usize {
    // SAFETY: `b.rs` is valid.
    unsafe { sift_rs_ib_stat(&*b.rs, 0) }
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_after(b: *const CSiftInvBuf, tid: *const CItemPointerData) -> bool {
    // SAFETY: `b` and `b.rs` are valid.
    unsafe { sift_rs_ib_after(&*(&*b).rs, tid_to_key(tid)) }
}

pub unsafe extern "C" fn sift_inv_empty(b: *const CSiftInvBuf) -> bool {
    // SAFETY: `b` and `b.rs` are valid.
    unsafe { sift_rs_ib_stat(&*(&*b).rs, 7) != 0 }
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
    // SAFETY: `b`, `b.rs`, and `terms[..nterms]` are valid.
    unsafe {
        sift_rs_ib_admit(
            (&*b).rs,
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
    // SAFETY: `b` and `b.rs` are disjoint allocations; `terms` has `nterms` elements.
    unwrap_or_raise(unsafe {
        let bm = &mut *b;
        let rs = bm.rs;
        let f21 = sift_rs_ib_stat(&*rs, 6) != 0;
        sift_rs_ib_add(
            &mut *rs,
            bm,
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
        )
    })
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

unsafe fn with_temp_mcxt<T>(
    parent: *mut HostMemCtx,
    name: &'static core::ffi::CStr,
    body: impl FnOnce(*mut HostMemCtx) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    // SAFETY: creates a temporary child memory context, switches to it, runs `body`, and restores/deletes it.
    unsafe {
        let cx = mcxt_create(parent, name, false)?;
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cx);
        let res = body(cx);
        drop(_old_mcxt);
        pg_mcxt_delete(cx);
        res
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn inv_write_tracked_inner(
    b: &mut CSiftInvBuf,
    wt: *mut HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
    progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: runs segment emission inside a scratch child memory context.
    unsafe {
        with_temp_mcxt(b.parent, c"sift segment write", |cxt| {
            let rs = b.rs;
            let budget = sift_rs_ib_stat(&*rs, 2);
            let nf = sift_rs_ib_stat(&*rs, 3) as i32;
            let layout = sift_rs_ib_stat(&*rs, 4) as u16;
            let positions = sift_rs_ib_stat(&*rs, 5) != 0;
            let sw = sift_rs_r3_segw_begin(wt, seg_gen, ref_p, cxt, positions, budget)?;
            let attr_src = if layout == 0 {
                pg_attr_src_try(wt, cxt)?
            } else {
                ptr::null_mut()
            };
            let bt = alloc_typed::<CBatch>(cxt, 1, true, false)?;
            (&mut *bt).pos_limit = batch_pos_limit(budget);
            if !attr_src.is_null() {
                sift_rs_r3_segw_attrs(sw, attr_src.cast())?;
            } else if layout != 0 {
                sift_rs_r3_segw_captured_attrs(sw, layout)?;
            }
            if nf != 0 {
                sift_rs_r3_segw_fields(sw, nf)?;
            }
            sift_segw_track(&mut *sw, progress, arg);
            b.sw = sw;
            b.bt = bt;
            let res = sift_rs_ib_write(&mut *rs, b);
            b.sw = ptr::null_mut();
            b.bt = ptr::null_mut();
            res?;
            sift_rs_r3_segw_finish(sw, entry)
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
    unwrap_or_raise(unsafe {
        inv_write_tracked_inner(&mut *b, wt, seg_gen, ref_p, entry, progress, arg)
    });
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

unsafe fn spill_to_inner(b: &mut CSiftInvBuf, run_ptr: *mut CSiftRun) -> Result<(), SiftError> {
    // SAFETY: runs spill inside a scratch child memory context.
    unsafe {
        with_temp_mcxt(b.parent, c"sift inv spill", |_cx| {
            let rs = b.rs;
            let mut io = CRunIO::default();
            let budget = sift_rs_ib_stat(&*rs, 2);
            sift_rs_r3_io_init_write(&mut io, run_ptr, budget)?;
            b.io = &mut io;
            let meta_res = sift_rs_ib_spill(&mut *rs, b);
            b.io = ptr::null_mut();
            let meta = meta_res?;
            {
                let run = &mut *run_ptr;
                run.ndocs = u64::from(meta.ndocs);
                run.sum_dl = meta.sum_dl;
                if run.nfields > 0 {
                    let fdl_dst = run_ptr.add(1).cast::<u64>();
                    sift_pg_base::guard::copy_opt(
                        meta.sum_fdl.as_ptr(),
                        fdl_dst,
                        run.nfields.max(0) as usize,
                    );
                }
            }
            sift_rs_r3_run_finish(run_ptr, &mut io)?;
            let run = &mut *run_ptr;
            run.maxdf = meta.maxdf;
            run.maxblob = meta.maxblob;
            run.dict = meta.dict_bytes;
            Ok(())
        })
    }
}

pub unsafe extern "C" fn sift_inv_spill(b: *mut CSiftInvBuf) -> *mut CSiftRun {
    // SAFETY: allocates run in `b.parent` and spills inverted buffer to it.
    unsafe {
        let bm = &mut *b;
        let nf = sift_rs_ib_stat(&*bm.rs, 3) as i32;
        let run = run_new(bm.parent, ptr::null_mut(), ptr::null_mut(), 0, 0, nf);
        unwrap_or_raise(spill_to_inner(bm, run));
        run
    }
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_spill_fileset(
    b: *mut CSiftInvBuf,
    home: *mut c_void,
) -> *mut CSiftRun {
    // SAFETY: allocates fileset-backed run in `b.parent` and spills inverted buffer to it.
    unsafe {
        let bm = &mut *b;
        let nf = sift_rs_ib_stat(&*bm.rs, 3) as i32;
        let run = run_new_home(bm.parent, home.cast(), nf);
        unwrap_or_raise(spill_to_inner(bm, run));
        run
    }
}
