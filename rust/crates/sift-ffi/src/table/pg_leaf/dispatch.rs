//! Rust-side fast-path dispatch for Format-2 PG leaf ops (`c_op`, `d_op`, `d2_op`, `cd_op`),
//! keeping `src/host_pg/table_f2_pg_ext.c` restricted to irreducible PG C-API leaf primitives.

use crate::col::gran::tramps::sift_granule_visit_wide;
use crate::col::gran::tramps_b::sift_granule_tags;
use crate::f2::manifest::prog_vm_rt::sift_f2_vacuum_progress_begin;
use crate::f2::manifest::prog_vm_rt::sift_f2_vacuum_progress_dead;
use crate::f2::manifest::prog_vm_rt::sift_f2_vacuum_progress_end;
use crate::f2::manifest::prog_vm_rt::sift_f2_vacuum_progress_indexes;
use crate::f2::manifest::prog_vm_rt::sift_f2_vacuum_progress_phase;
use crate::f2::manifest::prog_vm_rt::sift_f2_vacuum_progress_scanned;
use crate::pg::externs::sift_r3_host_alloc_exact_cx;
use crate::pg::externs::sift_r3_host_mcxt_allocated;
use crate::pg::externs::sift_r3_host_now_us;
use crate::pg::externs::sift_r3_host_read_next_fxid;
use crate::pg::externs::sift_shm_host_lwlock_acq;
use crate::pg::externs::sift_shm_host_lwlock_rel;
use crate::sys::crt::host::runtime::sift_part_append_counter;
use crate::sys::crt::host::runtime::sift_part_cd_append_counter;
use crate::sys::crt::host::shm_host::sift_struct_epoch_hold;
use crate::sys::maint::pacer::sift_pacer_record_foreground;
use crate::table::common::sift_tbl_f2_pg_log;
#[path = "dispatch_cd_ops.rs"]
mod cd_ops;
#[path = "dispatch_d_ops.rs"]
mod d_ops;
pub(crate) use cd_ops::*;
pub(crate) use d_ops::*;

use core::ffi::{c_char, c_int, c_void};
use core::mem::offset_of;
use core::ptr;
use core::sync::atomic::Ordering;
use std::ffi::CString;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_f2_manifest::meta::meta_seal_buf;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;

use crate::c_host::{
    sift_host_alloc, sift_host_buffile_close, sift_host_buffile_create_temp,
    sift_host_buffile_read_exact, sift_host_buffile_seek, sift_host_buffile_write, sift_host_free,
    sift_host_hash_bytes, sift_host_hash_bytes_ext,
};
use crate::f2_fsm_manifest_ffi::core_io_ops::{sift_page_seal, sift_page_sum_ok};
use crate::f2_fsm_manifest_ffi::f2_rt_io_meta::{
    CSiftNewPageLog, blk_new_inner, newlog_end_inner, newlog_page_inner, sift_page_init_part,
    sift_xlog_catch_release, xlog_done_inner,
};
use crate::f2_fsm_manifest_ffi::mf_io::{CSiftManifestPublish, sift_manifest_publish_unlock};
use crate::f2_fsm_manifest_ffi::pg_io::{
    CSiftXlog, sift_f2_pg_buf_unlock_release, sift_f2_pg_col_meta_lock_try,
    sift_f2_pg_xlog_register_try, sift_f2_pg_xlog_start_try,
};
use crate::f2d_storage_ffi::abi_structs::CSiftF2Store;
use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_def_map_key;
use crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_exc_payload_in;
use crate::guard::host_try;
use crate::r3_core_ffi::memtrack::sift_mem_delete_release;
use crate::r3_f2_fm_ffi::col_delta_overlay::iter::sift_col_delta_find_row;
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_switch;
use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::{
    sift_r3_stage_flush_with_deletes, sift_stage_has_pending,
};
use crate::r3_f2as_ffi::store_schema_ops::{
    sift_r3_rs_num64_datum, sift_r3_rs_num64_exc_datum, sift_r3_rs_store_hydrate,
    sift_r3_rs_store_scopes,
};
use crate::table::common::INVALID_BLOCK_NUMBER;
use crate::table::f2::api_slot_vac::sift_f2_slot_getattr_single;
use crate::table::f2::slot_fetch::sift_rs_f2_slot_patch_datum;
use crate::table::pg_leaf::lock::xid_fxid_at;
use crate::table::pg_leaf::scan_prune::CSiftTblF2Parallel;
use crate::table::pg_leaf::{
    CSiftF2HostOps, CSiftF2PgIo, CSiftTblF2ExtraPrefix, lock_op, sift_f2_pg_c_op_try,
    sift_f2_pg_def_pth_op_try, sift_f2_pg_rel_info, sift_f2_pg_snap_info, sift_tbl_host_ops,
};

