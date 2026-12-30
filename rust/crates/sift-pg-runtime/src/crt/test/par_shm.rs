use crate::abi::consts::{
    ERRCODE_INTERNAL_ERROR, ERRCODE_INVALID_PARAMETER_VALUE, SIFT_MAINT_TIER_DEFAULT,
    SIFT_PAR_MAX_THREADS, SIFT_SHM_TID_LEASES, SIFT_TID_LEASE_CLAIMING,
};
use crate::c::sift_host_alloc;
use crate::crt::sift_fmix64;
use crate::crt::test::{
    CtResult, TestMaintenance, TestParallel, ct_ereport, ct_err, ct_err_code, deconstruct_i32_arr,
    deconstruct_i64_arr, fc_arg, fc_bool, fc_i32, fc_i64, fc_oid, fc_text, make_sqlstate,
    pg_f1_check_int, sift_lease_block0_x_locks, srf_init, srf_put, text_datum, tuple_row,
};
use crate::f1::store::host::{GetCurrentTimestamp, InspectRuntime, PG_ELEVEL_NOTICE};
use crate::pg::externs::kill;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};
use sift_host::SiftError;
use sift_pg_base::pg_leaf;
use sift_shm::morsel_test::{
    ClaimOkArgs, check_lane_runs, claim_ok, fill_zipf_part_sizes, flat_start, lane_work_sum,
};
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
}
use sift_pg_agg_exec::abi::par::CSiftMorsel;
#[repr(C, align(64))]
#[derive(Copy, Clone, Default)]
struct TallySlot {
    groups: u64,
    rows: u64,
}
pub(crate) struct ParTestState {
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
pub(crate) struct LayoutProbe {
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
fn visits_off(parts: u32) -> CtResult<usize> {
    let a = unsafe { pg_leaf!(TestParallel; n2: parts, n1: 0, n0: 6).try_run()? };
    Ok(queue_off(parts) + align_up(a.u0 as usize, SIFT_PAR_SHM_ALIGN))
}
unsafe fn sizes_slice<'a>(s: *const MorselShared) -> &'a [u32] {
    unsafe {
        let parts = (&*s).parts as usize;
        if parts == 0 {
            &[]
        } else {
            sift_pg_base::guard::opt_slice(s.byte_add(size_of::<MorselShared>()).cast(), parts)
        }
    }
}
unsafe fn visits_ptr(s: *mut MorselShared, v_off: usize) -> *mut AtomicU32 {
    unsafe { s.byte_add(v_off).cast() }
}
fn participant_run(s_ptr: *mut MorselShared, v_off: usize) -> CtResult<()> {
    let s = unsafe { &*s_ptr };
    let q = unsafe { s_ptr.byte_add(queue_off(s.parts)).cast::<u8>() };
    let sizes = unsafe { sizes_slice(s_ptr) };
    let visits =
        unsafe { sift_pg_base::guard::opt_slice(visits_ptr(s_ptr, v_off), s.total as usize) };
    loop {
        let mut m = CSiftMorsel::default();
        let a = unsafe {
            pg_leaf!(TestParallel; n1: 3, n0: 6, p1: ptr::from_mut(&mut m), p0: q).try_run()?
        };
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
        if !claim_ok(ClaimOkArgs {
            sizes,
            total: s.total,
            participants: s.participants,
            weighted: s.weighted,
            part: m.part,
            first: m.first,
            n: m.n,
            flat,
        }) {
            s.bad_claims.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        for slot in &visits[flat as usize..(flat + m.n) as usize] {
            slot.fetch_add(1, Ordering::Relaxed);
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
pub(crate) fn run_morsel_worker(toc: *mut c_void) -> CtResult<()> {
    let a = unsafe { pg_leaf!(TestParallel; n0: 2, p0: toc, u0: KEY_SHARED).try_run()? };
    let s = a.p1.cast::<MorselShared>();
    let sh = unsafe { &*s };
    let v_off = visits_off(sh.parts)?;
    sh.arrived.fetch_add(1, Ordering::AcqRel);
    while sh.go.load(Ordering::Acquire) == 0 {
        pg_f1_check_int()?;
        core::hint::spin_loop();
    }
    participant_run(s, v_off)
}
fn morsel_open(workers: i32, size: usize) -> CtResult<(*mut c_void, *mut MorselShared)> {
    if workers == 0 {
        let mut eb = sift_abi::SiftErrBuf::default();
        let mem =
            unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), size, 8, false, &mut eb) };
        if mem.is_null() {
            return Err(SiftError::oom("out of memory", ""));
        }
        let aligned = align_up(mem as usize, SIFT_PAR_SHM_ALIGN) as *mut MorselShared;
        return Ok((ptr::null_mut(), aligned));
    }
    let a = unsafe {
        pg_leaf!(TestParallel; n0: 0, p0: c"sift_morsel_test_worker".as_ptr().cast_mut(), i0: i64::from(workers), u0: size as u64).try_run()?
    };
    let pcxt = a.p1;
    let s = align_up(a.p2 as usize, SIFT_PAR_SHM_ALIGN) as *mut MorselShared;
    unsafe { pg_leaf!(TestParallel; n0: 1, p1: s, p0: pcxt, u0: KEY_SHARED).try_call()? };
    Ok((pcxt, s))
}
fn morsel_run(pcxt: *mut c_void, s: *mut MorselShared, v_off: usize) -> CtResult<(i32, i64)> {
    let sh = unsafe { &*s };
    let mut launched = 0i32;
    if !pcxt.is_null() {
        let a = unsafe { pg_leaf!(TestParallel; n0: 3, p0: pcxt).try_run()? };
        launched = a.i0 as i32;
        while sh.arrived.load(Ordering::Acquire) < launched as u32 {
            pg_f1_check_int()?;
            core::hint::spin_loop();
        }
        sh.go.store(1, Ordering::Release);
    }
    participant_run(s, v_off)?;
    if !pcxt.is_null() {
        unsafe { pg_leaf!(TestParallel; n0: 4, p0: pcxt).try_call()? };
    }
    let visits = unsafe { sift_pg_base::guard::opt_slice(visits_ptr(s, v_off), sh.total as usize) };
    let wrong = visits
        .iter()
        .filter(|v| v.load(Ordering::Relaxed) != 1)
        .count() as i64;
    Ok((launched, wrong))
}
pub(crate) fn par_fill_cb(
    arg: *mut ParTestState,
    _worker: i32,
    lo: u32,
    hi: u32,
    batch: *mut c_void,
) -> bool {
    let t = unsafe { &mut *(arg) };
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
pub(crate) fn par_emit_cb(arg: *mut ParTestState, worker: i32, row: *mut c_void) {
    let t = unsafe { &mut *(arg) };
    let cnt = unsafe {
        ptr::addr_of!((*row.cast::<sift_pg_agg_exec::par::group_key::CSiftParGroupRow>()).count)
            .read_unaligned()
    };
    t.tally[worker as usize].groups += 1;
    t.tally[worker as usize].rows += cnt;
}
fn barrier_flag(t: &mut BarrierShared, f: &AtomicU32) -> CtResult<()> {
    f.store(1, Ordering::Release);
    unsafe { pg_leaf!(TestParallel; n1: 1, n0: 7, p0: ptr::addr_of_mut!(t.cv)).try_call() }
}
fn barrier_await(t: &mut BarrierShared, f: *const AtomicU32) -> CtResult<()> {
    unsafe {
        pg_leaf!(TestParallel; n1: 2, n0: 7, p1: f.cast_mut(), p0: ptr::addr_of_mut!(t.cv))
            .try_call()
    }
}
fn barrier_cancel_self() -> CtResult<()> {
    unsafe { pg_leaf!(TestParallel; n1: 3, n0: 7).try_call() }
}
pub(crate) fn run_barrier_worker(toc: *mut c_void) -> CtResult<()> {
    unsafe {
        let a = pg_leaf!(TestParallel; n0: 2, p0: toc, u0: KEY_TEST).try_run()?;
        let t = &mut *a.p1.cast::<BarrierShared>();
        let sc = t.scenario;
        if sc == 4 {
            let tested = &raw const t.tested;
            return barrier_await(t, tested);
        }
        let mut m = [0u8; 32];
        pg_leaf!(TestParallel; n1: 5, n0: 7, p1: &raw mut t.b, p0: m.as_mut_ptr()).try_call()?;
        let pwa = pg_leaf!(TestParallel; n1: 4, n0: 6).try_run()?;
        let wno = pwa.i0;
        let r = (|| -> CtResult<()> {
            let arrive = || -> CtResult<bool> {
                let aa =
                    pg_leaf!(TestParallel; n1: 6, n0: 7, p0: m.as_ptr().cast_mut()).try_run()?;
                Ok(aa.b0)
            };
            if wno == 0 {
                if sc == 1 {
                    return Err(ct_err_code(
                        ERRCODE_INTERNAL_ERROR,
                        "participant 0 of the test failed",
                        None,
                    ));
                }
                if sc == 3 {
                    return ct_ereport(
                        PG_ELEVEL_FATAL,
                        ERRCODE_ADMIN_SHUTDOWN,
                        "participant 0 of the test exited",
                        None,
                        None,
                    );
                }
                if sc == 2 {
                    let held = &raw const t.held;
                    barrier_await(t, held)?;
                    barrier_cancel_self()?;
                }
                if arrive()? {
                    t.passed.fetch_add(1, Ordering::Relaxed);
                }
                if arrive()? {
                    t.passed.fetch_add(1, Ordering::Relaxed);
                }
            } else {
                if sc == 2 {
                    let first_gone = &raw const t.first_gone;
                    barrier_await(t, first_gone)?;
                }
                if arrive()? {
                    t.passed.fetch_add(1, Ordering::Relaxed);
                }
                let tested = &raw const t.tested;
                barrier_flag(t, &*tested)?;
                if arrive()? {
                    t.passed.fetch_add(1, Ordering::Relaxed);
                }
            }
            pg_leaf!(TestParallel; n1: 9, n0: 7, p0: m.as_mut_ptr()).try_call()
        })();
        let _ = pg_leaf!(TestParallel; n1: 10, n0: 7, p0: m.as_mut_ptr()).try_call();
        if wno == 0 {
            let first_gone = &raw const t.first_gone;
            let _ = barrier_flag(t, &*first_gone);
        }
        r
    }
}
pub(crate) fn layout_probe_init_cb(ptr: *mut LayoutProbe) {
    unsafe {
        let p = &mut *(ptr);
        p.stamp = LAYOUT_PROBE_STAMP.load(Ordering::Relaxed);
        p.pad = 0;
        p.calls = 0;
    }
}
pub(crate) fn release_test_claim_cb(idx: i32) {
    if let Ok(a) = unsafe { pg_leaf!(TestParallel; n1: 7, n0: 9).try_run() }
        && !a.p0.is_null()
    {
        unsafe {
            let slot = &*a
                .p0
                .cast::<u8>()
                .add(1_064_960 + idx as usize * 128)
                .cast::<AtomicU32>();
            slot.store(0, Ordering::Release);
        }
    }
}
pub(crate) fn dispatch(id: u32, fc: *mut c_void) -> CtResult<Option<u64>> {
    match id {
        61 => run_morsel_par(fc).map(Some),
        62 => run_morsel_weighted(fc).map(Some),
        63 => run_par_group(fc).map(Some),
        64 => run_par_barrier(fc).map(Some),
        65 => {
            srf_init(fc.cast())?;
            let a = unsafe { pg_leaf!(TestParallel; n1: 0, n0: 9).try_run()? };
            for i in 0..SIFT_DSM_DEFERRED_MAX {
                let ent = unsafe { a.p0.cast::<u8>().add(i * 56) };
                let n = unsafe { ptr::read_unaligned(ent.add(48).cast::<u64>()) };
                if n == 0 {
                    break;
                }
                let nm = unsafe { sift_pg_base::cstr::cstr_lossy(ent.cast::<c_char>()) };
                srf_put(fc.cast(), &[text_datum(&nm)?, n], &[false; 2])?;
            }
            Ok(Some(0))
        }
        66 | 67 => {
            let nm = std::ffi::CString::new(fc_text(fc.cast(), 0)?).unwrap_or_default();
            unsafe {
                pg_leaf!(TestParallel; n1: if id == 66 { 1 } else { 2 }, n0: 9, p0: nm.as_ptr().cast_mut(), i0: fc_i64(fc.cast(), 1)?).try_call()?
            };
            Ok(Some(0))
        }
        68 => {
            let stamp = fc_i32(fc.cast(), 0)?;
            LAYOUT_PROBE_STAMP.store(stamp, Ordering::Relaxed);
            let bstr = std::ffi::CString::new(format!("layout{stamp}")).unwrap_or_default();
            let mut ba = unsafe {
                pg_leaf!(TestMaintenance; n1: 0, n0: 9, p0: bstr.as_ptr().cast_mut()).try_run()?
            };
            let nm = std::ffi::CString::new(fc_text(fc.cast(), 1)?).unwrap_or_default();
            let a = unsafe {
                pg_leaf!(TestParallel; n1: 2, n0: 9, p0: nm.as_ptr().cast_mut(), i0: fc_i64(fc.cast(), 2)?, b0: true).try_run()?
            };
            let empty = c"";
            ba.p0 = empty.as_ptr().cast_mut().cast();
            let _ = unsafe { ba.try_call() };
            let p = unsafe { &mut *(a.p1.cast::<LayoutProbe>()) };
            p.calls += 1;
            Ok(Some((i64::from(p.stamp) * 1_000_000 + p.calls) as u64))
        }
        69 => {
            let nm = std::ffi::CString::new(fc_text(fc.cast(), 0)?).unwrap_or_default();
            let a = unsafe {
                pg_leaf!(TestParallel; n1: 3, n0: 9, p0: nm.as_ptr().cast_mut(), i0: fc_i64(fc.cast(), 1)?).try_run()?
            };
            Ok(Some(u64::from(a.b0)))
        }
        70 => {
            let a = unsafe {
                pg_leaf!(TestParallel; n2: fc_i64(fc.cast(), 0)? as u32, n1: 4, n0: 9).try_run()?
            };
            Ok(Some(a.i0 as u64))
        }
        71 => {
            let (_, _, nargs) = fc_arg(fc.cast(), 0)?;
            let excl = nargs > 0 && fc_bool(fc.cast(), 0)?;
            srf_init(fc.cast())?;
            let mut i = 0i64;
            loop {
                let a = unsafe { pg_leaf!(TestParallel; n1: 5, n0: 9, i0: i, b0: excl).try_run()? };
                if !a.b1 {
                    break;
                }
                if a.n2 != 0 {
                    let nm = unsafe { sift_pg_base::cstr::cstr_lossy(a.p0.cast::<c_char>()) };
                    let bd = unsafe { sift_pg_base::cstr::cstr_lossy(a.p1.cast::<c_char>()) };
                    srf_put(
                        fc.cast(),
                        &[
                            text_datum(&nm)?,
                            text_datum(&bd)?,
                            a.u0,
                            u64::from(a.n2),
                            u64::from(a.n3),
                        ],
                        &[false; 5],
                    )?;
                }
                i += 1;
            }
            Ok(Some(0))
        }
        72 => {
            let a = unsafe {
                pg_leaf!(TestParallel; n1: 6, n0: 9, u0: fc_i64(fc.cast(), 0)? as u64).try_run()?
            };
            Ok(Some(u64::from(a.b0)))
        }
        73 => {
            let site = fc_i32(fc.cast(), 0)?;
            let mut n = 0u64;
            for i in 0..SIFT_B0_SITES {
                if site < 0 || site == i as i32 {
                    n += unsafe { sift_lease_block0_x_locks[i] };
                }
            }
            Ok(Some(n))
        }
        74 => {
            let rel = fc_oid(fc.cast(), 0)?;
            let iters = fc_i64(fc.cast(), 1)?;
            let what = fc_i32(fc.cast(), 2)?;
            let info = unsafe { pg_leaf!(TestMaintenance; n0: 6).try_run()? };
            let mut req = [0u8; 104];
            req[0..4].copy_from_slice(&info.n1.to_ne_bytes());
            req[4..8].copy_from_slice(&rel.to_ne_bytes());
            req[8..12].copy_from_slice(&(SIFT_MK_COMPACT_PART as i32).to_ne_bytes());
            req[12..16].copy_from_slice(&SIFT_MAINT_TIER_DEFAULT.to_ne_bytes());
            let mut a =
                unsafe { pg_leaf!(TestMaintenance; n1: 1, n0: 8, p1: req.as_mut_ptr()).try_run()? };
            if a.p0.is_null() {
                return Err(ct_err("sift test: the maintenance queue is not there"));
            }
            let start = unsafe { GetCurrentTimestamp() };
            for n in 0..iters {
                if what == 0 {
                    a.n1 = 1;
                    a.p1 = req.as_mut_ptr().cast();
                    unsafe { a.try_call()? };
                } else {
                    a.n1 = 9;
                    a.n2 = rel.wrapping_add((n & 63) as u32);
                    unsafe { a.try_call()? };
                }
                if (n & 1023) == 0 {
                    pg_f1_check_int()?;
                }
            }
            Ok(Some((unsafe { GetCurrentTimestamp() } - start) as u64))
        }
        75 => {
            let mut a = unsafe { pg_leaf!(TestParallel; n1: 7, n0: 9).try_run()? };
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
                    unsafe { a.try_call()? };
                    return Ok(Some(1));
                }
            }
            Ok(Some(0))
        }
        76 => {
            let a = unsafe { pg_leaf!(TestParallel; n1: 7, n0: 9).try_run()? };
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
        _ => Err(ct_err("unknown par_shm test id")),
    }
}
fn run_morsel_par(fc: *mut c_void) -> CtResult<u64> {
    if let Err((first, last)) = check_lane_runs() {
        return Err(ct_err(&format!(
            "a lane of 30 granules read by one of 8 participants starts with a run of {first} (4 or more wanted) and ends with {last} (1 wanted)"
        )));
    }
    let seed = fc_i64(fc.cast(), 0)? as u64;
    let workers = fc_i32(fc.cast(), 1)?;
    let parts = fc_i32(fc.cast(), 2)? as u32;
    let granules = fc_i32(fc.cast(), 3)? as u32;
    let v_off = visits_off(parts)?;
    let sz = SIFT_PAR_SHM_ALIGN + v_off + granules as usize * 4;
    let (pcxt, s) = morsel_open(workers, sz)?;
    let sizes_ptr = unsafe { s.byte_add(size_of::<MorselShared>()).cast::<u32>() };
    let sizes_mut = unsafe { sift_pg_base::guard::opt_slice_mut(sizes_ptr, parts as usize) };
    fill_zipf_part_sizes(sizes_mut, granules, seed);
    let total: u32 = sizes_mut.iter().copied().sum();
    unsafe {
        sift_pg_base::zero::zero_slice(s.cast::<u8>(), size_of::<MorselShared>());
        let sh = &mut *s;
        sh.parts = parts;
        sh.total = total;
        sh.participants = (workers + 1) as u32;
        sh.weighted = false;
        sift_pg_base::zero::zero_slice(visits_ptr(s, v_off).cast::<u8>(), total as usize * 4);
    }
    unsafe {
        pg_leaf!(TestParallel; n3: (workers + 1) as u32, n2: parts, n1: 1, n0: 6, p1: sizes_ptr, p0: s.cast::<u8>().add(queue_off(parts))).try_call()?
    };
    let (launched, wrong) = morsel_run(pcxt, s, v_off)?;
    let vals = unsafe {
        let sh = &*s;
        [
            launched as u64,
            sh.claims.load(Ordering::Relaxed),
            u64::from(total),
            wrong as u64,
            sh.bad_claims.load(Ordering::Relaxed),
            u64::from(sh.max_run.load(Ordering::Relaxed)),
            u64::from(sh.tail_run.load(Ordering::Relaxed)),
        ]
    };
    if !pcxt.is_null() {
        unsafe { pg_leaf!(TestParallel; n0: 5, p0: pcxt).try_call()? };
    }
    tuple_row(fc.cast(), &vals, &[false; 7])
}
fn run_morsel_weighted(fc: *mut c_void) -> CtResult<u64> {
    unsafe {
        let workers = fc_i32(fc.cast(), 0)?;
        let g_arr = deconstruct_i32_arr(fc.cast(), 1)?;
        let w_arr = deconstruct_i64_arr(fc.cast(), 2)?;
        if g_arr.is_empty() || g_arr.len() != w_arr.len() {
            return Err(ct_err(
                "granules and weights must have the same positive length",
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
        let v_off = visits_off(parts)?;
        let sz = SIFT_PAR_SHM_ALIGN + v_off + total as usize * 4;
        let (pcxt, s) = morsel_open(workers, sz)?;
        let sizes_ptr = s.byte_add(size_of::<MorselShared>()).cast::<u32>();
        sift_pg_base::zero::zero_slice(s.cast::<u8>(), size_of::<MorselShared>());
        {
            let sh = &mut *s;
            sh.parts = parts;
            sh.total = total;
            sh.participants = (workers + 1) as u32;
            sh.weighted = true;
        }
        sift_pg_base::guard::write_slice(sizes_ptr, sizes.as_ref());
        sift_pg_base::zero::zero_slice(visits_ptr(s, v_off).cast::<u8>(), total as usize * 4);
        let q = s.cast::<u8>().add(queue_off(parts));
        pg_leaf!(TestParallel; n3: (workers + 1) as u32, n2: parts, n1: 2, n0: 6, p2: weights.as_ptr().cast_mut(), p1: sizes.as_ptr().cast_mut(), p0: q).try_call()?;
        let n_lanes = ptr::read_unaligned(q.add(12).cast::<u32>()) as usize;
        let part_starts = {
            let ptr: *const u32 = q.add(4360).cast();
            sift_pg_base::guard::opt_slice(ptr, sizes.len())
        };
        let read_lane = |l: usize| -> (u32, u32) {
            let lp = q.add(128 + l * 128);
            let lo = (*(lp.cast::<AtomicU32>())).load(Ordering::Relaxed);
            let hi = ptr::read_unaligned(lp.add(4).cast::<u32>());
            (lo, hi)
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
        let (launched, wrong) = morsel_run(pcxt, s, v_off)?;
        let sh = &*s;
        let vals = [
            launched as u64,
            u64::from(total),
            wrong as u64,
            sh.local_claims.load(Ordering::Relaxed),
            sh.stolen_claims.load(Ordering::Relaxed),
            min_lw,
            max_lw,
            u64::from(first_lane_g),
        ];
        if !pcxt.is_null() {
            pg_leaf!(TestParallel; n0: 5, p0: pcxt).try_call()?;
        }
        tuple_row(fc.cast(), &vals, &[false; 8])
    }
}
fn run_par_group(fc: *mut c_void) -> CtResult<u64> {
    let ta = unsafe { pg_leaf!(TestParallel; n1: 0, n0: 8).try_run()? };
    let workers = fc_i32(fc.cast(), 0)?.min(ta.i0 as i32);
    let rows = fc_i32(fc.cast(), 1)? as u32;
    let groups = fc_i32(fc.cast(), 2)? as u32;
    let loops = fc_i32(fc.cast(), 3)?;
    let cancel_at = fc_i32(fc.cast(), 4)? as u32;
    let pa = unsafe { pg_leaf!(TestMaintenance; n0: 6).try_run()? };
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
    for _ in 0..loops {
        st.tally.fill(TallySlot::default());
        unsafe {
            pg_leaf!(TestParallel; n2: rows, n1: 1, n0: 8, p0: ptr::from_mut(&mut st), i0: i64::from(workers), b0: groups > SIFT_PAR_GROUP_LOW).try_call()?
        };
        let g: u64 = st.tally.iter().map(|x| x.groups).sum();
        let r: u64 = st.tally.iter().map(|x| x.rows).sum();
        bad += u64::from(r != u64::from(rows) || g > u64::from(groups) || g == 0);
        seen_groups = g;
        done += 1;
        pg_f1_check_int()?;
    }
    tuple_row(
        fc.cast(),
        &[workers as u64, done as u64, seen_groups, bad],
        &[false; 4],
    )
}
fn run_par_barrier(fc: *mut c_void) -> CtResult<u64> {
    unsafe {
        const SCENARIOS: [&str; 5] = ["ok", "error", "ghost", "fatal", "cancel"];
        let sname = fc_text(fc.cast(), 0)?;
        let Some(sc) = SCENARIOS.iter().position(|&x| x == sname) else {
            return Err(ct_err_code(
                ERRCODE_INVALID_PARAMETER_VALUE,
                &format!("unknown barrier scenario \"{sname}\""),
                None,
            ));
        };
        let a = pg_leaf!(TestParallel; n0: 0, p0: c"sift_test_par_barrier_worker".as_ptr().cast_mut(), i0: 2, u0: size_of::<BarrierShared>() as u64).try_run()?;
        let (pcxt, t_ptr) = (a.p1, a.p2.cast::<BarrierShared>());
        sift_pg_base::zero::zero_slice(t_ptr.cast::<u8>(), size_of::<BarrierShared>());
        let t = &mut *t_ptr;
        t.scenario = sc as i32;
        let mut ba = pg_leaf!(TestParallel; n1: 4, n0: 7, p0: &raw mut t.b);
        ba.try_call()?;
        ba.n1 = 0;
        ba.p0 = (&raw mut t.cv).cast();
        ba.try_call()?;
        pg_leaf!(TestParallel; n0: 1, p1: t_ptr, p0: pcxt, u0: KEY_TEST).try_call()?;
        let mut m = [0u8; 32];
        ba.n1 = 5;
        ba.p0 = m.as_mut_ptr().cast();
        ba.p1 = (&raw mut t.b).cast();
        ba.p2 = pcxt;
        ba.try_call()?;
        let mut passed = 0u32;
        let r = (|| -> CtResult<()> {
            let la = pg_leaf!(TestParallel; n0: 3, p0: pcxt, b0: true).try_run()?;
            if la.i0 != 2 {
                return Err(ct_err_code(
                    ERRCODE_INSUFFICIENT_RESOURCES,
                    "the barrier test needs 2 parallel workers",
                    None,
                ));
            }
            if sc == 2 {
                let mut ha = InspectRuntime::default();
                ha.n0 = 0;
                ha.read();
                let held = &raw const t.held;
                barrier_flag(t, &*held)?;
                let tested = &raw const t.tested;
                barrier_await(t, tested)?;
                ha.n0 = 1;
                ha.read();
                let p = t.passed.load(Ordering::Relaxed);
                ct_ereport(
                    PG_ELEVEL_NOTICE,
                    0,
                    &format!("phases passed without the leader: {p}"),
                    None,
                    None,
                )?;
            }
            if sc == 4 {
                barrier_cancel_self()?;
            }
            ba.n1 = 7;
            ba.p0 = m.as_mut_ptr().cast();
            ba.n2 = 3;
            ba.try_call()?;
            ba.n1 = 8;
            ba.try_call()?;
            ba.try_call()?;
            ba.n1 = 9;
            ba.try_call()?;
            pg_leaf!(TestParallel; n0: 4, p0: pcxt).try_call()?;
            passed = t.passed.load(Ordering::Relaxed);
            Ok(())
        })();
        ba.n1 = 10;
        ba.p0 = m.as_mut_ptr().cast();
        let _ = ba.try_call();
        let _ = pg_leaf!(TestParallel; n0: 5, p0: pcxt).try_call();
        r.map(|()| u64::from(passed))
    }
}
