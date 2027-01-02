use crate::cd::api::{sift_cddir_cov_page_append, sift_cddir_cov_page_init};
use crate::cd::compact::CSiftColDeltaBatch;
use crate::cd::dir_cov_pg::{
    CSiftCdCoverage, CSiftColDeltaDirEntry, sift_cddir_page_append_batch, sift_cddir_page_init,
    sift_cddir_page_widen_last,
};
use crate::cd::foreign::{CForeignHostOps, sift_rs_foreign_set_host_ops};
use crate::cd::xlog::{CSiftColDeltaAnchor, CSiftXlCddirAppend, CSiftXlCddirNewHdr};
use crate::common::{SIFT_PAGE_HDR_SIZE, SIFT_XL_CDDIR_NEW_PAGE, SIFT_XL_CDDIR_PREFIX, SIFT_XL_CDDIR_V2_COV};
use crate::host::{
    pg_mcxt_reset, sift_cache_resync_context, sift_col_delta_page_append, sift_mem_release_os, sift_part_tail_apply,
};
use crate::host::{sift_cache_create_context, sift_cache_room};
use crate::host::{sift_f2_key_plan, sift_f2_store_rel};
use crate::host::{sift_f2_key_set, sift_f2_time_window};
use crate::leaf::cd_disk::cd_anchor_sane;
use crate::leaf::cd_fold::cd_invariant_fail;
use crate::leaf::lock::sift_rowlock_txn_cx;
use crate::leaf::scan_prune::sift_rs_f2_prune_new;
use crate::lock::touched::{CTouchedHostOps, sift_rs_touched_cx_gone, sift_rs_touched_set_host_ops};
use crate::types::{CF2KeySet, CF2TimeWin};
use crate::types::{CSiftF2Store, CSiftKeyPlan};
use crate::types::{CSiftPartTailPageData, CSiftXlPartTailSet};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::SIFT_PART_TAIL_VER;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::common::CFullTransactionId;
use sift_table_f2::col_delta::chain::{AnchorXidState, cddir_apply_tail_anchor};
sift_pg_base::pg_backend_local! {
    static TOUCHED_CB_CX: Cell<*const HostMemCtx> = const { Cell::new(ptr::null()) };
    static FOREIGN_CX: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
}
extern "C" fn touched_cx_gone_cb(_arg: *mut c_void) {
    TOUCHED_CB_CX.set(ptr::null());
    sift_rs_touched_cx_gone();
}
fn touched_host_txn_cx() -> Result<McxtRef<'static>, SiftError> {
    let cx = sift_rowlock_txn_cx()?;
    if !ptr::eq(TOUCHED_CB_CX.get(), cx) {
        unsafe { cx.on_reset(touched_cx_gone_cb, ptr::null_mut()) }?;
        TOUCHED_CB_CX.set(cx);
    }
    Ok(cx)
}
fn foreign_host_shared_cx() -> Option<McxtRef<'static>> {
    unsafe {
        let mut cx = FOREIGN_CX.get();
        if cx.is_null() {
            cx = sift_cache_create_context(c"sift cache f2 column delta foreign log".as_ptr()).cast();
            FOREIGN_CX.set(cx);
        }
        cx.cast::<HostMemCtx>().as_ref()
    }
}
fn foreign_host_resync_cx() {
    let cx = FOREIGN_CX.get();
    if !cx.is_null() {
        unsafe { sift_cache_resync_context(cx.cast()) };
    }
}
fn foreign_host_reset_cx() {
    unsafe {
        let cx = FOREIGN_CX.get();
        if !cx.is_null() {
            let bytes = crate::leaf::cd_mcxt_allocated(&*cx.cast());

            pg_mcxt_reset(cx.cast());
            sift_cache_resync_context(cx.cast());

            if bytes > 0 {
                sift_mem_release_os(bytes);
            }
        }
    }
}
static TOUCHED_HOST_OPS: CTouchedHostOps =
    CTouchedHostOps { txn_cx: touched_host_txn_cx, cache_room: sift_cache_room, release_os: sift_mem_release_os };