use crate::abi::consts::BUFFER_LOCK_EXCLUSIVE;
#[allow(unused_imports)]
use crate::abi::consts::GENERIC_XLOG_FULL_IMAGE;
const SIFT_PAGE_DATA_OFFSET: u16 = 24;
const SIFT_PAGE_SPECIAL: u16 = (BLCKSZ - 16) as u16;
const SIFT_PT_FSM_META: u16 = 39;
use crate::table::common::SIFT_ROCOMPAT_TABLE_VM;
const PROGRESS_VACUUM_PHASE_VACUUM_INDEX: c_int = 2;
const PROGRESS_VACUUM_PHASE_INDEX_CLEANUP: c_int = 4;

use crate::r3_core_ffi::crt::runtime::{
    sift_r3_host_current_subxid, sift_r3_host_has_own_xid, sift_r3_host_in_parallel_mode,
    sift_r3_host_snap_is_mvcc,
};
use crate::r3_core_ffi::crt::runtime_ext::{
    sift_r3_host_guc_work_mem, sift_r3_host_maint_is_autovacuum,
};

#[inline]
pub(super) unsafe fn sift_r3_pg_pred_nleaves(cols: *const c_void, pred: *const c_void) -> c_int {
    unsafe { crate::r3_f2as_ffi::pg_leaf_ext::sift_f2_pred_nleaves(cols.cast(), pred.cast()) }
}

use crate::f2_fsm_manifest_ffi::core_f2_wrap_mf::sift_mf_pg_page_expect_snap_try;
use crate::f2_storage::col_delta::pg_leaves::sift_cd_pg_delta_changes;

