//! `RollupSharedC` / `sift_cpg_rollup_op` orchestration, and SQL SRF/tuple handlers
//! for Format 1 Slice B Group 3.

use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::pg::frame::pg_result;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::col::pg_prim::{
    CpgCall, sift_cpg_arg_i32, sift_cpg_arg_isnull, sift_cpg_arg_oid, sift_cpg_dir_free,
    sift_cpg_index_close, sift_cpg_maint_lock, sift_cpg_maint_unlock, sift_cpg_now_ts,
    sift_cpg_rel_oid, sift_cpg_result_row, sift_cpg_srf_init, sift_cpg_srf_put,
};

use crate::leaf::segment_callbacks::sift_r3_dir_segs;
use crate::root::am::sift_col_format_minor;
use crate::root::c_logic_exports::{
    RollupDoneC, RollupReqC, sift_rs_col_rollup_find_finish, sift_rs_col_rollup_find_pop,
    sift_rs_col_rollup_is_done,
};
use crate::root::rollup_driver::{
    sift_rs_col_caps_entry, sift_rs_col_f1_refresh, sift_rs_col_rollup_worker_main,
};
use crate::root::scan_sample_exports::{
    sift_rs_col_rollup_count_db, sift_rs_col_rollup_drop_busy, sift_rs_col_rollup_new_gen,
    sift_rs_col_rollup_release_worker,
};
use crate::wbuf::arena::sift_rs_col_arena_status_vals;
use crate::wbuf::pending::sift_rs_wbuf_count_rows;
use sift_pg_base::pg::frame::pg_rs_call;

use crate::abi::bm::SIFT_COL_FORMAT_TAGS;
use crate::abi::consts::{ERRCODE_INVALID_PARAMETER_VALUE, ROW_EXCLUSIVE_LOCK, SIFT_JOB_ROLLUP};
const ROLLUP_QUEUE: usize = 64;
const ROLLUP_DONE: usize = 256;
const ROLLUP_WORKERS: usize = 8;

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct RollupSharedC {
    pub lock: u8,
    pub _pad0: [u8; 3],
    pub nreq: c_int,
    pub ndone: c_int,
    pub donepos: c_int,
    pub nworkers: c_int,
    pub worker_db: [u32; ROLLUP_WORKERS],
    pub _pad1: [u8; 4],
    pub last_launch: [i64; ROLLUP_WORKERS],
    pub requested: i64,
    pub refreshed: i64,
    pub skipped: i64,
    pub dropped: i64,
    pub req: [RollupReqC; ROLLUP_QUEUE],
    pub done: [RollupDoneC; ROLLUP_DONE],
}

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_test_col_rollup_panic_armed: c_int;
    #[cfg(feature = "testing")]
    static mut sift_test_col_refresh_sleep_armed: c_int;
    pub(crate) static mut sift_col_hf_taken: i64;
    pub(crate) static mut sift_col_hf_asked: i64;
    pub(crate) static mut sift_col_segments_opened: i64;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_col_gkept_stat: [u64; 4];
}

#[inline]
pub(crate) unsafe fn b3_spin(lock_ptr: *mut c_void, acquire: bool) {
    unsafe {
        if acquire {
            pg::spin_acquire(lock_ptr)
        } else {
            pg::spin_release(lock_ptr)
        }
    };
}

