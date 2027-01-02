#![cfg(all(feature = "host-pg", feature = "testing"))]
//! BM25 posting codec property & corrupted-blob fuzz tests (replaces `tools/codec/{test,fuzz}.c`).
//! Env: `SIFT_CODEC_ITERS`, `SIFT_CODEC_SEED`, `SIFT_CODEC_BLOBS`, `SIFT_CODEC_ONLY`.

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use sift_pg_bm25::bitmap_api::sift_init;
use sift_pg_bm25::harness::{sift_codec_properties, sift_codec_sample};

mod unreachable_pg_stubs {
    use core::ffi::{c_char, c_int, c_void};
    #[unsafe(no_mangle)]
    static MyProcPid: c_int = 0;
    #[unsafe(no_mangle)]
    static work_mem: c_int = 4096;
    #[unsafe(no_mangle)]
    static sift_max_expansions: c_int = 0;
    #[unsafe(no_mangle)]
    static sift_test_count_gate: bool = false;
    #[unsafe(no_mangle)]
    static mut sift_backend_visits: [u64; 4096] = [0; 4096];
    #[unsafe(no_mangle)]
    extern "C" fn sift_host_interrupt_pending() -> bool {
        false
    }
    #[unsafe(no_mangle)]
    extern "C" fn sift_host_check_interrupts(_err: *mut c_void) -> c_int {
        0
    }
    #[unsafe(no_mangle)]
    extern "C" fn sift_host_limit_get(_name: *const c_char, def: i64) -> i64 {
        def
    }
    #[unsafe(no_mangle)]
    extern "C" fn sift_crt_pg_phase_count() -> u64 {
        0
    }
    #[unsafe(no_mangle)]
    extern "C" fn sift_crt_pg_phases() -> *const c_void {
        core::ptr::null()
    }
    #[unsafe(no_mangle)]
    extern "C" fn sift_crt_pg_resource_count() -> u64 {
        0
    }
    #[unsafe(no_mangle)]
    extern "C" fn sift_crt_pg_resources() -> *const c_void {
        core::ptr::null()
    }
    #[unsafe(no_mangle)]
    extern "C" fn sift_guard(_fn: *mut c_void, _arg: *mut c_void, _err: *mut c_void) -> c_int {
        std::process::abort()
    }
    #[unsafe(no_mangle)]
    extern "C" fn sift_pg_raise_status(_st: c_int, _err: *const c_void) -> ! {
        std::process::abort()
    }
    #[unsafe(no_mangle)]
    extern "C" fn sift_pg_try_call(_fn: *mut c_void, _arg: *mut c_void, _err: *mut c_void) -> c_int {
        std::process::abort()
    }
    #[unsafe(no_mangle)]
    extern "C" fn sift_test_wait_inval(_key: c_int) {
        std::process::abort()
    }
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

fn sync_cpu() {
    let cpu = sift_simd::rebind_mode(sift_simd::SimdMode::Auto);
    sift_pg_base::cpu::sift_cpu.flags.store(cpu.flags, core::sync::atomic::Ordering::Relaxed);
    sift_pg_base::cpu::sift_cpu.detected.store(cpu.detected as i32, core::sync::atomic::Ordering::Relaxed);
    sift_pg_base::cpu::sift_cpu.active.store(cpu.active as i32, core::sync::atomic::Ordering::Release);
}

#[test]
fn codec_test() {
    sync_cpu();
    let iters = env_u64("SIFT_CODEC_ITERS", 50).min(u32::MAX as u64) as u32;
    sift_codec_properties(iters);
}

#[test]
fn codec_fuzz() {
    sync_cpu();
    let seed = env_u64("SIFT_CODEC_SEED", 1);
    let iters = env_u64("SIFT_CODEC_BLOBS", 200);
    let only = std::env::var("SIFT_CODEC_ONLY").ok().and_then(|s| s.parse::<u64>().ok());
    sift_init();
    let mut first_tf = 0u8;
    let (mut accepted, mut rejected) = (0u64, 0u64);
    let range = only.map_or(0..iters, |i| i..i.saturating_add(1));
    for it in range {
        if sift_codec_sample(seed, it, &mut first_tf) {
            accepted += 1;
        } else {
            rejected += 1;
        }
    }
    println!("fuzz: seed {seed}, {accepted} accepted, {rejected} rejected, 0 failures");
}