unsafe extern "C" {
    static sift_tbl_v2_ops: c_void;
    fn sift_f2_pg_off() -> *const usize;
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

pub(crate) mod pg_off {
    use super::sift_f2_pg_off;

    pub(crate) const SCAN_SHELL_SIZE: usize = 0;
    pub(crate) const SCAN_RS_FLAGS: usize = 1;
    pub(crate) const SCAN_RS_PARALLEL: usize = 2;
    pub(crate) const F2_SCAN_OPS: usize = 3;
    pub(crate) const F2_SCAN_RS: usize = 4;
    pub(crate) const SLOT_MCXT: usize = 5;
    pub(crate) const SLOT_TID: usize = 6;
    pub(crate) const SLOT_TABLE_OID: usize = 7;
    pub(crate) const SLOT_F2_RS: usize = 8;
    pub(crate) const ATT_TYPMOD: usize = 9;
    pub(crate) const ATT_BYVAL: usize = 10;
    pub(crate) const ATT_ALIGN: usize = 11;
    pub(crate) const ATT_IDENTITY: usize = 12;
    pub(crate) const ATT_GENERATED: usize = 13;
    pub(crate) const ATT_ISDROPPED: usize = 14;
    pub(crate) const ATT_COLLATION: usize = 15;
    pub(crate) const CLASS_HASTRIGGERS: usize = 16;
    pub(crate) const CLASS_REPLIDENT: usize = 17;
    pub(crate) const SNAP_SIZE: usize = 18;
    pub(crate) const SNAP_XACT_COMPL: usize = 19;
    pub(crate) const CLASS_RELKIND: usize = 20;
    pub(crate) const CLASS_RELPERSISTENCE: usize = 21;
    pub(crate) const ISCAN_ITUP: usize = 22;
    pub(crate) const ISCAN_ITUPDESC: usize = 23;
    pub(crate) const ISCAN_HITUP: usize = 24;
    pub(crate) const ISCAN_HITUPDESC: usize = 25;
    pub(crate) const ISCAN_HEAPTID: usize = 26;
    pub(crate) const ISCAN_RECHECK: usize = 27;
    pub(crate) const SC_AMOID: usize = 28;
    pub(crate) const SC_NAMESPACEOID: usize = 29;
    pub(crate) const SC_PROCOID: usize = 30;
    pub(crate) const SC_OPEROID: usize = 31;
    pub(crate) const SC_RELOID: usize = 32;
    pub(crate) const SC_INDEXRELID: usize = 33;

    #[inline]
    pub(crate) fn get(idx: usize) -> usize {
        // SAFETY: `sift_f2_pg_off` returns a static 34-element `size_t` array.
        unsafe { *sift_f2_pg_off().add(idx) }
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
    let lower = unsafe { *pg.add(12).cast::<u16>() };
    let upper = unsafe { *pg.add(14).cast::<u16>() };
    let special = unsafe { *pg.add(16).cast::<u16>() };
    let ptype = unsafe { *pg.add(usize::from(SIFT_PAGE_SPECIAL)).cast::<u16>() };
    special == SIFT_PAGE_SPECIAL
        && lower >= SIFT_PAGE_DATA_OFFSET
        && lower <= upper
        && upper <= special
        && (upper == special || ptype == SIFT_PT_FSM_META)
}

#[inline]
unsafe fn page_opaque(pg: *const u8) -> (u16, u16, u32, u64) {
    let op = unsafe { pg.add(usize::from(SIFT_PAGE_SPECIAL)) };
    unsafe {
        (
            *op.cast::<u16>(),
            *op.add(2).cast::<u16>(),
            *op.add(4).cast::<u32>(),
            *op.add(8).cast::<u64>(),
        )
    }
}

#[inline]
unsafe fn page_lsn(pg: *const u8) -> u64 {
    let hi = unsafe { *pg.cast::<u32>() };
    let lo = unsafe { *pg.add(4).cast::<u32>() };
    (u64::from(hi) << 32) | u64::from(lo)
}

pub(crate) fn col_meta_update_raw<F>(rel: *mut c_void, mut f: F) -> Result<(), SiftError>
where
    F: FnMut(&mut SiftColMetaPageData) -> bool,
{
    let mut buf = 0i32;
    let mut page = ptr::null_mut();
    host_try(|eb| unsafe {
        sift_f2_pg_col_meta_lock_try(rel, BUFFER_LOCK_EXCLUSIVE, &mut buf, &mut page, eb)
    })?;
    let mut cur = unsafe {
        ptr::read(
            page.add(usize::from(SIFT_PAGE_DATA_OFFSET))
                .cast::<SiftColMetaPageData>(),
        )
    };
    if !f(&mut cur) {
        unsafe { sift_f2_pg_buf_unlock_release(buf) };
        return Ok(());
    }
    let mut x = CSiftXlog::default();
    let r = (|| -> Result<(), SiftError> {
        host_try(|eb| unsafe { sift_f2_pg_xlog_start_try(rel, &mut x, eb) })?;
        let mut p0 = ptr::null_mut();
        host_try(|eb| unsafe { sift_f2_pg_xlog_register_try(&mut x, buf, 0, &mut p0, eb) })?;
        let m = unsafe {
            &mut *p0
                .add(usize::from(SIFT_PAGE_DATA_OFFSET))
                .cast::<SiftColMetaPageData>()
        };
        *m = cur;
        let sz = m.common.struct_size as usize;
        unsafe { meta_seal_buf(&mut *p0.cast::<[u8; BLCKSZ]>(), sz) };
        xlog_done_inner(&mut x)
    })();
    if r.is_err() && x.n == 0 {
        unsafe { sift_f2_pg_buf_unlock_release(buf) };
    }
    r
}

pub(crate) fn vm_store_meta_inner(
    rel: *mut c_void,
    en: bool,
    cnt: bool,
    av: u32,
    af: u32,
    tot: u64,
    sf: u32,
    cf: u32,
    chk: extern "C" fn(u64, u64, u32, u32, u32, u64, bool, bool, u32, u32, u64, u32, u32) -> bool,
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
    rel: *mut c_void,
    exhausted: bool,
    err: Option<SiftError>,
}

unsafe extern "C" fn dml_vb_chunk_cb(arg: *mut c_void, want: u64, got: *mut u64) -> u64 {
    let c = unsafe { &mut *arg.cast::<VbChunkCtx>() };
    let mut first = 0u64;
    let mut take = 0u64;
    let res = col_meta_update_raw(c.rel, |m| {
        first = m.next_vblock;
        let lim = u64::from(INVALID_BLOCK_NUMBER);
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
        unsafe { *got = 0 };
        return 0;
    }
    unsafe { *got = take };
    first
}

#[inline]
unsafe fn bms_is_member_raw(p: *const c_void, x: c_int) -> bool {
    if p.is_null() || x < 0 {
        return false;
    }
    let wn = (x >> 6) as usize;
    let nw = unsafe { *p.cast::<u8>().add(4).cast::<c_int>() };
    if wn >= nw.max(0) as usize {
        return false;
    }
    let w = unsafe { *p.cast::<u8>().add(8).cast::<u64>().add(wn) };
    (w & (1u64 << (x & 63))) != 0
}

#[inline]
unsafe fn varlena_size_any(p: *const u8) -> u32 {
    let b0 = unsafe { *p };
    if (b0 & 1) != 0 {
        u32::from((b0 >> 1) & 0x7F)
    } else {
        unsafe { *p.cast::<u32>() >> 2 }
    }
}

pub(crate) fn c_op_dispatch(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    match op {
        1 | 2 => {
            io.u0 = new_table_compat();
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(op, io, eb) })
        }
        5 => {
            let mut flags = 0u8;
            unsafe {
                sift_f2_pg_rel_info(
                    io.p0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut flags,
                );
            }
            let mut sub = CSiftF2PgIo {
                p0: io.p0,
                cp0: io.cp0,
                a: 0,
                ..Default::default()
            };
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(5, &mut sub, eb) })?;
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
                    host_try(|eb| unsafe { sift_f2_pg_c_op_try(5, &mut fio, eb) })?;
                }
                Ok(())
            })();
            let _ = host_try(|eb| unsafe {
                sift_f2_pg_c_op_try(
                    5,
                    &mut CSiftF2PgIo {
                        p0: io.p0,
                        p1: dst,
                        a: 99,
                        ..Default::default()
                    },
                    eb,
                )
            });
            let _ = flags;
            res
        }
        7 => {
            io.b0 = (io.a.wrapping_sub(io.b) as i32) < 0;
            Ok(())
        }
        15 => {
            let xcnt = io.a as usize;
            let mut eb = SiftErrBuf::zeroed();
            let snap_sz = pg_off::get(pg_off::SNAP_SIZE);
            let raw = unsafe {
                sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    snap_sz + xcnt * 4,
                    8,
                    true,
                    &mut eb,
                )
            };
            if raw.is_null() {
                return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            let p = raw.cast::<u8>();
            let xip = unsafe { p.add(snap_sz).cast::<u32>() };
            unsafe {
                *p.cast::<u32>() = 0; // SNAPSHOT_MVCC
                *p.add(4).cast::<u32>() = io.b;
                *p.add(8).cast::<u32>() = sift_r3_host_read_next_fxid() as u32;
                *p.add(16).cast::<*mut u32>() = xip;
                if xcnt > 0 {
                    ptr::copy_nonoverlapping(io.cp0.cast::<u32>(), xip, xcnt);
                }
                *p.add(24).cast::<u32>() = io.a;
                *p.add(46).cast::<bool>() = true;
                *p.add(48).cast::<u32>() = io.c;
            }
            io.p2 = raw;
            host_try(|eb2| unsafe { sift_f2_pg_c_op_try(15, io, eb2) })
        }
        17 => {
            let mut sl = CSiftF2PgIo {
                p0: io.p0,
                ..Default::default()
            };
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(10, &mut sl, eb) })?;
            io.p4 = sl.p1;
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(17, io, eb) })
        }
        18 => {
            let sl = io.p3;
            host_try(|eb| unsafe {
                sift_f2_pg_c_op_try(
                    11,
                    &mut CSiftF2PgIo {
                        p1: sl,
                        ..Default::default()
                    },
                    eb,
                )
            })?;
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(18, io, eb) })
        }
        23 if io.a == 1 => {
            let blk = (io.u0 >> 16) as u32;
            io.u1 = (u64::from(blk) << 16) | (io.u0 & 0xFFFF);
            Ok(())
        }
        24 => {
            let mut bf: *mut HostBufFile = ptr::null_mut();
            host_try(|eb| unsafe { sift_host_buffile_create_temp(false, &mut bf, eb) })?;
            io.p1 = bf.cast();
            Ok(())
        }
        25 => {
            unsafe { sift_host_buffile_close(io.p1.cast()) };
            Ok(())
        }
        26 => {
            host_try(|eb| unsafe { sift_host_buffile_seek(io.p1.cast(), 0, io.u0 as i64, 0, eb) })?;
            if io.b0 {
                host_try(|eb| unsafe {
                    sift_host_buffile_write(io.p1.cast(), io.cp0.cast(), io.u1 as usize, eb)
                })
            } else {
                host_try(|eb| unsafe {
                    sift_host_buffile_read_exact(io.p1.cast(), io.p2.cast(), io.u1 as usize, eb)
                })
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
            io.a = unsafe { sift_host_hash_bytes(io.cp0.cast(), io.u0 as usize) };
            Ok(())
        }
        33 => {
            let oids = rel_index_oids(io.p0)?;
            let st = unsafe { &mut *io.p1.cast::<CSiftF2Store>() };
            let x = unsafe { &mut *crate::table::pg_leaf::tbl_extra(io.p1) };
            let old = unsafe { sift_r3_mcxt_switch(st.cx.cast()) };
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
                    host_try(|eb| unsafe { sift_f2_pg_c_op_try(33, &mut iio, eb) })?;
                    hb = iio.p2;
                }
                x.hot_blocking_attrs = hb;
                host_try(|eb| unsafe {
                    sift_f2_pg_c_op_try(
                        33,
                        &mut CSiftF2PgIo {
                            p0: io.p0,
                            p1: io.p1,
                            a: 2,
                            ..Default::default()
                        },
                        eb,
                    )
                })?;
                x.protected_attrs = unsafe {
                    crate::table::pg_leaf::cd_exec::sift_col_delta_protected_attrs(io.p0, io.p1)
                };
                Ok(())
            })();
            unsafe { sift_r3_mcxt_switch(old) };
            res
        }
        36 => {
            if io.b0 {
                io.u0 = 0;
                io.b1 = true;
                return Ok(());
            }
            let old = unsafe { sift_r3_mcxt_switch(io.p1) };
            let mut raw = 0u64;
            let mut isn = true;
            let res = host_try(|eb| unsafe {
                sift_f2_pg_def_pth_op_try(
                    3,
                    io.p0,
                    io.cp0.cast_mut(),
                    io.p1,
                    io.a as c_int,
                    1,
                    io.p2,
                    ptr::null_mut(),
                    &mut raw,
                    &mut isn,
                    eb,
                )
            });
            unsafe { sift_r3_mcxt_switch(old) };
            res?;
            io.u0 = raw;
            io.b1 = isn;
            Ok(())
        }
        40 => {
            let mut any = false;
            for oid in rel_index_oids(io.p0)? {
                let mut dio = CSiftF2PgIo {
                    p0: io.p0,
                    a: 3,
                    b: oid,
                    ..Default::default()
                };
                host_try(|eb| unsafe { sift_f2_pg_c_op_try(33, &mut dio, eb) })?;
                any |= dio.b0;
            }
            if any {
                host_try(|eb| unsafe {
                    sift_f2_pg_c_op_try(
                        33,
                        &mut CSiftF2PgIo {
                            a: 4,
                            ..Default::default()
                        },
                        eb,
                    )
                })?;
            }
            Ok(())
        }
        42 if io.a == 0 => host_try(|eb| unsafe { sift_r3_rs_store_scopes(io.p0, io.p1, eb) }),
        42 if io.a != 1 => host_try(|eb| unsafe { sift_r3_rs_store_hydrate(io.p0, io.p1, eb) }),
        43 if io.a != 0 => {
            unsafe {
                if let Some(cb) = crate::table::common::cast_fn_ptr(io.cp1) {
                    sift_granule_visit_wide(
                        io.cp0.cast(),
                        0,
                        io.b as c_int,
                        ptr::null(),
                        0,
                        io.c as c_int,
                        cb,
                        io.p2,
                    );
                }
            }
            Ok(())
        }
        44 => {
            io.b0 = unsafe { sift_f2_def_map_key(io.cp0) };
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
            unsafe {
                sift_f2_pg_snap_info(
                    sio.p3,
                    &mut ty,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
            }
            io.a = ty as u32;
            io.b0 = !sio.p4.is_null();
            Ok(())
        }
        _ => host_try(|eb| unsafe { sift_f2_pg_c_op_try(op, io, eb) }),
    }
}