unsafe fn rollup_shared_ptr(eb: *mut SiftErrBuf) -> Result<*mut RollupSharedC, SiftStatus> {
    let p = unsafe { pg::rollup_shared_ptr() } as usize as *mut RollupSharedC;
    if !p.is_null() {
        return Ok(p);
    }
    let (st, c) = unsafe { pg::raw::dsm_join(size_of::<RollupSharedC>() as u64, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(c as *mut RollupSharedC)
}

unsafe fn rollup_remember_done(
    index: u32,
    seg_gen: u64,
    hash: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let sh = match unsafe { rollup_shared_ptr(eb) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    unsafe {
        b3_spin(sh.cast(), true);
        let pos = (*sh).donepos as usize;
        (*sh).done[pos] = RollupDoneC {
            index,
            _pad0: 0,
            seg_gen,
            hash,
            _pad1: 0,
        };
        (*sh).donepos = ((pos + 1) % ROLLUP_DONE) as c_int;
        (*sh).ndone = ((*sh).ndone + 1).min(ROLLUP_DONE as c_int);
        b3_spin(sh.cast(), false);
    }
    SiftStatus::Ok
}

/// Central void C->Rust callback trampoline for `f1_pg_reader.c`.
///
/// # Safety
/// Invoked from C callbacks with valid handles for each `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b3_cb_void(
    id: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    _p2: *mut c_void,
    a: u64,
    b: u64,
) {
    match id {
        4 => {
            // worker_exit_cb(code, db)

            let sh = unsafe { pg::rollup_shared_ptr() } as usize as *mut RollupSharedC;
            if sh.is_null() {
                return;
            }
            let db = b as u32;

            let lim = ROLLUP_WORKERS as c_int;
            unsafe {
                b3_spin(sh.cast(), true);
                (*sh).skipped +=
                    sift_rs_col_rollup_drop_busy((*sh).req.as_mut_ptr(), &mut (*sh).nreq, db);
                sift_rs_col_rollup_release_worker(
                    (*sh).worker_db.as_mut_ptr(),
                    (*sh).last_launch.as_mut_ptr(),
                    &mut (*sh).nworkers,
                    lim,
                    db,
                );
                b3_spin(sh.cast(), false);
            }
        }
        6 => unsafe { crate::leaf::write_buffer_hooks::wbuf_or_ovf_cb_rs(p0, p1) },
        7 => unsafe { crate::leaf::write_buffer_hooks::wbuf_set_ref_cb_rs(p0, p1) },
        9 => unsafe { crate::leaf::write_buffer_hooks::wbuf_arena_init_cb_rs(p0, a as c_int) },
        10 => {
            // rollup_init zeroing
            unsafe { ptr::write_bytes(p0.cast::<u8>(), 0, size_of::<RollupSharedC>()) };
        }
        _ => {}
    }
}

/// Central u64-returning C->Rust callback trampoline for `f1_pg_reader.c`.
///
/// # Safety
/// Invoked from C callbacks with valid handles for each `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b3_cb_u64(
    id: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    a: u64,
    b: u64,
) -> u64 {
    match id {
        2 => unsafe {
            crate::leaf::scan_visibility::dv_unit_cb_rs(p0, p1, a as u32) as usize as u64
        },
        3 => unsafe {
            u64::from(crate::leaf::predicate_hooks::bound_keys_cb_rs(
                a as i64 as c_int,
                p0,
                p1.cast(),
                p2.cast(),
                b as usize as *mut bool,
            ))
        },
        5 => {
            // rollup_is_done_cb(index, gen, hash)
            let mut done = false;
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    let sh = match rollup_shared_ptr(eb) {
                        Ok(p) => p,
                        Err(st) => return st,
                    };
                    let idx_oid = sift_cpg_rel_oid(p0);
                    b3_spin(sh.cast(), true);
                    done = sift_rs_col_rollup_is_done(
                        (*sh).done.as_ptr(),
                        (*sh).ndone,
                        idx_oid,
                        a,
                        b as u32,
                    );
                    b3_spin(sh.cast(), false);
                    SiftStatus::Ok
                });
            }
            u64::from(done)
        }
        8 => {
            // has_rows_cb (a==1) / quarter_unit_cb (a==0)
            let first_only = a != 0;
            let mut rows = 0u64;
            unsafe {
                pg_result(p0, || {
                    sift_rs_wbuf_count_rows(p0, p1.cast(), first_only, &mut rows)
                });
            }
            if first_only {
                u64::from(rows > 0)
            } else {
                u64::from(rows >= 74496 / 4)
            }
        }
        _ => 0,
    }
}

