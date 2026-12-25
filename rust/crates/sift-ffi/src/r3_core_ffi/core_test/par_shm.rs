//! Parallel morsel, par_group, par_barrier, DSM registry, and SHM lease SQL tests
//! (`#[cfg(feature = "testing")]`), replacing `src/host_pg/core_test_par_shm_pg.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::morsel_test_ops::{
    check_lane_runs, claim_ok, fill_zipf_part_sizes, flat_start, lane_work_sum,
};

use crate::c_host::sift_host_alloc;
use crate::r3_core_ffi::core_test::{
    CtResult, SiftCoreTestArgs, ct_err, ct_err_code, ct_op, deconstruct_i32_arr,
    deconstruct_i64_arr, fc_arg, fc_bool, fc_i32, fc_i64, fc_oid, fc_text, make_sqlstate,
    pg_f1_check_int, sift_lease_block0_x_locks, srf_init, srf_put, text_datum, tuple_row,
};
use crate::r3_core_ffi::sift_fmix64;
use crate::r3_f1_ct_ffi::f1_host::{
    GetCurrentTimestamp, PG_ELEVEL_ERROR, PG_ELEVEL_LOG, PG_ELEVEL_NOTICE, SiftF1PgArgs, pg_query,
    raise_ereport,
};

const KEY_SHARED: u64 = 0x5200_0000_0000_0003;
const KEY_TEST: u64 = 0x5100_0000_0000_0101;
const SIFT_PAR_SHM_ALIGN: usize = 256;
const SIFT_PAR_GROUP_LOW: u32 = 4096;
const SIFT_PAR_MAX_THREADS: usize = 256;
const SIFT_DSM_DEFERRED_MAX: usize = 8;
const SIFT_SHM_TID_LEASES: usize = 4096;
const SIFT_TID_LEASE_CLAIMING: u32 = u32::MAX;
const SIFT_B0_SITES: usize = 4;
const SIFT_MK_COMPACT_PART: i32 = 3;
const SIFT_MAINT_TIER_DEFAULT: i32 = -1;
const PG_ELEVEL_FATAL: i64 = 22;
const ERRCODE_INTERNAL_ERROR: u32 = make_sqlstate(*b"XX000");
const ERRCODE_ADMIN_SHUTDOWN: u32 = make_sqlstate(*b"57P01");
const ERRCODE_INVALID_PARAMETER_VALUE: u32 = make_sqlstate(*b"22023");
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

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CSiftMorsel {
    part: u32,
    first: u32,
    n: u32,
    stolen: bool,
    _pad: [u8; 3],
}

#[repr(C, align(64))]
#[derive(Copy, Clone, Default)]
struct TallySlot {
    groups: u64,
    rows: u64,
}

struct ParTestState {
    rows: u32,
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
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 6;
    a.n[1] = 0;
    a.n[2] = parts;
    ct_op(4, &mut a, err)?;
    Ok(queue_off(parts) + align_up(a.u[0] as usize, SIFT_PAR_SHM_ALIGN))
}

unsafe fn sizes_slice<'a>(s: *const MorselShared) -> &'a [u32] {
    let parts = unsafe { (*s).parts } as usize;
    if parts == 0 {
        &[]
    } else {
        unsafe {
            core::slice::from_raw_parts(s.cast::<u8>().add(size_of::<MorselShared>()).cast(), parts)
        }
    }
}

unsafe fn visits_ptr(s: *mut MorselShared, v_off: usize) -> *mut AtomicU32 {
    unsafe { s.cast::<u8>().add(v_off).cast() }
}