static FOREIGN_HOST_OPS: CForeignHostOps = CForeignHostOps {
    shared_cx: foreign_host_shared_cx,
    resync_cx: foreign_host_resync_cx,
    reset_cx: foreign_host_reset_cx,
    cache_room: sift_cache_room,
};
pub extern "C" fn sift_rs_cd_touched_foreign_install() {
    sift_rs_touched_set_host_ops(&TOUCHED_HOST_OPS);
    sift_rs_foreign_set_host_ops(Some(&FOREIGN_HOST_OPS));
}
/* ---- Col-Delta WAL / Redo page appliers ---- */
pub extern "C" fn sift_rs_cdxl_apply(
    page: Option<&mut [u8; sift_abi::SIFT_RS_BLCKSZ]>,
    dpage: Option<&mut [u8; sift_abi::SIFT_RS_BLCKSZ]>,
    b: Option<&CSiftColDeltaBatch>,
) {
    let (Some(page), Some(b)) = (page, b) else { return };
    unsafe {
        if !sift_col_delta_page_append(page.as_mut_ptr(), b) {
            cd_invariant_fail(c"a column delta batch that fit the page did not");
        }
    }
    if let Some(dpage) = dpage {
        sift_cddir_page_widen_last(Some(dpage), Some(b));
    }
}
pub extern "C" fn sift_rs_cddir_apply_tail(
    tpage: Option<&mut [u8; sift_abi::SIFT_RS_BLCKSZ]>,
    dblk: u32,
    ntot: u32,
    rec: Option<&CSiftXlCddirAppend>,
) {
    let (Some(tpage), Some(rec)) = (tpage, rec) else { return };
    unsafe {
        let pt = &*tpage[SIFT_PAGE_HDR_SIZE..].as_ptr().cast::<CSiftPartTailPageData>();
        let mut a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&pt.col_delta).cast());
        if !cd_anchor_sane(&a) {
            cd_invariant_fail(c"PartTail column delta anchor is invalid during CDDIR append");
        }
        let upd = cddir_apply_tail_anchor(
            AnchorXidState { flags: a.flags, min_xid: a.min_xid, max_xid: a.max_xid },
            dblk,
            ntot,
            AnchorXidState { flags: rec.flags, min_xid: rec.min_xid, max_xid: rec.max_xid },
        );
        a.delta_head_blkno = upd.delta_head_blkno;
        a.npages = upd.npages;
        (a.flags, a.min_xid, a.max_xid) = (upd.flags, upd.min_xid, upd.max_xid);
        let opq = crate::leaf::cd_page_opaque_lsn(&*tpage.as_ptr().cast());
        let mut tset: CSiftXlPartTailSet = FromZeros::new_zeroed();
        tset.pgen = opq.part_gen;
        tset.tail_seq = pt.tail_seq + 1;
        tset.part_id = opq.part_id;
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
        sift_part_tail_apply(tpage.as_mut_ptr(), &tset);
    }
}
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
    unsafe {
        let rec = &*rec_p;
        let v2 = (rec.flags & SIFT_XL_CDDIR_V2_COV) != 0;
        if (rec.flags & SIFT_XL_CDDIR_NEW_PAGE) != 0 {
            let nh = &*nh_p;
            if v2 {
                sift_cddir_cov_page_init(
                    &mut *dpage.cast(),
                    nh.page_gen,
                    nh.part_id,
                    nh.next_dir_blk,
                    rec.prev_total_delta_pages,
                );
            } else {
                sift_cddir_page_init(
                    dpage.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>().as_mut(),
                    nh.page_gen,
                    nh.part_id,
                    nh.next_dir_blk,
                    rec.prev_total_delta_pages,
                );
            }
        }
        if (rec.flags & SIFT_XL_CDDIR_PREFIX) != 0 {
            let nh = &*nh_p;
            crate::leaf::cd_disk::set_dir_prefix(&mut *dpage.cast(), Some(nh.prefix as u32));
        }
        if v2 {
            sift_cddir_cov_page_append(
                &mut *dpage.cast(),
                sift_pg_base::guard::opt_slice(ents, usize::from(rec.nentries)),
                sift_pg_base::guard::opt_slice(cov, ncov as usize),
                rec.prev_total_delta_pages,
                (CFullTransactionId { value: rec.min_xid }, CFullTransactionId { value: rec.max_xid }),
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
                tpage.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>().as_mut(),
                dblk,
                rec.prev_total_delta_pages + u32::from(rec.nentries),
                Some(rec),
            );
        }
    }
}
/* ---- Scan Prune builder called from `f2_pr_walk_ps` ---- */
pub unsafe extern "C" fn sift_rs_f2_pr_build_prune(
    rel: *mut HostRel,
    st_p: *mut CSiftF2Store,
    preds: *const c_void,
    npreds: c_int,
    bloom: u64,
) -> *const c_void {
    unsafe {
        let st = &*st_p;
        let f = sift_f2_store_rel(st_p.cast());
        let mut keys: CF2KeySet = FromZeros::new_zeroed();
        let mut tw: CF2TimeWin = FromZeros::new_zeroed();
        let mut plan: CSiftKeyPlan = FromZeros::new_zeroed();
        if sift_f2_key_set(rel, ptr::from_ref(&f).cast(), preds.cast(), npreds, &mut keys) {
            sift_f2_key_plan(
                ptr::from_ref(&f).cast(),
                (*st.schema).cols_ptr().cast(),
                preds.cast(),
                npreds,
                &mut keys,
                ptr::from_mut(&mut plan).cast(),
            );
        }
        let _ = sift_f2_time_window(ptr::from_ref(&f).cast(), preds.cast(), npreds, &mut tw);
        crate::common::tbl_pg_ptr(rel.as_ref(), || {
            let predicates = sift_pg_base::guard::opt_slice(preds.cast(), npreds as usize);
            let prune = sift_rs_f2_prune_new(predicates, bloom, f, keys, tw, plan)?;
            Ok(ptr::from_ref(prune).cast_mut().cast())
        })
    }
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_18_cd_helpers: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    sift_rs_cd_touched_foreign_install as *const (),
    sift_rs_cdxl_apply as *const (),
    sift_rs_cddir_apply_tail as *const (),
    sift_rs_cddir_apply_both as *const (),
    sift_rs_f2_pr_build_prune as *const (),
]);
