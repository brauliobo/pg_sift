//! Rust replacement for `plan_agg2_scope_shells.c`:
//! Parallel hash join DSM coordination (`sift_jpar_*`), Star row/shape tuple extraction
//! (`sift_star_*`), and Scope keymap / keystore glue (`sift_keymap_*`, `sift_scope_key*`).

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{
    DATEOID, FLOAT4OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID,
    UUIDOID,
};
use sift_host::SiftError;

use crate::agg2_planner_ffi::col_scope_keys::{
    sift_keymap_type, sift_member_hash_bytes, sift_rs_keymap_column_refusal,
};
use crate::agg2_planner_ffi::join_grace::{CSiftGraceStats, sift_rs_gjoin_build};
use crate::agg2_planner_ffi::join_par::{
    sift_rs_jpar_atomic_max_u32, sift_rs_jpar_atomic_max_u64, sift_rs_jpar_buf_append,
    sift_rs_jpar_buf_cap, sift_rs_jpar_next_rec, sift_rs_jpar_worker_budget,
};
use crate::agg2_planner_ffi::star_abi::{
    CSiftStarRow, CSiftStarShape, SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_F64, SSC_STR,
    star_period,
};
use crate::agg2_planner_ffi::star_row::{
    sift_rs_star_cls_from_flags, sift_rs_star_norm_period, sift_rs_star_shape_build,
};
use crate::am_table_ffi::f1_dict::{sift_cdict_create, sift_cdict_find, sift_rs_cdict_intern};
use crate::c_host::{sift_host_check_interrupts, sift_host_free};
use crate::codec_policy::sift_cc_policy_default;
use crate::ffi_guard;
use crate::flip5_agg_exec::distinct_key::sift_distinct_f64_bits;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggXDim};
use crate::r3_f1_ct_ffi::ks_run::sift_cdict_str;
use crate::r3_f2_pc_ffi::{pg_alloc_cur, pg_alloc_in, pg_mcxt_delete, pg_mcxt_reset, pg_rs_call};

use super::agg2_shells::{CSiftGraceJoin, sift_gjoin_build};
use super::{
    SiftPmLeafArgs, cur_mcxt, err_internal, err_sqlstate, leaf_op, leaf_q, sift_agg_class,
    sift_agg_type_native, sift_f2_tid, sift_f4_datum_wide, sift_hash_budget,
    sift_star_date_to_ts_key, sift_stat_add,
};

pub(super) const SJPAR_SHARED_READY: u32 = 0;
pub(super) const SJPAR_LOCAL_FALLBACK: u32 = 1;
pub(super) const SJPAR_ABORTED: u32 = 2;
pub(super) const SIFT_STAT_WORKERS: c_int = 1;
pub(super) const ACCESS_SHARE_LOCK: i64 = 1;
pub(super) const ROW_EXCLUSIVE_LOCK: i64 = 3;
pub(super) const UUID_LEN: u32 = 16;

pub(super) const F_INT2EQ: u32 = 63;
pub(super) const F_INT4EQ: u32 = 65;
pub(super) const F_TEXTEQ: u32 = 67;
pub(super) const F_INT8EQ: u32 = 467;
pub(super) const F_DATE_EQ: u32 = 1086;
pub(super) const F_TIMESTAMPTZ_EQ: u32 = 1152;
pub(super) const F_TIMESTAMP_EQ: u32 = 2052;
pub(super) const F_UUID_EQ: u32 = 2956;

/* ---- 1. Parallel Hash Join DSM IPC ---- */

#[derive(Copy, Clone)]
pub(super) struct JparGuard {
    pub(super) dsm: *mut c_void,
    pub(super) attached: *mut bool,
    pub(super) is_builder: bool,
}

pub(super) struct JparGuards {
    pub(super) hooked: bool,
    pub(super) ev: u32,
    pub(super) depth: usize,
    pub(super) stack: [JparGuard; 16],
}

thread_local! {
    static JPAR_GUARDS: RefCell<JparGuards> = const {
        RefCell::new(JparGuards {
            hooked: false,
            ev: 0,
            depth: 0,
            stack: [JparGuard { dsm: ptr::null_mut(), attached: ptr::null_mut(), is_builder: false }; 16],
        })
    };
}

