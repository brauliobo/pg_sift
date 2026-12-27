//! Maintenance, pacer, and worker queue SQL tests (`#[cfg(feature = "testing")]`),
//! replacing `src/host_pg/core_test_maint_pg.c`.

use crate::crt::test_pg::TestMaintenance;
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_pg_base::pg_leaf;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::abi::consts::{
    ERRCODE_INVALID_PARAMETER_VALUE, SIFT_MAINT_COALESCED_SHARDS, SIFT_MAINT_MAX_WORKERS,
    SIFT_MAINT_TIER_DEFAULT, SIFT_TIER_P0, SIFT_TIER_P1,
};
use crate::crt::pg_rs_call;
use crate::crt::test_pg::{
    CtResult, ct_err, ct_err_code, fc_arg, fc_bool, fc_i32, fc_i64, fc_oid, fc_text, res_row,
    sift_core_test_guc_var, text_datum,
};
use crate::f1::store::host::GetCurrentTimestamp;

const MODE_NAMES: [&str; 4] = ["FULL", "MODERATE", "THROTTLED", "DEFERRED"];
const ENQ_NAMES: [&CStr; 6] = [
    c"queued",
    c"coalesced",
    c"upgraded",
    c"evicted",
    c"full",
    c"unavailable",
];
use crate::abi::consts::{
    SIFT_MK_DERIVED_REFRESH, SIFT_MK_N, SIFT_MK_QUARANTINE_MARK, SIFT_MK_SLAB_FLUSH,
    SIFT_MSTEP_BUSY, SIFT_MSTEP_MORE,
};
const SIFT_MAINT_TEST_PARTS: usize = 16;
const SIFT_TEST_PHASE_QUARANTINE_NO_SNAPSHOT: i64 = 40;
const SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT: i64 = 41;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CSiftPacerSnapshot {
    active_oltp: u32,
    mode: u32,
    delay_ms: i32,
}

