//! Direct Rust replacement for `src/host_pg/table_f2_aux_pg.c`.

#[path = "aux_paths.rs"]
mod paths;
pub(crate) use paths::*;

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use std::ffi::CString;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_UNKEYED};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2_fsm_manifest_ffi::f2_rt_inspect::sift_f2_inspect_partitions;
use crate::f2_fsm_manifest_ffi::pg_io::{
    sift_f2_pg_blk_read_try, sift_f2_pg_buf_page, sift_f2_pg_buf_unlock_release,
    sift_f2_pg_page_expect_try,
};
use crate::f2_storage::store::types::CSiftCell;
use crate::f2_storage::store::{sift_f2_rel_invalidate, store_open_impl};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2Store, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_cache_ffi::{CSiftPlanSnapshot, sift_plan_cache_get};
use crate::f2d_storage_ffi::f2_defaults_ffi::{
    CDefaultVal as CSiftDefaultVal, CSchemaDefaults as CSiftSchemaDefaults, sift_defaults_add,
    sift_defaults_add_dropped, sift_defaults_check, sift_defaults_decode, sift_defaults_encode,
    sift_defaults_free, sift_defaults_new, sift_defaults_status_text,
};
use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_def_top_key;
use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::{sift_f2_def_hint, sift_f2_def_kind};
use crate::ffi_guard;
use crate::flip7_core_root::col_jsonb::{sift_col_shred_leaf, sift_col_shred_nleaves};
use crate::flip7_core_root::extent::sift_ext_vec_add;
use crate::guard::host_try;
use crate::r3_aex_ffi::sift_host_mcxt_register_cb;
use crate::r3_col_ffi::compress::{sift_colz_available, sift_colz_decompress};
use crate::r3_core_ffi::sift_r3_host_rel_name;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_section;
use crate::r3_f2_gp_ffi::f2_part_ffi::sift_r3_part_open_desc;
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::stage_flush::sift_r3_stage_note_uncommitted_layout;
use crate::r3_f2_pc_ffi::pg_mcxt_delete;
use crate::r3_f2as_ffi::store_schema_ops::{sift_r3_rs_num64_datum, sift_r3_rs_num64_exc_datum};
use crate::r3_tbl2_ffi::cd_dir_cov::CSiftExtent;
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, c_op, cd_op, d_op, sift_f2_pg_def_pth_op_try, sift_f2_pg_gc_op_try,
    sift_f2_pg_module_version, sift_f2_pg_rel_info, sift_f2_pg_upg_op_try, sift_f2_pg_vm_op_try,
    tbl_extra,
};
use crate::r3_tbl2_ffi::tbl_ddl::{sift_rs_tbl_f2_build_col_map, sift_rs_tbl_f2_flush_all_slabs};
use crate::r3_tbl2_ffi::tbl_defaults_paths::{CR3PathDefMeta, sift_rs_tbl_f2_paths_distinct};
use crate::r3_tbl2_ffi::tbl_ops_upgrade::{CR3MetaPeek, CR3RowState};
use crate::r3_tbl2_ffi::tbl_row_orch::read_row_state_inner;
use crate::r3_tbl2_ffi::tbl_vac_dml_scan::{
    sift_rs_f2_path_ready_drop, sift_rs_f2_path_ready_has, sift_rs_f2_path_ready_put,
};
use crate::r3_tbl2_ffi::{
    INVALID_BLOCK_NUMBER, R3_ERR_FEATURE_NOT_SUPPORTED, cstr_str, raise_pg_err,
};

const SIFT_DEFAULTS_OK: c_int = 0;
const SIFT_DEFAULT_INT: u8 = 1;
const SIFT_DEFAULT_F8: u8 = 2;
const SIFT_DEFAULT_STR: u8 = 3;
const SEC_SCHEMA_DEFAULTS: u16 = 0x0305;
const SIFT_PT_DATA: u8 = 4;
const SIFT_PAGE_HDR_SIZE: usize = 24;
const BUFFER_LOCK_SHARE: c_int = 1;

