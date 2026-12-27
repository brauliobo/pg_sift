//! Leak and memtrack SQL tests and runtime telemetry hooks (`#[cfg(feature = "testing")]`),
//! replacing `src/host_pg/core_test_mem_pg.c`.

use crate::crt::test::TestMaintenance;
use crate::crt::test::TestMemory;
use crate::crt::test::TestRelation;
use crate::crt::test::TestRoot;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_pg_base::pg_leaf;

use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf, SiftStatus};
use sift_col_am::memtrack_telemetry::{assert_limit_bytes, classify_leak_kind};

use crate::abi::consts::ERRCODE_INTERNAL_ERROR;
use crate::crt::host::memory_transactions::sift_r3_host_hash_mem_limit;
use crate::crt::host::shm_budget::sift_shm_mem_admitted;
use crate::crt::memtrack::{sift_mem_end, sift_mem_used};
use crate::crt::memtrack_telemetry::{
    sift_rs_memt_begin, sift_rs_memt_dump_kinds, sift_rs_memt_dump_trace, sift_rs_memt_kinds_add,
    sift_rs_memt_kinds_drop, sift_rs_memt_kinds_new, sift_rs_memt_kinds_top,
    sift_rs_memt_mark_count, sift_rs_memt_mark_get, sift_rs_memt_note, sift_rs_memt_reset,
};
use crate::crt::pg_rs_call;
use crate::crt::test::CtResult;
use crate::crt::test::ct_err;
use crate::crt::test::fc_bool;
use crate::crt::test::fc_i32;
use crate::crt::test::fc_oid;
use crate::crt::test::fc_text;
use crate::crt::test::res_row;
use crate::crt::test::sift_core_test_guc_var;
use crate::crt::test::srf_init;
use crate::crt::test::srf_per_query_mcxt;
use crate::crt::test::srf_put;
use crate::crt::test::text_datum;
use crate::f1::store::host::{PG_ELEVEL_ERROR, PG_ELEVEL_LOG, raise_ereport, switch_mcxt};

const SIFT_TEST_PHASE_AGG_INPUT: i64 = 111;
const SIFT_TEST_PHASE_AGG_HANDOFF: i64 = 112;
const SIFT_TEST_PHASE_MEM_SLOTS: i64 = 113;
const SIFT_PAR_BUDGET_MIN_SLICE: u64 = 64 * 1024;

static EXIT_HOOK_REG: AtomicBool = AtomicBool::new(false);

use crate::crt::memtrack::CMemTracker;
const _: () = assert!(core::mem::size_of::<CMemTracker>() == 112);

#[repr(C)]
#[derive(Default)]
struct CRssReport {
    rss_before: u64,
    rss_after: u64,
    released: u64,
    budget: u64,
    trimmed: bool,
    _pad: [u8; 7],
}

fn tracker_args(op: u32) -> TestMemory {
    let a = pg_leaf!(TestMemory; n1: op, n0: 6);
    a
}

fn mcxt_info(
    cx: *mut HostMemCtx,
    recursive: bool,
    err: *mut SiftErrBuf,
) -> CtResult<(*mut c_void, *mut c_void, String, bool, u64, *mut c_void)> {
    let mut a = pg_leaf!(TestMemory; n0: 1, p0: cx, b1: recursive, b0: false);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    let name = if a.p3.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(a.p3.cast::<c_char>()) }
            .to_string_lossy()
            .into_owned()
    };
    Ok((a.p1, a.p2, name, a.b0, a.u0, a.p4))
}

fn report_contexts_rs(parent: *mut c_void, parent_name: &str, err: *mut SiftErrBuf) {
    let Ok((mut cx, _, _, _, _, _)) = mcxt_info(parent.cast(), false, err) else {
        return;
    };
    while !cx.is_null() {
        let Ok((_, next, name, is_msg, alloc_rec, _)) = mcxt_info(cx.cast(), true, err) else {
            break;
        };
        if !is_msg && !name.starts_with("sift cache") {
            if name.starts_with("sift") {
                let msg = format!(
                    "sift leak: memory context \"{name}\" ({alloc_rec} bytes) still allocated in \"{parent_name}\" at backend exit"
                );
                let _ = raise_ereport(PG_ELEVEL_LOG, 0, &msg, None, None, err);
            }
            report_contexts_rs(cx, &name, err);
        }
        cx = next;
    }
}

