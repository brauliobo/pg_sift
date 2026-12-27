//! Parallel morsel, par_group, par_barrier, DSM registry, and SHM lease SQL tests
//! (`#[cfg(feature = "testing")]`), replacing `src/host_pg/core_test_par_shm_pg.c`.

use crate::crt::test::TestMaintenance;
use crate::crt::test::TestParallel;
use crate::f1::store::host::InspectRuntime;
use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};
use sift_pg_base::pg_leaf;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::morsel_test::check_lane_runs;
use sift_shm::morsel_test::claim_ok;
use sift_shm::morsel_test::fill_zipf_part_sizes;
use sift_shm::morsel_test::flat_start;
use sift_shm::morsel_test::lane_work_sum;

use crate::abi::consts::{
    ERRCODE_INTERNAL_ERROR, ERRCODE_INVALID_PARAMETER_VALUE, SIFT_MAINT_TIER_DEFAULT,
    SIFT_PAR_MAX_THREADS, SIFT_SHM_TID_LEASES, SIFT_TID_LEASE_CLAIMING,
};
use crate::c::sift_host_alloc;
use crate::crt::sift_fmix64;
use crate::crt::test::CtResult;
use crate::crt::test::ct_err;
use crate::crt::test::ct_err_code;
use crate::crt::test::deconstruct_i32_arr;
use crate::crt::test::deconstruct_i64_arr;
use crate::crt::test::fc_arg;
use crate::crt::test::fc_bool;
use crate::crt::test::fc_i32;
use crate::crt::test::fc_i64;
use crate::crt::test::fc_oid;
use crate::crt::test::fc_text;
use crate::crt::test::make_sqlstate;
use crate::crt::test::pg_f1_check_int;
use crate::crt::test::sift_lease_block0_x_locks;
use crate::crt::test::srf_init;
use crate::crt::test::srf_put;
use crate::crt::test::text_datum;
use crate::crt::test::tuple_row;
use crate::f1::store::host::{GetCurrentTimestamp, PG_ELEVEL_NOTICE, raise_ereport};
use crate::pg::externs::kill;

const KEY_SHARED: u64 = 0x5200_0000_0000_0003;
const KEY_TEST: u64 = 0x5100_0000_0000_0101;
use sift_pg_agg_exec::abi::par::SIFT_PAR_SHM_ALIGN;
use sift_pg_agg_exec::consts::SIFT_PAR_GROUP_LOW;
const SIFT_DSM_DEFERRED_MAX: usize = 8;
const SIFT_B0_SITES: usize = 4;
use crate::abi::consts::SIFT_MK_COMPACT_PART;
const PG_ELEVEL_FATAL: i64 = 22;
const ERRCODE_ADMIN_SHUTDOWN: u32 = make_sqlstate(*b"57P01");
const ERRCODE_INSUFFICIENT_RESOURCES: u32 = make_sqlstate(*b"53000");

static LAYOUT_PROBE_STAMP: AtomicI32 = AtomicI32::new(0);

#[inline]
const fn align_up(v: usize, a: usize) -> usize {
    (v + a - 1) & !(a - 1)
}

#[repr(C, align(64))]
struct MorselShared {
    parts: u32,
    total: u32,
    participants: u32,
    weighted: bool,
    _p0: [u8; 51],
    arrived: AtomicU32,
    _p1: [u8; 60],
    go: AtomicU32,
    _p2: [u8; 60],
    claims: AtomicU64,
    local_claims: AtomicU64,
    stolen_claims: AtomicU64,
    bad_claims: AtomicU64,
    max_run: AtomicU32,
    tail_run: AtomicU32,
    // `sizes[parts]` follows immediately at offset `size_of::<Self>()` (256)
}

use sift_pg_agg_exec::abi::par::CSiftMorsel;

#[repr(C, align(64))]
#[derive(Copy, Clone, Default)]
struct TallySlot {
    groups: u64,
    rows: u64,
}

struct ParTestState {
    key: Vec<u64>,
    arg: Vec<u64>,
    cancel_at: u32,
    units: AtomicU32,
    tally: [TallySlot; SIFT_PAR_MAX_THREADS],
    pid: i32,
}

#[repr(C)]
struct BarrierShared {
    b: [u8; 56],
    scenario: i32,
    passed: AtomicU32,
    first_gone: AtomicU32,
    tested: AtomicU32,
    held: AtomicU32,
    cv: [u8; 12],
}

#[repr(C)]
struct LayoutProbe {
    stamp: i32,
    pad: i32,
    calls: i64,
}

fn queue_off(parts: u32) -> usize {
    align_up(
        size_of::<MorselShared>() + parts as usize * 4,
        SIFT_PAR_SHM_ALIGN,
    )
}