#[repr(C)]
struct CSiftF2ColMap {
    cur_ncols: u16,
    has_missing: bool,
    _pad: u8,
    phys_ncols: c_int,
    leaf_of_phys: *mut i16,
    phys_col: *mut i16,
    mode: *mut c_int,
    old_scale: *mut u8,
    phys_kind: *mut u8,
    missing_val: *mut usize,
    missing_null: *mut bool,
    missing_cell: *mut CSiftCell,
}

#[repr(C)]
struct CSiftColRemap {
    ncols: c_int,
    _pad0: u32,
    phys: *const i16,
    missing: *const CSiftCell,
    num64_scale: *const i16,
    incomplete: bool,
    _pad1: [u8; 7],
}

#[inline]
pub(crate) unsafe fn scan_rel(sc: *mut c_void) -> *mut c_void {
    unsafe { *sc.cast::<*mut c_void>() }
}

unsafe extern "C" fn ops_unkeyed_cb(
    _rel: *mut c_void,
    _e: *const CSiftPartitionEntry,
    _t: *const CSiftPartTailView,
    p: *const CSiftPartDesc,
    n: c_int,
    arg: *mut c_void,
) -> bool {
    let u = unsafe { &mut *arg.cast::<bool>() };
    for i in 0..n.max(0) as usize {
        if (u32::from(unsafe { (*p.add(i)).flags }) & SIFT_PART_FLAG_UNKEYED) != 0 {
            *u = true;
            break;
        }
    }
    !*u
}

pub(crate) unsafe fn ops_store_open_try(
    rel: *mut c_void,
    nk: *mut c_int,
    hp: *mut bool,
    so: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = store_open_impl(rel)?;
        let sr = unsafe { &*s };
        unsafe {
            *nk = sr.nkey;
            *hp = !sr.paths.is_null();
            *so = s.cast();
        }
        Ok(())
    })
}

pub(crate) unsafe fn ops_has_unkeyed_part_try(
    rel: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut u = false;
        let _ = unsafe {
            sift_f2_inspect_partitions(
                rel,
                true,
                Some(core::ptr::read(
                    ptr::from_ref(&(ops_unkeyed_cb as *const c_void)).cast(),
                )),
                ptr::from_mut(&mut u).cast(),
            )
        };
        unsafe { *out = u };
        Ok(())
    })
}

pub(crate) unsafe fn ops_row_state_read_try(
    rel: *mut c_void,
    tid: u64,
    o: *mut CR3RowState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rs = unsafe { read_row_state_inner(rel, tid)? };
        unsafe {
            *o = CR3RowState {
                found: rs.found,
                xmin: rs.xmin,
                cmin: rs.cmin,
                xmax: rs.xmax,
                cmax: rs.cmax,
            };
        }
        Ok(())
    })
}

pub(crate) unsafe fn ops_key_leaf_info(
    st: *const c_void,
    att: c_int,
    first: *mut c_int,
    ncols: *mut c_int,
) -> bool {
    let s = unsafe { &*st.cast::<CSiftF2Store>() };
    if att < 1 || att > s.natts || s.path_first.is_null() {
        return false;
    }
    unsafe {
        *first = *s.path_first.add(att as usize);
        *ncols = s.ncols;
    }
    true
}

pub(crate) unsafe fn ops_leaf_top_key(
    st: *const c_void,
    leaf: c_int,
    att: *mut c_int,
    k: *mut *const c_char,
    kl: *mut c_int,
) -> bool {
    let s = unsafe { &*st.cast::<CSiftF2Store>() };
    unsafe {
        *att = c_int::from(*s.leaf_attno.add(leaf as usize));
        sift_f2_def_top_key(s.path_def.add(leaf as usize).cast(), k, kl)
    }
}

/* ---- Upgrade host hooks ---- */

pub(crate) unsafe fn upg_open_try(
    relid: u32,
    ro: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2_pg_upg_op_try(
            1,
            relid,
            ptr::null_mut(),
            ptr::null(),
            ro.cast(),
            ptr::null_mut(),
            err,
        )
    }
}

pub(crate) unsafe fn upg_module_version() -> *const c_char {
    unsafe { sift_f2_pg_module_version() }
}

pub(crate) unsafe fn upg_peek_try(
    rel: *mut c_void,
    out: *mut CR3MetaPeek,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut packed = 0u64;
        host_try(|eb| unsafe {
            sift_f2_pg_upg_op_try(2, 0, rel, ptr::null(), ptr::null_mut(), &mut packed, eb)
        })?;
        unsafe {
            *out = CR3MetaPeek {
                status: (packed >> 32) as c_int,
                major: packed as u16,
            };
        }
        Ok(())
    })
}

