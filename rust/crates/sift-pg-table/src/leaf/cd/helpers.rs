//! Pure-Rust helpers called from thin PG C hooks (`table_f2_pg.c`):
//! - `sift_rs_f2_pr_build_prune` (SeqScan prune setup from compiled quals)
//! - `sift_rs_cdxl_apply`, `sift_rs_cddir_apply_tail`, `sift_rs_cddir_apply_both`
//! - `sift_rs_cd_touched_foreign_install` (touched & foreign host ops)

use crate::host::{sift_cache_create_context, sift_cache_room};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::{HostMemCtx, HostRel};

use crate::cd::api::{sift_cddir_cov_page_append, sift_cddir_cov_page_init};
use crate::cd::bridge::sift_rs_cddir_apply_tail_anchor;
use crate::cd::compact::CSiftColDeltaBatch;
use crate::cd::dir_cov_pg::{
    CSiftCdCoverage, CSiftColDeltaDirEntry, sift_cddir_page_append_batch, sift_cddir_page_init,
    sift_cddir_page_widen_last,
};
use crate::cd::foreign::{CForeignHostOps, sift_rs_foreign_set_host_ops};
use crate::cd::xlog::{CSiftColDeltaAnchor, CSiftXlCddirAppend, CSiftXlCddirNewHdr};
use crate::host::pg_mcxt_reset;
use crate::host::sift_cache_resync_context;
use crate::host::sift_col_delta_page_append;
use crate::host::sift_f2_pred_sets_new;
use crate::host::sift_mem_release_os;
use crate::host::sift_part_tail_apply;
use crate::host::sift_r3_mcxt_current;
use crate::host::{sift_f2_key_plan, sift_f2_store_rel};
use crate::host::{sift_f2_key_set, sift_f2_time_window};
use crate::leaf::CSiftF2PgIo;
use crate::leaf::cd_disk::cd_anchor_sane;
use crate::leaf::cd_fold::cd_invariant_fail;
use crate::leaf::cd_op;
use crate::leaf::lock::sift_rowlock_txn_cx;
use crate::leaf::scan_prune::sift_rs_f2_prune_new;
use crate::lock::touched::{
    CTouchedHostOps, sift_rs_touched_cx_gone, sift_rs_touched_set_host_ops,
};
use crate::types::sift_host_mcxt_register_cb;
use crate::types::{CF2KeySet, CF2TimeWin};
use crate::types::{CSiftF2Store, CSiftKeyPlan};
use crate::types::{CSiftPartTailPageData, CSiftXlPartTailSet};
use sift_pg_core::sys::common::CFullTransactionId;

use crate::common::{
    SIFT_PAGE_HDR_SIZE, SIFT_XL_CDDIR_NEW_PAGE, SIFT_XL_CDDIR_PREFIX, SIFT_XL_CDDIR_V2_COV,
};
#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::SIFT_PART_TAIL_VER;

thread_local! {
    static TOUCHED_CB_CX: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static FOREIGN_CX: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
}

unsafe extern "C" fn touched_cx_gone_cb(_arg: *mut c_void) {
    TOUCHED_CB_CX.set(ptr::null_mut());
    sift_rs_touched_cx_gone();
}

unsafe extern "C" fn touched_host_txn_cx() -> *mut HostMemCtx {
    let cx = unsafe { sift_rowlock_txn_cx() };
    if cx != TOUCHED_CB_CX.get().cast() {
        TOUCHED_CB_CX.set(cx.cast());
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let _ =
            unsafe { sift_host_mcxt_register_cb(cx, touched_cx_gone_cb, ptr::null_mut(), &mut eb) };
    }
    cx
}

unsafe extern "C" fn foreign_host_shared_cx() -> *mut HostMemCtx {
    let mut cx = FOREIGN_CX.get();
    if cx.is_null() {
        cx = unsafe {
            sift_cache_create_context(c"sift cache f2 column delta foreign log".as_ptr()).cast()
        };
        FOREIGN_CX.set(cx);
    }
    cx.cast()
}

