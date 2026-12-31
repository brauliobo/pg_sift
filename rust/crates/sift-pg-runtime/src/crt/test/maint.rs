use crate::abi::consts::{
    ERRCODE_INVALID_PARAMETER_VALUE, SIFT_MAINT_MAX_WORKERS, SIFT_MAINT_TIER_DEFAULT, SIFT_TIER_P0, SIFT_TIER_P1,
};
use crate::crt::test::{
    CtResult, TestMaintenance, ct_err, ct_err_code, fc_arg, fc_bool, fc_i32, fc_i64, fc_oid, fc_text, res_row,
    sift_core_test_guc_var, text_datum,
};
use crate::maint::runtime::{enqueue, sift_maint_table};
use crate::maint::table::Table;
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_host::pg_consts::{
    SIFT_MK_DERIVED_REFRESH, SIFT_MK_N, SIFT_MK_QUARANTINE_MARK, SIFT_MK_SLAB_FLUSH, SIFT_MSTEP_BUSY,
    SIFT_MSTEP_FAILED, SIFT_MSTEP_MORE,
};
use sift_maint::maint_shm_consts::SIFT_ENQ_QUEUED;
use sift_maint::sched::Worker;
use sift_maint::sched::request::{CMaintReq, kind_of_name};
use sift_maint::sched::watch::TestWatch;
use sift_maint::shm_defer::SIFT_MAINT_DEFER_US;
use sift_pg_base::pg_leaf;
const MODE_NAMES: [&str; 4] = ["FULL", "MODERATE", "THROTTLED", "DEFERRED"];
const ENQ_NAMES: [&CStr; 6] = [c"queued", c"coalesced", c"upgraded", c"evicted", c"full", c"unavailable"];
const SIFT_TEST_PHASE_QUARANTINE_NO_SNAPSHOT: i64 = 40;
const SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT: i64 = 41;
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CSiftPacerSnapshot {
    active_oltp: u32,
    mode: u32,
    delay_ms: i32,
}
sift_pg_base::pg_backend_local! {
    static HELD_WORKERS: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
}
fn my_db_id() -> CtResult<u32> {
    let a = unsafe { pg_leaf!(TestMaintenance; n0: 6).try_run()? };
    Ok(a.n1)
}
#[inline]
fn maint_part_parallel(kind: i32, part_id: u64) -> bool {
    part_id != 0 && (kind == 2 || kind == 3 || kind == 4)
}
pub fn sift_maint_enq_name(res: u32) -> *const c_char {
    ENQ_NAMES.get(res as usize).copied().unwrap_or(c"unavailable").as_ptr()
}
fn queue() -> CtResult<Table> {
    sift_maint_table().ok_or_else(|| ct_err("the maintenance queue is unavailable"))
}
fn kind_arg(fc: *mut sift_abi::HostCallInfo, i: u32) -> CtResult<u32> {
    let kind = fc_i32(fc, i)?;
    if (0..SIFT_MK_N as i32).contains(&kind) { Ok(kind as u32) } else { Err(ct_err("invalid kind of maintenance")) }
}
fn request(fc: *mut sift_abi::HostCallInfo, kind: u32) -> CtResult<CMaintReq> {
    Ok(CMaintReq { db: my_db_id()?, rel: fc_oid(fc, 0)?, kind, tier: SIFT_MAINT_TIER_DEFAULT, ..CMaintReq::default() })
}
fn enqueue_named(req: &CMaintReq) -> CtResult<Option<u64>> {
    let name = ENQ_NAMES.get(enqueue(req) as usize).copied().unwrap_or(c"unavailable");
    text_datum(&name.to_string_lossy()).map(Some)
}
/// The kind of this name, or `SIFT_MK_N` for any.
fn job_arg(job: &str) -> CtResult<u32> {
    let name = std::ffi::CString::new(job).unwrap_or_default();
    let kind = kind_of_name(&name);
    if kind == SIFT_MK_N && job != "any" {
        return Err(ct_err(&format!("unknown maintenance job \"{job}\"")));
    }
    Ok(kind)
}
fn watched(rel: u32, kind: u32) -> CtResult<TestWatch> {
    let (db, watch) = (my_db_id()?, queue()?.read().watch);
    if (watch.db, watch.rel, watch.kind) == (db, rel, kind) {
        return Ok(watch);
    }
    Err(ct_err("the maintenance queue is not watching this index and job"))
}
pub unsafe extern "C" fn sift_test_maint_snapshot_gate(kind: i32) {
    let gate = unsafe { sift_core_test_guc_var(84).cast::<i32>().read_unaligned() };
    if gate == 0 {
        return;
    }
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            let mut a = pg_leaf!(TestMaintenance; n0: 7);
            if kind == SIFT_MK_SLAB_FLUSH as i32 {
                a.n1 = 0;
                a.try_call()?;
                a.n1 = 1;
                a.i0 = SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT;
                a.try_call()?;
            } else if kind == SIFT_MK_QUARANTINE_MARK as i32 {
                a.n1 = 2;
                a.try_call()?;
                if !a.b0 {
                    a.n1 = 1;
                    a.i0 = SIFT_TEST_PHASE_QUARANTINE_NO_SNAPSHOT;
                    a.try_call()?;
                }
            }
            Ok(())
        });
    }
}
pub(crate) fn run_pg_worker_main(main_arg: *mut c_void) -> CtResult<()> {
    unsafe { pg_leaf!(TestMaintenance; n1: 3, n0: 9, u0: main_arg.expose_provenance() as u64).try_call() }
}
pub(crate) fn dispatch(id: u32, fc: *mut sift_abi::HostCallInfo) -> CtResult<Option<u64>> {
    match id {
        23 => {
            unsafe { pg_leaf!(TestMaintenance; n0: 0, i1: fc_i64(fc, 1)?, i0: i64::from(fc_i32(fc, 0)?)).try_call()? };
            Ok(Some(0))
        }
        24 => {
            let a = unsafe {
                pg_leaf!(TestMaintenance; n0: 1, i1: fc_i64(fc, 1)?, i0: i64::from(fc_i32(fc, 0)?)).try_run()?
            };
            Ok(Some(u64::from(a.b0)))
        }
        25 => {
            let usecs = fc_i64(fc, 0)?;
            let scans = fc_i64(fc, 1)?;
            for _ in 0..scans {
                unsafe { pg_leaf!(TestMaintenance; n0: 2, i0: usecs).try_call()? };
            }
            let sa = unsafe { pg_leaf!(TestMaintenance; n0: 3).try_run()? };
            text_datum(&format!("{} {}", sa.u0, sa.u1)).map(Some)
        }
        26 => {
            unsafe { pg_leaf!(TestMaintenance; n0: 5).try_call()? };
            Ok(Some(0))
        }
        27 => {
            let mut s = CSiftPacerSnapshot::default();
            unsafe { pg_leaf!(TestMaintenance; n0: 4, p0: ptr::from_mut(&mut s)).try_call()? };
            let mn = MODE_NAMES.get(s.mode as usize).copied().unwrap_or("FULL");
            text_datum(&format!("{mn} active={} delay={}", s.active_oltp, s.delay_ms)).map(Some)
        }
        28 => {
            let a = unsafe { pg_leaf!(TestMaintenance; n0: 6).try_run()? };
            Ok(Some(a.i0 as u64))
        }
        29 => {
            let a = unsafe { pg_leaf!(TestMaintenance; n0: 6).try_run()? };
            Ok(Some(a.i1 as u64))
        }
        30 => {
            let kind = kind_arg(fc, 1)?;
            enqueue_named(&CMaintReq { wake_backoff: kind == SIFT_MK_DERIVED_REFRESH, ..request(fc, kind)? })
        }
        31 => {
            let req = request(fc, kind_arg(fc, 1)?)?;
            let (_, _, nargs) = fc_arg(fc, 0)?;
            let delay_us = i64::from(fc_i32(fc, 4)?) * 1000;
            enqueue_named(&CMaintReq {
                tier: fc_i32(fc, 2)?,
                urgency: fc_i32(fc, 3)?.max(0) as u32,
                part_id: if nargs > 6 { fc_i64(fc, 6)? as u64 } else { 0 },
                wake_backoff: fc_bool(fc, 5)?,
                not_before: if delay_us > 0 { crate::maint::now_ts() + delay_us } else { 0 },
                ..req
            })
        }
        32 => {
            let (kind, part_id) = (kind_arg(fc, 1)?, fc_i64(fc, 2)? as u64);
            if maint_part_parallel(kind as i32, part_id) {
                return Err(ct_err_code(
                    ERRCODE_INVALID_PARAMETER_VALUE,
                    "a request for one partition needs the key of the partition",
                    Some("Use sift._test_f2_maint_enqueue_part."),
                ));
            }
            enqueue_named(&CMaintReq { part_id, ..request(fc, kind)? })
        }
        33 => {
            let reset = fc_bool(fc, 0)?;
            let mut v = [0u64; 3];
            if let Some(table) = sift_maint_table() {
                let watch = &mut table.write().watch;
                if reset {
                    (watch.self_wakes, watch.peer_wakes, watch.idle_rounds) = (0, 0, 0);
                }
                v = [watch.self_wakes, watch.peer_wakes, watch.idle_rounds];
            }
            res_row(fc, &v, &[false; 3]).map(Some)
        }
        34 => {
            let st = sift_maint_table().map_or_else(Default::default, |table| table.status());
            let pending = st.queued.iter().sum::<u32>() + st.claimed;
            let v = [st.stats.enqueued, st.stats.coalesced, st.stats.completed, st.stats.spawned, u64::from(pending)];
            res_row(fc, &v, &[false; 5]).map(Some)
        }
        35 => {
            let (db, rel, kind) = (my_db_id()?, fc_oid(fc, 0)?, job_arg(&fc_text(fc, 2)?)?);
            if fc_bool(fc, 1)? {
                queue()?.write().watch = TestWatch { db, rel, kind, ..TestWatch::default() };
            }
            let watch = watched(rel, kind)?;
            res_row(fc, &[watch.enqueued, watch.attempts], &[false; 2]).map(Some)
        }
        36 => {
            let watch = watched(fc_oid(fc, 0)?, job_arg(&fc_text(fc, 1)?)?)?;
            let parts: Vec<_> =
                watch.parts.iter().filter(|p| p.1 > 0).map(|(part, claims)| format!("{part}={claims}")).collect();
            text_datum(&parts.join(",")).map(Some)
        }
        37 => {
            let budget = (fc_i32(fc, 0)? as u64) << 20;
            let wal_add = (fc_i32(fc, 1)? as u64) << 10;
            let written = (fc_i32(fc, 2)? as u64) << 20;
            let bytes = (fc_i32(fc, 3)? as u64) << 20;
            let indiv = fc_bool(fc, 4)?;
            let twice = fc_bool(fc, 5)?;
            let mut a = unsafe { pg_leaf!(TestMaintenance; n1: 4, n0: 9).try_run()? };
            let wal_orig = a.u0;
            a.n1 = 5;
            a.b0 = false;
            a.u0 = wal_add;
            unsafe { a.try_call()? };
            a.n1 = 6;
            a.u0 = written;
            unsafe { a.try_call()? };
            a.n1 = 7;
            a.u0 = budget;
            a.u1 = bytes;
            a.b1 = indiv;
            unsafe { a.try_call()? };
            let mut allowed = a.b0;
            if allowed && twice {
                unsafe { a.try_call()? };
                allowed = a.b0;
            }
            a.n1 = 5;
            a.b0 = true;
            a.u0 = wal_orig;
            unsafe { a.try_call()? };
            a.n1 = 8;
            unsafe { a.try_call()? };
            Ok(Some(u64::from(allowed)))
        }
        38 => {
            let db = my_db_id()?;
            let mut cl = [0u8; 192];
            cl[8..12].copy_from_slice(&db.to_ne_bytes());
            cl[12..16].copy_from_slice(&fc_oid(fc, 0)?.to_ne_bytes());
            cl[16..20].copy_from_slice(&fc_i32(fc, 1)?.to_ne_bytes());
            cl[20..24].copy_from_slice(&SIFT_TIER_P1.to_ne_bytes());
            let seed = fc_i32(fc, 2)? as u64;
            let mut a = unsafe { pg_leaf!(TestMaintenance; n1: 4, n0: 9).try_run()? };
            let wal_at = a.u0;
            a.n1 = 5;
            a.b0 = false;
            a.u0 = seed;
            unsafe { a.try_call()? };
            a.n1 = 11;
            a.p0 = cl.as_mut_ptr().cast();
            let res = unsafe { a.try_call() };
            let mut ea = pg_leaf!(TestMaintenance; n1: 8, n0: 9);
            let _ = unsafe { ea.try_call() };
            ea.n1 = 5;
            ea.b0 = false;
            ea.u0 = seed.wrapping_neg();
            let _ = unsafe { ea.try_call() };
            res?;
            let step = a.i0;
            let vals = [
                u64::from(step == i64::from(SIFT_MSTEP_MORE)),
                a.u0,
                a.u1.wrapping_sub(wal_at).wrapping_sub(seed),
                u64::from(step == i64::from(SIFT_MSTEP_BUSY)),
            ];
            res_row(fc, &vals, &[false; 4]).map(Some)
        }
        39 => {
            let tier = fc_i32(fc, 0)?;
            let wr = (fc_i32(fc, 1)? as u64) << 10;
            let lim = fc_i32(fc, 2)?;
            let lock_rel = fc_oid(fc, 3)?;
            let mut a = unsafe { pg_leaf!(TestMaintenance; n1: 4, n0: 9).try_run()? };
            let wal_at = a.u0;
            let mut lock_wal = false;
            if lock_rel != 0 {
                a.n1 = 9;
                a.n2 = lock_rel;
                unsafe { a.try_call()? };
                lock_wal = a.u0 > wal_at;
            }
            a.n1 = 6;
            a.u0 = wr;
            unsafe { a.try_call()? };
            a.n1 = 10;
            a.i0 = i64::from(tier);
            a.i1 = i64::from(lim);
            unsafe { a.try_call()? };
            let spent = a.b0;
            a.n1 = 8;
            unsafe { a.try_call()? };
            if lock_rel != 0 && !lock_wal {
                return Err(ct_err("test maintenance lock generated no WAL"));
            }
            Ok(Some(u64::from(spent)))
        }
        40 => {
            let mut v = [0u64; 3];
            if let Some(table) = sift_maint_table() {
                let all = table.status().stats.coalesced;
                let locked = table.read().status(0).stats.coalesced;
                v = [locked, all - locked, u64::from(table.counters().max_workers.load(Ordering::Relaxed))];
            }
            res_row(fc, &v, &[false; 3]).map(Some)
        }
        41 => {
            let a = unsafe { pg_leaf!(TestMaintenance; n1: 12, n0: 9, i0: i64::from(fc_i32(fc, 0)?)).try_run()? };
            Ok(Some(a.i0 as u64))
        }
        42 => {
            let n = fc_i32(fc, 0)?.max(0) as usize;
            let (table, db) = (queue()?, my_db_id()?);
            let who = Worker { db, pid: crate::maint::my_proc_pid(), procno: crate::maint::my_proc_num() };
            for w in HELD_WORKERS.with(RefCell::take).into_iter().rev() {
                table.write().worker_exit(w, who.pid);
            }
            let mut held = Vec::new();
            while held.len() < n && held.len() < SIFT_MAINT_MAX_WORKERS {
                let ticket = table.reserve(db, SIFT_TIER_P0 as u32);
                if ticket.worker < 0 {
                    break;
                }
                let _ = table.worker_started(ticket, who);
                held.push(ticket.worker);
            }
            let count = held.len() as u64;
            HELD_WORKERS.with(|h| h.replace(held));
            Ok(Some(count))
        }
        43 => {
            let a = unsafe { pg_leaf!(TestMaintenance; n1: 12, n0: 9, i0: 0).try_run()? };
            res_row(fc, &[a.i1 as u64, a.i2 as u64], &[false; 2]).map(Some)
        }
        44 => {
            let db = my_db_id()?;
            queue()?.write().mark_rescan(db);
            Ok(Some(0))
        }
        45 => {
            let table = queue()?;
            let req = CMaintReq { tier: SIFT_TIER_P0, ..request(fc, SIFT_MK_SLAB_FLUSH)? };
            let claim = if table.enqueue(&req) == SIFT_ENQ_QUEUED { table.claim(req.db, true, false) } else { None };
            let claim = claim.ok_or_else(|| ct_err("the test could not claim its maintenance request"))?;
            let later = crate::maint::now_ts() + SIFT_MAINT_DEFER_US + 1_000_000;
            if !table.write().complete(&claim, crate::maint::my_proc_pid(), SIFT_MSTEP_FAILED, later) {
                return Err(ct_err("the test could not defer its maintenance request"));
            }
            crate::maint::runtime::sift_maint_wake_here();
            Ok(Some(0))
        }
        46 => {
            let b = fc_text(fc, 0)?;
            let cb = std::ffi::CString::new(b).unwrap_or_default();
            let a = unsafe { pg_leaf!(TestMaintenance; n1: 0, n0: 9, p0: cb.as_ptr().cast_mut()).try_run()? };
            if !a.b0 {
                return Err(ct_err("the test build ID is too long"));
            }
            Ok(Some(0))
        }
        47 => {
            let mut bytes = 0u64;
            let mut chunk = 1u64 << 20;
            while chunk != 0 {
                loop {
                    let a = unsafe { pg_leaf!(TestMaintenance; n1: 1, n0: 9, u0: chunk).try_run()? };
                    if a.p0.is_null() {
                        break;
                    }
                    bytes += chunk;
                }
                chunk >>= 1;
            }
            Ok(Some(bytes))
        }
        48 => {
            let a = unsafe { pg_leaf!(TestMaintenance; n1: 2, n0: 9, b0: fc_bool(fc, 0)?).try_run()? };
            if !a.b1 {
                return Err(ct_err("the test could not start a PostgreSQL background worker"));
            }
            Ok(Some(a.i0 as u64))
        }
        _ => Err(ct_err("unknown maint test id")),
    }
}