pub(crate) unsafe fn upg_resolve_major_try(
    rel: *mut c_void,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut maj = 0u64;
        host_try(|eb| unsafe {
            sift_f2_pg_upg_op_try(3, 0, rel, ptr::null(), ptr::null_mut(), &mut maj, eb)
        })?;
        unsafe { *out = maj as u16 };
        Ok(())
    })
}

pub(crate) unsafe fn upg_corrupt_try(
    rel: *mut c_void,
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        cd_op(
            2,
            &mut CSiftF2PgIo {
                p0: rel,
                a: 6,
                b: 0,
                cp0: msg.cast(),
                ..Default::default()
            },
        )
    })
}

fn fmt_size_pretty(bytes: u64) -> String {
    let limit = 10 * 1024u64;
    if bytes < limit {
        return format!("{bytes} bytes");
    }
    let kb = (bytes + 512) / 1024;
    if kb < limit {
        return format!("{kb} kB");
    }
    let mb = (kb + 512) / 1024;
    if mb < limit {
        return format!("{mb} MB");
    }
    let gb = (mb + 512) / 1024;
    if gb < limit {
        return format!("{gb} GB");
    }
    format!("{} TB", (gb + 512) / 1024)
}

use crate::r3_core_ffi::crt::runtime_ext::sift_r3_host_pstrdup_in_cur;

unsafe extern "C" {
    fn sift_tbl_f2_pg_log(elevel: c_int, msg: *const c_char);
    fn sift_r3_host_now_us() -> i64;
}

pub(crate) unsafe fn upg_left_as_is_try(
    rel: *mut c_void,
    why: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
        let w = unsafe { cstr_str(why) };
        if let Ok(msg) = CString::new(format!("sift_table \"{rname}\" {w}")) {
            unsafe { sift_tbl_f2_pg_log(18, msg.as_ptr()) };
        }
        c_op(
            35,
            &mut CSiftF2PgIo {
                p1: rel,
                b0: true,
                ..Default::default()
            },
        )
    })
}

pub(crate) unsafe fn upg_execute_try(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        let mut oid = 0u32;
        unsafe {
            sift_f2_pg_rel_info(
                rel,
                ptr::null_mut(),
                &mut oid,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        let name = unsafe { cstr_str(sift_r3_host_rel_name(rel)) }.to_owned();
        let mut sz0 = CSiftF2PgIo {
            p0: rel,
            ..Default::default()
        };
        c_op(6, &mut sz0)?;
        let before = u64::from(sz0.a) * 8192;
        let oldest = crate::r3_tbl2_ffi::pg_leaf::vm_oldest_xid(rel)?;
        let t0 = unsafe { sift_r3_host_now_us() };
        let mut rows_bits = oldest;
        host_try(|eb| unsafe {
            sift_f2_pg_upg_op_try(
                7,
                oid,
                rel,
                ptr::null(),
                ptr::null_mut(),
                &mut rows_bits,
                eb,
            )
        })?;
        let rows = f64::from_bits(rows_bits);
        let mut ro = CSiftF2PgIo {
            a: oid,
            ..Default::default()
        };
        c_op(34, &mut ro)?;
        let mut sz1 = CSiftF2PgIo {
            p0: ro.p1,
            ..Default::default()
        };
        c_op(6, &mut sz1)?;
        let _ = c_op(
            35,
            &mut CSiftF2PgIo {
                p1: ro.p1,
                ..Default::default()
            },
        );
        let after = u64::from(sz1.a) * 8192;
        let ms = (unsafe { sift_r3_host_now_us() } - t0) as f64 / 1000.0;
        if let Ok(msg) = CString::new(format!(
            "sift_table \"{name}\" upgraded to Format 2.0 ({} rows, {} -> {}, {ms:.1} ms)",
            rows as i64,
            fmt_size_pretty(before),
            fmt_size_pretty(after)
        )) {
            unsafe { sift_tbl_f2_pg_log(18, msg.as_ptr()) };
        }
        Ok(())
    })
}