fn participant_run(s_ptr: *mut MorselShared, v_off: usize, err: *mut SiftErrBuf) -> CtResult<()> {
    let s = unsafe { &*s_ptr };
    let q = unsafe { s_ptr.cast::<u8>().add(queue_off(s.parts)).cast::<c_void>() };
    let sizes = unsafe { sizes_slice(s_ptr) };
    let visits = unsafe { visits_ptr(s_ptr, v_off) };
    loop {
        let mut m = CSiftMorsel::default();
        let mut a = SiftCoreTestArgs::default();
        a.n[0] = 6;
        a.n[1] = 3;
        a.p[0] = q;
        a.p[1] = ptr::from_mut(&mut m).cast();
        ct_op(4, &mut a, err)?;
        if !a.b[0] {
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
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 2;
    a.p[0] = toc;
    a.u[0] = KEY_SHARED;
    ct_op(4, &mut a, err)?;
    let s = a.p[1].cast::<MorselShared>();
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
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 0;
    a.p[0] = c"sift_morsel_test_worker".as_ptr().cast_mut().cast();
    a.i[0] = i64::from(workers);
    a.u[0] = size as u64;
    ct_op(4, &mut a, err)?;
    let pcxt = a.p[1];
    let s = align_up(a.p[2] as usize, SIFT_PAR_SHM_ALIGN) as *mut MorselShared;
    let mut ia = SiftCoreTestArgs::default();
    ia.n[0] = 1;
    ia.p[0] = pcxt;
    ia.u[0] = KEY_SHARED;
    ia.p[1] = s.cast();
    ct_op(4, &mut ia, err)?;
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
        let mut a = SiftCoreTestArgs::default();
        a.n[0] = 3;
        a.p[0] = pcxt;
        ct_op(4, &mut a, err)?;
        launched = a.i[0] as i32;
        while unsafe { (*s).arrived.load(Ordering::Acquire) } < launched as u32 {
            pg_f1_check_int(err)?;
            core::hint::spin_loop();
        }
        unsafe { (*s).go.store(1, Ordering::Release) };
    }
    participant_run(s, v_off, err)?;
    if !pcxt.is_null() {
        let mut wa = SiftCoreTestArgs::default();
        wa.n[0] = 4;
        wa.p[0] = pcxt;
        ct_op(4, &mut wa, err)?;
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
        unsafe extern "C" {
            fn kill(pid: c_int, sig: c_int) -> c_int;
        }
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
    let cnt = unsafe { ptr::read_unaligned(row.cast::<u8>().add(776).cast::<u64>()) };
    t.tally[worker as usize].groups += 1;
    t.tally[worker as usize].rows += cnt;
}

fn barrier_flag(t: *mut BarrierShared, f: *const AtomicU32, err: *mut SiftErrBuf) -> CtResult<()> {
    unsafe { (*f).store(1, Ordering::Release) };
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 7;
    a.n[1] = 1;
    a.p[0] = unsafe { ptr::addr_of_mut!((*t).cv) }.cast();
    ct_op(4, &mut a, err)
}

fn barrier_await(t: *mut BarrierShared, f: *const AtomicU32, err: *mut SiftErrBuf) -> CtResult<()> {
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 7;
    a.n[1] = 2;
    a.p[0] = unsafe { ptr::addr_of_mut!((*t).cv) }.cast();
    a.p[1] = f.cast_mut().cast();
    ct_op(4, &mut a, err)
}

fn barrier_cancel_self(err: *mut SiftErrBuf) -> CtResult<()> {
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 7;
    a.n[1] = 3;
    ct_op(4, &mut a, err)
}

pub(crate) fn run_barrier_worker(toc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 2;
    a.p[0] = toc;
    a.u[0] = KEY_TEST;
    ct_op(4, &mut a, err)?;
    let t = a.p[1].cast::<BarrierShared>();
    let sc = unsafe { (*t).scenario };
    if sc == 4 {
        return barrier_await(t, unsafe { ptr::addr_of!((*t).tested) }, err);
    }
    let mut m = [0u8; 32];
    let mut ba = SiftCoreTestArgs::default();
    ba.n[0] = 7;
    ba.n[1] = 5;
    ba.p[0] = m.as_mut_ptr().cast();
    ba.p[1] = unsafe { ptr::addr_of_mut!((*t).b) }.cast();
    ct_op(4, &mut ba, err)?;
    let mut pwa = SiftCoreTestArgs::default();
    pwa.n[0] = 6;
    pwa.n[1] = 4;
    ct_op(4, &mut pwa, err)?;
    let wno = pwa.i[0];
    let r = (|| -> CtResult<()> {
        let arrive = |eb: *mut SiftErrBuf| -> CtResult<bool> {
            let mut aa = SiftCoreTestArgs::default();
            aa.n[0] = 7;
            aa.n[1] = 6;
            aa.p[0] = m.as_ptr().cast_mut().cast();
            ct_op(4, &mut aa, eb)?;
            Ok(aa.b[0])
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
                barrier_await(t, unsafe { ptr::addr_of!((*t).held) }, err)?;
                barrier_cancel_self(err)?;
            }
            if arrive(err)? {
                unsafe { (*t).passed.fetch_add(1, Ordering::Relaxed) };
            }
            if arrive(err)? {
                unsafe { (*t).passed.fetch_add(1, Ordering::Relaxed) };
            }
        } else {
            if sc == 2 {
                barrier_await(t, unsafe { ptr::addr_of!((*t).first_gone) }, err)?;
            }
            if arrive(err)? {
                unsafe { (*t).passed.fetch_add(1, Ordering::Relaxed) };
            }
            barrier_flag(t, unsafe { ptr::addr_of!((*t).tested) }, err)?;
            if arrive(err)? {
                unsafe { (*t).passed.fetch_add(1, Ordering::Relaxed) };
            }
        }
        let mut fa = SiftCoreTestArgs::default();
        fa.n[0] = 7;
        fa.n[1] = 9;
        fa.p[0] = m.as_mut_ptr().cast();
        ct_op(4, &mut fa, err)
    })();
    let mut cleanup_eb = SiftErrBuf::zeroed();
    let mut la = SiftCoreTestArgs::default();
    la.n[0] = 7;
    la.n[1] = 10;
    la.p[0] = m.as_mut_ptr().cast();
    let _ = ct_op(4, &mut la, &mut cleanup_eb);
    if wno == 0 {
        let _ = barrier_flag(
            t,
            unsafe { ptr::addr_of!((*t).first_gone) },
            &mut cleanup_eb,
        );
    }
    r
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
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 9;
    a.n[1] = 7;
    if ct_op(4, &mut a, &mut eb).is_ok() && !a.p[0].is_null() {
        unsafe {
            let slot = a.p[0]
                .cast::<u8>()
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
            srf_init(fc, err)?;
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 9;
            a.n[1] = 0;
            ct_op(4, &mut a, err)?;
            for i in 0..SIFT_DSM_DEFERRED_MAX {
                let ent = unsafe { a.p[0].cast::<u8>().add(i * 56) };
                let n = unsafe { ptr::read_unaligned(ent.add(48).cast::<u64>()) };
                if n == 0 {
                    break;
                }
                let nm = unsafe { CStr::from_ptr(ent.cast::<c_char>()) }.to_string_lossy();
                srf_put(fc, &[text_datum(&nm, err)?, n], &[false; 2], err)?;
            }
            Ok(Some(0))
        }
        66 | 67 => {
            let nm = std::ffi::CString::new(fc_text(fc, 0, err)?).unwrap_or_default();
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 9;
            a.n[1] = if id == 66 { 1 } else { 2 };
            a.p[0] = nm.as_ptr().cast_mut().cast();
            a.i[0] = fc_i64(fc, 1, err)?;
            ct_op(4, &mut a, err)?;
            Ok(Some(0))
        }
        68 => {
            let stamp = fc_i32(fc, 0, err)?;
            LAYOUT_PROBE_STAMP.store(stamp, Ordering::Relaxed);
            let bstr = std::ffi::CString::new(format!("layout{stamp}")).unwrap_or_default();
            let mut ba = SiftCoreTestArgs::default();
            ba.n[0] = 9;
            ba.n[1] = 0;
            ba.p[0] = bstr.as_ptr().cast_mut().cast();
            ct_op(3, &mut ba, err)?;
            let nm = std::ffi::CString::new(fc_text(fc, 1, err)?).unwrap_or_default();
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 9;
            a.n[1] = 2;
            a.p[0] = nm.as_ptr().cast_mut().cast();
            a.i[0] = fc_i64(fc, 2, err)?;
            a.b[0] = true;
            ct_op(4, &mut a, err)?;
            let empty = c"";
            ba.p[0] = empty.as_ptr().cast_mut().cast();
            let _ = ct_op(3, &mut ba, err);
            let p = unsafe { &mut *(a.p[1].cast::<LayoutProbe>()) };
            p.calls += 1;
            Ok(Some((i64::from(p.stamp) * 1_000_000 + p.calls) as u64))
        }
        69 => {
            let nm = std::ffi::CString::new(fc_text(fc, 0, err)?).unwrap_or_default();
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 9;
            a.n[1] = 3;
            a.p[0] = nm.as_ptr().cast_mut().cast();
            a.i[0] = fc_i64(fc, 1, err)?;
            ct_op(4, &mut a, err)?;
            Ok(Some(u64::from(a.b[0])))
        }
        70 => {
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 9;
            a.n[1] = 4;
            a.n[2] = fc_i64(fc, 0, err)? as u32;
            ct_op(4, &mut a, err)?;
            Ok(Some(a.i[0] as u64))
        }
        71 => {
            let (_, _, nargs) = fc_arg(fc, 0, err)?;
            let excl = nargs > 0 && fc_bool(fc, 0, err)?;
            srf_init(fc, err)?;
            let mut i = 0i64;
            loop {
                let mut a = SiftCoreTestArgs::default();
                a.n[0] = 9;
                a.n[1] = 5;
                a.i[0] = i;
                a.b[0] = excl;
                ct_op(4, &mut a, err)?;
                if !a.b[1] {
                    break;
                }
                if a.n[2] != 0 {
                    let nm = unsafe { CStr::from_ptr(a.p[0].cast::<c_char>()) }.to_string_lossy();
                    let bd = unsafe { CStr::from_ptr(a.p[1].cast::<c_char>()) }.to_string_lossy();
                    srf_put(
                        fc,
                        &[
                            text_datum(&nm, err)?,
                            text_datum(&bd, err)?,
                            a.u[0],
                            u64::from(a.n[2]),
                            u64::from(a.n[3]),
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
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 9;
            a.n[1] = 6;
            a.u[0] = fc_i64(fc, 0, err)? as u64;
            ct_op(4, &mut a, err)?;
            Ok(Some(u64::from(a.b[0])))
        }
        73 => {
            let site = fc_i32(fc, 0, err)?;
            let mut n = 0u64;
            for i in 0..SIFT_B0_SITES {
                if site < 0 || site == i as i32 {
                    n += unsafe { sift_lease_block0_x_locks[i] };
                }
            }
            Ok(Some(n))
        }
        74 => {
            let rel = fc_oid(fc, 0, err)?;
            let iters = fc_i64(fc, 1, err)?;
            let what = fc_i32(fc, 2, err)?;
            let mut info = SiftCoreTestArgs::default();
            info.n[0] = 6;
            ct_op(3, &mut info, err)?;
            let mut req = [0u8; 104];
            req[0..4].copy_from_slice(&info.n[1].to_ne_bytes());
            req[4..8].copy_from_slice(&rel.to_ne_bytes());
            req[8..12].copy_from_slice(&SIFT_MK_COMPACT_PART.to_ne_bytes());
            req[12..16].copy_from_slice(&SIFT_MAINT_TIER_DEFAULT.to_ne_bytes());
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 8;
            a.n[1] = 1;
            a.p[1] = req.as_mut_ptr().cast();
            ct_op(3, &mut a, err)?;
            if a.p[0].is_null() {
                return Err(ct_err("sift test: the maintenance queue is not there", err));
            }
            let start = unsafe { GetCurrentTimestamp() };
            for n in 0..iters {
                if what == 0 {
                    a.n[1] = 1;
                    a.p[1] = req.as_mut_ptr().cast();
                    ct_op(3, &mut a, err)?;
                } else {
                    a.n[1] = 9;
                    a.n[2] = rel.wrapping_add((n & 63) as u32);
                    ct_op(3, &mut a, err)?;
                }
                if (n & 1023) == 0 {
                    pg_f1_check_int(err)?;
                }
            }
            Ok(Some((unsafe { GetCurrentTimestamp() } - start) as u64))
        }
        75 => {
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 9;
            a.n[1] = 7;
            ct_op(4, &mut a, err)?;
            for i in (0..SIFT_SHM_TID_LEASES).rev() {
                let slot = unsafe {
                    &*(a.p[0]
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
                    a.n[1] = 8;
                    a.i[0] = i as i64;
                    ct_op(4, &mut a, err)?;
                    return Ok(Some(1));
                }
            }
            Ok(Some(0))
        }
        76 => {
            let mut a = SiftCoreTestArgs::default();
            a.n[0] = 9;
            a.n[1] = 7;
            ct_op(4, &mut a, err)?;
            let mut claims = 0i32;
            for i in 0..SIFT_SHM_TID_LEASES {
                let slot = unsafe {
                    &*(a.p[0]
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
    let seed = fc_i64(fc, 0, err)? as u64;
    let workers = fc_i32(fc, 1, err)?;
    let parts = fc_i32(fc, 2, err)? as u32;
    let granules = fc_i32(fc, 3, err)? as u32;
    let v_off = visits_off(parts, err)?;
    let sz = SIFT_PAR_SHM_ALIGN + v_off + granules as usize * 4;
    let (pcxt, s) = morsel_open(workers, sz, err)?;
    let sizes_ptr = unsafe { s.cast::<u8>().add(size_of::<MorselShared>()).cast::<u32>() };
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
    let mut ia = SiftCoreTestArgs::default();
    ia.n[0] = 6;
    ia.n[1] = 1;
    ia.p[0] = unsafe { s.cast::<u8>().add(queue_off(parts)).cast() };
    ia.n[2] = parts;
    ia.p[1] = sizes_ptr.cast();
    ia.n[3] = (workers + 1) as u32;
    ct_op(4, &mut ia, err)?;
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
        let mut da = SiftCoreTestArgs::default();
        da.n[0] = 5;
        da.p[0] = pcxt;
        ct_op(4, &mut da, err)?;
    }
    tuple_row(fc, &vals, &[false; 7], err)
}

fn run_morsel_weighted(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<u64> {
    let workers = fc_i32(fc, 0, err)?;
    let g_arr = deconstruct_i32_arr(fc, 1, err)?;
    let w_arr = deconstruct_i64_arr(fc, 2, err)?;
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
    let sizes_ptr = unsafe { s.cast::<u8>().add(size_of::<MorselShared>()).cast::<u32>() };
    unsafe {
        ptr::write_bytes(s.cast::<u8>(), 0, size_of::<MorselShared>());
        (*s).parts = parts;
        (*s).total = total;
        (*s).participants = (workers + 1) as u32;
        (*s).weighted = true;
        ptr::copy_nonoverlapping(sizes.as_ptr(), sizes_ptr, sizes.len());
        ptr::write_bytes(visits_ptr(s, v_off).cast::<u8>(), 0, total as usize * 4);
    }
    let q = unsafe { s.cast::<u8>().add(queue_off(parts)) };
    let mut ia = SiftCoreTestArgs::default();
    ia.n[0] = 6;
    ia.n[1] = 2;
    ia.p[0] = q.cast();
    ia.n[2] = parts;
    ia.p[1] = sizes.as_ptr().cast_mut().cast();
    ia.p[2] = weights.as_ptr().cast_mut().cast();
    ia.n[3] = (workers + 1) as u32;
    ct_op(4, &mut ia, err)?;
    let n_lanes = unsafe { ptr::read_unaligned(q.add(12).cast::<u32>()) } as usize;
    let part_starts =
        unsafe { core::slice::from_raw_parts(q.add(4360).cast::<u32>(), sizes.len()) };
    let read_lane = |l: usize| -> (u32, u32) {
        unsafe {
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
    let vals = unsafe {
        [
            launched as u64,
            u64::from(total),
            wrong as u64,
            (*s).local_claims.load(Ordering::Relaxed),
            (*s).stolen_claims.load(Ordering::Relaxed),
            min_lw,
            max_lw,
            u64::from(first_lane_g),
        ]
    };
    if !pcxt.is_null() {
        let mut da = SiftCoreTestArgs::default();
        da.n[0] = 5;
        da.p[0] = pcxt;
        ct_op(4, &mut da, err)?;
    }
    tuple_row(fc, &vals, &[false; 8], err)
}

fn run_par_group(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<u64> {
    let mut ta = SiftCoreTestArgs::default();
    ta.n[0] = 8;
    ta.n[1] = 0;
    ct_op(4, &mut ta, err)?;
    let workers = fc_i32(fc, 0, err)?.min(ta.i[0] as i32);
    let rows = fc_i32(fc, 1, err)? as u32;
    let groups = fc_i32(fc, 2, err)? as u32;
    let loops = fc_i32(fc, 3, err)?;
    let cancel_at = fc_i32(fc, 4, err)? as u32;
    let mut pa = SiftCoreTestArgs::default();
    pa.n[0] = 6;
    ct_op(3, &mut pa, err)?;
    let mut key = Vec::with_capacity(rows as usize);
    for i in 0..rows {
        key.push(
            (sift_fmix64(u64::from(i)) % u64::from(groups)).wrapping_mul(0x9E37_79B9_7F4A_7C15),
        );
    }
    let mut st = ParTestState {
        rows,
        key,
        arg: vec![1u64; rows as usize],
        cancel_at,
        units: AtomicU32::new(0),
        tally: [TallySlot::default(); SIFT_PAR_MAX_THREADS],
        pid: pa.n[2] as i32,
    };
    let mut done = 0i32;
    let mut bad = 0u64;
    let mut seen_groups = 0u64;
    while done < loops {
        st.tally.fill(TallySlot::default());
        let mut ra = SiftCoreTestArgs::default();
        ra.n[0] = 8;
        ra.n[1] = 1;
        ra.p[0] = ptr::from_mut(&mut st).cast();
        ra.i[0] = i64::from(workers);
        ra.n[2] = rows;
        ra.b[0] = groups > SIFT_PAR_GROUP_LOW;
        ct_op(4, &mut ra, err)?;
        let g: u64 = st.tally.iter().map(|x| x.groups).sum();
        let r: u64 = st.tally.iter().map(|x| x.rows).sum();
        bad += u64::from(r != u64::from(rows) || g > u64::from(groups) || g == 0);
        seen_groups = g;
        done += 1;
        pg_f1_check_int(err)?;
    }
    tuple_row(
        fc,
        &[workers as u64, done as u64, seen_groups, bad],
        &[false; 4],
        err,
    )
}

fn run_par_barrier(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<u64> {
    const SCENARIOS: [&str; 5] = ["ok", "error", "ghost", "fatal", "cancel"];
    let sname = fc_text(fc, 0, err)?;
    let Some(sc) = SCENARIOS.iter().position(|&x| x == sname) else {
        return Err(ct_err_code(
            ERRCODE_INVALID_PARAMETER_VALUE,
            &format!("unknown barrier scenario \"{sname}\""),
            None,
            err,
        ));
    };
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 0;
    a.p[0] = c"sift_test_par_barrier_worker".as_ptr().cast_mut().cast();
    a.i[0] = 2;
    a.u[0] = size_of::<BarrierShared>() as u64;
    ct_op(4, &mut a, err)?;
    let (pcxt, t) = (a.p[1], a.p[2].cast::<BarrierShared>());
    unsafe {
        ptr::write_bytes(t.cast::<u8>(), 0, size_of::<BarrierShared>());
        (*t).scenario = sc as i32;
    }
    let mut ba = SiftCoreTestArgs::default();
    ba.n[0] = 7;
    ba.n[1] = 4;
    ba.p[0] = unsafe { ptr::addr_of_mut!((*t).b) }.cast();
    ct_op(4, &mut ba, err)?;
    ba.n[1] = 0;
    ba.p[0] = unsafe { ptr::addr_of_mut!((*t).cv) }.cast();
    ct_op(4, &mut ba, err)?;
    let mut ia = SiftCoreTestArgs::default();
    ia.n[0] = 1;
    ia.p[0] = pcxt;
    ia.u[0] = KEY_TEST;
    ia.p[1] = t.cast();
    ct_op(4, &mut ia, err)?;
    let mut m = [0u8; 32];
    ba.n[1] = 5;
    ba.p[0] = m.as_mut_ptr().cast();
    ba.p[1] = unsafe { ptr::addr_of_mut!((*t).b) }.cast();
    ba.p[2] = pcxt;
    ct_op(4, &mut ba, err)?;
    let mut passed = 0u32;
    let r = (|| -> CtResult<()> {
        let mut la = SiftCoreTestArgs::default();
        la.n[0] = 3;
        la.p[0] = pcxt;
        la.b[0] = true;
        ct_op(4, &mut la, err)?;
        if la.i[0] != 2 {
            return Err(ct_err_code(
                ERRCODE_INSUFFICIENT_RESOURCES,
                "the barrier test needs 2 parallel workers",
                None,
                err,
            ));
        }
        if sc == 2 {
            let mut ha = SiftF1PgArgs::default();
            ha.n[0] = 0;
            pg_query(7, &mut ha);
            barrier_flag(t, unsafe { ptr::addr_of!((*t).held) }, err)?;
            barrier_await(t, unsafe { ptr::addr_of!((*t).tested) }, err)?;
            ha.n[0] = 1;
            pg_query(7, &mut ha);
            let p = unsafe { (*t).passed.load(Ordering::Relaxed) };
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
        ba.n[1] = 7;
        ba.p[0] = m.as_mut_ptr().cast();
        ba.n[2] = 3;
        ct_op(4, &mut ba, err)?;
        ba.n[1] = 8;
        ct_op(4, &mut ba, err)?;
        ct_op(4, &mut ba, err)?;
        ba.n[1] = 9;
        ct_op(4, &mut ba, err)?;
        let mut wa = SiftCoreTestArgs::default();
        wa.n[0] = 4;
        wa.p[0] = pcxt;
        ct_op(4, &mut wa, err)?;
        passed = unsafe { (*t).passed.load(Ordering::Relaxed) };
        Ok(())
    })();
    let mut cleanup_eb = SiftErrBuf::zeroed();
    ba.n[1] = 10;
    ba.p[0] = m.as_mut_ptr().cast();
    let _ = ct_op(4, &mut ba, &mut cleanup_eb);
    let mut da = SiftCoreTestArgs::default();
    da.n[0] = 5;
    da.p[0] = pcxt;
    let _ = ct_op(4, &mut da, &mut cleanup_eb);
    r.map(|()| u64::from(passed))
}
