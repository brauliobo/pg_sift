use crate::abi::consts::ERRCODE_INTERNAL_ERROR;
use crate::crt::host::memory_transactions::sift_r3_host_hash_mem_limit;
use crate::crt::host::shm_budget::sift_shm_mem_admitted;
use crate::crt::memtrack::{sift_mem_end, sift_mem_used};
use crate::crt::memtrack_telemetry::{
    sift_rs_memt_begin, sift_rs_memt_dump_kinds, sift_rs_memt_dump_trace, sift_rs_memt_kinds_add,
    sift_rs_memt_kinds_drop, sift_rs_memt_kinds_new, sift_rs_memt_kinds_top,
    sift_rs_memt_mark_count, sift_rs_memt_mark_get, sift_rs_memt_note, sift_rs_memt_reset,
};
use crate::crt::test::{
    CtResult, TestMaintenance, TestMemory, TestRelation, TestRoot, ct_ereport, ct_err, fc_bool,
    fc_i32, fc_oid, fc_text, res_row, sift_core_test_guc_var, srf_init, srf_per_query_mcxt,
    srf_put, text_datum,
};
use crate::f1::store::host::{PG_ELEVEL_ERROR, PG_ELEVEL_LOG, raise_ereport, switch_mcxt};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf, SiftStatus};
use sift_col_am::memtrack_telemetry::{assert_limit_bytes, classify_leak_kind};
use sift_pg_base::guard::write_error;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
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
) -> CtResult<(*mut c_void, *mut c_void, String, bool, u64, *mut c_void)> {
    let a = unsafe { pg_leaf!(TestMemory; n0: 1, p0: cx, b1: recursive, b0: false).try_run()? };
    let name = if a.p3.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(a.p3.cast::<c_char>()) }
            .to_string_lossy()
            .into_owned()
    };
    Ok((a.p1, a.p2.cast(), name, a.b0, a.u0, a.p4.cast()))
}
fn report_contexts_rs(parent: *mut c_void, parent_name: &str) {
    let Ok((mut cx, _, _, _, _, _)) = mcxt_info(parent.cast(), false) else {
        return;
    };
    while !cx.is_null() {
        let Ok((_, next, name, is_msg, alloc_rec, _)) = mcxt_info(cx.cast(), true) else {
            break;
        };
        if !is_msg && !name.starts_with("sift cache") {
            if name.starts_with("sift") {
                let msg = format!(
                    "sift leak: memory context \"{name}\" ({alloc_rec} bytes) still allocated in \"{parent_name}\" at backend exit"
                );
                let _ = ct_ereport(PG_ELEVEL_LOG, 0, &msg, None, None);
            }
            report_contexts_rs(cx, &name);
        }
        cx = next;
    }
}
pub(crate) fn leaked_contexts_exit_cb() {
    if let Ok((_, _, name, _, _, _)) = mcxt_info(ptr::null_mut(), false) {
        if !name.is_empty() {
            report_contexts_rs(ptr::null_mut(), &name);
        }
    }
}
pub(crate) fn log_marks_exit_cb() {
    let mut eb = SiftErrBuf::default();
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
fn ensure_exit_hook() {
    if !EXIT_HOOK_REG.swap(true, Ordering::Relaxed) {
        let _ = unsafe { pg_leaf!(TestMemory; n1: 1, n0: 0).try_call() };
    }
}
fn walk_kinds_rs(cx: *mut sift_abi::HostMemCtx, k: *mut sift_col_am::memtrack_telemetry::MemKinds) {
    let Ok((mut child, _, name, _, alloc_self, _)) = mcxt_info(cx.cast(), false) else {
        return;
    };
    let cname = std::ffi::CString::new(name).unwrap_or_default();
    unsafe { sift_rs_memt_kinds_add(k, cname.as_ptr(), alloc_self) };
    while !child.is_null() {
        walk_kinds_rs(child.cast(), k);
        let Ok((_, next, _, _, _, _)) = mcxt_info(child.cast(), false) else {
            break;
        };
        child = next;
    }
}
fn phase_gate_val() -> i32 {
    unsafe { sift_core_test_guc_var(84).cast::<i32>().read_unaligned() }
}
fn my_pid() -> i32 {
    let a = unsafe { pg_leaf!(TestMaintenance; n0: 6).run() };
    a.n2 as i32
}
fn serial_tracker(t: &CMemTracker) -> bool {
    if phase_gate_val() == 0 || t.name.is_null() || t.root_cx.is_null() {
        return false;
    }
    let tname = unsafe { CStr::from_ptr(t.name) }.to_str().unwrap_or("");
    if tname != "agg_group" {
        return false;
    }
    mcxt_info(t.root_cx, false).is_ok_and(|(_, _, n, _, _, _)| n == "sift agg groups")
}
pub(crate) fn serial_release_cb(arg: *mut c_void) {
    let bytes = mcxt_info(arg.cast(), true).map_or(0, |x| x.4);
    let msg = format!("ADMIT {} {} free bytes={bytes}", phase_gate_val(), my_pid());
    let _ = ct_ereport(PG_ELEVEL_LOG, 0, &msg, None, None);
}
fn serial_checkpoint(t: &CMemTracker, handoff: bool) -> CtResult<()> {
    let parent_name = if t.parent.is_null() {
        "none".to_owned()
    } else {
        unsafe { sift_pg_base::cstr::cstr_lossy((*t.parent).name) }.into_owned()
    };
    let (_, _, _, _, live, pcx) = mcxt_info(t.root_cx, true)?;
    let query = mcxt_info(pcx.cast(), true).map_or(0, |x| x.4);
    let msg = format!(
        "ADMIT {} {} {} owner=serial parent={parent_name} request={} grant={} class={} live={live} query={query}",
        phase_gate_val(),
        my_pid(),
        if handoff { "handoff" } else { "input" },
        sift_r3_host_hash_mem_limit(),
        t.budget,
        t.cls
    );
    let _ = ct_ereport(PG_ELEVEL_LOG, 0, &msg, None, None);
    let mut wa = pg_leaf!(TestMaintenance; n1: 1, n0: 7);
    wa.i0 = if handoff {
        SIFT_TEST_PHASE_AGG_HANDOFF
    } else {
        SIFT_TEST_PHASE_AGG_INPUT
    };
    unsafe { wa.try_call() }
}
fn note_tree_rs(
    name: *const c_char,
    root_cx: *mut HostMemCtx,
    used: usize,
    budget: usize,
    census_only: bool,
) {
    let kinds_on = unsafe { *sift_core_test_guc_var(47).cast::<bool>() };
    let trace_on = unsafe { *sift_core_test_guc_var(48).cast::<bool>() };
    ensure_exit_hook();
    let k = if kinds_on || trace_on {
        sift_rs_memt_kinds_new()
    } else {
        ptr::null_mut()
    };
    if !k.is_null() {
        walk_kinds_rs(root_cx.cast(), k);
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
    let _ = unsafe { pg_leaf!(TestMemory; n1: 0, n0: 0).try_call() };
}
pub unsafe fn sift_memtrack_begin(t_ptr: *mut CMemTracker) {
    let t = unsafe { &*(t_ptr) };
    unsafe {
        pg_global::result(|| {
            ensure_exit_hook();
            if serial_tracker(t) {
                let mut ca = tracker_args(6);
                ca.p0 = t.root_cx.cast();
                ca.try_call()?;
                serial_checkpoint(t, false)?;
            }
            let par = if t.parent.is_null() {
                ptr::null()
            } else {
                (*t.parent).name
            };
            sift_rs_memt_begin(t.name, t.budget as u64, par);
            Ok(())
        });
    }
}
pub unsafe fn sift_memtrack_note(t_ptr: *mut c_void, used: usize) {
    let t = unsafe { &*(t_ptr.cast::<CMemTracker>()) };
    note_tree_rs(t.name, t.root_cx, used, t.budget, false);
}
pub unsafe extern "C" fn sift_mem_assert_sample(t_ptr: *mut HostMemTracker) {
    let check_on = unsafe { *sift_core_test_guc_var(49).cast::<bool>() };
    if !check_on {
        return;
    }
    let scale = unsafe { sift_core_test_guc_var(118).cast::<f64>().read_unaligned() };
    unsafe {
        pg_global::result(|| {
            let used = sift_mem_used(t_ptr.cast());
            let t = &*t_ptr.cast::<CMemTracker>();
            let tname = sift_pg_base::guard::cstr_or_empty(t.name);
            let limit = assert_limit_bytes(tname, t.budget as u64, scale) as usize;
            if used > limit {
                let k = sift_rs_memt_kinds_new();
                let mut top: [c_char; 512] = [0; 512];
                walk_kinds_rs(t.root_cx.cast(), k);
                sift_rs_memt_kinds_top(k, &mut top);
                sift_rs_memt_kinds_drop(k);
                let top_s = CStr::from_ptr(top.as_ptr()).to_string_lossy();
                let msg = format!("sift memory budget exceeded: {tname}: {used} > {limit} bytes");
                let det = format!(
                    "The largest kinds of context of the tracker, in bytes and instances: {top_s}."
                );
                return ct_ereport(
                    PG_ELEVEL_ERROR,
                    ERRCODE_INTERNAL_ERROR,
                    &msg,
                    Some(&det),
                    None,
                );
            }
            let kinds_on = *sift_core_test_guc_var(47).cast::<bool>();
            let trace_on = *sift_core_test_guc_var(48).cast::<bool>();
            if !t.parent.is_null() && (kinds_on || trace_on) {
                let p = &*t.parent;
                let pused = mcxt_info(p.root_cx, true).map_or(0, |x| x.4) as usize;
                note_tree_rs(p.name, p.root_cx, pused, 0, true);
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_mem_assert_within(t_ptr: *mut HostMemTracker) {
    let t = unsafe { &*(t_ptr.cast::<CMemTracker>()) };
    unsafe {
        pg_global::result(|| {
            if serial_tracker(t) {
                serial_checkpoint(t, true)?;
            }
            Ok(())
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
    let res: CtResult<()> = (|| {
        let s = unsafe { sift_pg_base::cstr::cstr_lossy(scope) };
        let k = unsafe { sift_pg_base::cstr::cstr_lossy(kind) };
        let sd = text_datum(&s)?;
        let kd = text_datum(&k)?;
        srf_put(fc.cast(), &[sd, seq, kd, bytes], &[false; 4])
    })();
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { write_error(err, &e) },
    }
}
unsafe extern "C" fn emit_kind_cb(
    fc: *mut c_void,
    scope: *const c_char,
    kind: *const c_char,
    cnt: i64,
    bytes: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res: CtResult<()> = (|| {
        let s = unsafe { sift_pg_base::cstr::cstr_lossy(scope) };
        let k = unsafe { sift_pg_base::cstr::cstr_lossy(kind) };
        let sd = text_datum(&s)?;
        let kd = text_datum(&k)?;
        srf_put(fc.cast(), &[sd, kd, cnt as u64, bytes], &[false; 4])
    })();
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { write_error(err, &e) },
    }
}
pub(crate) fn dispatch(id: u32, fc: *mut c_void) -> CtResult<Option<u64>> {
    match id {
        49 => {
            let kind = fc_text(fc.cast(), 0)?;
            let relid = fc_oid(fc.cast(), 1)?;
            let cls = classify_leak_kind(&kind);
            if cls <= 0 {
                return Err(ct_err(&format!("unknown leak kind \"{kind}\"")));
            }
            let oa =
                unsafe { pg_leaf!(TestRelation; n1: relid, n0: 0, i0: 1, b0: false).try_run()? };
            unsafe { pg_leaf!(TestRelation; n0: 1, p0: oa.p0, i0: 1).try_call()? };
            unsafe { pg_leaf!(TestMemory; n2: relid, n1: cls as u32, n0: 2).try_call()? };
            Ok(Some(0))
        }
        50 => {
            let a = unsafe { pg_leaf!(TestMemory; n0: 3, b0: fc_bool(fc.cast(), 0)?).try_run()? };
            if !a.b1 {
                return Ok(None);
            }
            text_datum(&format!(
                "arena={} inuse={} free={} mmap={}",
                a.u0, a.u1, a.u2, a.u3
            ))
            .map(Some)
        }
        51 => {
            unsafe { pg_leaf!(TestMemory; n0: 4).try_call()? };
            Ok(Some(0))
        }
        52 | 53 => {
            let a = unsafe { pg_leaf!(TestMemory; n0: 5, b0: id == 53).try_run()? };
            Ok(Some(a.i0 as u64))
        }
        54 => {
            let relid = fc_oid(fc.cast(), 0)?;
            let n = fc_i32(fc.cast(), 1)?;
            for _ in 0..n {
                let mut ctx = [0u8; 256];
                let mut a = unsafe {
                    pg_leaf!(TestRoot; n2: relid, n1: 1, n0: 7, p0: ctx.as_mut_ptr()).try_run()?
                };
                a.n1 = 3;
                unsafe { a.try_call()? };
                a.n1 = 2;
                unsafe { a.try_call()? };
            }
            Ok(Some(0))
        }
        55 => {
            srf_init(fc.cast())?;
            let old = switch_mcxt(srf_per_query_mcxt(fc.cast())?.cast());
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
                        text_datum(&unsafe { CStr::from_ptr(par.as_ptr()) }.to_string_lossy())?
                    } else {
                        0
                    };
                    srf_put(
                        fc.cast(),
                        &[text_datum(&ns)?, v[0], v[1], v[2], v[3], ps],
                        &[false, false, false, false, false, !hp],
                    )?;
                }
                Ok(())
            })();
            switch_mcxt(old);
            r?;
            if fc_bool(fc.cast(), 0)? {
                sift_rs_memt_reset();
            }
            Ok(Some(0))
        }
        56 | 57 => {
            srf_init(fc.cast())?;
            let old = switch_mcxt(srf_per_query_mcxt(fc.cast())?.cast());
            let r = if id == 56 {
                unsafe { host_result!(sift_rs_memt_dump_kinds(fc, emit_kind_cb)) }
            } else {
                unsafe { host_result!(sift_rs_memt_dump_trace(fc, emit_trace_cb)) }
            };
            switch_mcxt(old);
            r.map(|()| Some(0))
        }
        58 => Ok(Some(sift_shm_mem_admitted() as u64)),
        59 => run_mem_admission(fc).map(|()| Some(0)),
        60 => {
            let alloc_kb = fc_i32(fc.cast(), 0)?;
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
            unsafe { a.try_call()? };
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
            )
            .map(Some)
        }
        _ => Err(ct_err("unknown mem_leak test id")),
    }
}
fn run_mem_admission(fc: *mut c_void) -> CtResult<()> {
    const CLASS_NAMES: [&CStr; 3] = [c"work", c"hash", c"maint"];
    const BUDGETS: [u64; 3] = [131_072, 262_144, 1_048_576];
    srf_init(fc.cast())?;
    let meas = |name: &str, bytes: u64, cap: u64| -> CtResult<()> {
        srf_put(fc.cast(), &[text_datum(name)?, bytes, cap], &[false; 3])
    };
    let mut slots = [[[0u64; 14]; 2]; 3];
    for c in 0..3 {
        for i in 0..2 {
            let mut a = tracker_args(0);
            a.p0 = slots[c][i].as_mut_ptr().cast();
            a.p1 = CLASS_NAMES[c].as_ptr().cast_mut().cast();
            a.n2 = c as u32;
            a.i0 = 2;
            a.i1 = 2;
            unsafe { a.try_call()? };
            let tr = unsafe { &*(slots[c][i].as_ptr().cast::<CMemTracker>()) };
            meas(
                CLASS_NAMES[c].to_str().unwrap_or(""),
                tr.budget as u64,
                BUDGETS[c] / 4,
            )?;
            let live = mcxt_info(tr.root_cx, true).map_or(0, |x| x.4);
            let pname = if tr.parent.is_null() {
                "none".to_owned()
            } else {
                unsafe { sift_pg_base::cstr::cstr_lossy((*tr.parent).name) }.into_owned()
            };
            let msg = format!(
                "ADMIT {} {} slot owner={} id={i} class={} parent={pname} request={} grant={} live={live}",
                phase_gate_val(),
                my_pid(),
                CLASS_NAMES[c].to_str().unwrap_or(""),
                tr.cls,
                BUDGETS[c] / 4,
                tr.budget
            );
            let _ = ct_ereport(PG_ELEVEL_LOG, 0, &msg, None, None);
        }
    }
    unsafe { pg_leaf!(TestMaintenance; n1: 1, n0: 7, i0: SIFT_TEST_PHASE_MEM_SLOTS).try_call()? };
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
            unsafe { a.try_call()? };
            let nm = CLASS_NAMES[c].to_str().unwrap_or("");
            meas(
                &format!("{nm}.shared{i}"),
                a.u2,
                if i == 0 && b / 4 >= SIFT_PAR_BUDGET_MIN_SLICE {
                    b / 4
                } else {
                    0
                },
            )?;
            meas(
                &format!("{nm}.reserved{i}"),
                a.u3,
                if d > b { 0 } else { d },
            )?;
        }
    }
    let mut t = [0u64; 14];
    let mut ia = tracker_args(0);
    ia.p0 = t.as_mut_ptr().cast();
    ia.p1 = c"resize".as_ptr().cast_mut().cast();
    ia.n2 = 0;
    ia.i0 = 1;
    ia.i1 = 1;
    unsafe { ia.try_call()? };
    let b = BUDGETS[0];
    let old = b * 3 / 4;
    let mut aa = tracker_args(1);
    aa.p0 = t.as_mut_ptr().cast();
    aa.u0 = old;
    unsafe { aa.try_call()? };
    let val_p = aa.p1.cast::<u8>();
    let root_cx = unsafe { (*t.as_ptr().cast::<CMemTracker>()).root_cx };
    let t_ptr: *mut c_void = t.as_mut_ptr().cast();
    let admitted = sift_shm_mem_admitted() as u64;
    let live = mcxt_info(root_cx, true)?.4;
    unsafe {
        *val_p = 42;
        *val_p.add(old as usize - 1) = 42;
    }
    let try_alloc = |sz: u64| -> CtResult<bool> {
        let mut ta = tracker_args(2);
        ta.p0 = t_ptr;
        ta.u0 = sz;
        unsafe { ta.try_call()? };
        Ok(ta.b0)
    };
    meas("oversize", u64::from(try_alloc(b + 1)?), 0)?;
    let live2 = mcxt_info(root_cx, true)?.4;
    let unchanged = sift_shm_mem_admitted() as u64 != admitted
        || live2 != live
        || unsafe { *val_p != 42 || *val_p.add(old as usize - 1) != 42 };
    meas("unchanged", u64::from(unchanged), 0)?;
    let mut pa = tracker_args(3);
    pa.p0 = t_ptr;
    pa.u0 = b / 2;
    unsafe { pa.try_call()? };
    meas("preflight", u64::from(!pa.b0), 0)?;
    meas("resize", old + if try_alloc(b / 2)? { b / 2 } else { 0 }, b)?;
    meas(
        "original",
        u64::from(unsafe { *val_p != 42 || *val_p.add(old as usize - 1) != 42 }),
        0,
    )?;
    meas("context", mcxt_info(root_cx, true)?.4, live)?;
    meas("ledger", sift_shm_mem_admitted() as u64, admitted)?;
    unsafe { sift_mem_end(t_ptr.cast()) };
    meas("release", sift_shm_mem_admitted() as u64, 0)
}
