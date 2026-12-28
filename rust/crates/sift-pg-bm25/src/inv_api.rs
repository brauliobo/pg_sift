#[cfg(feature = "host-pg")]
use crate::host::pg_pfree;
use crate::host::{
    host_alloc_zero_checked, pg_alloc, pg_check_interrupts, pg_mcxt_create, pg_mcxt_delete,
    pg_mcxt_switch,
};
#[cfg(not(feature = "host-embed"))]
use crate::inv_driver::sift_rs_ib_admit;
use crate::inv_driver::{
    RsInvBuf, SiftInvHostOps, SiftRsIbAddArgs, SiftSpillMetaC, sift_rs_ib_add, sift_rs_ib_drop,
    sift_rs_ib_f21, sift_rs_ib_fields, sift_rs_ib_fits, sift_rs_ib_full, sift_rs_ib_new,
    sift_rs_ib_spill, sift_rs_ib_stat, sift_rs_ib_write,
};
#[cfg(feature = "host-pg")]
use crate::inv_driver::{
    sift_rs_ib_after, sift_rs_ib_attrs, sift_rs_ib_lifecycle, sift_rs_ib_write_fits,
};
use crate::query_api::check_r3;
use crate::query_api::checked_call;
use crate::runs::entry::run_new;
#[cfg(feature = "host-pg")]
use crate::runs::entry::run_new_home;
use crate::runs::{
    CBatch, CRunIO, CSiftRun, batch_pos_limit, io_put_rs, sift_rs_r3_batch_flush,
    sift_rs_r3_batch_put, sift_rs_r3_io_init_write, sift_rs_r3_run_finish, sift_rs_r3_run_sample,
};
use crate::seg_abi::{CItemPointerData, CSiftScoreRef};
use crate::writer::{
    CSiftSegmentWriter, SiftRsR3SegwAddDocsAttrsArgs, SiftRsR3SegwBeginArgs,
    sift_rs_r3_segw_add_docs_attrs, sift_rs_r3_segw_attrs, sift_rs_r3_segw_begin,
    sift_rs_r3_segw_begin_term, sift_rs_r3_segw_captured_attrs, sift_rs_r3_segw_end_term,
    sift_rs_r3_segw_fields, sift_rs_r3_segw_finish, sift_segw_track,
};
use crate::{SiftSegEntry, SiftTermFreq};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostWriteTarget, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice_mut;
const POOL_MAX_BLOCKS: u32 = 60_000;
#[cfg(not(feature = "host-embed"))]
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
use crate::dispatch::io::{
    pg_attr_src_try, pg_blob_max, pg_dict_max, pg_inv_pool_max, pg_inv_run_docs_limit,
    pg_seg_postings_knob,
};
#[cfg(feature = "host-pg")]
use crate::dispatch::rs_drop_handle_now;
use crate::dispatch::rs_register_drop_handle;
#[inline]
fn tid_to_key(tid: *const CItemPointerData) -> u64 {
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
    unsafe { sift_rs_ib_drop(p.cast::<RsInvBuf>()) };
}
#[cfg(feature = "host-pg")]
unsafe fn inv_check_reserve_cb(
    ctx: *mut c_void,
    build_limit: usize,
    bytes: usize,
    rs_live: usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe extern "C" {
        fn sift_host_postings_limit(
            live: usize,
            bytes: usize,
            limit: usize,
            eb: *mut SiftErrBuf,
        ) -> SiftStatus;
    }
    if build_limit == 0 {
        return SiftStatus::Ok;
    }
    let parent = unsafe { (*ctx.cast::<CSiftInvBuf>()).parent };
    let live =
        unsafe { sift_pg_base::pg::mcxt::mcxt_allocated(parent, true) }.saturating_add(rs_live);
    if bytes
        .checked_add(ALLOCSET_SMALL_MAXSIZE)
        .is_some_and(|need| need <= build_limit.saturating_sub(live))
    {
        return SiftStatus::Ok;
    }
    unsafe { sift_host_postings_limit(live, bytes, build_limit, eb) }
}
unsafe fn inv_segw_add_docs_cb(
    ctx: *mut c_void,
    keys: *const u64,
    dl: *const u16,
    fdl: *const u16,
    attrs: *const i64,
    nulls: *const u8,
    n: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = ctx.cast::<CSiftInvBuf>();
    unsafe {
        sift_rs_r3_segw_add_docs_attrs(SiftRsR3SegwAddDocsAttrsArgs {
            w: (*b).sw,
            keys,
            dl,
            fdl,
            values: attrs,
            nulls,
            n,
            err: &mut *eb,
        })
    }
}
unsafe extern "C" fn inv_segw_begin_term_cb(
    ctx: *mut c_void,
    term: *const c_char,
    len: c_int,
    haspos: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = ctx.cast::<CSiftInvBuf>();
    let mut pw = ptr::null_mut();
    unsafe {
        crate::try_status!(sift_rs_r3_segw_begin_term(
            (*b).sw,
            term.cast::<u8>(),
            len,
            &mut pw,
            &mut *eb
        ));
        (*(*b).bt).pw = pw;
        (*(*b).bt).n = 0;
        (*(*b).bt).haspos = haspos;
    }
    SiftStatus::Ok
}
unsafe fn inv_segw_put_postings_cb(
    ctx: *mut c_void,
    keys: *const u64,
    tf: *const u8,
    dl: *const u16,
    pos: *const u8,
    plen: *const u32,
    n: c_int,
    haspos: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = ctx.cast::<CSiftInvBuf>();
    let mut off = 0usize;
    for i in 0..(n.max(0) as usize) {
        crate::try_status!(unsafe {
            let rec = if pos.is_null() {
                ptr::null()
            } else {
                pos.add(off)
            };
            let rlen = if plen.is_null() { 0 } else { *plen.add(i) };
            let st = sift_rs_r3_batch_put(
                (*b).bt,
                *keys.add(i),
                *tf.add(i),
                *dl.add(i),
                rec,
                rlen,
                &mut *eb,
            );
            if haspos {
                off += rlen as usize;
            }
            st
        });
    }
    SiftStatus::Ok
}
unsafe extern "C" fn inv_segw_end_term_cb(ctx: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    let b = ctx.cast::<CSiftInvBuf>();
    unsafe {
        crate::try_status!(sift_rs_r3_batch_flush((*b).bt, &mut *eb));
        sift_rs_r3_segw_end_term((*b).sw, &mut *eb)
    }
}
unsafe extern "C" fn inv_run_sample_cb(
    ctx: *mut c_void,
    term: *const c_char,
    len: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = ctx.cast::<CSiftInvBuf>();
    unsafe { sift_rs_r3_run_sample((*b).io, term.cast::<u8>(), len, &mut *eb) }
}
unsafe fn inv_run_put_cb(
    ctx: *mut c_void,
    data: *const u8,
    len: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = ctx.cast::<CSiftInvBuf>();
    match unsafe { io_put_rs(&mut *(*b).io, data, len.max(0) as usize, &mut *eb) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}
static INV_HOST_OPS: SiftInvHostOps = SiftInvHostOps {
    #[cfg(feature = "host-pg")]
    check_reserve: Some(inv_check_reserve_cb),
    #[cfg(not(feature = "host-pg"))]
    check_reserve: None,
    check_interrupts: Some(pg_check_interrupts),
    segw_add_docs: Some(inv_segw_add_docs_cb),
    segw_begin_term: Some(inv_segw_begin_term_cb),
    segw_put_postings: Some(inv_segw_put_postings_cb),
    segw_end_term: Some(inv_segw_end_term_cb),
    run_sample: Some(inv_run_sample_cb),
    run_put: Some(inv_run_put_cb),
};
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
    unsafe {
        rs_drop_handle_now((*b).drop_handle);
        (*b).rs = ptr::null_mut();
        pg_pfree(b);
    }
}
pub unsafe fn sift_inv_f21(b: *mut CSiftInvBuf, f21: bool) {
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
    unsafe { crate::query_api::checked_result(|| sift_rs_ib_fields((*b).rs, nfields)) };
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_attrs(b: *mut CSiftInvBuf, layout: u16) {
    unsafe { crate::query_api::checked_result(|| sift_rs_ib_attrs((*b).rs, layout)) };
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_park(b: *mut CSiftInvBuf) {
    unsafe { sift_rs_ib_lifecycle((*b).rs, 0, 0, 0) };
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_unpark(b: *mut CSiftInvBuf) {
    unsafe { sift_rs_ib_lifecycle((*b).rs, 1, 0, 0) };
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_set_build_limit(b: *mut CSiftInvBuf, bytes: usize, fill: usize) {
    unsafe { sift_rs_ib_lifecycle((*b).rs, 2, bytes, fill) };
}
pub unsafe extern "C" fn sift_inv_full(b: *const CSiftInvBuf) -> bool {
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
    unsafe { sift_rs_ib_fits((*b).rs, nterms, textlen, pool_max()) }
}
pub unsafe fn sift_inv_small_doc(b: &CSiftInvBuf) -> usize {
    unsafe { sift_rs_ib_stat(&*b.rs, 0) }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_after(b: *const CSiftInvBuf, tid: *const CItemPointerData) -> bool {
    unsafe { sift_rs_ib_after(&*(*b).rs, tid_to_key(tid)) }
}
pub unsafe extern "C" fn sift_inv_empty(b: *const CSiftInvBuf) -> bool {
    unsafe { sift_rs_ib_stat(&*(*b).rs, 7) != 0 }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_mem_bytes(b: &CSiftInvBuf) -> usize {
    unsafe { sift_rs_ib_stat(&*b.rs, 8) }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_write_fits(b: &CSiftInvBuf, available: usize) -> bool {
    unsafe { sift_rs_ib_write_fits(b.rs, available) }
}
#[cfg(not(feature = "host-embed"))]
pub(crate) fn sift_inv_build_space(fields: c_int, attrs: u16) -> usize {
    sift_bm25::inv_buf::build_space(fields, c_int::from(attrs & 0xff))
}
#[cfg(not(feature = "host-embed"))]
pub(crate) unsafe fn sift_inv_spill_space(b: &CSiftInvBuf) -> usize {
    unsafe { sift_rs_ib_stat(&*b.rs, 1) }
}
#[cfg(not(feature = "host-embed"))]
pub(crate) unsafe fn sift_inv_admit(
    b: *const CSiftInvBuf,
    terms: *mut SiftTermFreq,
    nterms: c_int,
    available: usize,
) -> bool {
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
struct InvAddCommonArgs {
    b: *mut CSiftInvBuf,
    tid: *const CItemPointerData,
    terms: *mut SiftTermFreq,
    nterms: c_int,
    dl: u32,
    attrs: *const i64,
    nulls: u8,
    resolve_first: bool,
}
unsafe fn inv_add_common(
    InvAddCommonArgs {
        b,
        tid,
        terms,
        nterms,
        dl,
        attrs,
        nulls,
        resolve_first,
    }: InvAddCommonArgs,
) -> bool {
    let mut full = false;
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        let f21 = sift_rs_ib_stat(&*(*b).rs, 6) != 0;
        crate::guard::run_ffi(&mut eb, || {
            sift_rs_ib_add(SiftRsIbAddArgs {
                b: (*b).rs,
                ctx: b.cast(),
                ops: &INV_HOST_OPS,
                key: tid_to_key(tid),
                terms: opt_slice_mut(terms, nterms.max(0) as usize),
                nterms,
                dl,
                attrs,
                nulls,
                resolve_first,
                pool_max: pool_max(),
                run_docs_limit: pg_inv_run_docs_limit(),
                dict_max: pg_dict_max(f21),
                full_out: &mut full,
            })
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
    unsafe {
        inv_add_common(InvAddCommonArgs {
            b,
            tid,
            terms,
            nterms,
            dl,
            attrs,
            nulls,
            resolve_first: false,
        })
    }
}
pub unsafe extern "C" fn sift_inv_add(
    b: *mut CSiftInvBuf,
    tid: *const CItemPointerData,
    terms: *mut SiftTermFreq,
    nterms: c_int,
    dl: u32,
) -> bool {
    unsafe {
        inv_add_common(InvAddCommonArgs {
            b,
            tid,
            terms,
            nterms,
            dl,
            attrs: ptr::null(),
            nulls: 0,
            resolve_first: true,
        })
    }
}
struct InvWriteTrackedInnerArgs<'a0> {
    b: *mut CSiftInvBuf,
    wt: *mut HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
    progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    arg: *mut c_void,
    eb: &'a0 mut SiftErrBuf,
}
unsafe fn inv_write_tracked_inner(
    InvWriteTrackedInnerArgs {
        b,
        wt,
        seg_gen,
        ref_p,
        entry,
        progress,
        arg,
        eb,
    }: InvWriteTrackedInnerArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut cxt = ptr::null_mut();
        crate::try_status!(pg_mcxt_create(
            (*b).parent,
            c"sift segment write".as_ptr(),
            false,
            &mut cxt,
            eb,
        ));
        let old = pg_mcxt_switch(cxt);
        let res = {
            let budget = sift_rs_ib_stat(&*(*b).rs, 2);
            let nf = sift_rs_ib_stat(&*(*b).rs, 3) as i32;
            let layout = sift_rs_ib_stat(&*(*b).rs, 4) as u16;
            let positions = sift_rs_ib_stat(&*(*b).rs, 5) != 0;
            let mut sw = ptr::null_mut();
            let st1 = sift_rs_r3_segw_begin(SiftRsR3SegwBeginArgs {
                wt,
                seg_gen,
                rf: ref_p,
                mcxt: cxt,
                positions,
                budget,
                out_w: &mut sw,
                err: eb,
            });
            if st1 != SiftStatus::Ok {
                st1
            } else {
                let mut attr_src = ptr::null_mut();
                let st2 = if layout == 0 {
                    pg_attr_src_try(wt, cxt, &mut attr_src, eb)
                } else {
                    SiftStatus::Ok
                };
                if st2 != SiftStatus::Ok {
                    st2
                } else {
                    let mut bt_raw = ptr::null_mut();
                    let st3 = pg_alloc(
                        cxt,
                        core::mem::size_of::<CBatch>(),
                        true,
                        false,
                        &mut bt_raw,
                        eb,
                    );
                    if st3 != SiftStatus::Ok {
                        st3
                    } else {
                        let bt = bt_raw.cast::<CBatch>();
                        (*bt).pos_limit = batch_pos_limit(budget);
                        let mut st4 = SiftStatus::Ok;
                        if !attr_src.is_null() {
                            st4 = sift_rs_r3_segw_attrs(sw, attr_src.cast(), eb);
                        } else if layout != 0 {
                            st4 = sift_rs_r3_segw_captured_attrs(sw, layout, eb);
                        }
                        if st4 == SiftStatus::Ok && nf != 0 {
                            st4 = sift_rs_r3_segw_fields(sw, nf, eb);
                        }
                        if st4 == SiftStatus::Ok {
                            sift_segw_track(&mut *sw, progress, arg);
                            (*b).sw = sw;
                            (*b).bt = bt;
                            st4 = crate::guard::run_ffi(eb, || {
                                sift_rs_ib_write((*b).rs, b.cast(), &INV_HOST_OPS)
                            });
                            (*b).sw = ptr::null_mut();
                            (*b).bt = ptr::null_mut();
                        }
                        if st4 == SiftStatus::Ok {
                            st4 = sift_rs_r3_segw_finish(sw, entry, eb);
                        }
                        st4
                    }
                }
            }
        };
        pg_mcxt_switch(old);
        pg_mcxt_delete(cxt);
        res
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
    unsafe {
        let mut eb = SiftErrBuf::default();
        let st = inv_write_tracked_inner(InvWriteTrackedInnerArgs {
            b,
            wt,
            seg_gen,
            ref_p,
            entry,
            progress,
            arg,
            eb: &mut eb,
        });
        check_r3(st, &eb);
    }
}
pub unsafe extern "C" fn sift_inv_write(
    b: *mut CSiftInvBuf,
    wt: *mut HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
) {
    unsafe { sift_inv_write_tracked(b, wt, seg_gen, ref_p, entry, None, ptr::null_mut()) };
}
unsafe fn spill_to_inner(
    b: *mut CSiftInvBuf,
    run: *mut CSiftRun,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut cx = ptr::null_mut();
        let st = pg_mcxt_create((*b).parent, c"sift inv spill".as_ptr(), false, &mut cx, eb);
        sift_pg_base::try_status!(st);
        let old = pg_mcxt_switch(cx);
        let res = {
            let mut io = CRunIO::default();
            let mut meta = SiftSpillMetaC::default();
            let budget = sift_rs_ib_stat(&*(*b).rs, 2);
            let st1 = sift_rs_r3_io_init_write(&mut io, run, budget, eb);
            if st1 != SiftStatus::Ok {
                st1
            } else {
                (*b).io = &mut io;
                let st2 = crate::guard::run_ffi(eb, || {
                    sift_rs_ib_spill((*b).rs, b.cast(), &INV_HOST_OPS, &mut meta)
                });
                (*b).io = ptr::null_mut();
                if st2 != SiftStatus::Ok {
                    st2
                } else {
                    (*run).ndocs = u64::from(meta.ndocs);
                    (*run).sum_dl = meta.sum_dl;
                    if (*run).nfields > 0 {
                        let fdl_dst = run.add(1).cast::<u64>();
                        ptr::copy_nonoverlapping(
                            meta.sum_fdl.as_ptr(),
                            fdl_dst,
                            (*run).nfields as usize,
                        );
                    }
                    let st3 = sift_rs_r3_run_finish(run, &mut io, eb);
                    if st3 == SiftStatus::Ok {
                        (*run).maxdf = meta.maxdf;
                        (*run).maxblob = meta.maxblob;
                        (*run).dict = meta.dict_bytes;
                    }
                    st3
                }
            }
        };
        pg_mcxt_switch(old);
        pg_mcxt_delete(cx);
        res
    }
}
pub unsafe extern "C" fn sift_inv_spill(b: *mut CSiftInvBuf) -> *mut CSiftRun {
    unsafe {
        let run = {
            let nf = sift_rs_ib_stat(&*(*b).rs, 3) as i32;
            run_new((*b).parent, ptr::null_mut(), ptr::null_mut(), 0, 0, nf)
        };
        checked_call(|eb| spill_to_inner(b, run, eb));
        run
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_spill_fileset(
    b: *mut CSiftInvBuf,
    home: *mut c_void,
) -> *mut CSiftRun {
    unsafe {
        let run = {
            let nf = sift_rs_ib_stat(&*(*b).rs, 3) as i32;
            run_new_home((*b).parent, home.cast(), nf)
        };
        checked_call(|eb| spill_to_inner(b, run, eb));
        run
    }
}
