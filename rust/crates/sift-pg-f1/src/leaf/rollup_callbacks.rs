use crate::abi::bm::SIFT_COL_FORMAT_TAGS;
use crate::abi::consts::{ERRCODE_INVALID_PARAMETER_VALUE, ROW_EXCLUSIVE_LOCK, SIFT_JOB_ROLLUP};
use crate::col::pg_prim::{
    sift_cpg_arg_i32, sift_cpg_arg_isnull, sift_cpg_arg_oid, sift_cpg_dir_free,
    sift_cpg_index_close, sift_cpg_maint_lock, sift_cpg_maint_unlock, sift_cpg_now_ts,
    sift_cpg_rel_oid, sift_cpg_result_row, sift_cpg_srf_init, sift_cpg_srf_put,
};
use crate::common::host_out;
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;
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
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostCallInfo, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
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
            pg::spin_acquire(lock_ptr.cast())
        } else {
            pg::spin_release(lock_ptr.cast())
        }
    };
}
unsafe fn rollup_shared_ptr(eb: *mut SiftErrBuf) -> Result<*mut RollupSharedC, SiftStatus> {
    unsafe {
        let p = pg::rollup_shared_ptr() as usize as *mut RollupSharedC;
        if !p.is_null() {
            return Ok(p);
        }
        let (st, c) = pg::raw::dsm_join(size_of::<RollupSharedC>() as u64, eb);
        st.into_result()?;
        Ok(c as *mut RollupSharedC)
    }
}
unsafe fn rollup_remember_done(
    index: u32,
    seg_gen: u64,
    hash: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sh = sift_pg_base::try_status!(value, rollup_shared_ptr(eb));
        {
            b3_spin(sh.cast(), true);
            let pos = (*sh).donepos as usize;
            (*sh).done[pos] = RollupDoneC {
                index,
                _pad0: 0,
                seg_gen,
                hash,
                _pad1: 0,
            };
            (*sh).donepos = ((pos + 1) % ROLLUP_DONE) as i32;
            (*sh).ndone = ((*sh).ndone + 1).min(ROLLUP_DONE as i32);
            b3_spin(sh.cast(), false);
        }
        SiftStatus::Ok
    }
}
pub unsafe extern "C" fn sift_rs_b3_cb_void(
    id: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    _p2: *mut c_void,
    a: u64,
    b: u64,
) {
    unsafe {
        match id {
            4 => {
                let sh = pg::rollup_shared_ptr() as usize as *mut RollupSharedC;
                if sh.is_null() {
                    return;
                }
                let (db, lim) = (b as u32, ROLLUP_WORKERS as i32);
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
            6 => crate::leaf::write_buffer_hooks::wbuf_or_ovf_cb_rs(p0, p1.cast()),
            7 => crate::leaf::write_buffer_hooks::wbuf_set_ref_cb_rs(p0, p1),
            9 => crate::leaf::write_buffer_hooks::wbuf_arena_init_cb_rs(p0.cast(), a as i32),
            10 => {
                sift_pg_base::zero::zero_slice(p0.cast::<u8>(), size_of::<RollupSharedC>());
            }
            _ => {}
        }
    }
}
pub unsafe extern "C" fn sift_rs_b3_cb_u64(
    id: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    a: u64,
    b: u64,
) -> u64 {
    unsafe {
        match id {
            2 => crate::leaf::scan_visibility::dv_unit_cb_rs(p0.cast(), p1.cast(), a as u32)
                as usize as u64,
            3 => u64::from(crate::leaf::predicate_hooks::bound_keys_cb_rs(
                a as i64 as i32,
                p0.cast_const().cast(),
                p1.cast(),
                p2.cast(),
                b as usize as *mut bool,
            )),
            5 => {
                let mut done = false;
                pg_global::call(|eb| {
                    let sh = sift_pg_base::try_status!(value, rollup_shared_ptr(eb));
                    let idx_oid = sift_cpg_rel_oid(p0.cast());
                    b3_spin(sh.cast(), true);
                    done = sift_rs_col_rollup_is_done(
                        opt_slice((*sh).done.as_ptr(), (*sh).ndone.max(0) as usize),
                        idx_oid,
                        a,
                        b as u32,
                    );
                    b3_spin(sh.cast(), false);
                    SiftStatus::Ok
                });
                u64::from(done)
            }
            8 => {
                let first_only = a != 0;
                let mut rows = 0u64;
                pg_result(p0.cast(), || {
                    sift_rs_wbuf_count_rows(p0.cast(), p1.cast(), first_only, &mut rows)
                });
                if first_only {
                    u64::from(rows > 0)
                } else {
                    u64::from(rows >= 74496 / 4)
                }
            }
            _ => 0,
        }
    }
}
pub(crate) unsafe fn register_rollup() -> Result<Option<u32>, SiftError> {
    let rc =
        unsafe { pg::run(|eb| pg::raw::rollup_register(size_of::<RollupSharedC>() as u64, eb))? };
    Ok((!rc.0.is_null()).then_some(rc.1 as u32))
}
pub(crate) unsafe fn pop_request(db: u32, index: u32) -> Result<Option<RollupReqC>, SiftError> {
    let mut eb = SiftErrBuf::default();
    let sh =
        unsafe { rollup_shared_ptr(&mut eb) }.map_err(|st| crate::guard::err_from_buf(st, &eb))?;
    unsafe {
        b3_spin(sh.cast(), true);
        let idx = sift_rs_col_rollup_find_pop((*sh).req.as_ptr(), (*sh).nreq, db, index);
        let out = if idx >= 0 {
            (*sh).req[idx as usize].busy = true;
            Some((*sh).req[idx as usize])
        } else {
            None
        };
        b3_spin(sh.cast(), false);
        Ok(out)
    }
}
pub(crate) unsafe fn finish_request(
    r: &RollupReqC,
    done: bool,
    newgen: u64,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    let sh =
        unsafe { rollup_shared_ptr(&mut eb) }.map_err(|st| crate::guard::err_from_buf(st, &eb))?;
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
            if done {
                (*sh).refreshed += i64::from((*sh).req[i].units);
            } else {
                (*sh).skipped += i64::from((*sh).req[i].units);
            }
            (*sh).nreq -= 1;
            (*sh).req[i] = (*sh).req[(*sh).nreq as usize];
        }
        b3_spin(sh.cast(), false);
    }
    if done && newgen != 0 {
        return unsafe { host_result!(rollup_remember_done(r.index, newgen, r.hash)) };
    }
    Ok(())
}
pub(crate) unsafe fn remember_done_req(
    index: u32,
    seg_gen: u64,
    hash: u32,
) -> Result<(), SiftError> {
    unsafe { host_result!(rollup_remember_done(index, seg_gen, hash)) }
}
pub(crate) unsafe fn run_request(r: &RollupReqC) -> Result<(bool, bool, u64), SiftError> {
    let rc = unsafe {
        pg::run(|eb| {
            pg::raw::rollup_transaction(u64::from(r.index), ptr::from_ref(r).cast_mut().cast(), eb)
        })?
    };
    Ok((rc.1, rc.2, rc.3))
}
pub(crate) unsafe fn begin_refresh(
    index_oid: u32,
    hash: u32,
    name_slot: *mut *const c_char,
    rcx: *mut c_void,
) -> Result<(*mut HostRel, bool, i64), SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::set_current_statement_start_timestamp(eb))?;
        let index = pg::run(|eb| {
            pg::raw::try_open_index(u64::from(index_oid), i64::from(ROW_EXCLUSIVE_LOCK), eb)
        })?;
        let mut ok = false;
        if !index.is_null() {
            let q = pg::index_state(index);
            let minor = sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
            if q.1 && pg::recovery_in_progress() == 0 && minor >= i32::from(SIFT_COL_FORMAT_TAGS) {
                ok = (pg::run(|eb| pg::raw::col_pagg_hash(index, eb))? as u32) == hash;
            }
        }
        let mut start = 0i64;
        if ok {
            start = sift_cpg_now_ts();
            let q = pg::index_state(index);
            let sc = pg::run(|eb| pg::raw::memory_context_strdup(rcx.cast(), q.3, eb))?;
            *name_slot = sc as usize as *const c_char;
        }
        Ok((index, ok, start))
    }
}
pub(crate) unsafe fn finish_refresh(
    index: *mut HostRel,
    ok: bool,
    start: i64,
) -> Result<(), SiftError> {
    unsafe {
        if ok {
            pg::run(|eb| pg::raw::worker_ok(index.cast(), i64::from(SIFT_JOB_ROLLUP), start, eb))?;
        }
        if !index.is_null() {
            sift_cpg_index_close(index, ROW_EXCLUSIVE_LOCK);
        }
        pg::run(|eb| pg::raw::commit_transaction_command(eb))
    }
}
pub(crate) struct RollupSnapshot {
    pub(crate) schema: *mut crate::table::col::api::SiftColSchema,
    pub(crate) policy: *mut c_void,
    pub(crate) pagg: *mut crate::pagg::types::SiftCPaggSpecC,
    pub(crate) snap: *mut sift_abi::handles::SiftDirSnapshot,
    pub(crate) segs: *mut crate::bm25::SiftSegEntry,
    pub(crate) nsegs: c_int,
    pub(crate) minor: c_int,
}
pub(crate) unsafe fn read_snapshot(
    index: *mut HostRel,
    private_rel: bool,
    refresh: bool,
) -> Result<RollupSnapshot, SiftError> {
    unsafe {
        if refresh {
            host_result!(sift_cpg_maint_lock(index, true, ptr::null_mut()))?;
        }
        let rc = pg::run(|eb| {
            pg::raw::private_relation(
                index.cast(),
                refresh || private_rel,
                crate::col::pg_prim::sift_cpg_mcxt_current().cast(),
                eb,
            )
        })?;
        let mut eb = SiftErrBuf::default();
        let CpgDirRead {
            snap, segs, nsegs, ..
        } = cpg_dir_read(index, &mut eb).map_err(|st| crate::guard::err_from_buf(st, &eb))?;
        Ok(RollupSnapshot {
            schema: rc.2.cast(),
            policy: rc.3.cast(),
            pagg: rc.4.cast(),
            snap,
            segs,
            nsegs,
            minor: sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed),
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn refresh_segment_op(
    index: *mut HostRel,
    schema: *mut crate::table::col::api::SiftColSchema,
    policy: *mut c_void,
    pagg: *mut crate::pagg::types::SiftCPaggSpecC,
    entry: *mut crate::bm25::SiftSegEntry,
    snap: *mut sift_abi::handles::SiftDirSnapshot,
    minor: c_int,
) -> Result<u64, SiftError> {
    unsafe {
        #[cfg(feature = "testing")]
        {
            let tq = pg::rollup_test_flags(ptr::null_mut());
            crate::maint::sift_test_col_rollup_panic_armed
                .store(tq.1 as i32, core::sync::atomic::Ordering::Relaxed);
            crate::maint::sift_test_col_refresh_sleep_armed
                .store(tq.2 as i32, core::sync::atomic::Ordering::Relaxed);
        }
        let res = host_result!(crate::maint::merge::exec::sift_rs_maint_merge_segments(
            index,
            schema,
            policy,
            pagg,
            entry,
            1,
            minor,
            ptr::null(),
            ptr::null_mut(),
            0,
            1,
            ptr::null(),
            ptr::null_mut()
        ));
        #[cfg(feature = "testing")]
        crate::maint::sift_test_col_refresh_sleep_armed
            .store(0, core::sync::atomic::Ordering::Relaxed);
        res?;
        let mut eb = SiftErrBuf::default();
        let CpgDirRead {
            snap: after,
            segs: asegs,
            nsegs: ansegs,
            ..
        } = cpg_dir_read(index, &mut eb).map_err(|st| crate::guard::err_from_buf(st, &eb))?;
        let mut bn = 0;
        let bsegs = sift_r3_dir_segs(snap.cast(), &mut bn);
        let new_gen = sift_rs_col_rollup_new_gen(bsegs, bn, asegs, ansegs);
        sift_cpg_dir_free(after);
        Ok(new_gen)
    }
}
pub(crate) unsafe fn unlock_snapshot(
    index: *mut HostRel,
    snap: *mut sift_abi::handles::SiftDirSnapshot,
) -> Result<(), SiftError> {
    let res = unsafe { host_result!(sift_cpg_maint_unlock(index)) };
    unsafe { sift_cpg_dir_free(snap) };
    res
}
pub(crate) unsafe fn open_index_for_rollup(
    fn_name: &'static core::ffi::CStr,
    index_oid: u32,
    check_limit: Option<i32>,
) -> Result<(*mut HostRel, u32, u32, u32), SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::require_writable(fn_name.as_ptr().cast_mut().cast(), eb))?;
        if let Some(lim) = check_limit
            && lim < 0
        {
            pg::run(|eb| {
                pg::raw::report(
                    21,
                    i64::from(ERRCODE_INVALID_PARAMETER_VALUE),
                    c"max_segments must not be negative"
                        .as_ptr()
                        .cast_mut()
                        .cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    eb,
                )
            })?;
        }
        let index = host_out(ptr::null_mut(), |o, eb| {
            crate::col::pg_prim::sift_cpg_col_open_index(index_oid, ROW_EXCLUSIVE_LOCK, o, eb)
        })?;
        let relid = sift_cpg_rel_oid(index);
        pg::run(|eb| pg::raw::check_maintain(u64::from(relid), eb))?;
        let db = pg::worker_env().0 as u32;
        let hc = pg::run(|eb| pg::raw::col_pagg_hash(index.cast(), eb))? as u32;
        Ok((index, db, hc, relid))
    }
}
pub(crate) unsafe fn close_index_for_rollup(
    index: *mut HostRel,
    say_choices: bool,
) -> Result<(), SiftError> {
    unsafe {
        if say_choices {
            pg::run(|eb| pg::raw::col_choices_say(index.cast(), eb))?;
        }
        sift_cpg_index_close(index, ROW_EXCLUSIVE_LOCK);
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_b3_rollup_counters_sql(
    fcinfo: *mut HostCallInfo,
    out_datum: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sh = sift_pg_base::try_status!(value, rollup_shared_ptr(eb));
        let db = pg::worker_env().0 as u32;
        let (mut waiting, mut busy) = (0, 0);
        let (req, refr, skip, drop) = {
            b3_spin(sh.cast(), true);
            sift_rs_col_rollup_count_db(
                opt_slice((*sh).req.as_ptr(), (*sh).nreq.max(0) as usize),
                db,
                &mut waiting,
                &mut busy,
            );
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
        let st = sift_cpg_result_row(fcinfo, v.as_ptr(), nulls.as_ptr(), &mut out, eb);
        if st == SiftStatus::Ok {
            *out_datum = out;
        }
        st
    }
}
pub unsafe extern "C" fn sift_rs_b3_rollup_queue_sql(
    fcinfo: *mut HostCallInfo,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_catch_or!(sift_abi::SiftStatus::ErrPanic, {
    unsafe {
        let sh = sift_pg_base::try_status!(value, rollup_shared_ptr(eb));
        let db = pg::worker_env().0 as u32;
        let (mut lim, mut rsi) = (ROLLUP_QUEUE, ptr::null_mut());
        crate::try_status!(sift_cpg_srf_init(fcinfo, &mut rsi, eb));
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
        {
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
            crate::try_status!({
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
            });
            let v: [usize; 5] = [
                r.index as usize,
                r.seg_gen as usize,
                r.units as usize,
                r.at as usize,
                tc as usize,
            ];
            let nulls = [false; 5];
            crate::try_status!(sift_cpg_srf_put(rsi, v.as_ptr(), nulls.as_ptr(), eb));
        }
        SiftStatus::Ok
    }
})
}
pub unsafe extern "C" fn sift_rs_b3_arena_status_sql(
    fcinfo: *mut HostCallInfo,
    out_datum: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_catch_or!(sift_abi::SiftStatus::ErrPanic, {
    unsafe {
        let mut vals = [0i64; 9];
        crate::try_status!(sift_rs_col_arena_status_vals(vals.as_mut_ptr(), &mut *eb));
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
        let st = sift_cpg_result_row(fcinfo, v.as_ptr(), nulls.as_ptr(), &mut out, eb);
        if st == SiftStatus::Ok {
            *out_datum = out;
        }
        st
    }
})
}
pub unsafe extern "C" fn sift_col_rollup_worker_main(_main_arg: usize) {
    unsafe { pg_global::result(|| sift_rs_col_rollup_worker_main()) };
}
unsafe fn leaf_label_rs_cb(
    index: *mut HostRel,
    d: *const crate::table::col::api::SiftColDef,
) -> *const c_char {
    let dr = unsafe { &*d };
    if !dr.path.is_null() && unsafe { *dr.path } != 0 {
        return dr.path;
    }
    unsafe { crate::keycols::pg::sift_r3_kc_leaf_name(index, dr.attno) }
}
unsafe fn rollup_is_done_rs_cb(index: *mut HostRel, seg_gen: u64, hash: u32) -> bool {
    unsafe {
        sift_rs_b3_cb_u64(
            5,
            index.cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            seg_gen,
            u64::from(hash),
        ) != 0
    }
}
pub unsafe extern "C" fn sift_col_caps(
    index: *mut HostRel,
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
pub unsafe extern "C" fn sift_col_f1_refresh(fcinfo: *mut HostCallInfo) -> usize {
    let mut out = 0usize;
    unsafe {
        pg_global::call(|eb| {
            let oid = sift_cpg_arg_oid(fcinfo, 0);
            let max_s = if sift_cpg_arg_isnull(fcinfo, 1) {
                i32::MAX
            } else {
                sift_cpg_arg_i32(fcinfo, 1)
            };
            let (mut done, mut left) = (0, 0);
            crate::try_status!(crate::guard::run_ffi(eb, || {
                sift_rs_col_f1_refresh(oid, max_s, rollup_is_done_rs_cb, &mut done, &mut left)
            }));
            let v: [usize; 2] = [done as u32 as usize, left as u32 as usize];
            let nulls = [false; 2];
            sift_cpg_result_row(fcinfo, v.as_ptr(), nulls.as_ptr(), &mut out, eb)
        });
    }
    out
}