unsafe extern "C" fn foreign_host_resync_cx() {
    let cx = FOREIGN_CX.get();
    if !cx.is_null() {
        unsafe { sift_cache_resync_context(cx.cast()) };
    }
}

unsafe extern "C" fn foreign_host_reset_cx() {
    let cx = FOREIGN_CX.get();
    if !cx.is_null() {
        let mut mio = CSiftF2PgIo {
            a: 4,
            p1: cx,
            ..Default::default()
        };
        let _ = cd_op(8, &mut mio);
        unsafe {
            pg_mcxt_reset(cx.cast());
            sift_cache_resync_context(cx.cast());
        }
        if mio.u0 > 0 {
            sift_mem_release_os(mio.u0 as usize);
        }
    }
}

static TOUCHED_HOST_OPS: CTouchedHostOps = CTouchedHostOps {
    txn_cx: touched_host_txn_cx,
    cache_room: sift_cache_room,
    release_os: sift_mem_release_os,
};

static FOREIGN_HOST_OPS: CForeignHostOps = CForeignHostOps {
    shared_cx: foreign_host_shared_cx,
    resync_cx: foreign_host_resync_cx,
    reset_cx: foreign_host_reset_cx,
    cache_room: sift_cache_room,
};

pub extern "C" fn sift_rs_cd_touched_foreign_install() {
    unsafe {
        sift_rs_touched_set_host_ops(&TOUCHED_HOST_OPS);
        sift_rs_foreign_set_host_ops(&FOREIGN_HOST_OPS);
    }
}

/* ---- Col-Delta WAL / Redo page appliers ---- */

pub unsafe extern "C" fn sift_rs_cdxl_apply(
    page: *mut u8,
    dpage: *mut u8,
    b: *const CSiftColDeltaBatch,
) {
    if !unsafe { sift_col_delta_page_append(page, b) } {
        unsafe { cd_invariant_fail(c"a column delta batch that fit the page did not".as_ptr()) };
    }
    if !dpage.is_null() {
        unsafe { sift_cddir_page_widen_last(dpage.cast(), b) };
    }
}

pub unsafe extern "C" fn sift_rs_cddir_apply_tail(
    tpage: *mut u8,
    dblk: u32,
    ntot: u32,
    rec_p: *const CSiftXlCddirAppend,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let rec = &*rec_p;
        let pt = &*tpage
            .add(SIFT_PAGE_HDR_SIZE)
            .cast::<CSiftPartTailPageData>();
        let mut a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&pt.col_delta).cast());
        if !cd_anchor_sane(&a) {
            cd_invariant_fail(
                c"PartTail column delta anchor is invalid during CDDIR append".as_ptr(),
            );
        }

        sift_rs_cddir_apply_tail_anchor(
            ptr::from_mut(&mut a),
            dblk,
            ntot,
            rec.flags,
            rec.min_xid,
            rec.max_xid,
        );

        let mut oio = CSiftF2PgIo {
            a: 13,
            cp0: tpage.cast(),
            ..Default::default()
        };
        let _ = cd_op(7, &mut oio);
        let mut tset: CSiftXlPartTailSet = zeroed();
        tset.pgen = oio.u0;
        tset.tail_seq = pt.tail_seq + 1;
        tset.part_id = oio.b;
        tset.is_new = 0;
        tset.l0_head = pt.l0_head;
        tset.l0_pages = pt.l0_pages;
        tset.l0_rows = pt.l0_rows;
        tset.pd_head = pt.pd_head;
        tset.pd_pages = pt.pd_pages;
        tset.pd_recs = pt.pd_recs;
        tset.col_delta = core::ptr::read(ptr::from_ref(&a).cast());
        if pt.version >= SIFT_PART_TAIL_VER {
            tset.l0_bounds = pt.l0_bounds;
        }
        sift_part_tail_apply(tpage, &tset);
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_cddir_apply_both(
    dpage: *mut u8,
    dblk: u32,
    tpage: *mut u8,
    rec_p: *const CSiftXlCddirAppend,
    nh_p: *const CSiftXlCddirNewHdr,
    ents: *const CSiftColDeltaDirEntry,
    cov: *const CSiftCdCoverage,
    ncov: u32,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let rec = &*rec_p;
        let v2 = (rec.flags & SIFT_XL_CDDIR_V2_COV) != 0;
        if (rec.flags & SIFT_XL_CDDIR_NEW_PAGE) != 0 {
            let nh = &*nh_p;
            if v2 {
                sift_cddir_cov_page_init(
                    dpage.cast(),
                    nh.page_gen,
                    nh.part_id,
                    nh.next_dir_blk,
                    rec.prev_total_delta_pages,
                );
            } else {
                sift_cddir_page_init(
                    dpage.cast(),
                    nh.page_gen,
                    nh.part_id,
                    nh.next_dir_blk,
                    rec.prev_total_delta_pages,
                );
            }
        }
        if (rec.flags & SIFT_XL_CDDIR_PREFIX) != 0 {
            let nh = &*nh_p;

            *dpage.add(SIFT_PAGE_HDR_SIZE + 6).cast::<u16>() |= 1;
            *dpage.add(SIFT_PAGE_HDR_SIZE + 28).cast::<u32>() = nh.prefix as u32;
        }
        if v2 {
            sift_cddir_cov_page_append(
                dpage.cast(),
                ents,
                c_int::from(rec.nentries),
                cov,
                ncov,
                rec.prev_total_delta_pages,
                CFullTransactionId { value: rec.min_xid },
                CFullTransactionId { value: rec.max_xid },
            );
        } else {
            sift_cddir_page_append_batch(
                dpage.cast(),
                ents,
                c_int::from(rec.nentries),
                rec.prev_total_delta_pages,
                rec.min_xid,
                rec.max_xid,
            );
        }
        if !tpage.is_null() {
            sift_rs_cddir_apply_tail(
                tpage,
                dblk,
                rec.prev_total_delta_pages + u32::from(rec.nentries),
                rec_p,
            );
        }
    }
}