/// Drop-in Rust implementation of `sift_cpg_rollup_op` (replacing `f1_pg_store_ops.c`).
///
/// # Safety
/// `c` and `eb` must be valid pointers.
pub(crate) unsafe extern "C" fn sift_cpg_rollup_op(
    op: i32,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cr = unsafe { &mut *c };
    match op {
        0 => {
            let (st, rc) =
                unsafe { pg::raw::rollup_register(size_of::<RollupSharedC>() as u64, eb) };
            if st == SiftStatus::Ok {
                cr.u[0] = rc.1;
                cr.b[0] = !rc.0.is_null();
            }
            st
        }
        1 => {
            let sh = match unsafe { rollup_shared_ptr(eb) } {
                Ok(p) => p,
                Err(st) => return st,
            };
            let idx = unsafe {
                b3_spin(sh.cast(), true);
                let idx = sift_rs_col_rollup_find_pop(
                    (*sh).req.as_ptr(),
                    (*sh).nreq,
                    cr.u[0] as u32,
                    cr.u[1] as u32,
                );
                if idx >= 0 {
                    (*sh).req[idx as usize].busy = true;
                    *cr.p[0].cast::<RollupReqC>() = (*sh).req[idx as usize];
                }
                b3_spin(sh.cast(), false);
                idx
            };
            cr.b[0] = idx >= 0;
            SiftStatus::Ok
        }
        2 => {
            let r = unsafe { &*cr.p[0].cast::<RollupReqC>() };
            let sh = match unsafe { rollup_shared_ptr(eb) } {
                Ok(p) => p,
                Err(st) => return st,
            };
            unsafe {
                b3_spin(sh.cast(), true);
                let idx = sift_rs_col_rollup_find_finish(
                    (*sh).req.as_ptr(),
                    (*sh).nreq,
                    r.db,
                    r.index,
                    r.seg_gen,
                );
                if idx >= 0 {
                    let i = idx as usize;
                    if cr.b[0] {
                        (*sh).refreshed += i64::from((*sh).req[i].units);
                    } else {
                        (*sh).skipped += i64::from((*sh).req[i].units);
                    }
                    (*sh).nreq -= 1;
                    (*sh).req[i] = (*sh).req[(*sh).nreq as usize];
                }
                b3_spin(sh.cast(), false);
            }
            if cr.b[0] && cr.u[0] != 0 {
                return unsafe { rollup_remember_done(r.index, cr.u[0], r.hash, eb) };
            }
            SiftStatus::Ok
        }
        3 => unsafe { rollup_remember_done(cr.u[0] as u32, cr.u[1], cr.u[2] as u32, eb) },
        4 => {
            let r = unsafe { &*cr.p[0].cast::<RollupReqC>() };
            let (st, rc) = unsafe { pg::raw::rollup_transaction(u64::from(r.index), cr.p[0], eb) };
            if st == SiftStatus::Ok {
                cr.b[0] = rc.1;
                cr.b[1] = rc.2;
                cr.u[0] = rc.3;
            }
            st
        }
        5 => {
            // Start tx + try_open_index + validate
            crate::pg_value!(unsafe { pg::raw::set_current_statement_start_timestamp(eb) });
            let oc = crate::pg_value!(unsafe {
                pg::raw::try_open_index(cr.u[0], i64::from(ROW_EXCLUSIVE_LOCK), eb)
            });
            let index = oc;
            cr.p[2] = index;
            let mut ok = false;
            if !index.is_null() {
                let q = unsafe { pg::index_state(index) };

                let in_rec = unsafe { pg::recovery_in_progress() != 0 };
                let minor = sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
                if q.1 && !in_rec && minor >= i32::from(SIFT_COL_FORMAT_TAGS) {
                    let hc = crate::pg_value!(unsafe { pg::raw::col_pagg_hash(index, eb) });
                    ok = (hc as u32) == (cr.u[1] as u32);
                }
            }
            cr.b[0] = ok;
            if ok {
                cr.i[0] = unsafe { sift_cpg_now_ts() };
                let q = unsafe { pg::index_state(index) };
                let sc =
                    crate::pg_value!(unsafe { pg::raw::memory_context_strdup(cr.p[1], q.3, eb) });
                unsafe { *cr.p[0].cast::<*const c_char>() = sc as usize as *const c_char };
            }
            SiftStatus::Ok
        }
        6 => {
            let index = cr.p[0];
            if cr.b[0] {
                crate::pg_value!(unsafe {
                    pg::raw::worker_ok(index, i64::from(SIFT_JOB_ROLLUP), cr.i[0], eb)
                });
            }
            if !index.is_null() {
                unsafe { sift_cpg_index_close(index, ROW_EXCLUSIVE_LOCK) };
            }

            unsafe { pg::raw::commit_transaction_command(eb).0 }
        }
        7 => {
            let index = cr.p[0];
            let st = unsafe { sift_cpg_maint_lock(index, true, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let rc = crate::pg_value!(unsafe {
                pg::raw::private_relation(
                    index,
                    true,
                    crate::col::pg_prim::sift_cpg_mcxt_current().cast(),
                    eb,
                )
            });
            let CpgDirRead {
                snap, segs, nsegs, ..
            } = match unsafe { cpg_dir_read(index, eb) } {
                Ok(d) => d,
                Err(st) => return st,
            };
            cr.p[1] = rc.2;
            cr.p[2] = rc.3;
            cr.p[3] = rc.4;
            cr.p[4] = snap;
            cr.p[5] = segs.cast();
            cr.i[0] = i64::from(nsegs);
            cr.i[1] = i64::from(sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed));
            SiftStatus::Ok
        }
        8 => {
            let index = cr.p[0];
            #[cfg(feature = "testing")]
            {
                unsafe {
                    let tq = pg::rollup_test_flags(core::ptr::null_mut());
                    sift_test_col_rollup_panic_armed = tq.1 as c_int;
                    sift_test_col_refresh_sleep_armed = tq.2 as c_int;
                }
            }
            let st = unsafe {
                crate::maint::merge_exec::sift_rs_maint_merge_segments(
                    index,
                    cr.p[1].cast(),
                    cr.p[2],
                    cr.p[3].cast(),
                    cr.p[4].cast(),
                    1,
                    cr.i[0] as c_int,
                    ptr::null(),
                    ptr::null_mut(),
                    0,
                    1,
                    ptr::null(),
                    ptr::null_mut(),
                    eb,
                )
            };
            #[cfg(feature = "testing")]
            unsafe {
                sift_test_col_refresh_sleep_armed = 0;
            }
            if st != SiftStatus::Ok {
                return st;
            }
            let CpgDirRead {
                snap: after,
                segs: asegs,
                nsegs: ansegs,
                ..
            } = match unsafe { cpg_dir_read(index, eb) } {
                Ok(d) => d,
                Err(st) => return st,
            };
            let mut bn = 0;
            let bsegs = unsafe { sift_r3_dir_segs(cr.p[5], &mut bn) };
            cr.u[0] = unsafe { sift_rs_col_rollup_new_gen(bsegs.cast(), bn, asegs.cast(), ansegs) };
            unsafe { sift_cpg_dir_free(after) };
            SiftStatus::Ok
        }
        9 => {
            let st = unsafe { sift_cpg_maint_unlock(cr.p[0], eb) };
            unsafe { sift_cpg_dir_free(cr.p[1]) };
            st
        }
        10 => {
            crate::pg_value!(unsafe { pg::raw::require_writable(cr.p[0], eb) });
            if cr.b[0] && cr.i[0] < 0 {
                // ERROR

                return unsafe {
                    pg::raw::report(
                        21,
                        i64::from(ERRCODE_INVALID_PARAMETER_VALUE),
                        c"max_segments must not be negative"
                            .as_ptr()
                            .cast_mut()
                            .cast(),
                        core::ptr::null_mut(),
                        core::ptr::null_mut(),
                        eb,
                    )
                    .0
                };
            }
            let mut index = ptr::null_mut();
            crate::try_status!(unsafe {
                crate::col::pg_prim::sift_cpg_col_open_index(
                    cr.u[0] as u32,
                    ROW_EXCLUSIVE_LOCK,
                    &mut index,
                    eb,
                )
            });
            let relid = unsafe { sift_cpg_rel_oid(index) };
            crate::pg_value!(unsafe { pg::raw::check_maintain(u64::from(relid), eb) });

            let db = unsafe { pg::worker_env().0 } as u32;
            let hc = crate::pg_value!(unsafe { pg::raw::col_pagg_hash(index, eb) });
            cr.p[1] = index;
            cr.u[1] = u64::from(db);
            cr.u[2] = hc;
            cr.u[3] = u64::from(relid);
            SiftStatus::Ok
        }
        11 => {
            if cr.b[0] {
                crate::pg_value!(unsafe { pg::raw::col_choices_say(cr.p[0], eb) });
            }
            unsafe { sift_cpg_index_close(cr.p[0], ROW_EXCLUSIVE_LOCK) };
            SiftStatus::Ok
        }
        12 => {
            let index = cr.p[0];
            let rc = crate::pg_value!(unsafe {
                pg::raw::private_relation(
                    index,
                    cr.b[0],
                    crate::col::pg_prim::sift_cpg_mcxt_current().cast(),
                    eb,
                )
            });
            let CpgDirRead {
                snap, segs, nsegs, ..
            } = match unsafe { cpg_dir_read(index, eb) } {
                Ok(d) => d,
                Err(st) => return st,
            };
            cr.p[1] = snap;
            cr.p[2] = segs.cast();
            cr.i[0] = i64::from(nsegs);
            cr.p[3] = rc.2;
            cr.p[4] = rc.4;
            cr.i[1] = i64::from(sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed));
            SiftStatus::Ok
        }
        13 => {
            unsafe { sift_cpg_dir_free(cr.p[0]) };
            SiftStatus::Ok
        }
        14 => unsafe { pg::raw::reader_check_for_interrupts(eb).0 },
        15 => {
            let (st, hc) = unsafe { pg::raw::col_pagg_hash(cr.p[0], eb) };
            if st == SiftStatus::Ok {
                cr.u[0] = hc;
            }
            st
        }
        _ => SiftStatus::Ok,
    }
}