pub(crate) fn leaked_contexts_exit_cb() {
    let mut eb = SiftErrBuf::zeroed();
    if let Ok((_, _, name, _, _, _)) = mcxt_info(ptr::null_mut(), false, &mut eb) {
        if !name.is_empty() {
            report_contexts_rs(ptr::null_mut(), &name, &mut eb);
        }
    }
}

pub(crate) fn log_marks_exit_cb() {
    let mut eb = SiftErrBuf::zeroed();
    let n = sift_rs_memt_mark_count();
    for i in 0..n {
        let mut name: [c_char; 64] = [0; 64];
        let mut par: [c_char; 64] = [0; 64];
        let mut hp = false;
        let mut v = [0u64; 5];
        if unsafe {
            sift_rs_memt_mark_get(
                i,
                name.as_mut_ptr(),
                name.len(),
                par.as_mut_ptr(),
                par.len(),
                &mut hp,
                v.as_mut_ptr(),
            )
        } {
            let ns = unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy();
            let msg = format!(
                "SIFTMEM_SCOPE name={ns} peak={} budget={} checks={}",
                v[0], v[1], v[3]
            );
            let _ = raise_ereport(PG_ELEVEL_LOG, 0, &msg, None, None, &mut eb);
        }
    }
}

fn ensure_exit_hook(err: *mut SiftErrBuf) {
    if !EXIT_HOOK_REG.swap(true, Ordering::Relaxed) {
        let mut a = pg_leaf!(TestMemory; n1: 1, n0: 0);
        let _ = crate::crt::test::checked(unsafe { a.call(err) });
    }
}

fn walk_kinds_rs(cx: *mut c_void, k: *mut c_void, err: *mut SiftErrBuf) {
    let Ok((mut child, _, name, _, alloc_self, _)) = mcxt_info(cx.cast(), false, err) else {
        return;
    };
    let cname = std::ffi::CString::new(name).unwrap_or_default();
    unsafe { sift_rs_memt_kinds_add(k, cname.as_ptr(), alloc_self) };
    while !child.is_null() {
        walk_kinds_rs(child, k, err);
        let Ok((_, next, _, _, _, _)) = mcxt_info(child.cast(), false, err) else {
            break;
        };
        child = next;
    }
}

fn phase_gate_val() -> i32 {
    unsafe { *sift_core_test_guc_var(84).cast::<i32>() }
}

fn my_pid(err: *mut SiftErrBuf) -> i32 {
    let mut a = pg_leaf!(TestMaintenance; n0: 6);
    let _ = crate::crt::test::checked(unsafe { a.call(err) });
    a.n2 as i32
}

fn serial_tracker(t: &CMemTracker, err: *mut SiftErrBuf) -> bool {
    if phase_gate_val() == 0 || t.name.is_null() || t.root_cx.is_null() {
        return false;
    }
    let tname = unsafe { CStr::from_ptr(t.name) }.to_str().unwrap_or("");
    if tname != "agg_group" {
        return false;
    }
    mcxt_info(t.root_cx, false, err).is_ok_and(|(_, _, n, _, _, _)| n == "sift agg groups")
}

pub(crate) fn serial_release_cb(arg: *mut c_void) {
    let mut eb = SiftErrBuf::zeroed();
    let bytes = mcxt_info(arg.cast(), true, &mut eb).map_or(0, |x| x.4);
    let msg = format!(
        "ADMIT {} {} free bytes={bytes}",
        phase_gate_val(),
        my_pid(&mut eb)
    );
    let _ = raise_ereport(PG_ELEVEL_LOG, 0, &msg, None, None, &mut eb);
}

fn serial_checkpoint(t: &CMemTracker, handoff: bool, err: *mut SiftErrBuf) -> CtResult<()> {
    let parent_name = if t.parent.is_null() {
        "none".to_owned()
    } else {
        unsafe { CStr::from_ptr((*t.parent).name) }
            .to_string_lossy()
            .into_owned()
    };
    let (_, _, _, _, live, pcx) = mcxt_info(t.root_cx, true, err)?;
    let query = mcxt_info(pcx.cast(), true, err).map_or(0, |x| x.4);
    let msg = format!(
        "ADMIT {} {} {} owner=serial parent={parent_name} request={} grant={} class={} live={live} query={query}",
        phase_gate_val(),
        my_pid(err),
        if handoff { "handoff" } else { "input" },
        sift_r3_host_hash_mem_limit(),
        t.budget,
        t.cls
    );
    let _ = raise_ereport(PG_ELEVEL_LOG, 0, &msg, None, None, err);
    let mut wa = pg_leaf!(TestMaintenance; n1: 1, n0: 7);
    wa.i0 = if handoff {
        SIFT_TEST_PHASE_AGG_HANDOFF
    } else {
        SIFT_TEST_PHASE_AGG_INPUT
    };
    crate::crt::test::checked(unsafe { wa.call(err) })
}