fn visits_off(parts: u32, err: *mut SiftErrBuf) -> CtResult<usize> {
    let mut a = pg_leaf!(TestParallel; n2: parts, n1: 0, n0: 6);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    Ok(queue_off(parts) + align_up(a.u0 as usize, SIFT_PAR_SHM_ALIGN))
}

unsafe fn sizes_slice<'a>(s: *const MorselShared) -> &'a [u32] {
    let parts = unsafe { (*s).parts } as usize;
    if parts == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(s.byte_add(size_of::<MorselShared>()).cast(), parts) }
    }
}

unsafe fn visits_ptr(s: *mut MorselShared, v_off: usize) -> *mut AtomicU32 {
    unsafe { s.byte_add(v_off).cast() }
}

fn participant_run(s_ptr: *mut MorselShared, v_off: usize, err: *mut SiftErrBuf) -> CtResult<()> {
    let s = unsafe { &*s_ptr };
    let q = unsafe { s_ptr.byte_add(queue_off(s.parts)).cast::<c_void>() };
    let sizes = unsafe { sizes_slice(s_ptr) };
    let visits = unsafe { visits_ptr(s_ptr, v_off) };
    loop {
        let mut m = CSiftMorsel::default();
        let mut a = pg_leaf!(TestParallel; n1: 3, n0: 6, p1: ptr::from_mut(&mut m), p0: q);
        crate::crt::test::checked(unsafe { a.call(err) })?;
        if !a.b0 {
            break;
        }
        let flat = if m.part < s.parts {
            flat_start(sizes, m.part) + m.first
        } else {
            0
        };
        s.claims.fetch_add(1, Ordering::Relaxed);
        if m.stolen {
            s.stolen_claims.fetch_add(1, Ordering::Relaxed);
        } else {
            s.local_claims.fetch_add(1, Ordering::Relaxed);
        }
        if !claim_ok(
            sizes,
            s.total,
            s.participants,
            s.weighted,
            m.part,
            m.first,
            m.n,
            flat,
        ) {
            s.bad_claims.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        for g in 0..m.n {
            unsafe { (*visits.add((flat + g) as usize)).fetch_add(1, Ordering::Relaxed) };
        }
        while m.n > s.max_run.load(Ordering::Relaxed) {
            s.max_run.store(m.n, Ordering::Relaxed);
        }
        if flat + m.n == s.total {
            s.tail_run.store(m.n, Ordering::Relaxed);
        }
    }
    Ok(())
}

pub(crate) fn run_morsel_worker(toc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    let mut a = pg_leaf!(TestParallel; n0: 2, p0: toc, u0: KEY_SHARED);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    let s = a.p1.cast::<MorselShared>();
    let parts = unsafe { (*s).parts };
    let v_off = visits_off(parts, err)?;
    unsafe { (*s).arrived.fetch_add(1, Ordering::AcqRel) };
    while unsafe { (*s).go.load(Ordering::Acquire) } == 0 {
        pg_f1_check_int(err)?;
        core::hint::spin_loop();
    }
    participant_run(s, v_off, err)
}

fn morsel_open(
    workers: i32,
    size: usize,
    err: *mut SiftErrBuf,
) -> CtResult<(*mut c_void, *mut MorselShared)> {
    if workers == 0 {
        let mem = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), size, 8, false, err) };
        if mem.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        let aligned = align_up(mem as usize, SIFT_PAR_SHM_ALIGN) as *mut MorselShared;
        return Ok((ptr::null_mut(), aligned));
    }
    let mut a = pg_leaf!(TestParallel; n0: 0, p0: c"sift_morsel_test_worker".as_ptr().cast_mut(), i0: i64::from(workers), u0: size as u64);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    let pcxt = a.p1;
    let s = align_up(a.p2 as usize, SIFT_PAR_SHM_ALIGN) as *mut MorselShared;
    let mut ia = pg_leaf!(TestParallel; n0: 1, p1: s, p0: pcxt, u0: KEY_SHARED);
    crate::crt::test::checked(unsafe { ia.call(err) })?;
    Ok((pcxt, s))
}