pub(super) fn jpar_barrier_event() -> Result<u32, SiftError> {
    let cur = JPAR_GUARDS.with(|g| g.borrow().ev);
    if cur != 0 {
        return Ok(cur);
    }
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 7;
    leaf_op(6, &mut a)?;
    let ev = a.u[0] as u32;
    JPAR_GUARDS.with(|g| g.borrow_mut().ev = ev);
    Ok(ev)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_jpar_guard_exit() {
    loop {
        let top = JPAR_GUARDS.with(|g| {
            let mut g = g.borrow_mut();
            if g.depth == 0 {
                None
            } else {
                g.depth -= 1;
                Some(g.stack[g.depth])
            }
        });
        let Some(entry) = top else {
            break;
        };
        if entry.is_builder {
            // SAFETY: `entry.dsm` was registered on the active join build.
            unsafe { sift_jpar_mark_error(entry.dsm) };
        }
        // SAFETY: `entry.dsm` and `entry.attached` are valid for the join frame.
        unsafe { sift_jpar_detach(entry.dsm, entry.attached) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_dsm_estimate(est_build_bytes: u64, nworkers: c_int) -> usize {
    let npart = (nworkers + 1).max(1) as u32;
    let hdr = leaf_q(1, ptr::null(), ptr::null(), 14) as usize;
    // SAFETY: `sift_hash_budget` is pure.
    let budget = unsafe { sift_hash_budget() };
    hdr + sift_rs_jpar_buf_cap(est_build_bytes, budget, npart) as usize
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_dsm_init(
    coordinate: *mut c_void,
    est_build_bytes: u64,
    nworkers: c_int,
) {
    let npart = (nworkers + 1).max(1) as u32;
    // SAFETY: `sift_hash_budget` is pure.
    let cap = sift_rs_jpar_buf_cap(est_build_bytes, unsafe { sift_hash_budget() }, npart);
    let args = [cap, u64::from(npart)];
    let _ = leaf_q(3, coordinate, args.as_ptr().cast(), 0);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_dsm_reinit(coordinate: *mut c_void) {
    let mut info = [0u64; 10];
    let _ = leaf_q(3, coordinate, info.as_mut_ptr().cast(), 6);
    let args = [info[1], info[0]];
    let _ = leaf_q(3, coordinate, args.as_ptr().cast(), 0);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_worker_work_mem(dsm: *const c_void) -> u64 {
    let npart = if dsm.is_null() {
        1
    } else {
        let mut info = [0u64; 10];
        let _ = leaf_q(3, dsm, info.as_mut_ptr().cast(), 6);
        info[0] as u32
    };
    // SAFETY: `sift_hash_budget` is pure.
    sift_rs_jpar_worker_budget(unsafe { sift_hash_budget() }, npart)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_attach(dsm: *mut c_void, attached: *mut bool) -> c_int {
    // SAFETY: `attached` is writable.
    unsafe { *attached = true };
    let mut phase = 0 as c_int;
    super::pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 1;
        a.p[0] = dsm;
        leaf_op(8, &mut a)?;
        phase = a.i[1] as c_int;
        Ok(())
    });
    phase
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_detach(dsm: *mut c_void, attached: *mut bool) {
    // SAFETY: `attached` is valid when `dsm` is non-null.
    if dsm.is_null() || !unsafe { *attached } {
        return;
    }
    // SAFETY: `attached` is writable.
    unsafe { *attached = false };
    super::pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 2;
        a.p[0] = dsm;
        leaf_op(8, &mut a)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_guard_push(
    dsm: *mut c_void,
    attached: *mut bool,
    is_builder: bool,
) {
    let need_hook = JPAR_GUARDS.with(|g| !g.borrow().hooked);
    if need_hook {
        // SAFETY: no Drop locals live across `pg_rs_call`.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                ffi_guard!(eb, {
                    let mut a = SiftPmLeafArgs::default();
                    a.i[0] = 4;
                    leaf_op(8, &mut a)
                })
            });
        }
        JPAR_GUARDS.with(|g| g.borrow_mut().hooked = true);
    }
    JPAR_GUARDS.with(|g| {
        let mut g = g.borrow_mut();
        if g.depth < g.stack.len() {
            let idx = g.depth;
            g.stack[idx] = JparGuard {
                dsm,
                attached,
                is_builder,
            };
            g.depth += 1;
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_guard_pop() {
    JPAR_GUARDS.with(|g| {
        let mut g = g.borrow_mut();
        if g.depth > 0 {
            g.depth -= 1;
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_try_claim_build(dsm: *mut c_void) -> bool {
    !dsm.is_null() && leaf_q(3, dsm, ptr::null(), 1) != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_mark_error(dsm: *mut c_void) {
    if !dsm.is_null() {
        let _ = leaf_q(3, dsm, ptr::null(), 2);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_has_error(dsm: *const c_void) -> bool {
    !dsm.is_null() && leaf_q(3, dsm, ptr::null(), 3) != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_buf_append(
    dsm: *mut c_void,
    key: *const c_void,
    klen: u32,
    key_null: bool,
    payload: *const c_void,
    plen: u32,
) -> bool {
    if dsm.is_null() {
        return false;
    }
    let mut info = [0u64; 10];
    let _ = leaf_q(3, dsm, info.as_mut_ptr().cast(), 6);
    // SAFETY: `dsm` payload begins at `info[9]`.
    unsafe {
        sift_rs_jpar_buf_append(
            dsm.cast::<u8>().add(info[9] as usize),
            info[1],
            info[4] as usize as *mut u64,
            info[5] as usize as *mut u64,
            key.cast(),
            klen,
            key_null,
            payload.cast(),
            plen,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_publish(dsm: *mut c_void, shared_ok: bool) {
    if !dsm.is_null() {
        let flag = if shared_ok {
            1usize as *const c_void
        } else {
            ptr::null()
        };
        let _ = leaf_q(3, dsm, flag, 4);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_arrive_and_wait(dsm: *mut c_void, phase: c_int) -> u32 {
    if dsm.is_null() {
        return SJPAR_LOCAL_FALLBACK;
    }
    // SAFETY: `dsm` is non-null.
    if unsafe { sift_jpar_has_error(dsm) } {
        return SJPAR_ABORTED;
    }
    if phase == 0 {
        // SAFETY: no Drop locals live across `pg_rs_call`.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                ffi_guard!(eb, {
                    let ev = jpar_barrier_event()?;
                    let mut a = SiftPmLeafArgs::default();
                    a.i[0] = 3;
                    a.p[0] = dsm;
                    a.u[0] = u64::from(ev);
                    leaf_op(8, &mut a)
                })
            });
        }
    }
    let ready = leaf_q(3, dsm, ptr::null(), 5) != 0;
    // SAFETY: `dsm` is non-null.
    if unsafe { sift_jpar_has_error(dsm) } {
        return SJPAR_ABORTED;
    }
    if ready {
        SJPAR_SHARED_READY
    } else {
        SJPAR_LOCAL_FALLBACK
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_run_build(
    dsm: *mut c_void,
    gj: *mut CSiftGraceJoin,
    cx: *mut c_void,
    build_fn: *const c_void,
    arg: *mut c_void,
    is_builder: *mut bool,
) {
    super::pg_call(|| {
        let mut attached = false;
        // SAFETY: `dsm` is valid.
        let phase = unsafe { sift_jpar_attach(dsm, &mut attached) };
        // SAFETY: `dsm` is valid.
        let claimed = phase == 0
            && !unsafe { sift_jpar_has_error(dsm) }
            && unsafe { sift_jpar_try_claim_build(dsm) };
        // SAFETY: registers exit guard.
        unsafe { sift_jpar_guard_push(dsm, &mut attached, claimed) };
        let body = (|| -> Result<u32, SiftError> {
            if claimed {
                let mut info = [0u64; 10];
                let _ = leaf_q(3, dsm, info.as_mut_ptr().cast(), 6);
                // SAFETY: `is_builder` is writable.
                unsafe { *is_builder = true };
                let mut a = SiftPmLeafArgs::default();
                a.i[0] = 5;
                a.p[0] = build_fn.cast_mut();
                a.p[1] = arg;
                a.u[0] = u64::from(info[1] > 0);
                leaf_op(8, &mut a)?;
                // SAFETY: `dsm` is valid.
                unsafe { sift_jpar_publish(dsm, a.u[1] != 0) };
            }
            if leaf_q(3, dsm, ptr::null(), 3) != 0 {
                return Ok(SJPAR_ABORTED);
            }
            if phase == 0 {
                let ev = jpar_barrier_event()?;
                let mut ba = SiftPmLeafArgs::default();
                ba.i[0] = 3;
                ba.p[0] = dsm;
                ba.u[0] = u64::from(ev);
                leaf_op(8, &mut ba)?;
            }
            let ready = leaf_q(3, dsm, ptr::null(), 5) != 0;
            if leaf_q(3, dsm, ptr::null(), 3) != 0 {
                return Ok(SJPAR_ABORTED);
            }
            Ok(if ready {
                SJPAR_SHARED_READY
            } else {
                SJPAR_LOCAL_FALLBACK
            })
        })();
        match body {
            Err(e) => {
                if claimed {
                    let _ = leaf_q(3, dsm, ptr::null(), 2);
                }
                // SAFETY: cleans up guard stack.
                unsafe { sift_jpar_guard_pop() };
                if attached {
                    attached = false;
                    let mut da = SiftPmLeafArgs::default();
                    da.i[0] = 2;
                    da.p[0] = dsm;
                    let _ = leaf_op(8, &mut da);
                }
                return Err(e);
            }
            Ok(pstate) => {
                // SAFETY: cleans up guard stack.
                unsafe { sift_jpar_guard_pop() };
                if attached {
                    attached = false;
                    let mut da = SiftPmLeafArgs::default();
                    da.i[0] = 2;
                    da.p[0] = dsm;
                    leaf_op(8, &mut da)?;
                }
                if pstate == SJPAR_ABORTED {
                    return Err(err_sqlstate(
                        b"57014",
                        "parallel hash join build aborted by peer worker".to_owned(),
                        "",
                        "",
                    ));
                }
                if !claimed {
                    if pstate == SJPAR_SHARED_READY {
                        let mut sa = SiftPmLeafArgs::default();
                        sa.i[0] = 13;
                        sa.p[0] = cx;
                        leaf_op(1, &mut sa)?;
                        let old = sa.u[0] as usize as *mut c_void;
                        let r = replay_into_impl(dsm, gj);
                        let mut ra = SiftPmLeafArgs::default();
                        ra.i[0] = 13;
                        ra.p[0] = old;
                        let _ = leaf_op(1, &mut ra);
                        r?;
                    } else {
                        let is_pw = leaf_q(3, dsm, ptr::null(), 10) != 0;
                        // SAFETY: `is_builder` is writable.
                        unsafe { *is_builder = !is_pw };
                        let mut a = SiftPmLeafArgs::default();
                        a.i[0] = 5;
                        a.p[0] = build_fn.cast_mut();
                        a.p[1] = arg;
                        a.u[0] = 0;
                        leaf_op(8, &mut a)?;
                    }
                }
            }
        }
        Ok(())
    });
}

pub(super) fn replay_into_impl(
    dsm: *const c_void,
    gj: *mut CSiftGraceJoin,
) -> Result<(), SiftError> {
    let mut info = [0u64; 10];
    let _ = leaf_q(3, dsm, info.as_mut_ptr().cast(), 6);
    let buf_used = info[2];
    let rec_count = info[3];
    // SAFETY: `dsm` payload begins at `info[9]`.
    let base = unsafe { dsm.cast::<u8>().add(info[9] as usize) };
    let mut off = 0u64;
    for _ in 0..rec_count {
        if off >= buf_used {
            break;
        }
        crate::guard::host_try(|eb| {
            // SAFETY: checks PG interrupts under `SIFT_HOST_TRY`.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
        let (mut key, mut pay) = (ptr::null(), ptr::null());
        let (mut klen, mut plen) = (0u32, 0u32);
        let mut key_null = false;
        // SAFETY: `base` covers `buf_used` bytes.
        if !unsafe {
            sift_rs_jpar_next_rec(
                base,
                buf_used,
                &mut off,
                &mut key,
                &mut klen,
                &mut key_null,
                &mut pay,
                &mut plen,
            )
        } {
            break;
        }
        crate::guard::host_try(|eb| {
            // SAFETY: `gj`, `key`, `pay` are valid.
            unsafe { sift_rs_gjoin_build((*gj).rs, key, klen, key_null, pay, plen, eb) }
        })?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_replay_into(dsm: *const c_void, gj: *mut CSiftGraceJoin) {
    super::pg_call(|| replay_into_impl(dsm, gj));
    let _ = sift_gjoin_build;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_record_stats(
    dsm: *mut c_void,
    st: *const CSiftGraceStats,
    is_builder: bool,
) {
    if dsm.is_null() {
        return;
    }
    let mut info = [0u64; 10];
    let _ = leaf_q(3, dsm, info.as_mut_ptr().cast(), 6);
    let _ = leaf_q(3, dsm, st.cast(), 7);
    // SAFETY: `st` and atomic pointers from `dsm` are valid.
    unsafe {
        let s = &*st;
        if is_builder {
            sift_rs_jpar_atomic_max_u64(info[6] as usize as *mut u64, s.build_rows);
        }
        sift_rs_jpar_atomic_max_u64(info[7] as usize as *mut u64, s.peak_bytes);
        sift_rs_jpar_atomic_max_u32(info[8] as usize as *mut u32, s.partitions);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_read_stats(dsm: *const c_void, out: *mut CSiftGraceStats) {
    if !dsm.is_null() {
        let _ = leaf_q(3, dsm, out.cast(), 8);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_worker_attach(coordinate: *mut c_void) -> *mut c_void {
    if !coordinate.is_null() {
        let _ = leaf_q(3, coordinate, ptr::null(), 9);
    }
    coordinate
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jpar_finish_stats(dsm: *const c_void, out: *mut CSiftGraceStats) {
    if dsm.is_null() {
        return;
    }
    let workers = leaf_q(3, dsm, out.cast(), 8) as u32;
    if workers > 0 {
        // SAFETY: `sift_stat_add` is infallible.
        unsafe { sift_stat_add(SIFT_STAT_WORKERS, i64::from(workers)) };
    }
}

/* ---- 2. Star Row & Shape ---- */

/// Mirror of `StarCell` (`src/agg/star/row.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStarCell {
    pub cls: u32,
    pub typid: u32,
    pub native: bool,
    pub _pad0: u8,
    pub typlen: i16,
}

/// Mirror of `StarRead` (`src/agg/star/row.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStarRead {
    pub shape: CSiftStarShape,
    pub key: [CStarCell; SIFT_STAR_MAX_KEYS],
    pub pay: [CStarCell; SIFT_STAR_MAX_PAY],
    pub range_tc: *mut c_void,
}

pub(super) fn star_type_info(typid: u32) -> Result<(bool, bool, u32, i16), SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 0;
    a.u[0] = u64::from(typid);
    leaf_op(9, &mut a)?;
    Ok((a.u[1] != 0, a.u[2] != 0, a.u[3] as u32, a.i[1] as i16))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_cls_of_type(typid: u32) -> u32 {
    let mut cls = 0u32;
    super::pg_call(|| {
        let (nat, byval, agg_cls, _) = star_type_info(typid)?;
        cls = sift_rs_star_cls_from_flags(nat, byval, agg_cls);
        Ok(())
    });
    cls
}

#[allow(clippy::too_many_arguments)]
pub(super) fn put_cell_impl(
    c: &CStarCell,
    v: usize,
    isnull: bool,
    is_key: bool,
    date_to_ts: bool,
    i_out: *mut i64,
    p_out: *mut *const c_char,
    len_out: *mut u32,
    null_out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: `null_out` is writable.
    unsafe { *null_out = isnull };
    if isnull {
        return Ok(());
    }
    if is_key && c.typid == NUMERICOID {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 1;
        a.u[0] = v as u64;
        leaf_op(9, &mut a)?;
        // SAFETY: out pointers are writable.
        unsafe {
            *p_out = a.p[1].cast();
            *len_out = a.u[1] as u32;
        }
    } else if c.cls == SSC_STR && !c.native {
        if c.typlen == -1 {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 2;
            a.u[0] = v as u64;
            leaf_op(9, &mut a)?;
            // SAFETY: out pointers are writable.
            unsafe {
                *p_out = a.p[1].cast();
                *len_out = a.u[1] as u32;
            }
        } else {
            // SAFETY: out pointers are writable.
            unsafe {
                *p_out = v as *const c_char;
                *len_out = c.typlen as u32;
            }
        }
    } else if c.cls == SSC_STR {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 3;
        a.u[0] = v as u64;
        leaf_op(9, &mut a)?;
        // SAFETY: out pointers are writable.
        unsafe {
            *p_out = a.p[1].cast();
            *len_out = a.u[1] as u32;
        }
    } else if c.cls == SSC_F64 {
        // SAFETY: `v` is a float4/float8 Datum.
        let f = if c.typid == FLOAT4OID {
            unsafe { sift_f4_datum_wide(v) }
        } else {
            f64::from_bits(v as u64)
        };
        let bits = if is_key {
            sift_distinct_f64_bits(f)
        } else {
            f.to_bits()
        };
        // SAFETY: `i_out` is writable.
        unsafe { *i_out = bits as i64 };
    } else if is_key && date_to_ts {
        // SAFETY: `i_out` is writable and `sift_star_date_to_ts_key` is pure.
        unsafe { *i_out = sift_star_date_to_ts_key(v as i32) };
    } else {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 4;
        a.u[0] = v as u64;
        a.u[1] = u64::from(c.typid);
        leaf_op(9, &mut a)?;
        // SAFETY: `i_out` is writable.
        unsafe { *i_out = a.i[1] };
    }
    Ok(())
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_star_put_cell(
    c: *const CStarCell,
    v: usize,
    isnull: bool,
    is_key: bool,
    date_to_ts: bool,
    i_out: *mut i64,
    p_out: *mut *const c_char,
    len_out: *mut u32,
    null_out: *mut bool,
) {
    super::pg_call(|| {
        // SAFETY: `c` is valid.
        let cell = unsafe { &*c };
        put_cell_impl(
            cell, v, isnull, is_key, date_to_ts, i_out, p_out, len_out, null_out,
        )
    });
}

pub(super) fn shape_of_impl(
    x: &CSiftAggExt,
    d: usize,
    budget: u64,
    sh: *mut CSiftStarShape,
) -> Result<(), SiftError> {
    let xd = &x.dim[d];
    let mut kcls = [0u32; SIFT_STAR_MAX_KEYS];
    let mut pcls = [0u32; SIFT_STAR_MAX_PAY];
    for k in 0..(xd.nkeys as usize) {
        let (nat, bv, ac, _) = star_type_info(xd.ktype[k])?;
        kcls[k] = sift_rs_star_cls_from_flags(nat, bv, ac);
    }
    for c in 0..(xd.npay as usize) {
        let (nat, bv, ac, _) = star_type_info(xd.ptype[c])?;
        pcls[c] = sift_rs_star_cls_from_flags(nat, bv, ac);
    }
    // SAFETY: all slices and `sh` are valid.
    unsafe {
        sift_rs_star_shape_build(
            xd.mode,
            xd.nkeys,
            xd.null_safe,
            xd.npay,
            budget,
            !x.on[d].is_null(),
            xd.sparse,
            xd.span,
            xd.plan_rows,
            xd.ftype.as_ptr(),
            xd.ktype.as_ptr(),
            kcls.as_ptr(),
            xd.ptype.as_ptr(),
            pcls.as_ptr(),
            sh,
        );
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_shape_of(
    x: *const CSiftAggExt,
    d: c_int,
    budget: u64,
    sh: *mut CSiftStarShape,
) {
    super::pg_call(|| {
        // SAFETY: `x` is valid.
        shape_of_impl(unsafe { &*x }, d as usize, budget, sh)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_read_of(
    x: *const CSiftAggExt,
    d: c_int,
    budget: u64,
    rd: *mut CStarRead,
) {
    super::pg_call(|| {
        // SAFETY: `x` and `rd` are valid.
        let (ext, r) = unsafe { (&*x, &mut *rd) };
        let xd = &ext.dim[d as usize];
        shape_of_impl(ext, d as usize, budget, &mut r.shape)?;
        for k in 0..(xd.nkeys as usize) {
            let (nat, _, _, tl) = star_type_info(xd.ktype[k])?;
            r.key[k] = CStarCell {
                cls: r.shape.kcls[k],
                typid: xd.ktype[k],
                native: nat,
                _pad0: 0,
                typlen: tl,
            };
        }
        for c in 0..(xd.npay as usize) {
            let (nat, _, _, tl) = star_type_info(xd.ptype[c])?;
            r.pay[c] = CStarCell {
                cls: r.shape.pcls[c],
                typid: xd.ptype[c],
                native: nat,
                _pad0: 0,
                typlen: tl,
            };
        }
        if star_period(xd.mode) {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 6;
            a.u[0] = u64::from(xd.ktype[0]);
            leaf_op(6, &mut a)?;
            r.range_tc = a.u[0] as usize as *mut c_void;
        } else {
            r.range_tc = ptr::null_mut();
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_dim_has_row_ref(xd: *const CSiftAggXDim) -> bool {
    // SAFETY: `xd` is valid.
    unsafe { (*xd).prow_ref != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_take_row(
    x: *const CSiftAggExt,
    d: c_int,
    rd: *const CStarRead,
    slot: *mut c_void,
    preserve_nulls: bool,
    row: *mut CSiftStarRow,
) -> bool {
    let mut anynull = false;
    super::pg_call(|| {
        // SAFETY: `x`, `rd`, `row` are valid.
        let (xd, r, rw) = unsafe { (&(*x).dim[d as usize], &*rd, &mut *row) };
        let is_per = star_period(xd.mode);
        for k in 0..(xd.nkeys as usize) {
            let mut ga = SiftPmLeafArgs::default();
            ga.i[0] = 6;
            ga.p[0] = slot;
            ga.i[1] = i64::from(xd.kcol[k]);
            leaf_op(9, &mut ga)?;
            let (v, isnull) = (ga.u[0] as usize, ga.u[1] != 0);
            if is_per {
                let (mut empty, mut lo_inf, mut lo_inc, mut hi_inf, mut hi_inc) =
                    (isnull, false, false, false, false);
                let (mut lo_k, mut hi_k) = (0i64, 0i64);
                if !isnull {
                    let mut ra = SiftPmLeafArgs::default();
                    ra.i[0] = 7;
                    ra.p[0] = r.range_tc;
                    ra.u[0] = v as u64;
                    ra.u[1] = u64::from(xd.ftype[0]);
                    leaf_op(9, &mut ra)?;
                    let f = ra.u[2];
                    empty = (f & 1) != 0;
                    lo_inf = (f & 2) != 0;
                    lo_inc = (f & 4) != 0;
                    hi_inf = (f & 8) != 0;
                    hi_inc = (f & 16) != 0;
                    lo_k = ra.i[1];
                    hi_k = ra.i[2];
                }
                rw.key_null[0] = isnull;
                // SAFETY: out pointers are valid.
                if empty
                    || !unsafe {
                        sift_rs_star_norm_period(
                            lo_inf, lo_inc, lo_k, hi_inf, hi_inc, hi_k, &mut rw.lo, &mut rw.hi,
                        )
                    }
                {
                    rw.lo_null = true;
                    rw.hi_null = true;
                } else {
                    rw.lo_null = false;
                    rw.hi_null = false;
                    rw.key_i[0] = rw.lo;
                }
            } else {
                put_cell_impl(
                    &r.key[k],
                    v,
                    isnull,
                    true,
                    ((r.shape.dim_date_to_ts_mask >> k) & 1) != 0,
                    &mut rw.key_i[k],
                    &mut rw.key_p[k],
                    &mut rw.key_len[k],
                    &mut rw.key_null[k],
                )?;
            }
            anynull |= isnull && (is_per || ((xd.null_safe >> k) & 1) == 0);
        }
        if anynull && !preserve_nulls {
            return Ok(());
        }
        for c in 0..(xd.npay as usize) {
            let mut ga = SiftPmLeafArgs::default();
            ga.i[0] = 6;
            ga.p[0] = slot;
            ga.i[1] = i64::from(xd.pcol[c]);
            leaf_op(9, &mut ga)?;
            let (v, isnull) = (ga.u[0] as usize, ga.u[1] != 0);
            if (xd.prow_ref & (1u32 << c)) != 0 {
                rw.pay_null[c] = isnull;
                rw.pay_i[c] = if isnull {
                    0
                } else {
                    // SAFETY: `v` is an ItemPointer Datum when non-null.
                    (unsafe { sift_f2_tid(v as *const c_void) }) as i64
                };
                continue;
            }
            put_cell_impl(
                &r.pay[c],
                v,
                isnull,
                false,
                false,
                &mut rw.pay_i[c],
                &mut rw.pay_p[c],
                &mut rw.pay_len[c],
                &mut rw.pay_null[c],
            )?;
        }
        Ok(())
    });
    anynull
}

pub use super::agg2_scope_keymap::*;