/// SQL SRF/composite body for `sift_col_rollup_counters`.
///
/// # Safety
/// `fcinfo` and `eb` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b3_rollup_counters_sql(
    fcinfo: *mut c_void,
    out_datum: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let sh = match unsafe { rollup_shared_ptr(eb) } {
        Ok(p) => p,
        Err(st) => return st,
    };

    let db = unsafe { pg::worker_env().0 } as u32;
    let (mut waiting, mut busy) = (0, 0);
    let (req, refr, skip, drop) = unsafe {
        b3_spin(sh.cast(), true);
        sift_rs_col_rollup_count_db((*sh).req.as_ptr(), (*sh).nreq, db, &mut waiting, &mut busy);
        let t = (
            (*sh).requested,
            (*sh).refreshed,
            (*sh).skipped,
            (*sh).dropped,
        );
        b3_spin(sh.cast(), false);
        t
    };
    let v: [usize; 6] = [
        req as usize,
        refr as usize,
        skip as usize,
        drop as usize,
        waiting as u32 as usize,
        busy as u32 as usize,
    ];
    let nulls = [false; 6];
    let mut out = 0usize;
    let st = unsafe { sift_cpg_result_row(fcinfo, v.as_ptr(), nulls.as_ptr(), &mut out, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_datum = out };
    }
    st
}

