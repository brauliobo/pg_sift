use crate::host::{
    sift_pacer_record_foreground, sift_part_append_counter, sift_part_cd_append_counter, sift_struct_epoch_hold,
};
use sift_pg_base::pg::externs::{
    sift_r3_host_alloc_exact_cx, sift_r3_host_mcxt_allocated, sift_r3_host_now_us, sift_r3_host_read_next_fxid,
};
use sift_pg_col::gran::chunk_api::sift_granule_tags;
use sift_table_f2::vm::state::{VmDesiredMeta, VmStoredMeta, vm_counts_stored};
pub mod cd;
pub mod d;
use crate::common::SIFT_ROCOMPAT_TABLE_VM;
use crate::f2::api_slot_vac::sift_f2_slot_getattr_single;
use crate::host::sift_mf_pg_page_expect_snap_try;
use crate::host::{
    blk_new_inner, exc_payload_one, sift_col_delta_find_row, sift_f2_pg_buf_unlock_release,
    sift_f2_pg_col_meta_lock_try, sift_f2_pg_xlog_register_try, sift_f2_pg_xlog_start_try, sift_r3_rs_num64_datum,
    sift_r3_rs_num64_exc_datum_inner as sift_r3_rs_num64_exc_datum, sift_r3_stage_flush_with_deletes,
    sift_stage_has_pending, xlog_done_inner,
};
use crate::host::{sift_r3_host_guc_work_mem, sift_r3_host_snap_is_mvcc};
pub use crate::leaf::dispatch::cd::*;
pub use crate::leaf::dispatch::d::*;
use crate::leaf::scan_prune::CSiftTblF2Parallel;
use crate::leaf::{CSiftTblF2ExtraPrefix, sift_tbl_host_ops};
use crate::types::{CSiftF2Store, CSiftManifestPublish, CSiftXlog, sift_manifest_publish_unlock};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::meta::meta_seal_buf;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{MAX_BLOCK_NUMBER, SIFT_PAGE_DATA_OFFSET};
use sift_pg_base::abi::consts_shared::GENERIC_XLOG_FULL_IMAGE;
use sift_pg_base::c::{sift_host_alloc, sift_host_free};
use sift_pg_base::sys::pg_layout;
unsafe extern "C" {
    pub static sift_tbl_v2_ops: c_void;
    pub(crate) fn sift_f2_slot_ops() -> &'static c_void;
    fn sift_f2_pg_epq_arm_xact();
    static mut sift_pacer_fg_ops: u32;
    #[cfg(feature = "testing")]
    static mut sift_test_cddir_v2_neg_hits: u64;
    #[cfg(feature = "testing")]
    static mut sift_test_cddir_dsm_hits: u64;
    #[cfg(feature = "testing")]
    static sift_test_headered_strings: bool;
}
#[inline]
pub(crate) fn new_table_compat() -> u64 {
    #[cfg(feature = "testing")]
    {
        if unsafe { sift_test_headered_strings } {
            return sift_tbl_host_ops.base_compat_flags & !(1u64 << 6);
        }
    }
    sift_tbl_host_ops.base_compat_flags
}
pub fn col_meta_update_raw<F>(rel: &HostRel, mut f: F) -> Result<(), SiftError>
where
    F: FnMut(&mut SiftColMetaPageData) -> bool,
{
    unsafe {
        let (mut buf, mut page) = (0i32, ptr::null_mut());
        sift_f2_pg_col_meta_lock_try(rel, i32::from(sift_abi::SIFT_BUF_LOCK_EXCLUSIVE), &mut buf, &mut page)?;
        let mut cur = ptr::read(
            (&*page.cast::<[u8; BLCKSZ]>())[usize::from(SIFT_PAGE_DATA_OFFSET)..]
                .as_ptr()
                .cast::<SiftColMetaPageData>(),
        );
        if !f(&mut cur) {
            sift_f2_pg_buf_unlock_release(buf);
            return Ok(());
        }
        let mut x = crate::types::CSiftXlog::default();
        let r = (|| -> Result<(), SiftError> {
            sift_f2_pg_xlog_start_try(Some(rel), &mut x)?;
            let mut p0 = ptr::null_mut();
            sift_f2_pg_xlog_register_try(&mut x, buf, 0, &mut p0)?;
            let p0_buf = &mut *p0.cast::<[u8; BLCKSZ]>();
            let sz = cur.common.struct_size as usize;
            *p0_buf[usize::from(SIFT_PAGE_DATA_OFFSET)..].as_mut_ptr().cast::<SiftColMetaPageData>() = cur;
            meta_seal_buf(p0_buf, sz);
            xlog_done_inner(&mut x)
        })();
        if r.is_err() && x.n == 0 {
            sift_f2_pg_buf_unlock_release(buf);
        }
        r
    }
}
pub fn vm_store_try(rel: &HostRel, want: VmDesiredMeta) -> Result<(), SiftError> {
    col_meta_update_raw(rel, |m| {
        let stored = VmStoredMeta {
            ro_compat_flags: m.common.ro_compat_flags,
            rocompat_table_vm: SIFT_ROCOMPAT_TABLE_VM,
            state_flags: m.state_flags,
            all_vis: m.vm_all_visible_vblocks,
            all_frz: m.vm_all_frozen_vblocks,
            total: m.vm_total_vblocks,
        };
        if vm_counts_stored(stored, want) {
            return false;
        }
        if want.enable_vm {
            m.common.ro_compat_flags |= SIFT_ROCOMPAT_TABLE_VM;
        }
        m.state_flags = (m.state_flags | want.set_flags) & !want.clear_flags;
        if want.counts {
            m.vm_all_visible_vblocks = want.all_visible;
            m.vm_all_frozen_vblocks = want.all_frozen;
            m.vm_total_vblocks = want.total;
        }
        true
    })
}
struct VbChunkCtx {
    rel: *mut HostRel,
    exhausted: bool,
    err: Option<SiftError>,
}
unsafe extern "C" fn dml_vb_chunk_cb(arg: *mut u8, want: u64, got: *mut u64) -> u64 {
    unsafe {
        let c = &mut *arg.cast::<VbChunkCtx>();
        let (mut first, mut take) = (0u64, 0u64);
        let res = col_meta_update_raw(&*c.rel, |m| {
            first = m.next_vblock;
            let lim = u64::from(MAX_BLOCK_NUMBER);
            take = if first < lim { want.min(lim - first) } else { 0 };
            if take == 0 {
                c.exhausted = true;
                return false;
            }
            m.next_vblock = first + take;
            true
        });
        if let Err(e) = res {
            c.err = Some(e);
            *got = 0;
            return 0;
        }
        *got = take;
        first
    }
}
pub fn rel_index_oids(rel: &HostRel) -> Result<Vec<u32>, SiftError> {
    let mut oids = vec![0u32; 64];
    loop {
        let n = crate::f2::pg::index_oids(rel.as_ptr(), oids.as_mut_ptr(), oids.len() as u32)? as usize;
        if n <= oids.len() {
            oids.truncate(n);
            return Ok(oids);
        }
        oids.resize(n, 0);
    }
}
pub fn define_index_attrs(rel: &HostRel, st: &mut CSiftF2Store) -> Result<(), SiftError> {
    let oids = rel_index_oids(rel)?;
    let x = crate::leaf::tbl_extra(st).get();
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(st.cx) };
    let res = (|| -> Result<(), SiftError> {
        let mut hb = ptr::null_mut();
        for oid in oids {
            hb = crate::f2::pg::hot_index(ptr::from_mut(st), oid, hb)?;
        }
        unsafe { (*x).hot_blocking_attrs = hb.cast() };
        crate::f2::pg::store_index_attrs(rel.as_ptr(), ptr::from_mut(st))?;
        unsafe {
            (*x).protected_attrs = crate::leaf::cd_exec::sift_col_delta_protected_attrs(rel, st)?.as_ptr().cast();
        }
        Ok(())
    })();
    drop(_old_mcxt);
    res
}
pub fn hide_snapshot(hide: &[u32], oldest: u32, cid: u32) -> Result<*mut sift_abi::HostSnap, SiftError> {
    let xcnt = hide.len();
    let mut eb = SiftErrBuf::default();
    let snap_sz = pg_layout().size_snapshotdata;
    let raw = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), snap_sz + xcnt * 4, 8, true, &mut eb) };
    if raw.is_null() {
        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    let p = raw.cast::<u8>();
    unsafe {
        let xip = p.add(snap_sz).cast::<u32>();
        crate::types::wr_at(p, pg_layout().snap_type, pg_layout().snapshot_mvcc);
        crate::types::wr_at(p, pg_layout().snap_xmin, oldest);
        crate::types::wr_at(p, pg_layout().snap_xmax, sift_r3_host_read_next_fxid() as u32);
        crate::types::wr_at(p, pg_layout().snap_xip, xip);
        if xcnt > 0 {
            sift_pg_base::guard::copy_opt(hide.as_ptr(), xip, xcnt);
        }
        crate::types::wr_at(p, pg_layout().snap_xcnt, xcnt as u32);
        crate::types::wr_at(p, pg_layout().snap_copied, true);
        crate::types::wr_at(p, pg_layout().snap_cid, cid);
    }
    Ok(raw.cast())
}
pub fn drop_derived_indexes(rel: &HostRel) -> Result<(), SiftError> {
    let mut any = false;
    for oid in rel_index_oids(rel)? {
        any |= crate::f2::pg::drop_derived(oid)?;
    }
    if any {
        crate::f2::pg::command_increment()?;
    }
    Ok(())
}
#[inline]
pub fn slot_pack_tid(slot: &sift_abi::HostSlot) -> u64 {
    unsafe { crate::types::rd_at::<sift_abi::ffi::CItemPointerData>(slot.as_ptr(), pg_layout().slot_tid).to_u64() }
}