fn morsel_run(
    pcxt: *mut c_void,
    s: *mut MorselShared,
    v_off: usize,
    err: *mut SiftErrBuf,
) -> CtResult<(i32, i64)> {
    let mut launched = 0i32;
    if !pcxt.is_null() {
        let mut a = pg_leaf!(TestParallel; n0: 3, p0: pcxt);
        crate::crt::test::checked(unsafe { a.call(err) })?;
        launched = a.i0 as i32;
        while unsafe { (*s).arrived.load(Ordering::Acquire) } < launched as u32 {
            pg_f1_check_int(err)?;
            core::hint::spin_loop();
        }
        unsafe { (*s).go.store(1, Ordering::Release) };
    }
    participant_run(s, v_off, err)?;
    if !pcxt.is_null() {
        let mut wa = pg_leaf!(TestParallel; n0: 4, p0: pcxt);
        crate::crt::test::checked(unsafe { wa.call(err) })?;
    }
    let total = unsafe { (*s).total };
    let visits = unsafe { visits_ptr(s, v_off) };
    let mut wrong = 0i64;
    for g in 0..total as usize {
        if unsafe { (*visits.add(g)).load(Ordering::Relaxed) } != 1 {
            wrong += 1;
        }
    }
    Ok((launched, wrong))
}

pub(crate) fn par_fill_cb(
    arg: *mut c_void,
    _worker: i32,
    lo: u32,
    hi: u32,
    batch: *mut c_void,
) -> bool {
    let t = unsafe { &mut *(arg.cast::<ParTestState>()) };
    if t.cancel_at > 0 && t.units.fetch_add(1, Ordering::Relaxed) + 1 == t.cancel_at {
        unsafe { kill(t.pid, 2) }; // SIGINT
    }
    unsafe {
        let bp = batch.cast::<u8>();
        ptr::write_unaligned(bp.cast::<u32>(), hi - lo);
        ptr::write_unaligned(
            bp.add(8).cast::<*const u64>(),
            t.key.as_ptr().add(lo as usize),
        );
        ptr::write_unaligned(
            bp.add(528).cast::<*const u64>(),
            t.arg.as_ptr().add(lo as usize),
        );
    }
    true
}

pub(crate) fn par_emit_cb(arg: *mut c_void, worker: i32, row: *mut c_void) {
    let t = unsafe { &mut *(arg.cast::<ParTestState>()) };
    let cnt = unsafe { ptr::read_unaligned(row.byte_add(776).cast::<u64>()) };
    t.tally[worker as usize].groups += 1;
    t.tally[worker as usize].rows += cnt;
}

fn barrier_flag(t: &mut BarrierShared, f: &AtomicU32, err: *mut SiftErrBuf) -> CtResult<()> {
    f.store(1, Ordering::Release);
    let mut a = pg_leaf!(TestParallel; n1: 1, n0: 7, p0: ptr::addr_of_mut!(t.cv));
    crate::crt::test::checked(unsafe { a.call(err) })
}

fn barrier_await(t: &mut BarrierShared, f: *const AtomicU32, err: *mut SiftErrBuf) -> CtResult<()> {
    let mut a = pg_leaf!(TestParallel; n1: 2, n0: 7, p1: f.cast_mut(), p0: ptr::addr_of_mut!(t.cv));
    crate::crt::test::checked(unsafe { a.call(err) })
}

fn barrier_cancel_self(err: *mut SiftErrBuf) -> CtResult<()> {
    let mut a = pg_leaf!(TestParallel; n1: 3, n0: 7);
    crate::crt::test::checked(unsafe { a.call(err) })
}

