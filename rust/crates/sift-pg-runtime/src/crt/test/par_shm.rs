use crate::abi::consts::{
    ERRCODE_INTERNAL_ERROR, ERRCODE_INVALID_PARAMETER_VALUE, SIFT_MAINT_TIER_DEFAULT, SIFT_PAR_MAX_THREADS,
};
use crate::c::sift_host_alloc;
use crate::crt::sift_fmix64;
use crate::crt::test::{
    CtResult, TestMaintenance, TestParallel, ct_ereport, ct_err, ct_err_code, deconstruct_i32_arr, deconstruct_i64_arr,
    fc_arg, fc_bool, fc_i32, fc_i64, fc_oid, fc_text, make_sqlstate, pg_f1_check_int, sift_lease_block0_x_locks,
    srf_init, srf_put, test_maint_op, test_par_op, text_datum, tuple_row,
};
use crate::f1::store::host::{InspectRuntime, PG_ELEVEL_NOTICE};
use crate::pg::externs::kill;
use crate::shm::tid::{test_claim_lease, test_claimed_leases, test_free_lease};
use core::cell::UnsafeCell;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};
use sift_abi::HostCallInfo;
use sift_host::SiftError;
use sift_pg_agg_exec::par::group_key::CSiftParGroupRow;
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::GetCurrentTimestamp;
use sift_shm::morsel_test::{ClaimOkArgs, check_lane_runs, claim_ok, fill_zipf_part_sizes, flat_start, lane_work_sum};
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
use sift_shm::morsel::Morsel;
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
#[repr(transparent)]
pub(crate) struct ShmToc(UnsafeCell<()>);
impl ShmToc {
    #[inline]
    fn as_ptr(&self) -> *mut c_void {
        self.0.get().cast()
    }
}
#[repr(C)]
pub(crate) struct ParFillBatch {
    count: u32,
    _pad0: u32,
    keys: *const u64,
    _pad1: [u8; 512],
    args: *const u64,
}
#[repr(C)]
struct BarrierShared {
    b: UnsafeCell<[u8; 56]>,
    scenario: i32,
    passed: AtomicU32,
    first_gone: AtomicU32,
    tested: AtomicU32,
    held: AtomicU32,
    cv: UnsafeCell<[u8; 12]>,
}
#[repr(C)]
pub(crate) struct LayoutProbe {
    stamp: i32,
    pad: i32,
    calls: i64,
}
fn queue_off(parts: u32) -> usize {
    align_up(size_of::<MorselShared>() + parts as usize * 4, SIFT_PAR_SHM_ALIGN)
}
fn visits_off(parts: u32) -> CtResult<usize> {
    let a = test_par_op(6, 0, parts, 0, 0, false)?;
    Ok(queue_off(parts) + align_up(a.u0 as usize, SIFT_PAR_SHM_ALIGN))
}
struct MorselArena {
    pcxt: Option<NonNull<c_void>>,
    shared: NonNull<MorselShared>,
    v_off: usize,
}
impl Drop for MorselArena {
    fn drop(&mut self) {
        if let Some(pcxt) = self.pcxt {
            let _ = unsafe { pg_leaf!(TestParallel; n0: 5, p0: pcxt.as_ptr()).try_call() };
        }
    }
}
impl MorselArena {
    fn open(workers: i32, parts: u32, total_cap: usize) -> CtResult<Self> {
        let v_off = visits_off(parts)?;
        let size = SIFT_PAR_SHM_ALIGN + v_off + total_cap * 4;
        if workers == 0 {
            let mut eb = sift_abi::SiftErrBuf::default();
            let mem = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), size, 8, false, &mut eb) };
            if mem.is_null() {
                return Err(SiftError::oom("out of memory", ""));
            }
            let aligned = align_up(mem as usize, SIFT_PAR_SHM_ALIGN) as *mut MorselShared;
            let shared = NonNull::new(aligned).ok_or_else(|| SiftError::oom("out of memory", ""))?;
            return Ok(Self { pcxt: None, shared, v_off });
        }
        let (pcxt, shared) = unsafe {
            let a = pg_leaf!(TestParallel; n0: 0, p0: c"sift_morsel_test_worker".as_ptr().cast_mut(), i0: i64::from(workers), u0: size as u64).try_run()?;
            let pcxt = NonNull::new(a.p1);
            let aligned = align_up(a.p2 as usize, SIFT_PAR_SHM_ALIGN) as *mut MorselShared;
            let shared = NonNull::new(aligned).ok_or_else(|| ct_err("parallel shm allocation returned null"))?;
            pg_leaf!(TestParallel; n0: 1, p1: shared.as_ptr(), p0: a.p1, u0: KEY_SHARED).try_call()?;
            (pcxt, shared)
        };
        Ok(Self { pcxt, shared, v_off })
    }
    fn attach(toc: &ShmToc) -> CtResult<Self> {
        let (shared, parts) = unsafe {
            let a = pg_leaf!(TestParallel; n0: 2, p0: toc.as_ptr(), u0: KEY_SHARED).try_run()?;
            let shared =
                NonNull::new(a.p1.cast::<MorselShared>()).ok_or_else(|| ct_err("morsel shared segment missing"))?;
            (shared, shared.as_ref().parts)
        };
        let v_off = visits_off(parts)?;
        Ok(Self { pcxt: None, shared, v_off })
    }
    fn shared(&self) -> &MorselShared {
        // SAFETY: `self.shared` points to an initialized `MorselShared` for `&self`.
        unsafe { self.shared.as_ref() }
    }
    fn sizes(&self) -> &[u32] {
        let parts = self.shared().parts as usize;
        // SAFETY: `sizes` immediately follows `MorselShared` with `parts` entries.
        unsafe {
            sift_pg_base::guard::opt_slice(self.shared.as_ptr().byte_add(size_of::<MorselShared>()).cast(), parts)
        }
    }
    fn sizes_mut(&mut self, parts: usize) -> &mut [u32] {
        // SAFETY: `sizes` immediately follows `MorselShared` with `parts` entries.
        unsafe {
            sift_pg_base::guard::opt_slice_mut(self.shared.as_ptr().byte_add(size_of::<MorselShared>()).cast(), parts)
        }
    }
    fn queue_ptr(&self) -> *mut u8 {
        // SAFETY: `queue_off(parts)` lies inside the allocated shared segment.
        unsafe { self.shared.as_ptr().byte_add(queue_off(self.shared().parts)).cast() }
    }
    fn visits(&self) -> &[AtomicU32] {
        let total = self.shared().total as usize;
        // SAFETY: `v_off` holds `total` `AtomicU32` visit counters.
        unsafe { sift_pg_base::guard::opt_slice(self.shared.as_ptr().byte_add(self.v_off).cast(), total) }
    }
    fn init_header(&mut self, parts: u32, total: u32, participants: u32, weighted: bool) {
        unsafe {
            sift_pg_base::zero::zero_slice(self.shared.as_ptr().cast::<u8>(), size_of::<MorselShared>());
            let sh = self.shared.as_mut();
            sh.parts = parts;
            sh.total = total;
            sh.participants = participants;
            sh.weighted = weighted;
            sift_pg_base::zero::zero_slice(self.shared.as_ptr().byte_add(self.v_off).cast::<u8>(), total as usize * 4);
        }
    }
    fn participant_run(&self) -> CtResult<()> {
        let s = self.shared();
        let q = self.queue_ptr();
        let sizes = self.sizes();
        let visits = self.visits();
        loop {
            let mut m = Morsel::default();
            let a = unsafe { pg_leaf!(TestParallel; n1: 3, n0: 6, p1: ptr::from_mut(&mut m), p0: q).try_run()? };
            if !a.b0 {
                break;
            }
            let flat = if m.part < s.parts { flat_start(sizes, m.part) + m.first } else { 0 };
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
    fn run(&self) -> CtResult<(i32, i64)> {
        let sh = self.shared();
        let mut launched = 0i32;
        if let Some(pcxt) = self.pcxt {
            let a = unsafe { pg_leaf!(TestParallel; n0: 3, p0: pcxt.as_ptr()).try_run()? };
            launched = a.i0 as i32;
            while sh.arrived.load(Ordering::Acquire) < launched as u32 {
                pg_f1_check_int()?;
                core::hint::spin_loop();
            }
            sh.go.store(1, Ordering::Release);
        }
        self.participant_run()?;
        if let Some(pcxt) = self.pcxt {
            unsafe { pg_leaf!(TestParallel; n0: 4, p0: pcxt.as_ptr()).try_call()? };
        }
        let wrong = self.visits().iter().filter(|v| v.load(Ordering::Relaxed) != 1).count() as i64;
        Ok((launched, wrong))
    }
}
pub(crate) fn run_morsel_worker(toc: &ShmToc) -> CtResult<()> {
    let arena = MorselArena::attach(toc)?;
    let sh = arena.shared();
    sh.arrived.fetch_add(1, Ordering::AcqRel);
    while sh.go.load(Ordering::Acquire) == 0 {
        pg_f1_check_int()?;
        core::hint::spin_loop();
    }
    arena.participant_run()
}
pub(crate) fn par_fill_cb(t: &mut ParTestState, _worker: i32, lo: u32, hi: u32, batch: &mut ParFillBatch) -> bool {
    if t.cancel_at > 0 && t.units.fetch_add(1, Ordering::Relaxed) + 1 == t.cancel_at {
        unsafe { kill(t.pid, 2) }; // SIGINT
    }
    batch.count = hi - lo;
    batch.keys = t.key[lo as usize..].as_ptr();
    batch.args = t.arg[lo as usize..].as_ptr();
    true
}
pub(crate) fn par_emit_cb(t: &mut ParTestState, worker: i32, row: &CSiftParGroupRow) {
    t.tally[worker as usize].groups += 1;
    t.tally[worker as usize].rows += row.count;
}
fn barrier_flag(t: &BarrierShared, f: &AtomicU32) -> CtResult<()> {
    f.store(1, Ordering::Release);
    unsafe { pg_leaf!(TestParallel; n1: 1, n0: 7, p0: t.cv.get()).try_call() }
}
fn barrier_await(t: &BarrierShared, f: &AtomicU32) -> CtResult<()> {
    unsafe { pg_leaf!(TestParallel; n1: 2, n0: 7, p1: ptr::from_ref(f).cast_mut(), p0: t.cv.get()).try_call() }
}
fn barrier_cancel_self() -> CtResult<()> {
    test_par_op(7, 3, 0, 0, 0, false).map(drop)
}
pub(crate) fn run_barrier_worker(toc: &ShmToc) -> CtResult<()> {
    unsafe {
        let a = pg_leaf!(TestParallel; n0: 2, p0: toc.as_ptr(), u0: KEY_TEST).try_run()?;
        let t = &*a.p1.cast::<BarrierShared>();
        let sc = t.scenario;
        if sc == 4 {
            return barrier_await(t, &t.tested);
        }
        let mut m = [0u8; 32];
        pg_leaf!(TestParallel; n1: 5, n0: 7, p1: t.b.get(), p0: m.as_mut_ptr()).try_call()?;
        let pwa = pg_leaf!(TestParallel; n1: 4, n0: 6).try_run()?;
        let wno = pwa.i0;
        let r = (|| -> CtResult<()> {
            let arrive = || -> CtResult<bool> {
                let aa = pg_leaf!(TestParallel; n1: 6, n0: 7, p0: m.as_ptr().cast_mut()).try_run()?;
                Ok(aa.b0)
            };
            if wno == 0 {
                if sc == 1 {
                    return Err(ct_err_code(ERRCODE_INTERNAL_ERROR, "participant 0 of the test failed", None));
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
                    barrier_await(t, &t.held)?;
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
                    barrier_await(t, &t.first_gone)?;
                }
                if arrive()? {
                    t.passed.fetch_add(1, Ordering::Relaxed);
                }
                barrier_flag(t, &t.tested)?;
                if arrive()? {
                    t.passed.fetch_add(1, Ordering::Relaxed);
                }
            }
            pg_leaf!(TestParallel; n1: 9, n0: 7, p0: m.as_mut_ptr()).try_call()
        })();
        let mut r = r;
        r = r.and(pg_leaf!(TestParallel; n1: 10, n0: 7, p0: m.as_mut_ptr()).try_call());
        if wno == 0 {
            r = r.and(barrier_flag(t, &t.first_gone));
        }
        r
    }
}
pub(crate) fn layout_probe_init_cb(p: &mut LayoutProbe) {
    p.stamp = LAYOUT_PROBE_STAMP.load(Ordering::Relaxed);
    p.pad = 0;
    p.calls = 0;
}
pub(crate) fn release_test_claim_cb(idx: i32) {
    test_free_lease(idx as usize);
}
pub(crate) fn dispatch(id: u32, fc: &HostCallInfo) -> CtResult<Option<u64>> {
    match id {
        61 => run_morsel_par(fc).map(Some),
        62 => run_morsel_weighted(fc).map(Some),
        63 => run_par_group(fc).map(Some),
        64 => run_par_barrier(fc).map(Some),
        65 => {
            srf_init(fc)?;
            let a = test_par_op(9, 0, 0, 0, 0, false)?;
            for i in 0..SIFT_DSM_DEFERRED_MAX {
                let (n, nm) = unsafe {
                    let ent = a.p0.cast::<u8>().add(i * 56);
                    let n = ptr::read_unaligned(ent.add(48).cast::<u64>());
                    if n == 0 {
                        break;
                    }
                    (n, sift_pg_base::cstr::cstr_lossy(ent.cast::<c_char>()).into_owned())
                };
                srf_put(fc, &[text_datum(&nm)?, n], &[false; 2])?;
            }
            Ok(Some(0))
        }
        66 | 67 => {
            let nm = std::ffi::CString::new(fc_text(fc, 0)?).unwrap_or_default();
            unsafe {
                pg_leaf!(TestParallel; n1: if id == 66 { 1 } else { 2 }, n0: 9, p0: nm.as_ptr().cast_mut(), i0: fc_i64(fc, 1)?).try_call()?
            };
            Ok(Some(0))
        }
        68 => {
            let stamp = fc_i32(fc, 0)?;
            LAYOUT_PROBE_STAMP.store(stamp, Ordering::Relaxed);
            let bstr = std::ffi::CString::new(format!("layout{stamp}")).unwrap_or_default();
            let nm = std::ffi::CString::new(fc_text(fc, 1)?).unwrap_or_default();
            let arg2 = fc_i64(fc, 2)?;
            let res = unsafe {
                let mut ba = pg_leaf!(TestMaintenance; n1: 0, n0: 9, p0: bstr.as_ptr().cast_mut()).try_run()?;
                let a =
                    pg_leaf!(TestParallel; n1: 2, n0: 9, p0: nm.as_ptr().cast_mut(), i0: arg2, b0: true).try_run()?;
                ba.p0 = crate::ffi_ptr(c"".as_ptr());
                ba.try_call()?;
                let p = &mut *(a.p1.cast::<LayoutProbe>());
                p.calls += 1;
                (i64::from(p.stamp) * 1_000_000 + p.calls) as u64
            };
            Ok(Some(res))
        }
        69 => {
            let nm = std::ffi::CString::new(fc_text(fc, 0)?).unwrap_or_default();
            let a = unsafe {
                pg_leaf!(TestParallel; n1: 3, n0: 9, p0: nm.as_ptr().cast_mut(), i0: fc_i64(fc, 1)?).try_run()?
            };
            Ok(Some(u64::from(a.b0)))
        }
        70 => Ok(Some(test_par_op(9, 4, fc_i64(fc, 0)? as u32, 0, 0, false)?.i0 as u64)),
        71 => {
            let (_, _, nargs) = fc_arg(fc, 0)?;
            let excl = nargs > 0 && fc_bool(fc, 0)?;
            srf_init(fc)?;
            let mut i = 0i64;
            loop {
                let a = test_par_op(9, 5, 0, i, 0, excl)?;
                if !a.b1 {
                    break;
                }
                if a.n2 != 0 {
                    let (nm, bd) = unsafe {
                        (
                            sift_pg_base::cstr::cstr_lossy(a.p0.cast::<c_char>()).into_owned(),
                            sift_pg_base::cstr::cstr_lossy(a.p1.cast::<c_char>()).into_owned(),
                        )
                    };
                    srf_put(
                        fc,
                        &[text_datum(&nm)?, text_datum(&bd)?, a.u0, u64::from(a.n2), u64::from(a.n3)],
                        &[false; 5],
                    )?;
                }
                i += 1;
            }
            Ok(Some(0))
        }
        72 => Ok(Some(u64::from(test_par_op(9, 6, 0, 0, fc_i64(fc, 0)? as u64, false)?.b0))),
        73 => {
            let site = fc_i32(fc, 0)?;
            let mut n = 0u64;
            for i in 0..SIFT_B0_SITES {
                if site < 0 || site == i as i32 {
                    n += unsafe { sift_lease_block0_x_locks[i] };
                }
            }
            Ok(Some(n))
        }
        74 => {
            let rel = fc_oid(fc, 0)?;
            let iters = fc_i64(fc, 1)?;
            let what = fc_i32(fc, 2)?;
            let table = crate::maint::runtime::sift_maint_table()
                .ok_or_else(|| ct_err("sift test: the maintenance queue is not there"))?;
            let req = sift_maint::sched::request::CMaintReq {
                db: crate::maint::my_db_id(),
                rel,
                kind: SIFT_MK_COMPACT_PART as u32,
                tier: SIFT_MAINT_TIER_DEFAULT,
                ..Default::default()
            };
            let start = GetCurrentTimestamp();
            for n in 0..iters {
                if what == 0 {
                    table.enqueue(&req);
                } else {
                    crate::maint::table::note_heat(rel.wrapping_add((n & 63) as u32));
                }
                if (n & 1023) == 0 {
                    pg_f1_check_int()?;
                }
            }
            Ok(Some((GetCurrentTimestamp() - start) as u64))
        }
        75 => {
            let claimed = test_claim_lease()?;
            if let Some(at) = claimed {
                test_par_op(9, 8, 0, at as i64, 0, false)?;
            }
            Ok(Some(u64::from(claimed.is_some())))
        }
        76 => Ok(Some(test_claimed_leases()? as u64)),
        _ => Err(ct_err("unknown par_shm test id")),
    }
}
fn run_morsel_par(fc: &HostCallInfo) -> CtResult<u64> {
    if let Err((first, last)) = check_lane_runs() {
        return Err(ct_err(&format!(
            "a lane of 30 granules read by one of 8 participants starts with a run of {first} (4 or more wanted) and ends with {last} (1 wanted)"
        )));
    }
    let seed = fc_i64(fc, 0)? as u64;
    let workers = fc_i32(fc, 1)?;
    let parts = fc_i32(fc, 2)? as u32;
    let granules = fc_i32(fc, 3)? as u32;
    let mut arena = MorselArena::open(workers, parts, granules as usize)?;
    let sizes_mut = arena.sizes_mut(parts as usize);
    fill_zipf_part_sizes(sizes_mut, granules, seed);
    let total: u32 = sizes_mut.iter().copied().sum();
    arena.init_header(parts, total, (workers + 1) as u32, false);
    unsafe {
        pg_leaf!(TestParallel; n3: (workers + 1) as u32, n2: parts, n1: 1, n0: 6, p1: arena.sizes().as_ptr().cast_mut(), p0: arena.queue_ptr()).try_call()?
    };
    let (launched, wrong) = arena.run()?;
    let sh = arena.shared();
    let vals = [
        launched as u64,
        sh.claims.load(Ordering::Relaxed),
        u64::from(total),
        wrong as u64,
        sh.bad_claims.load(Ordering::Relaxed),
        u64::from(sh.max_run.load(Ordering::Relaxed)),
        u64::from(sh.tail_run.load(Ordering::Relaxed)),
    ];
    drop(arena);
    tuple_row(fc, &vals, &[false; 7])
}
fn run_morsel_weighted(fc: &HostCallInfo) -> CtResult<u64> {
    unsafe {
        let workers = fc_i32(fc, 0)?;
        let g_arr = deconstruct_i32_arr(fc, 1)?;
        let w_arr = deconstruct_i64_arr(fc, 2)?;
        if g_arr.is_empty() || g_arr.len() != w_arr.len() {
            return Err(ct_err("granules and weights must have the same positive length"));
        }
        let sizes: Vec<u32> = g_arr.into_iter().map(|v| v.unwrap_or(0).max(0) as u32).collect();
        let weights: Vec<u64> = w_arr.into_iter().map(|v| v.unwrap_or(0).max(0) as u64).collect();
        let total: u32 = sizes.iter().copied().sum();
        let parts = sizes.len() as u32;
        let mut arena = MorselArena::open(workers, parts, total as usize)?;
        arena.init_header(parts, total, (workers + 1) as u32, true);
        arena.sizes_mut(sizes.len()).copy_from_slice(&sizes);
        let q = arena.queue_ptr();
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
        let (launched, wrong) = arena.run()?;
        let sh = arena.shared();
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
        drop(arena);
        tuple_row(fc, &vals, &[false; 8])
    }
}
fn run_par_group(fc: &HostCallInfo) -> CtResult<u64> {
    let ta = test_par_op(8, 0, 0, 0, 0, false)?;
    let workers = fc_i32(fc, 0)?.min(ta.i0 as i32);
    let rows = fc_i32(fc, 1)? as u32;
    let groups = fc_i32(fc, 2)? as u32;
    let loops = fc_i32(fc, 3)?;
    let cancel_at = fc_i32(fc, 4)? as u32;
    let pa = test_maint_op(6, 0, 0, 0, 0, false)?;
    let mut key = Vec::with_capacity(rows as usize);
    for i in 0..rows {
        key.push((sift_fmix64(u64::from(i)) % u64::from(groups)).wrapping_mul(0x9E37_79B9_7F4A_7C15));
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
    tuple_row(fc, &[workers as u64, done as u64, seen_groups, bad], &[false; 4])
}
fn run_par_barrier(fc: &HostCallInfo) -> CtResult<u64> {
    unsafe {
        const SCENARIOS: [&str; 5] = ["ok", "error", "ghost", "fatal", "cancel"];
        let sname = fc_text(fc, 0)?;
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
        (*t_ptr).scenario = sc as i32;
        let t = &*t_ptr;
        let mut ba = pg_leaf!(TestParallel; n1: 4, n0: 7, p0: t.b.get());
        ba.try_call()?;
        ba.n1 = 0;
        ba.p0 = t.cv.get().cast();
        ba.try_call()?;
        pg_leaf!(TestParallel; n0: 1, p1: t_ptr, p0: pcxt, u0: KEY_TEST).try_call()?;
        let mut m = [0u8; 32];
        ba.n1 = 5;
        ba.p0 = m.as_mut_ptr().cast();
        ba.p1 = t.b.get().cast();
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
                barrier_flag(t, &t.held)?;
                barrier_await(t, &t.tested)?;
                ha.n0 = 1;
                ha.read();
                let p = t.passed.load(Ordering::Relaxed);
                ct_ereport(PG_ELEVEL_NOTICE, 0, &format!("phases passed without the leader: {p}"), None, None)?;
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
        let r1 = ba.try_call();
        let r2 = pg_leaf!(TestParallel; n0: 5, p0: pcxt).try_call();
        r.and(r1).and(r2).map(|()| u64::from(passed))
    }
}
