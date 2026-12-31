#[path = "common/no_server.rs"]
mod no_server;

use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::ptr::null_mut;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::abi::{SiftGranuleDict, engine::CSiftDirSnapshot};
use sift_pg_base::backend_cell::{PgBackendCell, PgBackendLazy};
use sift_pg_base::{guard, pg};

unsafe extern "C" fn enter_ok(
    tramp: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: the trampoline and its argument are paired.
    unsafe { tramp(arg) };
    SiftStatus::Ok
}

unsafe extern "C" fn enter_failing(
    tramp: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: as `enter_ok`, with an exclusively leased buffer.
    unsafe {
        tramp(arg);
        (*err).set_args(7, 2);
    }
    SiftStatus::ErrArenaFull
}

unsafe extern "C" fn enter_without_call(
    _tramp: unsafe extern "C" fn(*mut c_void),
    _arg: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    SiftStatus::Ok
}

unsafe extern "C" fn enter_failing_in_drop(
    tramp: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: as `enter_failing`.
    unsafe {
        tramp(arg);
        (*err).set_args(8, 3);
    }
    SiftStatus::ErrArenaFull
}

#[test]
fn a_try_frame_runs_its_closure_once_and_returns_the_value() {
    let mut calls = 0;
    // SAFETY: `enter_ok` calls the trampoline once.
    let value = unsafe {
        guard::try_result(enter_ok, || {
            calls += 1;
            "value".to_owned()
        })
    };
    assert_eq!((value.ok().as_deref(), calls), (Some("value"), 1));
}

#[test]
fn a_panic_in_a_try_frame_drops_its_values_and_becomes_an_error() {
    guard::install_panic_hook();
    let held = std::rc::Rc::new(());
    let inner = std::rc::Rc::clone(&held);
    // SAFETY: as above; the closure owns `inner`.
    let result: Result<(), _> = unsafe {
        guard::try_result(enter_ok, move || {
            let _inner = inner;
            panic!("closure panic")
        })
    };
    let kind = result.err().map(|e| e.kind().clone());
    assert!(
        matches!(&kind, Some(sift_host::SiftErrorKind::Panic { msg }) if msg.contains("closure panic")),
        "{kind:?}"
    );
    assert_eq!(std::rc::Rc::strong_count(&held), 1);
}

#[test]
fn a_host_error_is_kept_apart_from_a_panic() {
    let expected = sift_host::SiftError::arena_full(7, 2);
    // SAFETY: as above.
    let (plain, panicking) = unsafe {
        (
            guard::try_result(enter_failing, || 1u8),
            guard::try_result(enter_failing, || -> u8 { panic!("hidden by the host error") }),
        )
    };
    for result in [plain, panicking] {
        assert_eq!(result.err().as_ref().map(sift_host::SiftError::kind), Some(expected.kind()));
    }
}

struct FailsInDrop;

impl Drop for FailsInDrop {
    fn drop(&mut self) {
        // SAFETY: as above.
        assert!(unsafe { guard::try_result(enter_failing_in_drop, || ()) }.is_err());
    }
}

#[test]
fn an_error_is_read_before_the_value_of_the_frame_is_dropped() {
    let expected = sift_host::SiftError::arena_full(7, 2);
    // SAFETY: as above.
    let result = unsafe { guard::try_result(enter_failing, || FailsInDrop) };
    assert_eq!(result.err().as_ref().map(sift_host::SiftError::kind), Some(expected.kind()));
}

#[test]
fn a_try_frame_that_skips_its_closure_is_an_error() {
    // SAFETY: the trampoline is never called.
    assert!(unsafe { guard::try_result(enter_without_call, || ()) }.is_err());
    assert!(guard::require_cb::<fn()>(None, "callback").is_err());
}

#[test]
fn pg_errors_preserve_arena_arguments() {
    let mut buf = SiftErrBuf::zero();
    buf.set_args(u32::MAX, 9);
    let status = SiftStatus::ErrArenaFull;
    let expected = pg::err_from_buf(status, &buf);
    for result in [
        pg::error::check_status(status, &buf),
        pg::pg_try(|out| {
            *out = buf;
            status
        }),
    ] {
        assert_eq!(result.err().as_ref().map(sift_host::SiftError::kind), Some(expected.kind()));
    }
}

#[test]
fn boxed_arrays_transfer_unsized_ownership() {
    let mut count = 0;
    let values: Box<[usize]> = guard::boxed_array::<_, 4>(|| {
        count += 1;
        count
    });
    let raw = Box::into_raw(values);
    // SAFETY: the fat pointer retains its length and is reclaimed exactly once.
    let recovered = unsafe { guard::take_raw_box(raw) };
    assert_eq!(recovered.as_deref(), Some(&[1, 2, 3, 4][..]));
    let empty = guard::boxed_array::<_, 0>(|| {
        count += 1;
        count
    });
    assert!(empty.is_empty());
    assert_eq!(count, 4);
}

#[test]
fn dictionary_borrows_only_the_selected_bytes() {
    let offsets = [0, 2, 2, 3];
    let dict = SiftGranuleDict { n: 3, off: offsets.as_ptr(), bytes: b"abc".as_ptr().cast(), part: false, gcx_gen: 0 };
    // SAFETY: each code has a pair of offsets into the live byte array.
    unsafe {
        assert_eq!(dict.value(0), b"ab");
        assert_eq!(dict.value(1), b"");
        assert_eq!(dict.value(2), b"c");
    }
}

