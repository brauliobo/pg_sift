#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;
use sift_pg_base::guard::ErrorText;

use sift_abi::{SIFT_CPU_AVX2, SIFT_RS_ABI_VERSION, SIFT_SIMD_AVX2, SiftErrBuf, SiftRsCpu, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::{ffi_guard, guard};
use sift_rs::{sift_rs_abi_version, sift_rs_init};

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