fn note_tree_rs(
    name: *const c_char,
    root_cx: *mut HostMemCtx,
    used: usize,
    budget: usize,
    census_only: bool,
    err: *mut SiftErrBuf,
) {
    let kinds_on = unsafe { *sift_core_test_guc_var(47).cast::<bool>() };
    let trace_on = unsafe { *sift_core_test_guc_var(48).cast::<bool>() };
    ensure_exit_hook(err);
    let k = if kinds_on || trace_on {
        sift_rs_memt_kinds_new()
    } else {
        ptr::null_mut()
    };
    if !k.is_null() {
        walk_kinds_rs(root_cx.cast(), k, err);
    }
    unsafe {
        sift_rs_memt_note(
            name,
            used as u64,
            budget as u64,
            k,
            kinds_on,
            trace_on,
            census_only,
        );
        sift_rs_memt_kinds_drop(k);
    }
}

pub unsafe fn sift_leak_test_init() {
    let mut eb = SiftErrBuf::zeroed();
    let mut a = pg_leaf!(TestMemory; n1: 0, n0: 0);
    let _ = crate::crt::test::checked(unsafe { a.call(&mut eb) });
}

pub unsafe fn sift_memtrack_begin(t_ptr: *mut c_void) {
    let t = unsafe { &*(t_ptr.cast::<CMemTracker>()) };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            ensure_exit_hook(eb);
            if serial_tracker(t, eb) {
                let mut ca = tracker_args(6);
                ca.p0 = t.root_cx.cast();
                if let Err(st) = crate::crt::test::checked(ca.call(eb)) {
                    return st;
                }
                if let Err(st) = serial_checkpoint(t, false, eb) {
                    return st;
                }
            }
            let par = if t.parent.is_null() {
                ptr::null()
            } else {
                (*t.parent).name
            };
            sift_rs_memt_begin(t.name, t.budget as u64, par);
            SiftStatus::Ok
        });
    }
}

pub unsafe fn sift_memtrack_note(t_ptr: *mut c_void, used: usize) {
    let t = unsafe { &*(t_ptr.cast::<CMemTracker>()) };
    let mut eb = SiftErrBuf::zeroed();
    note_tree_rs(t.name, t.root_cx, used, t.budget, false, &mut eb);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_assert_sample(t_ptr: *mut HostMemTracker) {
    let check_on = unsafe { *sift_core_test_guc_var(49).cast::<bool>() };
    if !check_on {
        return;
    }
    let scale = unsafe { *sift_core_test_guc_var(118).cast::<f64>() };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let used = sift_mem_used(t_ptr.cast());
            let t = &*t_ptr.cast::<CMemTracker>();
            let tname = CStr::from_ptr(t.name).to_str().unwrap_or("");
            let limit = assert_limit_bytes(tname, t.budget as u64, scale) as usize;
            if used > limit {
                let k = sift_rs_memt_kinds_new();
                let mut top: [c_char; 512] = [0; 512];
                walk_kinds_rs(t.root_cx.cast(), k, eb);
                sift_rs_memt_kinds_top(k, top.as_mut_ptr(), top.len());
                sift_rs_memt_kinds_drop(k);
                let top_s = CStr::from_ptr(top.as_ptr()).to_string_lossy();
                let msg = format!("sift memory budget exceeded: {tname}: {used} > {limit} bytes");
                let det = format!(
                    "The largest kinds of context of the tracker, in bytes and instances: {top_s}."
                );
                return raise_ereport(
                    PG_ELEVEL_ERROR,
                    ERRCODE_INTERNAL_ERROR,
                    &msg,
                    Some(&det),
                    None,
                    eb,
                );
            }
            let kinds_on = *sift_core_test_guc_var(47).cast::<bool>();
            let trace_on = *sift_core_test_guc_var(48).cast::<bool>();
            if !t.parent.is_null() && (kinds_on || trace_on) {
                let p = &*t.parent;
                let pused = mcxt_info(p.root_cx, true, eb).map_or(0, |x| x.4) as usize;
                note_tree_rs(p.name, p.root_cx, pused, 0, true, eb);
            }
            SiftStatus::Ok
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_assert_within(t_ptr: *mut HostMemTracker) {
    let t = unsafe { &*(t_ptr.cast::<CMemTracker>()) };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            if serial_tracker(t, eb) {
                if let Err(st) = serial_checkpoint(t, true, eb) {
                    return st;
                }
            }
            SiftStatus::Ok
        });
        sift_mem_assert_sample(t_ptr);
    }
}

