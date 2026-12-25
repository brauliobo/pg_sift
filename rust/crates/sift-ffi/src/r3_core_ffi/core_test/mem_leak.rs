//! Leak and memtrack SQL tests and runtime telemetry hooks (`#[cfg(feature = "testing")]`),
//! replacing `src/host_pg/core_test_mem_pg.c`.

use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::memtrack_telemetry::{assert_limit_bytes, classify_leak_kind};

use crate::r3_core_ffi::core_test::{
    CtResult, SiftCoreTestArgs, ct_err, ct_op, fc_bool, fc_i32, fc_oid, fc_text, res_row,
    sift_core_test_guc_var, srf_init, srf_per_query_mcxt, srf_put, text_datum,
};
use crate::r3_core_ffi::memtrack::sift_mem_end;
use crate::r3_core_ffi::memtrack_telemetry_ffi::{
    sift_rs_memt_begin, sift_rs_memt_dump_kinds, sift_rs_memt_dump_trace, sift_rs_memt_kinds_add,
    sift_rs_memt_kinds_drop, sift_rs_memt_kinds_new, sift_rs_memt_kinds_top,
    sift_rs_memt_mark_count, sift_rs_memt_mark_get, sift_rs_memt_note, sift_rs_memt_reset,
};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_ct_ffi::f1_host::{PG_ELEVEL_ERROR, PG_ELEVEL_LOG, raise_ereport, switch_mcxt};

const SIFT_TEST_PHASE_AGG_INPUT: i64 = 111;
const SIFT_TEST_PHASE_AGG_HANDOFF: i64 = 112;
const SIFT_TEST_PHASE_MEM_SLOTS: i64 = 113;
const SIFT_PAR_BUDGET_MIN_SLICE: u64 = 64 * 1024;
const ERRCODE_INTERNAL_ERROR: u32 = crate::r3_core_ffi::core_test::make_sqlstate(*b"XX000");

static EXIT_HOOK_REG: AtomicBool = AtomicBool::new(false);

#[repr(C)]
struct CMemTracker {
    name: *const c_char,
    root_cx: *mut c_void,
    cls: i32,
    _pad0: u32,
    budget: usize,
    _mid: [u8; 64],
    parent: *mut CMemTracker,
    _tail: [u8; 8],
}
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

fn mcxt_info(
    cx: *mut c_void,
    recursive: bool,
    err: *mut SiftErrBuf,
) -> CtResult<(*mut c_void, *mut c_void, String, bool, u64, *mut c_void)> {
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 1;
    a.p[0] = cx;
    a.b[1] = recursive;
    ct_op(5, &mut a, err)?;
    let name = if a.p[3].is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(a.p[3].cast::<c_char>()) }
            .to_string_lossy()
            .into_owned()
    };
    Ok((a.p[1], a.p[2], name, a.b[0], a.u[0], a.p[4]))
}