#[test]
fn empty_snapshot_reads_unaligned_metadata_without_a_segment_tail() {
    let mut snap = CSiftDirSnapshot {
        meta: [0; 704],
        version: 0,
        nsegs: -1,
        partial: false,
        _pad0: [0; 7],
        chain: null_mut(),
        nchain: 0,
        _pad1: 0,
    };
    let bytes = [1, 2, 3, 4, 5, 6, 7, 8];
    snap.meta[1..9].copy_from_slice(&bytes);
    assert_eq!(snap.meta_u64(1), u64::from_ne_bytes(bytes));
    assert_eq!(snap.meta_u32(1), u32::from_ne_bytes([1, 2, 3, 4]));
    assert_eq!(snap.total_bytes(), size_of::<CSiftDirSnapshot>());
    // SAFETY: a negative count is clamped to zero, so no tail is accessed.
    unsafe {
        assert!(snap.segs_slice().is_empty());
        assert_eq!(snap.segs_mut_ptr().cast_const(), snap.segs_ptr());
    }
}

#[test]
fn float_widening_preserves_signed_zeros_and_nan_payloads() {
    for bits in [0, 1, 0x80000000, 0x7f800000, 0xff800000, 0x7fc01234, 0xff800001] {
        assert_eq!(pg::float4::narrow(pg::float4::wide(f32::from_bits(bits))).to_bits(), bits);
    }
    assert!(pg::float4::narrow(f64::from_bits(0x7ff0000000000001)).is_nan());
}

#[test]
fn lazy_and_direct_backend_cells_reuse_the_same_storage() {
    macro_rules! check {
        ($scalar:expr, $items:expr) => {{
            let scalar = $scalar;
            assert_eq!(scalar.with(Cell::get), 1);
            scalar.set(2);
            assert_eq!(scalar.replace(3), 2);
            assert_eq!(scalar.take(), 3);
            assert_eq!(scalar.get(), 0);
            assert_eq!(scalar.try_with(Cell::get), Ok(0));
            let items = $items;
            items.set(vec![1]);
            items.with_borrow_mut(|v| v.push(2));
            assert_eq!(items.with_borrow(Vec::len), 2);
            assert_eq!(items.replace(vec![3]), [1, 2]);
            assert_eq!(items.take(), [3]);
            assert_eq!(items.try_with(|v| v.borrow().len()), Ok(0));
        }};
    }
    check!(PgBackendCell::new(Cell::new(1)), PgBackendCell::new(RefCell::new(Vec::new())));
    check!(PgBackendLazy::new(|| Cell::new(1)), PgBackendLazy::new(|| RefCell::new(Vec::new())));
}

#[test]
fn cpu_registration_keeps_callback_provenance_across_rebinds() {
    use core::sync::atomic::{AtomicUsize, Ordering};
    use sift_pg_base::{abi::engine::CSiftCpu, cpu, cstr};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn record(_: *const CSiftCpu) {
        CALLS.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: record has static lifetime and the returned name is a C literal.
    unsafe {
        cpu::sift_cpu_register(record);
        assert_eq!(cstr::cstr_bytes(cpu::sift_simd_level_name(-1)), b"scalar");
    }
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);
    cpu::run_rebinds();
    assert_eq!(CALLS.load(Ordering::Relaxed), 2);
    let [scalar, avx2, avx512, neon] = &[0, 1, 2, 3];
    for level in 0..=3 {
        let table = guard::select_simd_table(level, 1, 2, 3, scalar, avx2, avx512, neon);
        let expected = match level {
            1 if cfg!(all(target_arch = "x86_64", not(feature = "simd-none"))) => avx2,
            2 if cfg!(all(target_arch = "x86_64", not(feature = "simd-none"))) => avx512,
            3 if cfg!(all(target_arch = "aarch64", not(feature = "simd-none"))) => neon,
            _ => scalar,
        };
        assert!(core::ptr::eq(table, expected));
    }
}

#[test]
#[cfg(not(feature = "host-pg"))]
fn a_pool_worker_cannot_use_backend_state() {
    use sift_pg_base::backend_cell::{PgBackendRaw, mark_pool_worker};
    static RAW: PgBackendRaw<i32> = PgBackendRaw::new(1);
    sift_pg_base::pg_backend_local! {
        static STATE: Cell<i32> = const { Cell::new(1) };
        static LAZY: RefCell<Vec<i32>> = RefCell::new(vec![1]);
    }
    std::thread::spawn(|| assert_eq!((STATE.get(), LAZY.with_borrow(Vec::len)), (1, 1))).join().unwrap();
    let uses: [(&str, fn()); 3] = [
        ("STATE", || STATE.set(2)),
        ("LAZY", || LAZY.with_borrow(|_| ())),
        ("i32", || {
            std::hint::black_box(RAW.as_ptr());
        }),
    ];
    for (name, use_state) in uses {
        let worker = std::thread::spawn(move || {
            mark_pool_worker();
            use_state();
        });
        let panic = worker.join().unwrap_err();
        assert!(panic.downcast_ref::<String>().is_some_and(|text| text.contains(&format!("used {name},"))));
    }
}