#[inline]
unsafe fn slot_unpack_tid(slot: *mut c_void, pk: u64) {
    let blk = (pk >> 16) as u32;
    let dst = unsafe {
        slot.cast::<u8>()
            .add(pg_off::get(pg_off::SLOT_TID))
            .cast::<u16>()
    };
    unsafe {
        *dst = (blk >> 16) as u16;
        *dst.add(1) = blk as u16;
        *dst.add(2) = pk as u16;
    }
}

fn rel_index_oids(rel: *mut c_void) -> Result<Vec<u32>, SiftError> {
    let mut oids = vec![0u32; 64];
    loop {
        let mut lio = CSiftF2PgIo {
            p0: rel,
            p1: oids.as_mut_ptr().cast(),
            a: 0,
            b: oids.len() as u32,
            ..Default::default()
        };
        host_try(|eb| unsafe { sift_f2_pg_c_op_try(33, &mut lio, eb) })?;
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
    host_try(|eb| unsafe { sift_f2_pg_c_op_try(203, &mut a_io, eb) })?;
    Ok(a_io.p1)
}

#[inline]
pub(crate) unsafe fn snap_info_raw(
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
            *ty = *p.cast::<c_int>();
        }
        for (dst, off) in [(xmin, 4usize), (xmax, 8), (cid, 48), (tok, 52)] {
            if !dst.is_null() {
                *dst = *p.add(off).cast::<u32>();
            }
        }
    }
}