/// SQL SRF body for `sift_col_rollup_queue`.
///
/// # Safety
/// `fcinfo` and `eb` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b3_rollup_queue_sql(
    fcinfo: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let sh = match unsafe { rollup_shared_ptr(eb) } {
        Ok(p) => p,
        Err(st) => return st,
    };

    let db = unsafe { pg::worker_env().0 } as u32;
    let mut lim = ROLLUP_QUEUE;
    let mut rsi = ptr::null_mut();
    crate::try_status!(unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) });
    let mut copy = [RollupReqC {
        db: 0,
        index: 0,
        seg_gen: 0,
        hash: 0,
        units: 0,
        busy: false,
        _pad: [0; 7],
        at: 0,
    }; ROLLUP_QUEUE];
    let mut n = 0usize;
    unsafe {
        b3_spin(sh.cast(), true);
        let nreq = ((*sh).nreq.max(0) as usize).min(ROLLUP_QUEUE);
        for i in 0..nreq {
            if n >= lim {
                break;
            }
            if (*sh).req[i].db == db {
                copy[n] = (*sh).req[i];
                n += 1;
            }
        }
        b3_spin(sh.cast(), false);
    }
    let _ = &mut lim;
    for r in copy.iter().take(n) {
        let tc;

        crate::try_status!(unsafe {
            {
                let (status, value) = pg::raw::cstring_to_text(
                    if r.busy {
                        c"refreshing".as_ptr().cast_mut().cast()
                    } else {
                        c"queued".as_ptr().cast_mut().cast()
                    },
                    eb,
                );
                tc = value;
                status
            }
        });
        let v: [usize; 5] = [
            r.index as usize,
            r.seg_gen as usize,
            r.units as usize,
            r.at as usize,
            tc as usize,
        ];
        let nulls = [false; 5];
        crate::try_status!(unsafe { sift_cpg_srf_put(rsi, v.as_ptr(), nulls.as_ptr(), eb) });
    }
    SiftStatus::Ok
}