unsafe extern "C" fn emit_trace_cb(
    fc: *mut c_void,
    scope: *const c_char,
    seq: u64,
    kind: *const c_char,
    bytes: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s = unsafe { CStr::from_ptr(scope) }.to_string_lossy();
    let k = unsafe { CStr::from_ptr(kind) }.to_string_lossy();
    let Ok(sd) = text_datum(&s, err) else {
        return SiftStatus::ErrHostPropagate;
    };
    let Ok(kd) = text_datum(&k, err) else {
        return SiftStatus::ErrHostPropagate;
    };
    srf_put(fc.cast(), &[sd, seq, kd, bytes], &[false; 4], err)
        .err()
        .unwrap_or(SiftStatus::Ok)
}

unsafe extern "C" fn emit_kind_cb(
    fc: *mut c_void,
    scope: *const c_char,
    kind: *const c_char,
    cnt: i64,
    bytes: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s = unsafe { CStr::from_ptr(scope) }.to_string_lossy();
    let k = unsafe { CStr::from_ptr(kind) }.to_string_lossy();
    let Ok(sd) = text_datum(&s, err) else {
        return SiftStatus::ErrHostPropagate;
    };
    let Ok(kd) = text_datum(&k, err) else {
        return SiftStatus::ErrHostPropagate;
    };
    srf_put(fc.cast(), &[sd, kd, cnt as u64, bytes], &[false; 4], err)
        .err()
        .unwrap_or(SiftStatus::Ok)
}