#[inline]
pub(crate) unsafe fn snap_set_dirty_raw(s: *mut c_void, xmin: u32, xmax: u32, tok: u32) {
    let p = s.cast::<u8>();
    unsafe {
        *p.add(4).cast::<u32>() = xmin;
        *p.add(8).cast::<u32>() = xmax;
        *p.add(52).cast::<u32>() = tok;
    }
}

#[inline]
pub(crate) unsafe fn slot_pack_tid(slot: *const c_void) -> u64 {
    let src = unsafe {
        slot.cast::<u8>()
            .add(pg_off::get(pg_off::SLOT_TID))
            .cast::<u16>()
    };
    let (hi, lo, pos) = unsafe { (*src, *src.add(1), *src.add(2)) };
    let blk = (u32::from(hi) << 16) | u32::from(lo);
    (u64::from(blk) << 16) | u64::from(pos)
}

#[inline]
unsafe fn bms_is_empty_raw(p: *const c_void) -> bool {
    if p.is_null() {
        return true;
    }
    let nw = unsafe { *p.cast::<u8>().add(4).cast::<c_int>() };
    let words = unsafe { p.cast::<u8>().add(8).cast::<u64>() };
    for i in 0..nw.max(0) as usize {
        if unsafe { *words.add(i) } != 0 {
            return false;
        }
    }
    true
}

#[inline]
unsafe fn bms_next_member_raw(p: *const c_void, prev: c_int) -> c_int {
    if p.is_null() {
        return -2;
    }
    let nw = unsafe { *p.cast::<u8>().add(4).cast::<c_int>() };
    let words = unsafe { p.cast::<u8>().add(8).cast::<u64>() };
    let next = if prev < -1 { 0 } else { prev + 1 };
    let mut wn = (next >> 6) as usize;
    let bn = (next & 63) as u32;
    if wn >= nw.max(0) as usize {
        return -2;
    }
    let mut w = unsafe { *words.add(wn) } & (!0u64 << bn);
    loop {
        if w != 0 {
            return ((wn as c_int) << 6) + (w.trailing_zeros() as c_int);
        }
        wn += 1;
        if wn >= nw.max(0) as usize {
            return -2;
        }
        w = unsafe { *words.add(wn) };
    }
}