fn report_contexts_rs(parent: *mut c_void, parent_name: &str, err: *mut SiftErrBuf) {
    let Ok((mut cx, _, _, _, _, _)) = mcxt_info(parent, false, err) else {
        return;
    };
    while !cx.is_null() {
        let Ok((_, next, name, is_msg, alloc_rec, _)) = mcxt_info(cx, true, err) else {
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
        let mut name = [0 as c_char; 64];
        let mut par = [0 as c_char; 64];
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
        let mut a = SiftCoreTestArgs::default();
        a.n[0] = 0;
        a.n[1] = 1;
        let _ = ct_op(5, &mut a, err);
    }
}

fn walk_kinds_rs(cx: *mut c_void, k: *mut c_void, err: *mut SiftErrBuf) {
    let Ok((mut child, _, name, _, alloc_self, _)) = mcxt_info(cx, false, err) else {
        return;
    };
    let cname = std::ffi::CString::new(name).unwrap_or_default();
    unsafe { sift_rs_memt_kinds_add(k, cname.as_ptr(), alloc_self) };
    while !child.is_null() {
        walk_kinds_rs(child, k, err);
        let Ok((_, next, _, _, _, _)) = mcxt_info(child, false, err) else {
            break;
        };
        child = next;
    }
}

fn phase_gate_val() -> i32 {
    unsafe { *sift_core_test_guc_var(84).cast::<i32>() }
}

fn my_pid(err: *mut SiftErrBuf) -> i32 {
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 6;
    let _ = ct_op(3, &mut a, err);
    a.n[2] as i32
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
    let bytes = mcxt_info(arg, true, &mut eb).map_or(0, |x| x.4);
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
    let mut ma = SiftCoreTestArgs::default();
    ma.n[0] = 6;
    ma.n[1] = 5;
    ma.p[0] = ptr::from_ref(t).cast_mut().cast();
    ct_op(5, &mut ma, err)?;
    let (_, _, _, _, live, pcx) = mcxt_info(t.root_cx, true, err)?;
    let query = mcxt_info(pcx, true, err).map_or(0, |x| x.4);
    let msg = format!(
        "ADMIT {} {} {} owner=serial parent={parent_name} request={} grant={} class={} live={live} query={query}",
        phase_gate_val(),
        my_pid(err),
        if handoff { "handoff" } else { "input" },
        ma.u[1],
        t.budget,
        t.cls
    );
    let _ = raise_ereport(PG_ELEVEL_LOG, 0, &msg, None, None, err);
    let mut wa = SiftCoreTestArgs::default();
    wa.n[0] = 7;
    wa.n[1] = 1;
    wa.i[0] = if handoff {
        SIFT_TEST_PHASE_AGG_HANDOFF
    } else {
        SIFT_TEST_PHASE_AGG_INPUT
    };
    ct_op(3, &mut wa, err)
}

fn note_tree_rs(
    name: *const c_char,
    root_cx: *mut c_void,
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
        walk_kinds_rs(root_cx, k, err);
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_leak_test_init() {
    let mut eb = SiftErrBuf::zeroed();
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 0;
    a.n[1] = 0;
    let _ = ct_op(5, &mut a, &mut eb);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_memtrack_begin(t_ptr: *mut c_void) {
    let t = unsafe { &*(t_ptr.cast::<CMemTracker>()) };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            ensure_exit_hook(eb);
            if serial_tracker(t, eb) {
                let mut ca = SiftCoreTestArgs::default();
                ca.n[0] = 6;
                ca.n[1] = 6;
                ca.p[0] = t.root_cx;
                if let Err(st) = ct_op(5, &mut ca, eb) {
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_memtrack_note(t_ptr: *mut c_void, used: usize) {
    let t = unsafe { &*(t_ptr.cast::<CMemTracker>()) };
    let mut eb = SiftErrBuf::zeroed();
    note_tree_rs(t.name, t.root_cx, used, t.budget, false, &mut eb);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_assert_sample(t_ptr: *mut c_void) {
    let check_on = unsafe { *sift_core_test_guc_var(49).cast::<bool>() };
    if !check_on {
        return;
    }
    let scale = unsafe { *sift_core_test_guc_var(118).cast::<f64>() };
    let t = unsafe { &*(t_ptr.cast::<CMemTracker>()) };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut ma = SiftCoreTestArgs::default();
            ma.n[0] = 6;
            ma.n[1] = 5;
            ma.p[0] = t_ptr;
            if let Err(st) = ct_op(5, &mut ma, eb) {
                return st;
            }
            let used = ma.u[2] as usize;
            let tname = CStr::from_ptr(t.name).to_str().unwrap_or("");
            let limit = assert_limit_bytes(tname, t.budget as u64, scale) as usize;
            if used > limit {
                let k = sift_rs_memt_kinds_new();
                let mut top = [0 as c_char; 512];
                walk_kinds_rs(t.root_cx, k, eb);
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
pub unsafe extern "C" fn sift_mem_assert_within(t_ptr: *mut c_void) {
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
    srf_put(fc, &[sd, seq, kd, bytes], &[false; 4], err)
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
    srf_put(fc, &[sd, kd, cnt as u64, bytes], &[false; 4], err)
        .err()
        .unwrap_or(SiftStatus::Ok)
}

pub(crate) fn dispatch(id: u32, fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<Option<u64>> {
    match id {
        49 => {
            let kind = fc_text(fc, 0, err)?;
            let relid = fc_oid(fc, 1, err)?;
            let cls = classify_leak_kind(&kind);
            if cls <= 0 {
                return Err(ct_err(&format!("unknown leak kind \"{kind}\""), err));
            }
            let mut oa = SiftCoreTestArgs::default();
            oa.n[0] = 0;
            oa.n[1] = relid;
            oa.i[0] = 1;
            oa.b[0] = false;
            ct_op(2, &mut oa, err)?;
            let mut ca = SiftCoreTestArgs::default();
            ca.n[0] = 1;
            ca.p[0] = oa.p[0];
            ca.i[0] = 1;
            ct_op(2, &mut ca, err)?;
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 2;
            a.n[1] = cls as u32;
            a.n[2] = relid;
            ct_op(5, &mut a, err)?;
            Ok(Some(0))
        }
        50 => {
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 3;
            a.b[0] = fc_bool(fc, 0, err)?;
            ct_op(5, &mut a, err)?;
            if !a.b[1] {
                return Ok(None);
            }
            text_datum(
                &format!(
                    "arena={} inuse={} free={} mmap={}",
                    a.u[0], a.u[1], a.u[2], a.u[3]
                ),
                err,
            )
            .map(Some)
        }
        51 => {
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 4;
            ct_op(5, &mut a, err)?;
            Ok(Some(0))
        }
        52 | 53 => {
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 5;
            a.b[0] = id == 53;
            ct_op(5, &mut a, err)?;
            Ok(Some(a.i[0] as u64))
        }
        54 => {
            let relid = fc_oid(fc, 0, err)?;
            let n = fc_i32(fc, 1, err)?;
            for _ in 0..n {
                let mut ctx = [0u8; 256];
                let mut a = SiftCoreTestArgs::default();
                a.n[0] = 7;
                a.n[1] = 1;
                a.n[2] = relid;
                a.p[0] = ctx.as_mut_ptr().cast();
                ct_op(6, &mut a, err)?;
                a.n[1] = 3;
                ct_op(6, &mut a, err)?;
                a.n[1] = 2;
                ct_op(6, &mut a, err)?;
            }
            Ok(Some(0))
        }
        55 => {
            srf_init(fc, err)?;
            let old = switch_mcxt(srf_per_query_mcxt(fc, err)?);
            let nm = sift_rs_memt_mark_count();
            let r: CtResult<()> = (|| {
                for i in 0..nm {
                    let mut name = [0 as c_char; 64];
                    let mut par = [0 as c_char; 64];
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
                        fc,
                        &[text_datum(&ns, err)?, v[0], v[1], v[2], v[3], ps],
                        &[false, false, false, false, false, !hp],
                        err,
                    )?;
                }
                Ok(())
            })();
            switch_mcxt(old);
            r?;
            if fc_bool(fc, 0, err)? {
                sift_rs_memt_reset();
            }
            Ok(Some(0))
        }
        56 | 57 => {
            srf_init(fc, err)?;
            let old = switch_mcxt(srf_per_query_mcxt(fc, err)?);
            let st = if id == 56 {
                unsafe { sift_rs_memt_dump_kinds(fc, emit_kind_cb, err) }
            } else {
                unsafe { sift_rs_memt_dump_trace(fc, emit_trace_cb, err) }
            };
            switch_mcxt(old);
            if st.is_ok() { Ok(Some(0)) } else { Err(st) }
        }
        58 => {
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 6;
            a.n[1] = 5;
            ct_op(5, &mut a, err)?;
            Ok(Some(a.u[0]))
        }
        59 => run_mem_admission(fc, err).map(|()| Some(0)),
        60 => {
            let alloc_kb = fc_i32(fc, 0, err)?;
            if alloc_kb > 0 {
                let nchunks = (alloc_kb / 32).max(1) as usize;
                let mut chunks: Vec<Vec<u8>> = Vec::with_capacity(nchunks);
                for i in 0..nchunks {
                    chunks.push(vec![((i & 0xFF) | 1) as u8; 32 * 1024]);
                }
                drop(chunks);
            }
            let mut rep = CRssReport::default();
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 6;
            a.n[1] = 7;
            a.p[0] = ptr::from_mut(&mut rep).cast();
            ct_op(5, &mut a, err)?;
            res_row(
                fc,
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
    const NAMES: [&CStr; 3] = [c"work", c"hash", c"maint"];
    const BUDGETS: [u64; 3] = [131_072, 262_144, 1_048_576];
    srf_init(fc, err)?;
    let meas = |name: &str, bytes: u64, cap: u64, eb: *mut SiftErrBuf| -> CtResult<()> {
        srf_put(fc, &[text_datum(name, eb)?, bytes, cap], &[false; 3], eb)
    };
    let mut slots = [[[0u8; 112]; 2]; 3];
    for c in 0..3 {
        for i in 0..2 {
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 6;
            a.n[1] = 0;
            a.p[0] = slots[c][i].as_mut_ptr().cast();
            a.p[1] = NAMES[c].as_ptr().cast_mut().cast();
            a.n[2] = c as u32;
            a.i[0] = 2;
            a.i[1] = 2;
            ct_op(5, &mut a, err)?;
            let tr = unsafe { &*(slots[c][i].as_ptr().cast::<CMemTracker>()) };
            meas(
                NAMES[c].to_str().unwrap_or(""),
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
                NAMES[c].to_str().unwrap_or(""),
                tr.cls,
                BUDGETS[c] / 4,
                tr.budget
            );
            let _ = raise_ereport(PG_ELEVEL_LOG, 0, &msg, None, None, err);
        }
    }
    let mut wa = SiftCoreTestArgs::default();
    wa.n[0] = 7;
    wa.n[1] = 1;
    wa.i[0] = SIFT_TEST_PHASE_MEM_SLOTS;
    ct_op(3, &mut wa, err)?;
    for c in 0..3 {
        for i in 0..2 {
            unsafe { sift_mem_end(slots[c][i].as_mut_ptr().cast()) };
        }
        let b = BUDGETS[c];
        let demand = [0, b - 1, b, b + 1];
        for (i, &d) in demand.iter().enumerate() {
            let mut sh = [0u8; 128];
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 6;
            a.n[1] = 4;
            a.p[0] = sh.as_mut_ptr().cast();
            a.u[0] = b;
            a.u[1] = d;
            ct_op(5, &mut a, err)?;
            let nm = NAMES[c].to_str().unwrap_or("");
            meas(
                &format!("{nm}.shared{i}"),
                a.u[2],
                if i == 0 && b / 4 >= SIFT_PAR_BUDGET_MIN_SLICE {
                    b / 4
                } else {
                    0
                },
                err,
            )?;
            meas(
                &format!("{nm}.reserved{i}"),
                a.u[3],
                if d > b { 0 } else { d },
                err,
            )?;
        }
    }
    let mut t = [0u8; 112];
    let mut ia = SiftCoreTestArgs::default();
    ia.n[0] = 6;
    ia.n[1] = 0;
    ia.p[0] = t.as_mut_ptr().cast();
    ia.p[1] = c"resize".as_ptr().cast_mut().cast();
    ia.n[2] = 0;
    ia.i[0] = 1;
    ia.i[1] = 1;
    ct_op(5, &mut ia, err)?;
    let b = BUDGETS[0];
    let old = b * 3 / 4;
    let mut aa = SiftCoreTestArgs::default();
    aa.n[0] = 6;
    aa.n[1] = 1;
    aa.p[0] = t.as_mut_ptr().cast();
    aa.u[0] = old;
    ct_op(5, &mut aa, err)?;
    let val_p = aa.p[1].cast::<u8>();
    let root_cx = unsafe { (*t.as_ptr().cast::<CMemTracker>()).root_cx };
    let t_ptr: *mut c_void = t.as_mut_ptr().cast();
    let mut sa = SiftCoreTestArgs::default();
    sa.n[0] = 6;
    sa.n[1] = 5;
    ct_op(5, &mut sa, err)?;
    let admitted = sa.u[0];
    let live = mcxt_info(root_cx, true, err)?.4;
    unsafe {
        *val_p = 42;
        *val_p.add(old as usize - 1) = 42;
    }
    let try_alloc = |sz: u64, eb: *mut SiftErrBuf| -> CtResult<bool> {
        let mut ta = SiftCoreTestArgs::default();
        ta.n[0] = 6;
        ta.n[1] = 2;
        ta.p[0] = t_ptr;
        ta.u[0] = sz;
        ct_op(5, &mut ta, eb)?;
        Ok(ta.b[0])
    };
    meas("oversize", u64::from(try_alloc(b + 1, err)?), 0, err)?;
    ct_op(5, &mut sa, err)?;
    let live2 = mcxt_info(root_cx, true, err)?.4;
    let unchanged = sa.u[0] != admitted
        || live2 != live
        || unsafe { *val_p != 42 || *val_p.add(old as usize - 1) != 42 };
    meas("unchanged", u64::from(unchanged), 0, err)?;
    let mut pa = SiftCoreTestArgs::default();
    pa.n[0] = 6;
    pa.n[1] = 3;
    pa.p[0] = t_ptr;
    pa.u[0] = b / 2;
    ct_op(5, &mut pa, err)?;
    meas("preflight", u64::from(!pa.b[0]), 0, err)?;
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
    ct_op(5, &mut sa, err)?;
    meas("ledger", sa.u[0], admitted, err)?;
    unsafe { sift_mem_end(t_ptr.cast()) };
    ct_op(5, &mut sa, err)?;
    meas("release", sa.u[0], 0, err)
}