pub(crate) fn dispatch(id: u32, fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<Option<u64>> {
    match id {
        49 => {
            let kind = fc_text(fc.cast(), 0, err)?;
            let relid = fc_oid(fc.cast(), 1, err)?;
            let cls = classify_leak_kind(&kind);
            if cls <= 0 {
                return Err(ct_err(&format!("unknown leak kind \"{kind}\""), err));
            }
            let mut oa = pg_leaf!(TestRelation; n1: relid, n0: 0, i0: 1, b0: false);
            crate::crt::test::checked(unsafe { oa.call(err) })?;
            let mut ca = pg_leaf!(TestRelation; n0: 1, p0: oa.p0, i0: 1);
            crate::crt::test::checked(unsafe { ca.call(err) })?;
            let mut a = pg_leaf!(TestMemory; n2: relid, n1: cls as u32, n0: 2);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            Ok(Some(0))
        }
        50 => {
            let mut a = pg_leaf!(TestMemory; n0: 3, b0: fc_bool(fc.cast(), 0, err)?);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            if !a.b1 {
                return Ok(None);
            }
            text_datum(
                &format!("arena={} inuse={} free={} mmap={}", a.u0, a.u1, a.u2, a.u3),
                err,
            )
            .map(Some)
        }
        51 => {
            let mut a = pg_leaf!(TestMemory; n0: 4);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            Ok(Some(0))
        }
        52 | 53 => {
            let mut a = pg_leaf!(TestMemory; n0: 5, b0: id == 53);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            Ok(Some(a.i0 as u64))
        }
        54 => {
            let relid = fc_oid(fc.cast(), 0, err)?;
            let n = fc_i32(fc.cast(), 1, err)?;
            for _ in 0..n {
                let mut ctx = [0u8; 256];
                let mut a = pg_leaf!(TestRoot; n2: relid, n1: 1, n0: 7, p0: ctx.as_mut_ptr());
                crate::crt::test::checked(unsafe { a.call(err) })?;
                a.n1 = 3;
                crate::crt::test::checked(unsafe { a.call(err) })?;
                a.n1 = 2;
                crate::crt::test::checked(unsafe { a.call(err) })?;
            }
            Ok(Some(0))
        }
        55 => {
            srf_init(fc.cast(), err)?;
            let old = switch_mcxt(srf_per_query_mcxt(fc.cast(), err)?.cast());
            let nm = sift_rs_memt_mark_count();
            let r: CtResult<()> = (|| {
                for i in 0..nm {
                    let mut name: [c_char; 64] = [0; 64];
                    let mut par: [c_char; 64] = [0; 64];
                    let mut hp = false;
                    let mut v = [0u64; 5];
                    if !unsafe {
                        sift_rs_memt_mark_get(
                            i,
                            name.as_mut_ptr(),
                            name.len(),
                            par.as_mut_ptr(),
                            par.len(),
                            &mut hp,
                            v.as_mut_ptr(),
                        )
                    } {
                        continue;
                    }
                    let ns = unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy();
                    let ps = if hp {
                        text_datum(
                            &unsafe { CStr::from_ptr(par.as_ptr()) }.to_string_lossy(),
                            err,
                        )?
                    } else {
                        0
                    };
                    srf_put(
                        fc.cast(),
                        &[text_datum(&ns, err)?, v[0], v[1], v[2], v[3], ps],
                        &[false, false, false, false, false, !hp],
                        err,
                    )?;
                }
                Ok(())
            })();
            switch_mcxt(old);
            r?;
            if fc_bool(fc.cast(), 0, err)? {
                sift_rs_memt_reset();
            }
            Ok(Some(0))
        }
        56 | 57 => {
            srf_init(fc.cast(), err)?;
            let old = switch_mcxt(srf_per_query_mcxt(fc.cast(), err)?.cast());
            let st = if id == 56 {
                unsafe { sift_rs_memt_dump_kinds(fc, emit_kind_cb, err) }
            } else {
                unsafe { sift_rs_memt_dump_trace(fc, emit_trace_cb, err) }
            };
            switch_mcxt(old);
            if st.is_ok() { Ok(Some(0)) } else { Err(st) }
        }
        58 => Ok(Some(sift_shm_mem_admitted() as u64)),
        59 => run_mem_admission(fc, err).map(|()| Some(0)),
        60 => {
            let alloc_kb = fc_i32(fc.cast(), 0, err)?;
            if alloc_kb > 0 {
                let nchunks = (alloc_kb / 32).max(1) as usize;
                let mut chunks: Vec<Vec<u8>> = Vec::with_capacity(nchunks);
                for i in 0..nchunks {
                    chunks.push(vec![((i & 0xFF) | 1) as u8; 32 * 1024]);
                }
                drop(chunks);
            }
            let mut rep = CRssReport::default();
            let mut a = tracker_args(7);
            a.p0 = ptr::from_mut(&mut rep).cast();
            crate::crt::test::checked(unsafe { a.call(err) })?;
            res_row(
                fc.cast(),
                &[
                    rep.rss_before,
                    rep.rss_after,
                    rep.released,
                    rep.budget,
                    u64::from(rep.trimmed),
                ],
                &[false; 5],
                err,
            )
            .map(Some)
        }
        _ => Err(ct_err("unknown mem_leak test id", err)),
    }
}

fn run_mem_admission(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    const CLASS_NAMES: [&CStr; 3] = [c"work", c"hash", c"maint"];
    const BUDGETS: [u64; 3] = [131_072, 262_144, 1_048_576];
    srf_init(fc.cast(), err)?;
    let meas = |name: &str, bytes: u64, cap: u64, eb: *mut SiftErrBuf| -> CtResult<()> {
        srf_put(
            fc.cast(),
            &[text_datum(name, eb)?, bytes, cap],
            &[false; 3],
            eb,
        )
    };
    let mut slots = [[[0u8; 112]; 2]; 3];
    for c in 0..3 {
        for i in 0..2 {
            let mut a = tracker_args(0);
            a.p0 = slots[c][i].as_mut_ptr().cast();
            a.p1 = CLASS_NAMES[c].as_ptr().cast_mut().cast();
            a.n2 = c as u32;
            a.i0 = 2;
            a.i1 = 2;
            crate::crt::test::checked(unsafe { a.call(err) })?;
            let tr = unsafe { &*(slots[c][i].as_ptr().cast::<CMemTracker>()) };
            meas(
                CLASS_NAMES[c].to_str().unwrap_or(""),
                tr.budget as u64,
                BUDGETS[c] / 4,
                err,
            )?;
            let live = mcxt_info(tr.root_cx, true, err).map_or(0, |x| x.4);
            let pname = if tr.parent.is_null() {
                "none".to_owned()
            } else {
                unsafe { CStr::from_ptr((*tr.parent).name) }
                    .to_string_lossy()
                    .into_owned()
            };
            let msg = format!(
                "ADMIT {} {} slot owner={} id={i} class={} parent={pname} request={} grant={} live={live}",
                phase_gate_val(),
                my_pid(err),
                CLASS_NAMES[c].to_str().unwrap_or(""),
                tr.cls,
                BUDGETS[c] / 4,
                tr.budget
            );
            let _ = raise_ereport(PG_ELEVEL_LOG, 0, &msg, None, None, err);
        }
    }
    let mut wa = pg_leaf!(TestMaintenance; n1: 1, n0: 7, i0: SIFT_TEST_PHASE_MEM_SLOTS);
    crate::crt::test::checked(unsafe { wa.call(err) })?;
    for c in 0..3 {
        for i in 0..2 {
            unsafe { sift_mem_end(slots[c][i].as_mut_ptr().cast()) };
        }
        let b = BUDGETS[c];
        let demand = [0, b - 1, b, b + 1];
        for (i, &d) in demand.iter().enumerate() {
            let mut sh = [0u8; 128];
            let mut a = tracker_args(4);
            a.p0 = sh.as_mut_ptr().cast();
            a.u0 = b;
            a.u1 = d;
            crate::crt::test::checked(unsafe { a.call(err) })?;
            let nm = CLASS_NAMES[c].to_str().unwrap_or("");
            meas(
                &format!("{nm}.shared{i}"),
                a.u2,
                if i == 0 && b / 4 >= SIFT_PAR_BUDGET_MIN_SLICE {
                    b / 4
                } else {
                    0
                },
                err,
            )?;
            meas(
                &format!("{nm}.reserved{i}"),
                a.u3,
                if d > b { 0 } else { d },
                err,
            )?;
        }
    }
    let mut t = [0u8; 112];
    let mut ia = tracker_args(0);
    ia.p0 = t.as_mut_ptr().cast();
    ia.p1 = c"resize".as_ptr().cast_mut().cast();
    ia.n2 = 0;
    ia.i0 = 1;
    ia.i1 = 1;
    crate::crt::test::checked(unsafe { ia.call(err) })?;
    let b = BUDGETS[0];
    let old = b * 3 / 4;
    let mut aa = tracker_args(1);
    aa.p0 = t.as_mut_ptr().cast();
    aa.u0 = old;
    crate::crt::test::checked(unsafe { aa.call(err) })?;
    let val_p = aa.p1.cast::<u8>();
    let root_cx = unsafe { (*t.as_ptr().cast::<CMemTracker>()).root_cx };
    let t_ptr: *mut c_void = t.as_mut_ptr().cast();
    let admitted = sift_shm_mem_admitted() as u64;
    let live = mcxt_info(root_cx, true, err)?.4;
    unsafe {
        *val_p = 42;
        *val_p.add(old as usize - 1) = 42;
    }
    let try_alloc = |sz: u64, eb: *mut SiftErrBuf| -> CtResult<bool> {
        let mut ta = tracker_args(2);
        ta.p0 = t_ptr;
        ta.u0 = sz;
        crate::crt::test::checked(unsafe { ta.call(eb) })?;
        Ok(ta.b0)
    };
    meas("oversize", u64::from(try_alloc(b + 1, err)?), 0, err)?;
    let live2 = mcxt_info(root_cx, true, err)?.4;
    let unchanged = sift_shm_mem_admitted() as u64 != admitted
        || live2 != live
        || unsafe { *val_p != 42 || *val_p.add(old as usize - 1) != 42 };
    meas("unchanged", u64::from(unchanged), 0, err)?;
    let mut pa = tracker_args(3);
    pa.p0 = t_ptr;
    pa.u0 = b / 2;
    crate::crt::test::checked(unsafe { pa.call(err) })?;
    meas("preflight", u64::from(!pa.b0), 0, err)?;
    meas(
        "resize",
        old + if try_alloc(b / 2, err)? { b / 2 } else { 0 },
        b,
        err,
    )?;
    meas(
        "original",
        u64::from(unsafe { *val_p != 42 || *val_p.add(old as usize - 1) != 42 }),
        0,
        err,
    )?;
    meas("context", mcxt_info(root_cx, true, err)?.4, live, err)?;
    meas("ledger", sift_shm_mem_admitted() as u64, admitted, err)?;
    unsafe { sift_mem_end(t_ptr.cast()) };
    meas("release", sift_shm_mem_admitted() as u64, 0, err)
}