/* ---- Scan Prune builder called from `f2_pr_walk_ps` ---- */

pub unsafe extern "C" fn sift_rs_f2_pr_build_prune(
    rel: *mut HostRel,
    st_p: *mut c_void,
    preds: *const c_void,
    npreds: c_int,
    bloom: u64,
) -> *const c_void {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let st = &*st_p.cast::<CSiftF2Store>();
        let cx = sift_r3_mcxt_current();
        let psets = sift_f2_pred_sets_new(cx, npreds);
        let f = sift_f2_store_rel(st_p.cast());
        let mut keys: CF2KeySet = zeroed();
        let mut tw: CF2TimeWin = zeroed();
        let mut plan: CSiftKeyPlan = zeroed();
        if sift_f2_key_set(
            rel,
            ptr::from_ref(&f).cast(),
            preds.cast(),
            npreds,
            &mut keys,
        ) {
            sift_f2_key_plan(
                ptr::from_ref(&f).cast(),
                (*st.schema).cols.cast(),
                preds.cast(),
                npreds,
                &mut keys,
                ptr::from_mut(&mut plan).cast(),
            );
        }
        let _ = sift_f2_time_window(ptr::from_ref(&f).cast(), preds.cast(), npreds, &mut tw);

        sift_rs_f2_prune_new(
            preds,
            psets.cast(),
            npreds,
            bloom,
            ptr::from_ref(&f).cast(),
            ptr::from_ref(&keys).cast(),
            ptr::from_ref(&tw).cast(),
            ptr::from_ref(&plan),
        )
    }
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl18C([*const core::ffi::c_void; 5]);
unsafe impl Sync for SiftFnTbl18C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_18_cd_helpers: SiftFnTbl18C = SiftFnTbl18C([
    sift_rs_cd_touched_foreign_install as *const core::ffi::c_void,
    sift_rs_cdxl_apply as *const core::ffi::c_void,
    sift_rs_cddir_apply_tail as *const core::ffi::c_void,
    sift_rs_cddir_apply_both as *const core::ffi::c_void,
    sift_rs_f2_pr_build_prune as *const core::ffi::c_void,
]);
