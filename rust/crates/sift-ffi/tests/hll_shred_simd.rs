#![allow(clippy::unwrap_used, clippy::expect_used)]

use core::ffi::{CStr, c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf, SiftStatus};
use sift_pg_bm25::bm25_kern::{SiftBm25, sift_kernels_avx2, sift_kernels_avx2_nopdep};
use sift_pg_core::codec_policy::{
    SiftCcPolicy, sift_cc_policy_default, sift_cc_policy_for_column, sift_cc_policy_name,
    sift_cc_policy_parse, sift_cc_policy_validate_list,
};
use sift_pg_core::shred_dec::{
    SiftShredDec, sift_shred_dec_float, sift_shred_dec_integral, sift_shred_dec_parse,
};
use sift_pg_core::sys::hll::{
    SiftHll, sift_hll_add, sift_hll_check, sift_hll_encode_buf, sift_hll_estimate,
    sift_hll_hash_bytes, sift_hll_hash_i32, sift_hll_hash_i64, sift_hll_init, sift_hll_merge,
    sift_hll_merge_blob, sift_hll_simd_init,
};
use sift_pg_runtime::simd::agg_kern::{
    SiftI128, sift_aggkern_avx2, sift_aggkern_avx512, sift_aggkern_avx512_conflict,
};
use sift_pg_runtime::simd::cfilt_kern::sift_cf_range_w8_avx2;
use sift_pg_runtime::simd::codec_kern::{sift_cc_kernels_avx2, sift_cc_kernels_avx512};
use sift_pg_runtime::simd::col_kern::sift_col_kernels_avx2;
use sift_pg_runtime::simd::shred_kern::sift_shred_kernels_avx2;
use sift_rs::sift_rs_init;

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}

/// # Safety
/// Test-only C-ABI allocator stub matching `sift_host_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_alloc(
    _cx: *mut HostMemCtx,
    _tracker: *mut HostMemTracker,
    bytes: usize,
    align: usize,
    zero: bool,
    _err: *mut SiftErrBuf,
) -> *mut c_void {
    let a = align.max(16);
    let total = bytes.saturating_add(a);
    let layout = Layout::from_size_align(total, a).unwrap();
    // SAFETY: `total >= a >= 16`.
    let raw = unsafe {
        if zero {
            alloc_zeroed(layout)
        } else {
            alloc(layout)
        }
    };
    if raw.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: leading `a >= 16` bytes store `(total, a)`.
    unsafe {
        let user = raw.add(a);
        ptr::write(user.sub(16).cast::<usize>(), total);
        ptr::write(user.sub(8).cast::<usize>(), a);
        user.cast()
    }
}

/// # Safety
/// Test-only C-ABI deallocator stub matching `sift_host_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(ptr_arg: *mut c_void) {
    if ptr_arg.is_null() {
        return;
    }
    // SAFETY: pointer originated from `sift_host_alloc` above.
    unsafe {
        let user = ptr_arg.cast::<u8>();
        let total = ptr::read(user.sub(16).cast::<usize>());
        let a = ptr::read(user.sub(8).cast::<usize>());
        let raw = user.sub(a);
        dealloc(raw, Layout::from_size_align(total, a).unwrap());
    }
}