pub(crate) fn run_barrier_worker(toc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut a = pg_leaf!(TestParallel; n0: 2, p0: toc, u0: KEY_TEST);
        crate::crt::test::checked(a.call(err))?;
        let t = a.p1.cast::<BarrierShared>();
        let sc = (*t).scenario;
        if sc == 4 {
            return barrier_await(&mut *(t), ptr::addr_of!((*t).tested), err);
        }
        let mut m = [0u8; 32];
        let mut ba = pg_leaf!(TestParallel; n1: 5, n0: 7, p1:  ptr::addr_of_mut!((*t).b) , p0: m.as_mut_ptr());
        crate::crt::test::checked(ba.call(err))?;
        let mut pwa = pg_leaf!(TestParallel; n1: 4, n0: 6);
        crate::crt::test::checked(pwa.call(err))?;
        let wno = pwa.i0;
        let r = (|| -> CtResult<()> {
            let arrive = |eb: *mut SiftErrBuf| -> CtResult<bool> {
                let mut aa = pg_leaf!(TestParallel; n1: 6, n0: 7, p0: m.as_ptr().cast_mut());
                crate::crt::test::checked(aa.call(eb))?;
                Ok(aa.b0)
            };
            if wno == 0 {
                if sc == 1 {
                    return Err(ct_err_code(
                        ERRCODE_INTERNAL_ERROR,
                        "participant 0 of the test failed",
                        None,
                        err,
                    ));
                }
                if sc == 3 {
                    return Err(raise_ereport(
                        PG_ELEVEL_FATAL,
                        ERRCODE_ADMIN_SHUTDOWN,
                        "participant 0 of the test exited",
                        None,
                        None,
                        err,
                    ));
                }
                if sc == 2 {
                    barrier_await(&mut *(t), ptr::addr_of!((*t).held), err)?;
                    barrier_cancel_self(err)?;
                }
                if arrive(err)? {
                    (*t).passed.fetch_add(1, Ordering::Relaxed);
                }
                if arrive(err)? {
                    (*t).passed.fetch_add(1, Ordering::Relaxed);
                }
            } else {
                if sc == 2 {
                    barrier_await(&mut *(t), ptr::addr_of!((*t).first_gone), err)?;
                }
                if arrive(err)? {
                    (*t).passed.fetch_add(1, Ordering::Relaxed);
                }
                barrier_flag(&mut *(t), &*(ptr::addr_of!((*t).tested)), err)?;
                if arrive(err)? {
                    (*t).passed.fetch_add(1, Ordering::Relaxed);
                }
            }
            let mut fa = pg_leaf!(TestParallel; n1: 9, n0: 7, p0: m.as_mut_ptr());
            crate::crt::test::checked(fa.call(err))
        })();
        let mut cleanup_eb = SiftErrBuf::zeroed();
        let mut la = pg_leaf!(TestParallel; n1: 10, n0: 7, p0: m.as_mut_ptr());
        let _ = crate::crt::test::checked(la.call(&mut cleanup_eb));
        if wno == 0 {
            let _ = barrier_flag(
                &mut *(t),
                &*(ptr::addr_of!((*t).first_gone)),
                &mut cleanup_eb,
            );
        }
        r
    }
}

pub(crate) fn layout_probe_init_cb(ptr: *mut c_void) {
    unsafe {
        let p = &mut *(ptr.cast::<LayoutProbe>());
        p.stamp = LAYOUT_PROBE_STAMP.load(Ordering::Relaxed);
        p.pad = 0;
        p.calls = 0;
    }
}

pub(crate) fn release_test_claim_cb(idx: i32) {
    let mut eb = SiftErrBuf::zeroed();
    let mut a = pg_leaf!(TestParallel; n1: 7, n0: 9);
    if crate::crt::test::checked(unsafe { a.call(&mut eb) }).is_ok() && !a.p0.is_null() {
        unsafe {
            let slot =
                a.p0.cast::<u8>()
                    .add(1_064_960 + idx as usize * 128)
                    .cast::<AtomicU32>();
            (*slot).store(0, Ordering::Release);
        }
    }
}