pub(crate) unsafe fn aux_damage_other_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        cd_op(
            2,
            &mut CSiftF2PgIo {
                a: 6,
                b: 1,
                cp0: msg.cast(),
                ..Default::default()
            },
        )
    })
}

/* ---- Defaults & Paths host hooks ---- */

fn rel_natts(rel: *mut c_void) -> Result<c_int, SiftError> {
    let mut n = 0u64;
    host_try(|eb| unsafe {
        sift_f2_pg_def_pth_op_try(
            1,
            rel,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut n,
            ptr::null_mut(),
            eb,
        )
    })?;
    Ok(n as c_int)
}

pub(crate) unsafe fn def_natts(rel: *mut c_void) -> c_int {
    rel_natts(rel).unwrap_or(0)
}

fn leaf_is_path(s: &CSiftF2Store, leaf: c_int) -> bool {
    !s.path_def.is_null() && !unsafe { (*s.path_def.add(leaf as usize)).path }.is_null()
}

fn plain_varlena(s: *const u8, len: u32) -> bool {
    if s.is_null() || len < 1 {
        return false;
    }
    let b0 = unsafe { *s };
    if (b0 & 0x01) != 0 {
        if b0 == 0x01 {
            return false;
        }
        return ((b0 >> 1) as u32) == len;
    }
    if len < 4 {
        return false;
    }
    let hdr = unsafe { *s.cast::<u32>() };
    if (hdr & 0x03) == 0x02 {
        return false;
    }
    (hdr >> 2) == len
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn def_attach_scan_try(
    rel: *mut c_void,
    store_p: *mut c_void,
    bad_att: *mut c_int,
    bad_st: *mut c_int,
    bad_txt: *mut *const c_char,
    enc_fail: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let store = unsafe { &mut *store_p.cast::<CSiftF2Store>() };
        let old = unsafe { sift_r3_mcxt_switch(store.cx.cast()) };
        let mut tmp: *mut c_void = ptr::null_mut();
        let res = (|| -> Result<(), SiftError> {
            tmp = crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt(store.cx.cast(), c"sift table defaults")?;
            let natts = rel_natts(rel)?;
            let d = unsafe { sift_defaults_new() };
            unsafe {
                *bad_att = 0;
                *bad_st = SIFT_DEFAULTS_OK;
                *bad_txt = ptr::null();
                *enc_fail = false;
            }
            for a in 1..=natts {
                let (f, _) = crate::r3_tbl2_ffi::pg_leaf::def_att_info(rel, a)?;
                let mut ds = SIFT_DEFAULTS_OK;
                if (f & 1) != 0 {
                    ds = unsafe { sift_defaults_add_dropped(d, a as i16) };
                } else if (f & 2) != 0 && (f & 4) != 0 {
                    let k = (f >> 8) as u32;
                    let mut dv: CSiftDefaultVal = unsafe { zeroed() };
                    dv.attnum = a as i16;
                    dv.kind = if k == SIFT_CELL_INT {
                        SIFT_DEFAULT_INT
                    } else if k == SIFT_CELL_F8 {
                        SIFT_DEFAULT_F8
                    } else {
                        SIFT_DEFAULT_STR
                    };
                    let mut cell: CSiftCell = unsafe { zeroed() };
                    let mut isnull = false;
                    host_try(|eb| unsafe {
                        sift_f2_pg_def_pth_op_try(
                            3,
                            rel,
                            store_p,
                            tmp,
                            a,
                            0,
                            ptr::from_mut(&mut cell).cast(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            &mut isnull,
                            eb,
                        )
                    })?;
                    dv.isnull = isnull;
                    if !isnull {
                        if cell.tag != 0 {
                            dv.kind = SIFT_DEFAULT_STR;
                            dv.s = cell.xp.cast();
                            dv.slen = cell.xplen;
                        } else {
                            dv.i = cell.i;
                            dv.f = cell.f;
                            dv.s = cell.s.cast();
                            dv.slen = cell.slen;
                        }
                    }
                    ds = unsafe { sift_defaults_add(d, &dv) };
                }
                if ds != SIFT_DEFAULTS_OK {
                    unsafe {
                        *bad_att = a;
                        *bad_st = ds;
                        *bad_txt = sift_defaults_status_text(ds);
                    }
                    break;
                }
            }
            if !tmp.is_null() {
                unsafe { pg_mcxt_delete(tmp) };
                tmp = ptr::null_mut();
            }
            let dr = unsafe { &*d };
            if unsafe { *bad_st } == SIFT_DEFAULTS_OK && (dr.n > 0 || dr.ndropped > 0) {
                let mut bytes: *mut u8 = ptr::null_mut();
                let mut len = 0u64;
                if unsafe { sift_defaults_encode(d, &mut bytes, &mut len) } != SIFT_DEFAULTS_OK {
                    unsafe {
                        *enc_fail = true;
                        sift_defaults_free(d);
                    }
                } else {
                    unsafe {
                        (*tbl_extra(store_p)).defaults = d.cast();
                        store.spec.defaults = bytes.cast();
                        store.spec.defaults_len = len;
                        store.spec.defaults_stamp = dr.stamp;
                    }
                }
            } else {
                unsafe { sift_defaults_free(d) };
            }
            Ok(())
        })();
        if !tmp.is_null() {
            unsafe { pg_mcxt_delete(tmp) };
        }
        unsafe { sift_r3_mcxt_switch(old) };
        res
    })
}