#[repr(C, align(8))]
#[derive(Copy, Clone)]
struct CSiftMaintReq {
    raw: [u8; 104],
}
impl Default for CSiftMaintReq {
    fn default() -> Self {
        Self { raw: [0; 104] }
    }
}
impl CSiftMaintReq {
    fn set(
        &mut self,
        db: u32,
        rel: u32,
        kind: i32,
        tier: i32,
        urgency: u32,
        part_id: u64,
        wake_backoff: bool,
        not_before: i64,
    ) {
        self.raw[0..4].copy_from_slice(&db.to_ne_bytes());
        self.raw[4..8].copy_from_slice(&rel.to_ne_bytes());
        self.raw[8..12].copy_from_slice(&kind.to_ne_bytes());
        self.raw[12..16].copy_from_slice(&tier.to_ne_bytes());
        self.raw[16..20].copy_from_slice(&urgency.to_ne_bytes());
        self.raw[24..32].copy_from_slice(&part_id.to_ne_bytes());
        self.raw[32] = u8::from(wake_backoff);
        self.raw[40..48].copy_from_slice(&not_before.to_ne_bytes());
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftMaintTestWatch {
    db: u32,
    rel: u32,
    kind: i32,
    _pad: u32,
    enqueued: u64,
    attempts: u64,
    nparts: u32,
    _pad2: u32,
    part_id: [u64; SIFT_MAINT_TEST_PARTS],
    part_attempts: [u64; SIFT_MAINT_TEST_PARTS],
    self_wakes: u64,
    peer_wakes: u64,
    idle_rounds: u64,
}
const _: () = assert!(core::mem::size_of::<CSiftMaintTestWatch>() == 320);

impl Default for CSiftMaintTestWatch {
    fn default() -> Self {
        Self {
            db: 0,
            rel: 0,
            kind: 0,
            _pad: 0,
            enqueued: 0,
            attempts: 0,
            nparts: 0,
            _pad2: 0,
            part_id: [0; SIFT_MAINT_TEST_PARTS],
            part_attempts: [0; SIFT_MAINT_TEST_PARTS],
            self_wakes: 0,
            peer_wakes: 0,
            idle_rounds: 0,
        }
    }
}

thread_local! {
    static HELD_WORKERS: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
}

fn my_db_id(err: *mut SiftErrBuf) -> CtResult<u32> {
    let mut a = pg_leaf!(TestMaintenance; n0: 6);
    crate::crt::test_pg::checked(unsafe { a.call(err) })?;
    Ok(a.n1)
}

#[inline]
fn maint_part_parallel(kind: i32, part_id: u64) -> bool {
    part_id != 0 && (kind == 2 || kind == 3 || kind == 4)
}

pub fn sift_maint_enq_name(res: u32) -> *const c_char {
    ENQ_NAMES
        .get(res as usize)
        .copied()
        .unwrap_or(c"unavailable")
        .as_ptr()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_test_watch_attempt(w_ptr: *mut c_void, part_id: u64) {
    let w = unsafe { &mut *(w_ptr.cast::<CSiftMaintTestWatch>()) };
    w.attempts += 1;
    let np = w.nparts as usize;
    let mut k = 0usize;
    while k < np {
        if w.part_id[k] == part_id {
            break;
        }
        k += 1;
    }
    if k < SIFT_MAINT_TEST_PARTS {
        if k == np {
            w.part_id[k] = part_id;
            w.nparts += 1;
        }
        w.part_attempts[k] += 1;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_maint_snapshot_gate(kind: i32) {
    let gate = unsafe { *sift_core_test_guc_var(84).cast::<i32>() };
    if gate == 0 {
        return;
    }
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut a = pg_leaf!(TestMaintenance; n0: 7);
            if kind == SIFT_MK_SLAB_FLUSH as i32 {
                a.n1 = 0;
                if let Err(st) = crate::crt::test_pg::checked(a.call(eb)) {
                    return st;
                }
                a.n1 = 1;
                a.i0 = SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT;
                if let Err(st) = crate::crt::test_pg::checked(a.call(eb)) {
                    return st;
                }
            } else if kind == SIFT_MK_QUARANTINE_MARK as i32 {
                a.n1 = 2;
                if let Err(st) = crate::crt::test_pg::checked(a.call(eb)) {
                    return st;
                }
                if !a.b0 {
                    a.n1 = 1;
                    a.i0 = SIFT_TEST_PHASE_QUARANTINE_NO_SNAPSHOT;
                    if let Err(st) = crate::crt::test_pg::checked(a.call(eb)) {
                        return st;
                    }
                }
            }
            SiftStatus::Ok
        });
    }
}

pub(crate) fn run_pg_worker_main(main_arg: u64, err: *mut SiftErrBuf) -> CtResult<()> {
    let mut a = pg_leaf!(TestMaintenance; n1: 3, n0: 9, u0: main_arg);
    crate::crt::test_pg::checked(unsafe { a.call(err) })
}

pub(crate) fn dispatch(id: u32, fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<Option<u64>> {
    match id {
        23 => {
            let mut a = pg_leaf!(TestMaintenance; n0: 0, i1: fc_i64(fc.cast(), 1, err)?, i0: i64::from(fc_i32(fc.cast(), 0, err)?));
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            Ok(Some(0))
        }
        24 => {
            let mut a = pg_leaf!(TestMaintenance; n0: 1, i1: fc_i64(fc.cast(), 1, err)?, i0: i64::from(fc_i32(fc.cast(), 0, err)?));
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            Ok(Some(u64::from(a.b0)))
        }
        25 => {
            let usecs = fc_i64(fc.cast(), 0, err)?;
            let scans = fc_i64(fc.cast(), 1, err)?;
            for _ in 0..scans {
                let mut a = pg_leaf!(TestMaintenance; n0: 2, i0: usecs);
                crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            }
            let mut sa = pg_leaf!(TestMaintenance; n0: 3);
            crate::crt::test_pg::checked(unsafe { sa.call(err) })?;
            text_datum(&format!("{} {}", sa.u0, sa.u1), err).map(Some)
        }
        26 => {
            let mut a = pg_leaf!(TestMaintenance; n0: 5);
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            Ok(Some(0))
        }
        27 => {
            let mut s = CSiftPacerSnapshot::default();
            let mut a = pg_leaf!(TestMaintenance; n0: 4, p0: ptr::from_mut(&mut s).cast());
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            let mn = MODE_NAMES.get(s.mode as usize).copied().unwrap_or("FULL");
            text_datum(
                &format!("{mn} active={} delay={}", s.active_oltp, s.delay_ms),
                err,
            )
            .map(Some)
        }
        28 => {
            let mut a = pg_leaf!(TestMaintenance; n0: 6);
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            Ok(Some(a.i0 as u64))
        }
        29 => {
            let mut a = pg_leaf!(TestMaintenance; n0: 6);
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            Ok(Some(a.i1 as u64))
        }
        30 => {
            let db = my_db_id(err)?;
            let kind = fc_i32(fc.cast(), 1, err)?;
            if !(0..SIFT_MK_N as i32).contains(&kind) {
                return Err(ct_err("invalid kind of maintenance", err));
            }
            let mut req = CSiftMaintReq::default();
            req.set(
                db,
                fc_oid(fc.cast(), 0, err)?,
                kind,
                SIFT_MAINT_TIER_DEFAULT,
                0,
                0,
                kind == SIFT_MK_DERIVED_REFRESH as i32,
                0,
            );
            let mut a = pg_leaf!(TestMaintenance; n1: 5, n0: 8, p1: ptr::from_mut(&mut req).cast(), p0: core::ptr::null_mut());
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            let nm = unsafe { CStr::from_ptr(sift_maint_enq_name(a.i0 as u32)) }.to_string_lossy();
            text_datum(&nm, err).map(Some)
        }
        31 => {
            let db = my_db_id(err)?;
            let kind = fc_i32(fc.cast(), 1, err)?;
            if !(0..SIFT_MK_N as i32).contains(&kind) {
                return Err(ct_err("invalid kind of maintenance", err));
            }
            let (_, _, nargs) = fc_arg(fc.cast(), 0, err)?;
            let part_id = if nargs > 6 {
                fc_i64(fc.cast(), 6, err)? as u64
            } else {
                0
            };
            let delay_ms = fc_i32(fc.cast(), 4, err)?;
            let not_before = if delay_ms > 0 {
                (unsafe { GetCurrentTimestamp() }) + i64::from(delay_ms) * 1000
            } else {
                0
            };
            let mut req = CSiftMaintReq::default();
            req.set(
                db,
                fc_oid(fc.cast(), 0, err)?,
                kind,
                fc_i32(fc.cast(), 2, err)?,
                fc_i32(fc.cast(), 3, err)?.max(0) as u32,
                part_id,
                fc_bool(fc.cast(), 5, err)?,
                not_before,
            );
            let mut a = pg_leaf!(TestMaintenance; n1: 5, n0: 8, p1: ptr::from_mut(&mut req).cast(), p0: core::ptr::null_mut());
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            let nm = unsafe { CStr::from_ptr(sift_maint_enq_name(a.i0 as u32)) }.to_string_lossy();
            text_datum(&nm, err).map(Some)
        }
        32 => {
            let db = my_db_id(err)?;
            let kind = fc_i32(fc.cast(), 1, err)?;
            let part_id = fc_i64(fc.cast(), 2, err)? as u64;
            if !(0..SIFT_MK_N as i32).contains(&kind) {
                return Err(ct_err("invalid kind of maintenance", err));
            }
            if maint_part_parallel(kind, part_id) {
                return Err(ct_err_code(
                    ERRCODE_INVALID_PARAMETER_VALUE,
                    "a request for one partition needs the key of the partition",
                    Some("Use sift._test_f2_maint_enqueue_part."),
                    err,
                ));
            }
            let mut req = CSiftMaintReq::default();
            req.set(
                db,
                fc_oid(fc.cast(), 0, err)?,
                kind,
                SIFT_MAINT_TIER_DEFAULT,
                0,
                part_id,
                false,
                0,
            );
            let mut a = pg_leaf!(TestMaintenance; n1: 5, n0: 8, p1: ptr::from_mut(&mut req).cast(), p0: core::ptr::null_mut());
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            let nm = unsafe { CStr::from_ptr(sift_maint_enq_name(a.i0 as u32)) }.to_string_lossy();
            text_datum(&nm, err).map(Some)
        }
        33 => {
            let reset = fc_bool(fc.cast(), 0, err)?;
            let mut a = pg_leaf!(TestMaintenance; n1: 0, n0: 8);
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            let mut v = [0u64; 3];
            if !a.p0.is_null() {
                unsafe {
                    let tw = a.p0.cast::<u8>().add(22_470_864);
                    let sw = &*(tw.add(296).cast::<AtomicU64>());
                    let pw = &*(tw.add(304).cast::<AtomicU64>());
                    let ir = &*(tw.add(312).cast::<AtomicU64>());
                    if reset {
                        sw.store(0, Ordering::Relaxed);
                        pw.store(0, Ordering::Relaxed);
                        ir.store(0, Ordering::Relaxed);
                    }
                    v = [
                        sw.load(Ordering::Relaxed),
                        pw.load(Ordering::Relaxed),
                        ir.load(Ordering::Relaxed),
                    ];
                }
            }
            res_row(fc.cast(), &v, &[false; 3], err).map(Some)
        }
        34 => {
            let mut st_buf = [0u8; 120];
            let mut a = pg_leaf!(TestMaintenance; n1: 6, n0: 8, p1: st_buf.as_mut_ptr().cast(), p0: core::ptr::null_mut());
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            let r_u64 =
                |off: usize| u64::from_ne_bytes(st_buf[off..off + 8].try_into().unwrap_or([0; 8]));
            let r_i32 =
                |off: usize| i32::from_ne_bytes(st_buf[off..off + 4].try_into().unwrap_or([0; 4]));
            let pending = r_i32(8) + r_i32(12) + r_i32(16) + r_i32(20) + r_i32(24);
            res_row(
                fc.cast(),
                &[r_u64(32), r_u64(40), r_u64(80), r_u64(96), pending as u64],
                &[false; 5],
                err,
            )
            .map(Some)
        }
        35 => {
            let db = my_db_id(err)?;
            let rel = fc_oid(fc.cast(), 0, err)?;
            let reset = fc_bool(fc.cast(), 1, err)?;
            let job = fc_text(fc.cast(), 2, err)?;
            let cjob = std::ffi::CString::new(job.as_str()).unwrap_or_default();
            let mut ka = pg_leaf!(TestMaintenance; n1: 7, n0: 8, p1: cjob.as_ptr().cast_mut().cast(), p0: core::ptr::null_mut());
            crate::crt::test_pg::checked(unsafe { ka.call(err) })?;
            if ka.p0.is_null() {
                return Err(ct_err("the maintenance queue is unavailable", err));
            }
            let kind = ka.i0 as i32;
            if kind == SIFT_MK_N as i32 && job != "any" {
                return Err(ct_err(&format!("unknown maintenance job \"{job}\""), err));
            }
            let mut w = CSiftMaintTestWatch {
                db,
                rel,
                kind,
                ..Default::default()
            };
            let mut wa = pg_leaf!(TestMaintenance; n1: 8, n0: 8, b0: reset, p1: ptr::from_mut(&mut w).cast(), p0: core::ptr::null_mut());
            crate::crt::test_pg::checked(unsafe { wa.call(err) })?;
            if w.db != db || w.rel != rel || w.kind != kind {
                return Err(ct_err(
                    "the maintenance queue is not watching this index and job",
                    err,
                ));
            }
            res_row(fc.cast(), &[w.enqueued, w.attempts], &[false; 2], err).map(Some)
        }
        36 => {
            let db = my_db_id(err)?;
            let rel = fc_oid(fc.cast(), 0, err)?;
            let job = fc_text(fc.cast(), 1, err)?;
            let cjob = std::ffi::CString::new(job.as_str()).unwrap_or_default();
            let mut ka = pg_leaf!(TestMaintenance; n1: 7, n0: 8, p1: cjob.as_ptr().cast_mut().cast(), p0: core::ptr::null_mut());
            crate::crt::test_pg::checked(unsafe { ka.call(err) })?;
            if ka.p0.is_null() {
                return Err(ct_err("the maintenance queue is unavailable", err));
            }
            let kind = ka.i0 as i32;
            if kind == SIFT_MK_N as i32 && job != "any" {
                return Err(ct_err(&format!("unknown maintenance job \"{job}\""), err));
            }
            let mut w = CSiftMaintTestWatch::default();
            let mut wa = pg_leaf!(TestMaintenance; n1: 8, n0: 8, b0: false, p1: ptr::from_mut(&mut w).cast(), p0: core::ptr::null_mut());
            crate::crt::test_pg::checked(unsafe { wa.call(err) })?;
            if w.db != db || w.rel != rel || w.kind != kind {
                return Err(ct_err(
                    "the maintenance queue is not watching this index and job",
                    err,
                ));
            }
            let mut s = String::new();
            for k in 0..(w.nparts as usize).min(SIFT_MAINT_TEST_PARTS) {
                if k > 0 {
                    s.push(',');
                }
                s.push_str(&format!("{}={}", w.part_id[k], w.part_attempts[k]));
            }
            text_datum(&s, err).map(Some)
        }
        37 => {
            let budget = (fc_i32(fc.cast(), 0, err)? as u64) << 20;
            let wal_add = (fc_i32(fc.cast(), 1, err)? as u64) << 10;
            let written = (fc_i32(fc.cast(), 2, err)? as u64) << 20;
            let bytes = (fc_i32(fc.cast(), 3, err)? as u64) << 20;
            let indiv = fc_bool(fc.cast(), 4, err)?;
            let twice = fc_bool(fc.cast(), 5, err)?;
            let mut a = pg_leaf!(TestMaintenance; n1: 4, n0: 9);
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            let wal_orig = a.u0;
            a.n1 = 5;
            a.b0 = false;
            a.u0 = wal_add;
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            a.n1 = 6;
            a.u0 = written;
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            a.n1 = 7;
            a.u0 = budget;
            a.u1 = bytes;
            a.b1 = indiv;
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            let mut allowed = a.b0;
            if allowed && twice {
                crate::crt::test_pg::checked(unsafe { a.call(err) })?;
                allowed = a.b0;
            }
            a.n1 = 5;
            a.b0 = true;
            a.u0 = wal_orig;
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            a.n1 = 8;
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            Ok(Some(u64::from(allowed)))
        }
        38 => {
            let db = my_db_id(err)?;
            let mut cl = [0u8; 192];
            cl[8..12].copy_from_slice(&db.to_ne_bytes());
            cl[12..16].copy_from_slice(&fc_oid(fc.cast(), 0, err)?.to_ne_bytes());
            cl[16..20].copy_from_slice(&fc_i32(fc.cast(), 1, err)?.to_ne_bytes());
            cl[20..24].copy_from_slice(&SIFT_TIER_P1.to_ne_bytes());
            let seed = fc_i32(fc.cast(), 2, err)? as u64;
            let mut a = pg_leaf!(TestMaintenance; n1: 4, n0: 9);
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            let wal_at = a.u0;
            a.n1 = 5;
            a.b0 = false;
            a.u0 = seed;
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            a.n1 = 11;
            a.p0 = cl.as_mut_ptr().cast();
            let res = crate::crt::test_pg::checked(unsafe { a.call(err) });
            let mut ea = pg_leaf!(TestMaintenance; n1: 8, n0: 9);
            let _ = crate::crt::test_pg::checked(unsafe { ea.call(err) });
            ea.n1 = 5;
            ea.b0 = false;
            ea.u0 = seed.wrapping_neg();
            let _ = crate::crt::test_pg::checked(unsafe { ea.call(err) });
            res?;
            let step = a.i0;
            let vals = [
                u64::from(step == i64::from(SIFT_MSTEP_MORE)),
                a.u0,
                a.u1.wrapping_sub(wal_at).wrapping_sub(seed),
                u64::from(step == i64::from(SIFT_MSTEP_BUSY)),
            ];
            res_row(fc.cast(), &vals, &[false; 4], err).map(Some)
        }
        39 => {
            let tier = fc_i32(fc.cast(), 0, err)?;
            let wr = (fc_i32(fc.cast(), 1, err)? as u64) << 10;
            let lim = fc_i32(fc.cast(), 2, err)?;
            let lock_rel = fc_oid(fc.cast(), 3, err)?;
            let mut a = pg_leaf!(TestMaintenance; n1: 4, n0: 9);
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            let wal_at = a.u0;
            let mut lock_wal = false;
            if lock_rel != 0 {
                a.n1 = 9;
                a.n2 = lock_rel;
                crate::crt::test_pg::checked(unsafe { a.call(err) })?;
                lock_wal = a.u0 > wal_at;
            }
            a.n1 = 6;
            a.u0 = wr;
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            a.n1 = 10;
            a.i0 = i64::from(tier);
            a.i1 = i64::from(lim);
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            let spent = a.b0;
            a.n1 = 8;
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            if lock_rel != 0 && !lock_wal {
                return Err(ct_err("test maintenance lock generated no WAL", err));
            }
            Ok(Some(u64::from(spent)))
        }
        40 => {
            let mut w = CSiftMaintTestWatch::default();
            let mut a = pg_leaf!(TestMaintenance; n1: 8, n0: 8, b0: false, p1: ptr::from_mut(&mut w).cast(), p0: core::ptr::null_mut());
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            let mut v = [0u64; 3];
            if !a.p0.is_null() {
                v[0] = a.u0;
                let mut fast = 0u64;
                unsafe {
                    let base = a.p0.cast::<u8>();
                    for i in 0..SIFT_MAINT_COALESCED_SHARDS {
                        fast += (*(base.add(512 + i * 128).cast::<AtomicU64>()))
                            .load(Ordering::Relaxed);
                    }
                    v[1] = fast;
                    v[2] = u64::from((*(base.add(20).cast::<AtomicU32>())).load(Ordering::Relaxed));
                }
            }
            res_row(fc.cast(), &v, &[false; 3], err).map(Some)
        }
        41 => {
            let mut a =
                pg_leaf!(TestMaintenance; n1: 12, n0: 9, i0: i64::from(fc_i32(fc.cast(), 0, err)?));
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            Ok(Some(a.i0 as u64))
        }
        42 => {
            let n = fc_i32(fc.cast(), 0, err)?.max(0) as usize;
            let mut check = pg_leaf!(TestMaintenance; n1: 0, n0: 8);
            crate::crt::test_pg::checked(unsafe { check.call(err) })?;
            if check.p0.is_null() {
                return Err(ct_err("the table of the queue is not there", err));
            }
            let prev: Vec<i32> = HELD_WORKERS.with(|h| h.borrow_mut().drain(..).collect());
            for w in prev.into_iter().rev() {
                let mut a = pg_leaf!(TestMaintenance; n1: 12, n0: 8, i0: i64::from(w));
                crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            }
            let mut cur = Vec::new();
            while cur.len() < n && cur.len() < SIFT_MAINT_MAX_WORKERS {
                let mut tk = [0i32; 2];
                let mut a = pg_leaf!(TestMaintenance; n1: 11, n0: 8, p1: tk.as_mut_ptr().cast(), p0: core::ptr::null_mut());
                crate::crt::test_pg::checked(unsafe { a.call(err) })?;
                if tk[0] < 0 {
                    break;
                }
                cur.push(tk[0]);
            }
            let cnt = cur.len() as u64;
            HELD_WORKERS.with(|h| *h.borrow_mut() = cur);
            Ok(Some(cnt))
        }
        43 => {
            let mut a = pg_leaf!(TestMaintenance; n1: 12, n0: 9, i0: 0);
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            res_row(fc.cast(), &[a.i1 as u64, a.i2 as u64], &[false; 2], err).map(Some)
        }
        44 => {
            let mut a = pg_leaf!(TestMaintenance; n1: 10, n0: 8);
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            if a.p0.is_null() {
                return Err(ct_err("the table of the queue is not there", err));
            }
            Ok(Some(0))
        }
        45 => {
            let db = my_db_id(err)?;
            let mut req = CSiftMaintReq::default();
            req.set(
                db,
                fc_oid(fc.cast(), 0, err)?,
                SIFT_MK_SLAB_FLUSH as i32,
                SIFT_TIER_P0,
                0,
                0,
                false,
                0,
            );
            let mut cl = [0u8; 192];
            let mut a = pg_leaf!(TestMaintenance; n1: 1, n0: 8, p1: ptr::from_mut(&mut req).cast(), p0: core::ptr::null_mut());
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            if a.p0.is_null() || a.i0 != 0 {
                return Err(ct_err(
                    "the test could not claim its maintenance request",
                    err,
                ));
            }
            a.n1 = 2;
            a.b0 = true;
            a.p1 = cl.as_mut_ptr().cast();
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            if !a.b0 {
                return Err(ct_err(
                    "the test could not claim its maintenance request",
                    err,
                ));
            }
            a.n1 = 3;
            a.p1 = cl.as_mut_ptr().cast();
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            if !a.b0 {
                return Err(ct_err(
                    "the test could not defer its maintenance request",
                    err,
                ));
            }
            a.n1 = 4;
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            Ok(Some(0))
        }
        46 => {
            let b = fc_text(fc.cast(), 0, err)?;
            let cb = std::ffi::CString::new(b).unwrap_or_default();
            let mut a = pg_leaf!(TestMaintenance; n1: 0, n0: 9, p0: cb.as_ptr().cast_mut().cast());
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            if !a.b0 {
                return Err(ct_err("the test build ID is too long", err));
            }
            Ok(Some(0))
        }
        47 => {
            let mut bytes = 0u64;
            let mut chunk = 1u64 << 20;
            while chunk != 0 {
                loop {
                    let mut a = pg_leaf!(TestMaintenance; n1: 1, n0: 9, u0: chunk);
                    crate::crt::test_pg::checked(unsafe { a.call(err) })?;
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
            let mut a = pg_leaf!(TestMaintenance; n1: 2, n0: 9, b0: fc_bool(fc.cast(), 0, err)?);
            crate::crt::test_pg::checked(unsafe { a.call(err) })?;
            if !a.b1 {
                return Err(ct_err(
                    "the test could not start a PostgreSQL background worker",
                    err,
                ));
            }
            Ok(Some(a.i0 as u64))
        }
        _ => Err(ct_err("unknown maint test id", err)),
    }
}