pub(crate) fn dispatch(id: u32, fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<Option<u64>> {
    match id {
        61 => run_morsel_par(fc, err).map(Some),
        62 => run_morsel_weighted(fc, err).map(Some),
        63 => run_par_group(fc, err).map(Some),
        64 => run_par_barrier(fc, err).map(Some),
        65 => {
            srf_init(fc.cast(), err)?;
            let mut a = pg_leaf!(TestParallel; n1: 0, n0: 9);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            for i in 0..SIFT_DSM_DEFERRED_MAX {
                let ent = unsafe { a.p0.cast::<u8>().add(i * 56) };
                let n = unsafe { ptr::read_unaligned(ent.add(48).cast::<u64>()) };
                if n == 0 {
                    break;
                }
                let nm = unsafe { CStr::from_ptr(ent.cast::<c_char>()) }.to_string_lossy();
                srf_put(fc.cast(), &[text_datum(&nm, err)?, n], &[false; 2], err)?;
            }
            Ok(Some(0))
        }
        66 | 67 => {
            let nm = std::ffi::CString::new(fc_text(fc.cast(), 0, err)?).unwrap_or_default();
            let mut a = pg_leaf!(TestParallel; n1: if id == 66 { 1 } else { 2 }, n0: 9, p0: nm.as_ptr().cast_mut(), i0: fc_i64(fc.cast(), 1, err)?);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            Ok(Some(0))
        }
        68 => {
            let stamp = fc_i32(fc.cast(), 0, err)?;
            LAYOUT_PROBE_STAMP.store(stamp, Ordering::Relaxed);
            let bstr = std::ffi::CString::new(format!("layout{stamp}")).unwrap_or_default();
            let mut ba = pg_leaf!(TestMaintenance; n1: 0, n0: 9, p0: bstr.as_ptr().cast_mut());
            crate::crt::test::checked(unsafe { ba.call(err) })?;
            let nm = std::ffi::CString::new(fc_text(fc.cast(), 1, err)?).unwrap_or_default();
            let mut a = pg_leaf!(TestParallel; n1: 2, n0: 9, p0: nm.as_ptr().cast_mut(), i0: fc_i64(fc.cast(), 2, err)?, b0: true);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            let empty = c"";
            ba.p0 = empty.as_ptr().cast_mut().cast();
            let _ = crate::crt::test::checked(unsafe { ba.call(err) });
            let p = unsafe { &mut *(a.p1.cast::<LayoutProbe>()) };
            p.calls += 1;
            Ok(Some((i64::from(p.stamp) * 1_000_000 + p.calls) as u64))
        }
        69 => {
            let nm = std::ffi::CString::new(fc_text(fc.cast(), 0, err)?).unwrap_or_default();
            let mut a = pg_leaf!(TestParallel; n1: 3, n0: 9, p0: nm.as_ptr().cast_mut(), i0: fc_i64(fc.cast(), 1, err)?);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            Ok(Some(u64::from(a.b0)))
        }
        70 => {
            let mut a = pg_leaf!(TestParallel; n2: fc_i64(fc.cast(), 0, err)? as u32, n1: 4, n0: 9);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            Ok(Some(a.i0 as u64))
        }
        71 => {
            let (_, _, nargs) = fc_arg(fc.cast(), 0, err)?;
            let excl = nargs > 0 && fc_bool(fc.cast(), 0, err)?;
            srf_init(fc.cast(), err)?;
            let mut i = 0i64;
            loop {
                let mut a = pg_leaf!(TestParallel; n1: 5, n0: 9, i0: i, b0: excl);
                crate::crt::test::checked(unsafe { a.call(err) })?;
                if !a.b1 {
                    break;
                }
                if a.n2 != 0 {
                    let nm = unsafe { CStr::from_ptr(a.p0.cast::<c_char>()) }.to_string_lossy();
                    let bd = unsafe { CStr::from_ptr(a.p1.cast::<c_char>()) }.to_string_lossy();
                    srf_put(
                        fc.cast(),
                        &[
                            text_datum(&nm, err)?,
                            text_datum(&bd, err)?,
                            a.u0,
                            u64::from(a.n2),
                            u64::from(a.n3),
                        ],
                        &[false; 5],
                        err,
                    )?;
                }
                i += 1;
            }
            Ok(Some(0))
        }
        72 => {
            let mut a = pg_leaf!(TestParallel; n1: 6, n0: 9, u0: fc_i64(fc.cast(), 0, err)? as u64);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            Ok(Some(u64::from(a.b0)))
        }
        73 => {
            let site = fc_i32(fc.cast(), 0, err)?;
            let mut n = 0u64;
            for i in 0..SIFT_B0_SITES {
                if site < 0 || site == i as i32 {
                    n += unsafe { sift_lease_block0_x_locks[i] };
                }
            }
            Ok(Some(n))
        }
        74 => {
            let rel = fc_oid(fc.cast(), 0, err)?;
            let iters = fc_i64(fc.cast(), 1, err)?;
            let what = fc_i32(fc.cast(), 2, err)?;
            let mut info = pg_leaf!(TestMaintenance; n0: 6);
            crate::crt::test::checked(unsafe { info.call(err) })?;
            let mut req = [0u8; 104];
            req[0..4].copy_from_slice(&info.n1.to_ne_bytes());
            req[4..8].copy_from_slice(&rel.to_ne_bytes());
            req[8..12].copy_from_slice(&(SIFT_MK_COMPACT_PART as i32).to_ne_bytes());
            req[12..16].copy_from_slice(&SIFT_MAINT_TIER_DEFAULT.to_ne_bytes());
            let mut a = pg_leaf!(TestMaintenance; n1: 1, n0: 8, p1: req.as_mut_ptr());
            crate::crt::test::checked(unsafe { a.call(err) })?;
            if a.p0.is_null() {
                return Err(ct_err("sift test: the maintenance queue is not there", err));
            }
            let start = unsafe { GetCurrentTimestamp() };
            for n in 0..iters {
                if what == 0 {
                    a.n1 = 1;
                    a.p1 = req.as_mut_ptr().cast();
                    crate::crt::test::checked(unsafe { a.call(err) })?;
                } else {
                    a.n1 = 9;
                    a.n2 = rel.wrapping_add((n & 63) as u32);
                    crate::crt::test::checked(unsafe { a.call(err) })?;
                }
                if (n & 1023) == 0 {
                    pg_f1_check_int(err)?;
                }
            }
            Ok(Some((unsafe { GetCurrentTimestamp() } - start) as u64))
        }
        75 => {
            let mut a = pg_leaf!(TestParallel; n1: 7, n0: 9);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            for i in (0..SIFT_SHM_TID_LEASES).rev() {
                let slot = unsafe {
                    &*(a.p0
                        .cast::<u8>()
                        .add(1_064_960 + i * 128)
                        .cast::<AtomicU32>())
                };
                if slot
                    .compare_exchange(
                        0,
                        SIFT_TID_LEASE_CLAIMING,
                        Ordering::AcqRel,
                        Ordering::Relaxed,
                    )
                    .is_ok()
                {
                    a.n1 = 8;
                    a.i0 = i as i64;
                    crate::crt::test::checked(unsafe { a.call(err) })?;
                    return Ok(Some(1));
                }
            }
            Ok(Some(0))
        }
        76 => {
            let mut a = pg_leaf!(TestParallel; n1: 7, n0: 9);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            let mut claims = 0i32;
            for i in 0..SIFT_SHM_TID_LEASES {
                let slot = unsafe {
                    &*(a.p0
                        .cast::<u8>()
                        .add(1_064_960 + i * 128)
                        .cast::<AtomicU32>())
                };
                if slot.load(Ordering::Relaxed) == SIFT_TID_LEASE_CLAIMING {
                    claims += 1;
                }
            }
            Ok(Some(claims as u64))
        }
        _ => Err(ct_err("unknown par_shm test id", err)),
    }
}

fn run_morsel_par(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<u64> {
    if let Err((first, last)) = check_lane_runs() {
        return Err(ct_err(
            &format!(
                "a lane of 30 granules read by one of 8 participants starts with a run of {first} (4 or more wanted) and ends with {last} (1 wanted)"
            ),
            err,
        ));
    }
    let seed = fc_i64(fc.cast(), 0, err)? as u64;
    let workers = fc_i32(fc.cast(), 1, err)?;
    let parts = fc_i32(fc.cast(), 2, err)? as u32;
    let granules = fc_i32(fc.cast(), 3, err)? as u32;
    let v_off = visits_off(parts, err)?;
    let sz = SIFT_PAR_SHM_ALIGN + v_off + granules as usize * 4;
    let (pcxt, s) = morsel_open(workers, sz, err)?;
    let sizes_ptr = unsafe { s.byte_add(size_of::<MorselShared>()).cast::<u32>() };
    let sizes_mut = unsafe { core::slice::from_raw_parts_mut(sizes_ptr, parts as usize) };
    fill_zipf_part_sizes(sizes_mut, granules, seed);
    let total: u32 = sizes_mut.iter().copied().sum();
    unsafe {
        ptr::write_bytes(s.cast::<u8>(), 0, size_of::<MorselShared>());
        (*s).parts = parts;
        (*s).total = total;
        (*s).participants = (workers + 1) as u32;
        (*s).weighted = false;
        ptr::write_bytes(visits_ptr(s, v_off).cast::<u8>(), 0, total as usize * 4);
    }
    let mut ia = pg_leaf!(TestParallel; n3: (workers + 1) as u32, n2: parts, n1: 1, n0: 6, p1: sizes_ptr, p0: unsafe { s.cast::<u8>().add(queue_off(parts)) });
    crate::crt::test::checked(unsafe { ia.call(err) })?;
    let (launched, wrong) = morsel_run(pcxt, s, v_off, err)?;
    let vals = unsafe {
        [
            launched as u64,
            (*s).claims.load(Ordering::Relaxed),
            u64::from(total),
            wrong as u64,
            (*s).bad_claims.load(Ordering::Relaxed),
            u64::from((*s).max_run.load(Ordering::Relaxed)),
            u64::from((*s).tail_run.load(Ordering::Relaxed)),
        ]
    };
    if !pcxt.is_null() {
        let mut da = pg_leaf!(TestParallel; n0: 5, p0: pcxt);
        crate::crt::test::checked(unsafe { da.call(err) })?;
    }
    tuple_row(fc.cast(), &vals, &[false; 7], err)
}

fn run_morsel_weighted(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<u64> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let workers = fc_i32(fc.cast(), 0, err)?;
        let g_arr = deconstruct_i32_arr(fc.cast(), 1, err)?;
        let w_arr = deconstruct_i64_arr(fc.cast(), 2, err)?;
        if g_arr.is_empty() || g_arr.len() != w_arr.len() {
            return Err(ct_err(
                "granules and weights must have the same positive length",
                err,
            ));
        }
        let sizes: Vec<u32> = g_arr
            .into_iter()
            .map(|v| v.unwrap_or(0).max(0) as u32)
            .collect();
        let weights: Vec<u64> = w_arr
            .into_iter()
            .map(|v| v.unwrap_or(0).max(0) as u64)
            .collect();
        let total: u32 = sizes.iter().copied().sum();
        let parts = sizes.len() as u32;
        let v_off = visits_off(parts, err)?;
        let sz = SIFT_PAR_SHM_ALIGN + v_off + total as usize * 4;
        let (pcxt, s) = morsel_open(workers, sz, err)?;
        let sizes_ptr = s.byte_add(size_of::<MorselShared>()).cast::<u32>();

        ptr::write_bytes(s.cast::<u8>(), 0, size_of::<MorselShared>());
        (*s).parts = parts;
        (*s).total = total;
        (*s).participants = (workers + 1) as u32;
        (*s).weighted = true;
        sift_pg_base::guard::write_slice(sizes_ptr, sizes.as_ref());
        ptr::write_bytes(visits_ptr(s, v_off).cast::<u8>(), 0, total as usize * 4);

        let q = s.cast::<u8>().add(queue_off(parts));
        let mut ia = pg_leaf!(TestParallel; n3: (workers + 1) as u32, n2: parts, n1: 2, n0: 6, p2: weights.as_ptr().cast_mut(), p1: sizes.as_ptr().cast_mut(), p0: q);
        crate::crt::test::checked(ia.call(err))?;
        let n_lanes = ptr::read_unaligned(q.add(12).cast::<u32>()) as usize;
        let part_starts = core::slice::from_raw_parts(q.add(4360).cast::<u32>(), sizes.len());
        let read_lane = |l: usize| -> (u32, u32) {
            {
                let lp = q.add(128 + l * 128);
                let lo = (*(lp.cast::<AtomicU32>())).load(Ordering::Relaxed);
                let hi = ptr::read_unaligned(lp.add(4).cast::<u32>());
                (lo, hi)
            }
        };
        let (lo0, hi0) = read_lane(0);
        let first_lane_g = hi0.saturating_sub(lo0);
        let mut min_lw = u64::MAX;
        let mut max_lw = 0u64;
        for l in 0..n_lanes {
            let (lo, hi) = read_lane(l);
            let lw = lane_work_sum(part_starts, &sizes, &weights, lo, hi);
            if lo < hi && lw < min_lw {
                min_lw = lw;
            }
            if lw > max_lw {
                max_lw = lw;
            }
        }
        if min_lw == u64::MAX {
            min_lw = 0;
        }
        let (launched, wrong) = morsel_run(pcxt, s, v_off, err)?;
        let vals = [
            launched as u64,
            u64::from(total),
            wrong as u64,
            (*s).local_claims.load(Ordering::Relaxed),
            (*s).stolen_claims.load(Ordering::Relaxed),
            min_lw,
            max_lw,
            u64::from(first_lane_g),
        ];
        if !pcxt.is_null() {
            let mut da = pg_leaf!(TestParallel; n0: 5, p0: pcxt);
            crate::crt::test::checked(da.call(err))?;
        }
        tuple_row(fc.cast(), &vals, &[false; 8], err)
    }
}

fn run_par_group(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<u64> {
    let mut ta = pg_leaf!(TestParallel; n1: 0, n0: 8);
    crate::crt::test::checked(unsafe { ta.call(err) })?;
    let workers = fc_i32(fc.cast(), 0, err)?.min(ta.i0 as i32);
    let rows = fc_i32(fc.cast(), 1, err)? as u32;
    let groups = fc_i32(fc.cast(), 2, err)? as u32;
    let loops = fc_i32(fc.cast(), 3, err)?;
    let cancel_at = fc_i32(fc.cast(), 4, err)? as u32;
    let mut pa = pg_leaf!(TestMaintenance; n0: 6);
    crate::crt::test::checked(unsafe { pa.call(err) })?;
    let mut key = Vec::with_capacity(rows as usize);
    for i in 0..rows {
        key.push(
            (sift_fmix64(u64::from(i)) % u64::from(groups)).wrapping_mul(0x9E37_79B9_7F4A_7C15),
        );
    }
    let mut st = ParTestState {
        key,
        arg: vec![1u64; rows as usize],
        cancel_at,
        units: AtomicU32::new(0),
        tally: [TallySlot::default(); SIFT_PAR_MAX_THREADS],
        pid: pa.n2 as i32,
    };
    let mut done = 0i32;
    let mut bad = 0u64;
    let mut seen_groups = 0u64;
    while done < loops {
        st.tally.fill(TallySlot::default());
        let mut ra = pg_leaf!(TestParallel; n2: rows, n1: 1, n0: 8, p0: ptr::from_mut(&mut st), i0: i64::from(workers), b0: groups > SIFT_PAR_GROUP_LOW);
        crate::crt::test::checked(unsafe { ra.call(err) })?;
        let g: u64 = st.tally.iter().map(|x| x.groups).sum();
        let r: u64 = st.tally.iter().map(|x| x.rows).sum();
        bad += u64::from(r != u64::from(rows) || g > u64::from(groups) || g == 0);
        seen_groups = g;
        done += 1;
        pg_f1_check_int(err)?;
    }
    tuple_row(
        fc.cast(),
        &[workers as u64, done as u64, seen_groups, bad],
        &[false; 4],
        err,
    )
}

fn run_par_barrier(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<u64> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        const SCENARIOS: [&str; 5] = ["ok", "error", "ghost", "fatal", "cancel"];
        let sname = fc_text(fc.cast(), 0, err)?;
        let Some(sc) = SCENARIOS.iter().position(|&x| x == sname) else {
            return Err(ct_err_code(
                ERRCODE_INVALID_PARAMETER_VALUE,
                &format!("unknown barrier scenario \"{sname}\""),
                None,
                err,
            ));
        };
        let mut a = pg_leaf!(TestParallel; n0: 0, p0: c"sift_test_par_barrier_worker".as_ptr().cast_mut(), i0: 2, u0: size_of::<BarrierShared>() as u64);
        crate::crt::test::checked(a.call(err))?;
        let (pcxt, t) = (a.p1, a.p2.cast::<BarrierShared>());

        ptr::write_bytes(t.cast::<u8>(), 0, size_of::<BarrierShared>());
        (*t).scenario = sc as i32;

        let mut ba = pg_leaf!(TestParallel; n1: 4, n0: 7, p0:  ptr::addr_of_mut!((*t).b) );
        crate::crt::test::checked(ba.call(err))?;
        ba.n1 = 0;
        ba.p0 = ptr::addr_of_mut!((*t).cv).cast();
        crate::crt::test::checked(ba.call(err))?;
        let mut ia = pg_leaf!(TestParallel; n0: 1, p1: t, p0: pcxt, u0: KEY_TEST);
        crate::crt::test::checked(ia.call(err))?;
        let mut m = [0u8; 32];
        ba.n1 = 5;
        ba.p0 = m.as_mut_ptr().cast();
        ba.p1 = ptr::addr_of_mut!((*t).b).cast();
        ba.p2 = pcxt;
        crate::crt::test::checked(ba.call(err))?;
        let mut passed = 0u32;
        let r = (|| -> CtResult<()> {
            let mut la = pg_leaf!(TestParallel; n0: 3, p0: pcxt, b0: true);
            crate::crt::test::checked(la.call(err))?;
            if la.i0 != 2 {
                return Err(ct_err_code(
                    ERRCODE_INSUFFICIENT_RESOURCES,
                    "the barrier test needs 2 parallel workers",
                    None,
                    err,
                ));
            }
            if sc == 2 {
                let mut ha = InspectRuntime::default();
                ha.n0 = 0;
                ha.read();
                barrier_flag(&mut *(t), &*(ptr::addr_of!((*t).held)), err)?;
                barrier_await(&mut *(t), ptr::addr_of!((*t).tested), err)?;
                ha.n0 = 1;
                ha.read();
                let p = (*t).passed.load(Ordering::Relaxed);
                let st = raise_ereport(
                    PG_ELEVEL_NOTICE,
                    0,
                    &format!("phases passed without the leader: {p}"),
                    None,
                    None,
                    err,
                );
                if !st.is_ok() {
                    return Err(st);
                }
            }
            if sc == 4 {
                barrier_cancel_self(err)?;
            }
            ba.n1 = 7;
            ba.p0 = m.as_mut_ptr().cast();
            ba.n2 = 3;
            crate::crt::test::checked(ba.call(err))?;
            ba.n1 = 8;
            crate::crt::test::checked(ba.call(err))?;
            crate::crt::test::checked(ba.call(err))?;
            ba.n1 = 9;
            crate::crt::test::checked(ba.call(err))?;
            let mut wa = pg_leaf!(TestParallel; n0: 4, p0: pcxt);
            crate::crt::test::checked(wa.call(err))?;
            passed = (*t).passed.load(Ordering::Relaxed);
            Ok(())
        })();
        let mut cleanup_eb = SiftErrBuf::zeroed();
        ba.n1 = 10;
        ba.p0 = m.as_mut_ptr().cast();
        let _ = crate::crt::test::checked(ba.call(&mut cleanup_eb));
        let mut da = pg_leaf!(TestParallel; n0: 5, p0: pcxt);
        let _ = crate::crt::test::checked(da.call(&mut cleanup_eb));
        r.map(|()| u64::from(passed))
    }
}