pub(crate) unsafe fn def_build_col_remap_try(
    store_p: *const c_void,
    rel: *mut c_void,
    part: *const c_void,
    cx: *mut c_void,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut m_raw: *mut c_void = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_rs_tbl_f2_build_col_map(store_p, rel, part, cx, &mut m_raw, eb)
        })?;
        if m_raw.is_null() {
            unsafe { *out = ptr::null() };
            return Ok(());
        }
        let store = unsafe { &*store_p.cast::<CSiftF2Store>() };
        let m = unsafe { &*m_raw.cast::<CSiftF2ColMap>() };
        let mut slen = 0u64;
        let mut bytes: *mut c_void = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_r3_part_read_section(rel, part, SEC_SCHEMA_DEFAULTS, &mut slen, &mut bytes, eb)
        })?;
        if !bytes.is_null() {
            let mut pd: *mut CSiftSchemaDefaults = ptr::null_mut();
            let ds = unsafe { sift_defaults_decode(bytes.cast(), slen, &mut pd) };
            unsafe { sift_host_free(bytes) };
            if ds != SIFT_DEFAULTS_OK {
                let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
                let dtxt = unsafe { cstr_str(sift_defaults_status_text(ds)) };
                let msg = CString::new(format!(
                    "the defaults of a part of sift_table \"{rname}\" are damaged: {dtxt}"
                ))
                .unwrap_or_default();
                host_try(|eb| unsafe { aux_damage_other_try(msg.as_ptr(), eb) })?;
            }
            let pdr = unsafe { &mut *pd };
            for i in 0..pdr.n.max(0) as usize {
                let e = unsafe { &mut *pdr.e.add(i) };
                let lf = if c_int::from(e.attnum) <= store.natts {
                    unsafe { *store.att_first.add(e.attnum as usize) }
                } else {
                    -1
                };
                if e.isnull
                    || lf < 0
                    || unsafe { *m.phys_col.add(lf as usize) } < 0
                    || unsafe { *m.phys_kind.add(lf as usize) } != SIFT_CELL_INT as u8
                    || unsafe { *store.kinds.add(lf as usize) } != SIFT_CELL_STR as i32
                    || (e.kind != SIFT_DEFAULT_INT
                        && (e.kind != SIFT_DEFAULT_STR || !plain_varlena(e.s, e.slen)))
                {
                    continue;
                }
                let mut cell: CSiftCell = unsafe { zeroed() };
                let mut num_d = 0u64;
                if e.kind == SIFT_DEFAULT_INT {
                    let sc = unsafe { *m.old_scale.add(lf as usize) };
                    host_try(|eb| unsafe { sift_r3_rs_num64_datum(e.i, sc, &mut num_d, eb) })?;
                } else {
                    let cur_cx = unsafe { sift_r3_mcxt_current() };
                    host_try(|eb| unsafe {
                        sift_r3_rs_num64_exc_datum(e.s.cast(), e.slen, cur_cx, &mut num_d, eb)
                    })?;
                }
                let num_ptr = num_d as usize as *mut c_void;
                d_op(
                    10,
                    &mut CSiftF2PgIo {
                        p0: rel,
                        cp0: store_p,
                        a: c_int::from(e.attnum) as u32,
                        u0: num_d,
                        p2: ptr::from_mut(&mut cell).cast(),
                        ..Default::default()
                    },
                )?;
                if !e.s.is_null() {
                    unsafe { sift_host_free(e.s.cast_mut().cast()) };
                }
                let mut eb = SiftErrBuf::zeroed();
                let cur_cx = unsafe { sift_r3_mcxt_current() };
                let cp = unsafe {
                    sift_host_alloc(
                        cur_cx.cast(),
                        ptr::null_mut(),
                        (cell.slen as usize).max(1),
                        8,
                        false,
                        &mut eb,
                    )
                };
                if cp.is_null() {
                    return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
                }
                if cell.slen > 0 {
                    unsafe {
                        ptr::copy_nonoverlapping(cell.s.cast::<u8>(), cp.cast(), cell.slen as usize)
                    };
                }
                *e = CSiftDefaultVal {
                    attnum: e.attnum,
                    kind: SIFT_DEFAULT_STR,
                    isnull: false,
                    _pad0: 0,
                    i: 0,
                    f: 0.0,
                    s: cp.cast(),
                    slen: cell.slen,
                    _pad1: 0,
                };
                if cell.s.cast::<c_void>() != num_ptr && !cell.s.is_null() {
                    unsafe { sift_host_free(cell.s.cast_mut().cast()) };
                }
                if !num_ptr.is_null() {
                    unsafe { sift_host_free(num_ptr) };
                }
            }
            let none: CSiftSchemaDefaults = unsafe { zeroed() };
            let cat = unsafe { (*tbl_extra(store_p)).defaults.cast::<CSiftSchemaDefaults>() };
            let mut bad: i16 = 0;
            let chk = unsafe {
                sift_defaults_check(pd, if cat.is_null() { &none } else { cat }, &mut bad)
            };
            unsafe { sift_defaults_free(pd) };
            if chk != SIFT_DEFAULTS_OK {
                let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
                let msg = CString::new(format!(
                    "column {bad} of sift_table \"{rname}\" has another fast default or another dropped state than a part was written under"
                ))
                .unwrap_or_default();
                host_try(|eb| unsafe { aux_damage_other_try(msg.as_ptr(), eb) })?;
            }
        }
        let mut num64: *mut i16 = ptr::null_mut();
        let cur_n = usize::from(m.cur_ncols);
        for c in 0..cur_n {
            if unsafe { *m.phys_col.add(c) } >= 0
                && unsafe { *m.phys_kind.add(c) } == SIFT_CELL_INT as u8
                && unsafe { *store.kinds.add(c) } == SIFT_CELL_STR as i32
            {
                if num64.is_null() {
                    let mut eb = SiftErrBuf::zeroed();
                    let p = unsafe {
                        sift_host_alloc(cx.cast(), ptr::null_mut(), cur_n * 2, 2, false, &mut eb)
                    };
                    if p.is_null() {
                        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
                    }
                    unsafe { ptr::write_bytes(p.cast::<u8>(), 0xFF, cur_n * 2) };
                    num64 = p.cast();
                }
                unsafe { *num64.add(c) = i16::from(*m.old_scale.add(c)) };
            }
        }
        let mut eb = SiftErrBuf::zeroed();
        let rp = unsafe {
            sift_host_alloc(
                cx.cast(),
                ptr::null_mut(),
                size_of::<CSiftColRemap>(),
                8,
                false,
                &mut eb,
            )
        };
        if rp.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        let mut incomplete = false;
        for c in 0..store.ncols.max(0) as usize {
            if unsafe { *m.phys_col.add(c) } < 0 && leaf_is_path(store, c as c_int) {
                incomplete = true;
                break;
            }
        }
        unsafe {
            *rp.cast::<CSiftColRemap>() = CSiftColRemap {
                ncols: c_int::from(m.cur_ncols),
                _pad0: 0,
                phys: m.phys_col,
                missing: m.missing_cell,
                num64_scale: num64,
                incomplete,
                _pad1: [0; 7],
            };
            *out = rp;
        }
        Ok(())
    })
}
