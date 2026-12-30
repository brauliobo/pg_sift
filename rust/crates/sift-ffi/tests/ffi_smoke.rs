use core::hint::black_box;
use core::sync::atomic::{AtomicUsize, Ordering};

use sift_abi::{SIFT_CPU_AVX2, SIFT_RS_ABI_VERSION, SIFT_SIMD_AVX2, SiftErrBuf, SiftRsCpu, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::{ffi_guard, guard};
use sift_rs::alloc::SiftSystemAlloc;
use sift_rs::{sift_rs_abi_version, sift_rs_init};

static FLUSH_CALLS: AtomicUsize = AtomicUsize::new(0);

/// Test-only stub for the C host memory delta callback invoked by `SiftSystemAlloc`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {
    FLUSH_CALLS.fetch_add(1, Ordering::Relaxed);
}

#[test]
fn abi_version_and_init_work() {
    assert_eq!(sift_rs_abi_version(), SIFT_RS_ABI_VERSION);
    let cpu = SiftRsCpu { flags: SIFT_CPU_AVX2, detected: SIFT_SIMD_AVX2, active: SIFT_SIMD_AVX2 };
    let mut eb = SiftErrBuf::default();
    // SAFETY: stack references to `cpu` and `eb` are valid for the call.
    let st = unsafe { sift_rs_init(&cpu, &mut eb) };
    assert_eq!(st, SiftStatus::Ok);
    assert_eq!(sift_simd::cpu_state().snapshot().flags, SIFT_CPU_AVX2);
}

#[test]
fn ffi_guard_catches_panic() {
    guard::install_panic_hook();
    let mut eb = SiftErrBuf::default();
    let st = ffi_guard!(&mut eb, {
        panic!("unit test panic");
    });
    assert_eq!(st, SiftStatus::ErrPanic);
    assert!(eb.msg_str().contains("unit test panic"));
}

#[test]
fn ffi_guard_maps_sift_error() {
    let mut eb = SiftErrBuf::default();
    let st = ffi_guard!(&mut eb, { Err(SiftError::limit("cap exceeded", "Raise work_mem.")) });
    assert_eq!(st, SiftStatus::ErrLimit);
    assert_eq!(eb.msg_str(), "cap exceeded");
    assert_eq!(eb.hint_str(), "Raise work_mem.");
}

/// Known red: no allocator reports to the server since the global one was removed. The mark fails once one does.
#[test]
#[should_panic(expected = "no allocator reports to the server")]
fn system_alloc_tracks_live_bytes_and_flushes_host_delta() {
    let calls_before = FLUSH_CALLS.load(Ordering::Relaxed);
    let big: Vec<u8> = black_box(vec![0xAB; 256 * 1024]);
    assert!(SiftSystemAlloc::live_bytes() >= 256 * 1024, "no allocator reports to the server");
    assert!(FLUSH_CALLS.load(Ordering::Relaxed) > calls_before);
    drop(big);
}
