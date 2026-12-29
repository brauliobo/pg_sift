use crate::common::sift_tbl_f2_pg_log;
use crate::host::{
    sift_f2_vacuum_progress_begin, sift_f2_vacuum_progress_dead, sift_f2_vacuum_progress_end,
    sift_f2_vacuum_progress_indexes, sift_f2_vacuum_progress_phase,
    sift_f2_vacuum_progress_scanned, sift_pacer_record_foreground, sift_part_append_counter,
    sift_part_cd_append_counter, sift_struct_epoch_hold,
};
use sift_pg_base::host_result;
use sift_pg_base::pg::externs::{
    sift_r3_host_alloc_exact_cx, sift_r3_host_mcxt_allocated, sift_r3_host_now_us,
    sift_r3_host_read_next_fxid, sift_shm_host_lwlock_acq, sift_shm_host_lwlock_rel,
};
use sift_pg_col::gran::chunk_api::sift_granule_tags;
use sift_pg_col::gran::tramps::sift_granule_visit_wide;
mod cd;
mod d;
use crate::f2::api_slot_vac::sift_f2_slot_getattr_single;
use crate::f2::slot_fetch::sift_rs_f2_slot_patch_datum;
use crate::host::{
    blk_new_inner, exc_payload_one, newlog_end_inner, newlog_page_inner, sift_col_delta_find_row,
    sift_f2_def_map_key, sift_f2_pg_buf_unlock_release, sift_f2_pg_col_meta_lock_try,
    sift_f2_pg_xlog_register_try, sift_f2_pg_xlog_start_try, sift_mem_delete_release,
    sift_page_init_part, sift_page_seal, sift_page_sum_ok, sift_r3_mcxt_switch,
    sift_r3_rs_num64_datum, sift_r3_rs_num64_exc_datum_inner as sift_r3_rs_num64_exc_datum,
    sift_r3_rs_store_hydrate_inner, sift_r3_rs_store_scopes_inner,
    sift_r3_stage_flush_with_deletes, sift_stage_has_pending, sift_xlog_catch_release,
    xlog_done_inner,
};
pub use crate::leaf::dispatch::cd::*;
pub use crate::leaf::dispatch::d::*;
use crate::leaf::lock::xid_fxid_at;
use crate::leaf::scan_prune::CSiftTblF2Parallel;
use crate::leaf::{
    CSiftF2PgIo, CSiftTblF2ExtraPrefix, def_pth_op, lock_op, sift_f2_pg_c_op_try,
    sift_f2_pg_rel_info, sift_f2_pg_snap_info, sift_tbl_host_ops,
};
use crate::types::{
    CSiftF2Store, CSiftManifestPublish, CSiftNewPageLog, CSiftXlog, sift_manifest_publish_unlock,
};
use core::ffi::{c_int, c_void};
use core::mem::offset_of;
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
use sift_pg_base::c::{
    sift_host_alloc, sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_free,
    sift_host_hash_bytes, sift_host_hash_bytes_ext,
};
use sift_pg_base::sys::pg_layout;
use std::ffi::CString;
const SIFT_PAGE_SPECIAL: u16 = (BLCKSZ - 16) as u16;
const SIFT_PT_FSM_META: u16 = 39;
use crate::common::SIFT_ROCOMPAT_TABLE_VM;
const PROGRESS_VACUUM_PHASE_VACUUM_INDEX: c_int = 2;
const PROGRESS_VACUUM_PHASE_INDEX_CLEANUP: c_int = 4;
use crate::host::{sift_cd_pg_delta_changes, sift_mf_pg_page_expect_snap_try};
use crate::host::{
    sift_r3_host_current_subxid, sift_r3_host_guc_work_mem, sift_r3_host_has_own_xid,
    sift_r3_host_in_parallel_mode, sift_r3_host_maint_is_autovacuum, sift_r3_host_snap_is_mvcc,
};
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
pub mod pg_off {
    use sift_pg_base::sys::{SiftPgLayout, pg_layout};
    macro_rules! fields {
        ($($name:ident => $field:ident),+ $(,)?) => {
            $(pub const $name: usize = core::mem::offset_of!(SiftPgLayout, $field);)+
            pub fn get(field: usize) -> usize {
                let layout = pg_layout();
                match field {
                    $($name => layout.$field,)+
                    _ => unreachable!(),
                }
            }
        };
    }
    fields! {
        ATT_BYVAL => att_byval,
        ATT_TYPMOD => att_typmod,
        CLASS_RELKIND => class_relkind,
        ISCAN_HEAPTID => iscan_heaptid,
        ISCAN_HITUP => iscan_hitup,
        ISCAN_HITUPDESC => iscan_hitupdesc,
        ISCAN_ITUP => iscan_itup,
        ISCAN_ITUPDESC => iscan_itupdesc,
        ISCAN_RECHECK => iscan_recheck,
        SC_AMOID => amoid,
        SC_INDEXRELID => indexrelid,
        SC_NAMESPACEOID => namespaceoid,
        SC_OPEROID => operoid,
        SC_PROCOID => procoid,
        SC_RELOID => reloid,
    }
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
#[inline]
fn log_debug1(msg: &str) {
    if let Ok(c) = CString::new(msg) {
        unsafe { sift_tbl_f2_pg_log(14, c.as_ptr()) };
    }
}
#[inline]
unsafe fn page_layout_ok(pg: *const u8) -> bool {
    unsafe {
        let (lower, upper, special) = (
            pg.add(pg_layout().page_lower)
                .cast::<u16>()
                .read_unaligned(),
            pg.add(pg_layout().page_upper)
                .cast::<u16>()
                .read_unaligned(),
            pg.add(pg_layout().page_special)
                .cast::<u16>()
                .read_unaligned(),
        );
        let ptype = pg
            .add(usize::from(SIFT_PAGE_SPECIAL))
            .cast::<u16>()
            .read_unaligned();
        special == SIFT_PAGE_SPECIAL
            && lower >= SIFT_PAGE_DATA_OFFSET as u16
            && lower <= upper
            && upper <= special
            && (upper == special || ptype == SIFT_PT_FSM_META)
    }
}
#[inline]
unsafe fn page_opaque(pg: *const u8) -> (u16, u16, u32, u64) {
    unsafe {
        let op = pg.add(usize::from(SIFT_PAGE_SPECIAL));
        (
            op.cast::<u16>().read_unaligned(),
            op.add(2).cast::<u16>().read_unaligned(),
            op.add(4).cast::<u32>().read_unaligned(),
            op.add(8).cast::<u64>().read_unaligned(),
        )
    }
}
#[inline]
unsafe fn page_lsn(pg: *const u8) -> u64 {
    unsafe {
        let lsn = pg.add(pg_layout().page_lsn).cast::<u32>();
        let (hi, lo) = (*lsn, *lsn.add(1));
        (u64::from(hi) << 32) | u64::from(lo)
    }
}
pub fn col_meta_update_raw<F>(rel: *mut HostRel, mut f: F) -> Result<(), SiftError>
where
    F: FnMut(&mut SiftColMetaPageData) -> bool,
{
    unsafe {
        let (mut buf, mut page) = (0i32, ptr::null_mut());
        sift_f2_pg_col_meta_lock_try(
            rel,
            i32::from(sift_abi::SIFT_BUF_LOCK_EXCLUSIVE),
            &mut buf,
            &mut page,
        )?;
        let mut cur = ptr::read(
            page.add(usize::from(SIFT_PAGE_DATA_OFFSET))
                .cast::<SiftColMetaPageData>(),
        );
        if !f(&mut cur) {
            sift_f2_pg_buf_unlock_release(buf);
            return Ok(());
        }
        let mut x = crate::types::CSiftXlog::default();
        let r = (|| -> Result<(), SiftError> {
            sift_f2_pg_xlog_start_try(rel, &mut x)?;
            let mut p0 = ptr::null_mut();
            sift_f2_pg_xlog_register_try(&mut x, buf, 0, &mut p0)?;
            let m = &mut *p0
                .add(usize::from(SIFT_PAGE_DATA_OFFSET))
                .cast::<SiftColMetaPageData>();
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
pub struct VmStoreMetaReq {
    pub rel: *mut HostRel,
    pub en: bool,
    pub cnt: bool,
    pub av: u32,
    pub af: u32,
    pub tot: u64,
    pub sf: u32,
    pub cf: u32,
    pub chk:
        extern "C" fn(u64, u64, u32, u32, u32, u64, bool, bool, u32, u32, u64, u32, u32) -> bool,
}
impl core::fmt::Debug for VmStoreMetaReq {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("VmStoreMetaReq").finish_non_exhaustive()
    }
}
pub fn vm_store_meta_inner(
    VmStoreMetaReq {
        rel,
        en,
        cnt,
        av,
        af,
        tot,
        sf,
        cf,
        chk,
    }: VmStoreMetaReq,
) -> Result<(), SiftError> {
    col_meta_update_raw(rel, |m| {
        if chk(
            m.common.ro_compat_flags,
            SIFT_ROCOMPAT_TABLE_VM,
            m.state_flags,
            m.vm_all_visible_vblocks,
            m.vm_all_frozen_vblocks,
            m.vm_total_vblocks,
            en,
            cnt,
            av,
            af,
            tot,
            sf,
            cf,
        ) {
            return false;
        }
        if en {
            m.common.ro_compat_flags |= SIFT_ROCOMPAT_TABLE_VM;
        }
        m.state_flags = (m.state_flags | sf) & !cf;
        if cnt {
            m.vm_all_visible_vblocks = av;
            m.vm_all_frozen_vblocks = af;
            m.vm_total_vblocks = tot;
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
        let res = col_meta_update_raw(c.rel, |m| {
            first = m.next_vblock;
            let lim = u64::from(MAX_BLOCK_NUMBER);
            take = if first < lim {
                want.min(lim - first)
            } else {
                0
            };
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
#[inline]
unsafe fn varlena_size_any(p: *const u8) -> u32 {
    unsafe {
        let b0 = *p;
        if (b0 & 1) != 0 {
            u32::from((b0 >> 1) & 0x7F)
        } else {
            *p.cast::<u32>() >> 2
        }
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
                let flags = crate::leaf::rel_flags(io.p0.cast());
                let mut sub = CSiftF2PgIo {
                    p0: io.p0,
                    cp0: io.cp0,
                    a: 0,
                    ..Default::default()
                };
                pg_call(5, &mut sub)?;
                let dst = sub.p1;
                let res = (|| -> Result<(), SiftError> {
                    for f in 1u32..=3 {
                        let mut fio = CSiftF2PgIo {
                            p0: io.p0,
                            p1: dst,
                            cp0: io.cp0,
                            a: f,
                            ..Default::default()
                        };
                        pg_call(5, &mut fio)?;
                    }
                    Ok(())
                })();
                let _ = pg_call(
                    5,
                    &mut CSiftF2PgIo {
                        p0: io.p0,
                        p1: dst,
                        a: 99,
                        ..Default::default()
                    },
                );
                let _ = flags;
                res
            }
            7 => {
                io.b0 = (io.a.wrapping_sub(io.b) as i32) < 0;
                Ok(())
            }
            15 => {
                let xcnt = io.a as usize;
                let mut eb = SiftErrBuf::default();
                let snap_sz = pg_layout().size_snapshotdata;
                let raw = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    snap_sz + xcnt * 4,
                    8,
                    true,
                    &mut eb,
                );
                if raw.is_null() {
                    return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
                }
                let p = raw.cast::<u8>();
                let xip = p.add(snap_sz).cast::<u32>();
                p.add(pg_layout().snap_type)
                    .cast::<c_int>()
                    .write_unaligned(pg_layout().snapshot_mvcc);
                p.add(pg_layout().snap_xmin)
                    .cast::<u32>()
                    .write_unaligned(io.b);
                p.add(pg_layout().snap_xmax)
                    .cast::<u32>()
                    .write_unaligned(sift_r3_host_read_next_fxid() as u32);
                *p.add(pg_layout().snap_xip).cast::<*mut u32>() = xip;
                if xcnt > 0 {
                    ptr::copy_nonoverlapping(io.cp0.cast::<u32>(), xip, xcnt);
                }
                p.add(pg_layout().snap_xcnt)
                    .cast::<u32>()
                    .write_unaligned(io.a);
                *p.add(pg_layout().snap_copied).cast::<bool>() = true;
                p.add(pg_layout().snap_cid)
                    .cast::<u32>()
                    .write_unaligned(io.c);
                io.p2 = raw.cast();
                pg_call(15, io)
            }
            17 => {
                let mut sl = CSiftF2PgIo {
                    p0: io.p0,
                    ..Default::default()
                };
                pg_call(10, &mut sl)?;
                io.p4 = sl.p1;
                pg_call(17, io)
            }
            18 => {
                let sl = io.p3;
                pg_call(
                    11,
                    &mut CSiftF2PgIo {
                        p1: sl,
                        ..Default::default()
                    },
                )?;
                pg_call(18, io)
            }
            23 if io.a == 1 => {
                let blk = (io.u0 >> 16) as u32;
                io.u1 = (u64::from(blk) << 16) | (io.u0 & 0xFFFF);
                Ok(())
            }
            24 => {
                let bf = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_host_buffile_create_temp(false, output, eb)
                })?;
                io.p1 = bf.cast();
                Ok(())
            }
            25 => {
                sift_host_buffile_close(io.p1.cast());
                Ok(())
            }
            26 => {
                sift_pg_base::c::buffile_seek(io.p1.cast(), 0, io.u0 as i64, 0)?;
                if io.b0 {
                    sift_pg_base::c::buffile_write(io.p1.cast(), io.cp0.cast(), io.u1 as usize)
                } else {
                    sift_pg_base::c::buffile_read_exact(io.p1.cast(), io.p2.cast(), io.u1 as usize)
                }
            }
            27 => {
                let msg = match io.a {
                    9 => format!("sift vacuum merge: passes={}", io.u0),
                    10 => format!("sift vacuum host: generation={} attached={}", io.u0, io.u1),
                    _ => format!(
                        "sift vacuum attachments: strays={} attached={}",
                        io.u0, io.u1
                    ),
                };
                log_debug1(&msg);
                Ok(())
            }
            31 => {
                io.a = sift_host_hash_bytes(io.cp0.cast(), io.u0 as usize);
                Ok(())
            }
            33 => {
                let oids = rel_index_oids(io.p0.cast())?;
                let st = &mut *io.p1.cast::<CSiftF2Store>();
                let x = &mut *crate::leaf::tbl_extra(&*io.p1.cast::<CSiftF2Store>());
                let old = sift_r3_mcxt_switch(st.cx);
                let res = (|| -> Result<(), SiftError> {
                    let mut hb = ptr::null_mut();
                    for oid in oids {
                        let mut iio = CSiftF2PgIo {
                            p0: io.p0,
                            p1: io.p1,
                            p2: hb,
                            a: 1,
                            b: oid,
                            ..Default::default()
                        };
                        pg_call(33, &mut iio)?;
                        hb = iio.p2;
                    }
                    x.hot_blocking_attrs = hb;
                    pg_call(
                        33,
                        &mut CSiftF2PgIo {
                            p0: io.p0,
                            p1: io.p1,
                            a: 2,
                            ..Default::default()
                        },
                    )?;
                    x.protected_attrs = (crate::leaf::cd_exec::sift_col_delta_protected_attrs(
                        io.p0.cast(),
                        io.p1.cast(),
                    ))
                    .cast();
                    Ok(())
                })();
                sift_r3_mcxt_switch(old);
                res
            }
            36 => {
                if io.b0 {
                    io.u0 = 0;
                    io.b1 = true;
                    return Ok(());
                }
                let old = sift_r3_mcxt_switch(io.p1.cast());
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
                sift_r3_mcxt_switch(old);
                res?;
                io.u0 = dio.u0;
                io.b1 = dio.b0;
                Ok(())
            }
            40 => {
                let mut any = false;
                for oid in rel_index_oids(io.p0.cast())? {
                    let mut dio = CSiftF2PgIo {
                        p0: io.p0,
                        a: 3,
                        b: oid,
                        ..Default::default()
                    };
                    pg_call(33, &mut dio)?;
                    any |= dio.b0;
                }
                if any {
                    pg_call(
                        33,
                        &mut CSiftF2PgIo {
                            a: 4,
                            ..Default::default()
                        },
                    )?;
                }
                Ok(())
            }
            42 if io.a == 0 => sift_r3_rs_store_scopes_inner(io.p0.cast(), io.p1),
            42 if io.a != 1 => sift_r3_rs_store_hydrate_inner(io.p0.cast(), io.p1),
            43 if io.a != 0 => {
                if let Some(cb) = crate::common::cast_fn_ptr(io.cp1.cast()) {
                    sift_granule_visit_wide(
                        io.cp0.cast(),
                        0,
                        io.b as i32,
                        ptr::null(),
                        0,
                        io.c as i32,
                        cb,
                        io.p2,
                    );
                }
                Ok(())
            }
            44 => {
                io.b0 = sift_f2_def_map_key(io.cp0);
                Ok(())
            }
            45 => {
                let mut sio = CSiftF2PgIo {
                    a: 4,
                    p1: io.p1,
                    ..Default::default()
                };
                d_op_dispatch(14, &mut sio)?;
                let mut ty = 0i32;
                sift_f2_pg_snap_info(
                    sio.p3,
                    &mut ty,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                io.a = ty as u32;
                io.b0 = !sio.p4.is_null();
                Ok(())
            }
            _ => pg_call(op, io),
        }
    }
}
#[inline]
unsafe fn slot_unpack_tid(slot: *mut sift_abi::HostSlot, pk: u64) {
    unsafe {
        let blk = (pk >> 16) as u32;
        let dst = slot.byte_add(pg_layout().slot_tid).cast::<u16>();
        *dst = (blk >> 16) as u16;
        *dst.add(1) = blk as u16;
        *dst.add(2) = pk as u16;
    }
}
fn rel_index_oids(rel: *mut HostRel) -> Result<Vec<u32>, SiftError> {
    let mut oids = vec![0u32; 64];
    loop {
        let mut lio = CSiftF2PgIo {
            p0: rel.cast(),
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
fn resolve_att(io: &CSiftF2PgIo) -> Result<*mut c_void, SiftError> {
    if !io.p1.is_null() {
        return Ok(io.p1);
    }
    let mut a_io = CSiftF2PgIo {
        p2: io.p2,
        a: io.a,
        b: 9,
        ..Default::default()
    };
    pg_call(203, &mut a_io)?;
    Ok(a_io.p1)
}
#[inline]
pub unsafe fn snap_info_raw(
    s: *mut c_void,
    ty: *mut c_int,
    cid: *mut u32,
    xmin: *mut u32,
    xmax: *mut u32,
    tok: *mut u32,
) {
    let p = s.cast::<u8>();
    unsafe {
        if !ty.is_null() {
            *ty = p
                .add(pg_layout().snap_type)
                .cast::<c_int>()
                .read_unaligned();
        }
        for (dst, off) in [
            (xmin, pg_layout().snap_xmin),
            (xmax, pg_layout().snap_xmax),
            (cid, pg_layout().snap_cid),
            (tok, pg_layout().snap_token),
        ] {
            if !dst.is_null() {
                *dst = p.add(off).cast::<u32>().read_unaligned();
            }
        }
    }
}
#[inline]
pub unsafe fn snap_set_dirty_raw(s: *mut c_void, xmin: u32, xmax: u32, tok: u32) {
    let p = s.cast::<u8>();
    unsafe {
        p.add(pg_layout().snap_xmin)
            .cast::<u32>()
            .write_unaligned(xmin);
        p.add(pg_layout().snap_xmax)
            .cast::<u32>()
            .write_unaligned(xmax);
        p.add(pg_layout().snap_token)
            .cast::<u32>()
            .write_unaligned(tok);
    }
}
#[inline]
pub unsafe fn slot_pack_tid(slot: *const sift_abi::HostSlot) -> u64 {
    unsafe {
        let src = slot.byte_add(pg_layout().slot_tid).cast::<u16>();
        let (hi, lo, pos) = (*src, *src.add(1), *src.add(2));
        let blk = (u32::from(hi) << 16) | u32::from(lo);
        (u64::from(blk) << 16) | u64::from(pos)
    }
}
