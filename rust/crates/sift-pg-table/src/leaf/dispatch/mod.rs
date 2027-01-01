use crate::host::{
    sift_pacer_record_foreground, sift_part_append_counter, sift_part_cd_append_counter, sift_struct_epoch_hold,
};
use sift_pg_base::host_result;
use sift_pg_base::pg::externs::{
    sift_r3_host_alloc_exact_cx, sift_r3_host_mcxt_allocated, sift_r3_host_now_us, sift_r3_host_read_next_fxid,
};
use sift_pg_col::gran::chunk_api::sift_granule_tags;
use sift_pg_col::gran::tramps::sift_granule_visit_wide;
use sift_table_f2::vm::state::{VmDesiredMeta, VmStoredMeta, vm_counts_stored};
pub mod cd;
pub mod d;
use crate::common::SIFT_ROCOMPAT_TABLE_VM;
use crate::f2::api_slot_vac::sift_f2_slot_getattr_single;
use crate::host::sift_mf_pg_page_expect_snap_try;
use crate::host::{
    blk_new_inner, exc_payload_one, sift_col_delta_find_row, sift_f2_def_map_key, sift_f2_pg_buf_unlock_release,
    sift_f2_pg_col_meta_lock_try, sift_f2_pg_xlog_register_try, sift_f2_pg_xlog_start_try, sift_r3_rs_num64_datum,
    sift_r3_rs_num64_exc_datum_inner as sift_r3_rs_num64_exc_datum, sift_r3_rs_store_hydrate_inner,
    sift_r3_rs_store_scopes_inner, sift_r3_stage_flush_with_deletes, sift_stage_has_pending, xlog_done_inner,
};
use crate::host::{sift_r3_host_guc_work_mem, sift_r3_host_snap_is_mvcc};
pub use crate::leaf::dispatch::cd::*;
pub use crate::leaf::dispatch::d::*;
use crate::leaf::scan_prune::CSiftTblF2Parallel;
use crate::leaf::{
    CSiftF2PgIo, CSiftTblF2ExtraPrefix, def_pth_op, sift_f2_pg_c_op_try, sift_f2_pg_rel_info, sift_tbl_host_ops,
};
use crate::types::{CSiftF2Store, CSiftManifestPublish, CSiftXlog, sift_manifest_publish_unlock};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::meta::meta_seal_buf;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{MAX_BLOCK_NUMBER, SIFT_PAGE_DATA_OFFSET};
use sift_pg_base::abi::consts_shared::GENERIC_XLOG_FULL_IMAGE;
use sift_pg_base::c::{sift_host_alloc, sift_host_free};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes;
use sift_pg_base::sys::pg_layout;
unsafe extern "C" {
    pub static sift_tbl_v2_ops: c_void;
    fn sift_f2_slot_ops() -> *const c_void;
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
fn new_table_compat() -> u64 {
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
        sift_f2_pg_col_meta_lock_try(rel.as_ptr(), i32::from(sift_abi::SIFT_BUF_LOCK_EXCLUSIVE), &mut buf, &mut page)?;
        let mut cur = ptr::read(page.add(usize::from(SIFT_PAGE_DATA_OFFSET)).cast::<SiftColMetaPageData>());
        if !f(&mut cur) {
            sift_f2_pg_buf_unlock_release(buf);
            return Ok(());
        }
        let mut x = crate::types::CSiftXlog::default();
        let r = (|| -> Result<(), SiftError> {
            sift_f2_pg_xlog_start_try(rel.as_ptr(), &mut x)?;
            let mut p0 = ptr::null_mut();
            sift_f2_pg_xlog_register_try(&mut x, buf, 0, &mut p0)?;
            let m = &mut *p0.add(usize::from(SIFT_PAGE_DATA_OFFSET)).cast::<SiftColMetaPageData>();
            *m = cur;
            let sz = m.common.struct_size as usize;
            meta_seal_buf(&mut *p0.cast::<[u8; BLCKSZ]>(), sz);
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
unsafe extern "C" fn dml_vb_chunk_cb(arg: *mut c_void, want: u64, got: *mut u64) -> u64 {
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
pub(super) fn pg_call(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    unsafe { host_result!(sift_f2_pg_c_op_try(op, io)) }
}
pub fn c_op_dispatch(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    unsafe {
        match op {
            1 | 2 => {
                io.u0 = new_table_compat();
                pg_call(op, io)
            }
            5 => {
                let flags = crate::leaf::rel_flags(&*io.p0.cast());
                let mut sub = CSiftF2PgIo { p0: io.p0, cp0: io.cp0, a: 0, ..Default::default() };
                pg_call(5, &mut sub)?;
                let dst = sub.p1;
                let res = (|| -> Result<(), SiftError> {
                    for f in 1u32..=3 {
                        let mut fio = CSiftF2PgIo { p0: io.p0, p1: dst, cp0: io.cp0, a: f, ..Default::default() };
                        pg_call(5, &mut fio)?;
                    }
                    Ok(())
                })();
                let _ = pg_call(5, &mut CSiftF2PgIo { p0: io.p0, p1: dst, a: 99, ..Default::default() });
                let _ = flags;
                res
            }
            15 => {
                let xcnt = io.a as usize;
                let mut eb = SiftErrBuf::default();
                let snap_sz = pg_layout().size_snapshotdata;
                let raw = sift_host_alloc(ptr::null_mut(), ptr::null_mut(), snap_sz + xcnt * 4, 8, true, &mut eb);
                if raw.is_null() {
                    return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
                }
                let p = raw.cast::<u8>();
                let xip = p.add(snap_sz).cast::<u32>();
                p.add(pg_layout().snap_type).cast::<c_int>().write_unaligned(pg_layout().snapshot_mvcc);
                p.add(pg_layout().snap_xmin).cast::<u32>().write_unaligned(io.b);
                p.add(pg_layout().snap_xmax).cast::<u32>().write_unaligned(sift_r3_host_read_next_fxid() as u32);
                *p.add(pg_layout().snap_xip).cast::<*mut u32>() = xip;
                if xcnt > 0 {
                    sift_pg_base::guard::copy_opt(io.cp0.cast::<u32>(), xip, xcnt);
                }
                p.add(pg_layout().snap_xcnt).cast::<u32>().write_unaligned(io.a);
                *p.add(pg_layout().snap_copied).cast::<bool>() = true;
                p.add(pg_layout().snap_cid).cast::<u32>().write_unaligned(io.c);
                io.p2 = raw.cast();
                pg_call(15, io)
            }
            17 => {
                let mut sl = CSiftF2PgIo { p0: io.p0, ..Default::default() };
                pg_call(10, &mut sl)?;
                io.p4 = sl.p1;
                pg_call(17, io)
            }
            18 => {
                let sl = io.p3;
                pg_call(11, &mut CSiftF2PgIo { p1: sl, ..Default::default() })?;
                pg_call(18, io)
            }
            23 if io.a == 1 => {
                let blk = (io.u0 >> 16) as u32;
                io.u1 = (u64::from(blk) << 16) | (io.u0 & 0xFFFF);
                Ok(())
            }
            31 => {
                io.a = hash_bytes(opt_slice(io.cp0.cast(), io.u0 as usize));
                Ok(())
            }
            33 => {
                let oids = rel_index_oids(&*io.p0.cast())?;
                let st = &*io.p1.cast::<CSiftF2Store>();
                let x = crate::leaf::tbl_extra(st);
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.cx);
                let res = (|| -> Result<(), SiftError> {
                    let mut hb = ptr::null_mut();
                    for oid in oids {
                        let mut iio = CSiftF2PgIo { p0: io.p0, p1: io.p1, p2: hb, a: 1, b: oid, ..Default::default() };
                        pg_call(33, &mut iio)?;
                        hb = iio.p2;
                    }
                    (*x).hot_blocking_attrs = hb;
                    pg_call(33, &mut CSiftF2PgIo { p0: io.p0, p1: io.p1, a: 2, ..Default::default() })?;
                    (*x).protected_attrs =
                        crate::leaf::cd_exec::sift_col_delta_protected_attrs(&*io.p0.cast::<sift_abi::HostRel>(), st)?
                            .as_ptr()
                            .cast();
                    Ok(())
                })();
                drop(_old_mcxt);
                res
            }
            36 => {
                if io.b0 {
                    io.u0 = 0;
                    io.b1 = true;
                    return Ok(());
                }
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(io.p1.cast());
                let mut dio = CSiftF2PgIo {
                    p0: io.p0,
                    p1: io.cp0.cast_mut(),
                    p2: io.p1,
                    p3: io.p2,
                    a: 3,
                    b: io.a,
                    c: 1,
                    ..Default::default()
                };
                let res = def_pth_op(&mut dio);
                drop(_old_mcxt);
                res?;
                io.u0 = dio.u0;
                io.b1 = dio.b0;
                Ok(())
            }
            40 => {
                let mut any = false;
                for oid in rel_index_oids(&*io.p0.cast())? {
                    let mut dio = CSiftF2PgIo { p0: io.p0, a: 3, b: oid, ..Default::default() };
                    pg_call(33, &mut dio)?;
                    any |= dio.b0;
                }
                if any {
                    pg_call(33, &mut CSiftF2PgIo { a: 4, ..Default::default() })?;
                }
                Ok(())
            }
            42 if io.a == 0 => sift_r3_rs_store_scopes_inner(io.p0.cast(), io.p1),
            42 if io.a != 1 => sift_r3_rs_store_hydrate_inner(io.p0.cast(), io.p1),
            43 if io.a != 0 => {
                if let Some(cb) = crate::common::cast_fn_ptr(io.cp1.cast()) {
                    sift_granule_visit_wide(io.cp0.cast(), 0, io.b as i32, ptr::null(), 0, io.c as i32, cb, io.p2);
                }
                Ok(())
            }
            44 => {
                io.b0 = sift_f2_def_map_key(io.cp0);
                Ok(())
            }
            45 => {
                let snap: *mut sift_abi::HostSnap = crate::types::rd_at(io.p1, pg_layout().scan_snapshot);
                let par: *mut CSiftTblF2Parallel = crate::types::rd_at(io.p1, pg_layout().scan_rs_parallel);
                io.a = snap_type_of(&*snap) as u32;
                io.b0 = !par.is_null();
                Ok(())
            }
            _ => pg_call(op, io),
        }
    }
}
fn rel_index_oids(rel: &HostRel) -> Result<Vec<u32>, SiftError> {
    let mut oids = vec![0u32; 64];
    loop {
        let mut lio = CSiftF2PgIo {
            p0: rel.as_ptr().cast(),
            p1: oids.as_mut_ptr().cast(),
            a: 0,
            b: oids.len() as u32,
            ..Default::default()
        };
        pg_call(33, &mut lio)?;
        let n = lio.c as usize;
        if n <= oids.len() {
            oids.truncate(n);
            return Ok(oids);
        }
        oids.resize(n, 0);
    }
}
#[inline]
pub fn slot_pack_tid(slot: &sift_abi::HostSlot) -> u64 {
    unsafe { crate::types::rd_at::<sift_abi::ffi::CItemPointerData>(slot.as_ptr(), pg_layout().slot_tid).to_u64() }
}