/// # Safety
/// Test-only well-distributed byte hash stub matching `sift_host_hash_bytes_ext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_hash_bytes_ext(data: *const u8, len: usize, seed: u64) -> u64 {
    let mut h = seed ^ 0xcbf2_9ce4_8422_2325u64;
    if !data.is_null() && len > 0 {
        // SAFETY: caller guarantees `data[..len]`.
        let slice = unsafe { core::slice::from_raw_parts(data, len) };
        for &b in slice {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_hash_u32_ext(k: u32, seed: u64) -> u64 {
    let b = k.to_le_bytes();
    // SAFETY: stack buffer `b` is valid for 4 bytes.
    unsafe { sift_host_hash_bytes_ext(b.as_ptr(), 4, seed) }
}

fn init_cpu() {
    let cpu = sift_simd::detect_cpu();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: valid stack references.
    let st = unsafe { sift_rs_init(&cpu, &mut eb) };
    assert_eq!(st, SiftStatus::Ok);
    sift_hll_simd_init();
}

#[test]
fn hll_ffi_sparse_dense_merge_and_encode() {
    init_cpu();
    let mut a = MaybeUninit::<SiftHll>::uninit();
    let mut b = MaybeUninit::<SiftHll>::uninit();
    // SAFETY: valid uninit stack storage.
    unsafe {
        sift_hll_init(a.as_mut_ptr(), ptr::null_mut());
        sift_hll_init(b.as_mut_ptr(), ptr::null_mut());
        let a = a.assume_init_mut();
        let b = b.assume_init_mut();

        assert_eq!(sift_hll_estimate(a), 0);
        for i in 0..5000i32 {
            sift_hll_add(a, sift_hll_hash_i32(i));
        }
        for i in 2500..12000i64 {
            sift_hll_add(b, sift_hll_hash_i64(i));
        }
        let s = b"hello-hll";
        sift_hll_add(a, sift_hll_hash_bytes(s.as_ptr().cast(), s.len() as i32));

        let mut blob = vec![0u8; 8 + 16384 * 6 / 8];
        let blen = sift_hll_encode_buf(b, blob.as_mut_ptr(), blob.len() as u32);
        assert!(blen > 8);
        assert!(sift_hll_check(blob.as_ptr(), blen));

        let mut merged1 = MaybeUninit::<SiftHll>::uninit();
        let mut merged2 = MaybeUninit::<SiftHll>::uninit();
        sift_hll_init(merged1.as_mut_ptr(), ptr::null_mut());
        sift_hll_init(merged2.as_mut_ptr(), ptr::null_mut());
        let m1 = merged1.assume_init_mut();
        let m2 = merged2.assume_init_mut();
        sift_hll_merge(m1, a);
        sift_hll_merge(m1, b);
        sift_hll_merge(m2, a);
        sift_hll_merge_blob(m2, blob.as_ptr());
        let est1 = sift_hll_estimate(m1);
        let est2 = sift_hll_estimate(m2);
        assert_eq!(est1, est2);
        assert!((11_000..=13_000).contains(&est1));

        for h in [a, b, m1, m2] {
            sift_host_free(h.e.cast());
            sift_host_free(h.r.cast());
        }
    }
}

#[test]
fn policy_and_shred_dec_ffi_roundtrip() {
    let mut pol = MaybeUninit::<SiftCcPolicy>::uninit();
    // SAFETY: valid C strings and writable policy struct.
    unsafe {
        sift_cc_policy_default(pol.as_mut_ptr());
        let err = sift_cc_policy_parse(c"delta+rle+zstd:5".as_ptr(), pol.as_mut_ptr());
        assert!(err.is_null());
        let p = pol.assume_init();
        let name_ptr = sift_cc_policy_name(&p);
        assert!(!name_ptr.is_null());
        assert_eq!(
            CStr::from_ptr(name_ptr).to_str().unwrap(),
            "delta+rle+zstd:5"
        );
        sift_host_free(name_ptr.cast());

        assert!(sift_cc_policy_validate_list(c"auto; price=alp+lz4:3".as_ptr()).is_null());
        let mut col_pol = MaybeUninit::<SiftCcPolicy>::uninit();
        assert!(
            sift_cc_policy_for_column(
                c"auto; price=alp+lz4:3".as_ptr(),
                c"price".as_ptr(),
                col_pol.as_mut_ptr(),
            )
            .is_null()
        );
        let cp = col_pol.assume_init();
        assert_eq!(cp.level, 3);

        let txt = b"-42.5";
        let mut dec = MaybeUninit::<SiftShredDec>::uninit();
        assert!(sift_shred_dec_parse(
            txt.as_ptr().cast::<c_char>(),
            txt.len() as i32,
            dec.as_mut_ptr(),
        ));
        let d = dec.assume_init();
        let mut mag = 0u64;
        assert!(!sift_shred_dec_integral(&d, &mut mag));
        let mut fv = 0.0f64;
        assert!(sift_shred_dec_float(
            &d,
            txt.as_ptr().cast(),
            txt.len() as i32,
            false,
            &mut fv
        ));
        assert_eq!(fv, -42.5);
    }
}

#[test]
fn simd_ffi_kernel_tables_parity() {
    init_cpu();
    if !sift_simd::cpu_state().use_avx2() {
        return;
    }
    // SAFETY: CPU supports AVX2; all stack arrays are properly sized and aligned.
    unsafe {
        let bm = SiftBm25 {
            k1: 1.2,
            b: 0.75,
            avgdl: 100.0,
            c0: 0.3,
            c1: 0.009,
        };
        let mut ub = [0.0f32; 16];
        let bounds = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        (sift_kernels_avx2.ub_accum)(ub.as_mut_ptr(), bounds.as_ptr(), 2.0, 16);
        assert_eq!(ub[0], 2.0);
        assert_eq!(ub[15], 32.0);
        let _ = (bm, sift_kernels_avx2_nopdep);

        let vals = [10u32, 20, 30, 40, 50, 60, 70, 80];
        assert_eq!((sift_cc_kernels_avx2.max32)(vals.as_ptr(), 8), 80);
        let _ = sift_cc_kernels_avx512;

        let states = [0u8, 1, 2, 3, 2, 2, 1, 0];
        let mut counts = [0u32; 4];
        (sift_shred_kernels_avx2.state_counts)(states.as_ptr(), 8, counts.as_mut_ptr());
        assert_eq!(counts, [2, 2, 3, 1]);

        let bytes = [5u8; 64];
        let mut out_w = [0u64; 1];
        sift_cf_range_w8_avx2(bytes.as_ptr(), 64, 3, 4, out_w.as_mut_ptr());
        assert_eq!(out_w[0], u64::MAX);

        let a = [0xFFFFu64; 4];
        let b = [0x0F0Fu64; 4];
        assert_eq!(
            (sift_col_kernels_avx2.bits_and_count)(a.as_ptr(), b.as_ptr(), 4),
            32
        );

        let xs = [1i64, 2, 3, 4, 5, 6, 7, 8];
        let sum =
            (sift_aggkern_avx2.sum_i64_to_i128)(xs.as_ptr(), ptr::null(), 8, SiftI128::default());
        assert_eq!(sum, SiftI128 { lo: 36, hi: 0 });
        assert_ne!(
            sift_aggkern_avx512.count_gid as usize,
            sift_aggkern_avx512_conflict.count_gid as usize
        );
    }
}