/// SQL composite body for `sift_col_arena_status`.
///
/// # Safety
/// `fcinfo` and `eb` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b3_arena_status_sql(
    fcinfo: *mut c_void,
    out_datum: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut vals = [0i64; 9];
    crate::try_status!(unsafe { sift_rs_col_arena_status_vals(vals.as_mut_ptr(), eb) });
    let v: [usize; 9] = [
        vals[0] as i32 as u32 as usize,
        vals[1] as i32 as u32 as usize,
        vals[2] as usize,
        vals[3] as usize,
        vals[4] as usize,
        vals[5] as usize,
        vals[6] as usize,
        vals[7] as i32 as u32 as usize,
        vals[8] as usize,
    ];
    let nulls = [false; 9];
    let mut out = 0usize;
    let st = unsafe { sift_cpg_result_row(fcinfo, v.as_ptr(), nulls.as_ptr(), &mut out, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_datum = out };
    }
    st
}

pub unsafe extern "C" fn sift_col_rollup_worker_main(_main_arg: usize) {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_col_rollup_worker_main()) };
}

unsafe extern "C" fn leaf_label_rs_cb(
    index: *mut c_void,
    d: *const crate::table::col::api::SiftColDef,
) -> *const c_char {
    let dr = unsafe { &*d };
    if !dr.path.is_null() && unsafe { *dr.path } != 0 {
        return dr.path;
    }
    unsafe { crate::keycols::pg_ops::sift_r3_kc_leaf_name(index, dr.attno) }
}

unsafe extern "C" fn rollup_is_done_rs_cb(index: *mut c_void, seg_gen: u64, hash: u32) -> bool {
    unsafe {
        sift_rs_b3_cb_u64(
            5,
            index,
            ptr::null_mut(),
            ptr::null_mut(),
            seg_gen,
            u64::from(hash),
        ) != 0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_caps(
    index: *mut c_void,
    add: crate::root::rollup_orch::ChoiceFn,
    ctx: *mut c_void,
) {
    unsafe {
        pg_result(index, || {
            sift_rs_col_caps_entry(index, leaf_label_rs_cb, add, ctx)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_refresh(fcinfo: *mut c_void) -> usize {
    let mut out = 0usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let oid = sift_cpg_arg_oid(fcinfo, 0);
            let max_s = if sift_cpg_arg_isnull(fcinfo, 1) {
                i32::MAX
            } else {
                sift_cpg_arg_i32(fcinfo, 1)
            };
            let (mut done, mut left) = (0, 0);
            let st =
                sift_rs_col_f1_refresh(oid, max_s, rollup_is_done_rs_cb, &mut done, &mut left, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            let v: [usize; 2] = [done as u32 as usize, left as u32 as usize];
            let nulls = [false; 2];
            sift_cpg_result_row(fcinfo, v.as_ptr(), nulls.as_ptr(), &mut out, eb)
        });
    }
    out
}
