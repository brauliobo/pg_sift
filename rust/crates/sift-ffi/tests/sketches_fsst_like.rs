#![allow(clippy::unwrap_used, clippy::expect_used)]

use core::ffi::{c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_pg_base::guard::opt_slice;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{
    HostMemCtx, HostMemTracker, SIFT_SIMD_AVX2, SIFT_SIMD_AVX512, SIFT_SIMD_SCALAR, SiftErrBuf,
    SiftRsCpu, SiftStatus,
};
use sift_pg_core::bm25::simd::SiftGrp;
use sift_pg_core::bm25::simd::SiftKernels;
use sift_pg_core::bm25::simd::sift_kern_avx2;
use sift_pg_core::bm25::simd::sift_kern_avx512;
use sift_pg_core::bm25::simd::sift_kern_neon;
use sift_pg_core::codec::{
    SiftFsst, sift_fsst_decode, sift_fsst_decode_strs, sift_fsst_encode,
    sift_fsst_encode_safe_prefix, sift_fsst_encode_table, sift_fsst_read_table, sift_fsst_train,
};
use sift_pg_core::kll::{
    SiftKll, SiftKllSecIn, SiftKllSpecCol, sift_kll_add, sift_kll_dirty_ok, sift_kll_free,
    sift_kll_init, sift_kll_init_seeded, sift_kll_merge, sift_kll_merge_wire, sift_kll_size,
    sift_kll_weight,
};
use sift_pg_core::kll_wire::{
    sift_kll_check, sift_kll_decode, sift_kll_encode, sift_kll_quantiles, sift_kll_sec_build,
    sift_kll_sec_check, sift_kll_sec_find, sift_kll_spec_col_is, sift_kll_spec_parse,
    sift_kll_wire_size,
};
use sift_pg_core::shred::{
    SiftLikeNeedle, SiftLikeShape, SiftLikeVerdict, sift_like_dict, sift_like_find,
    sift_like_find_scalar, sift_like_find_twoway, sift_like_fold_ascii, sift_like_has_high,
    sift_like_needle_borrow, sift_like_parse, sift_like_shape_holds, sift_like_simd_init,
    sift_like_test,
};
use sift_pg_core::sketches::{
    sift_bits_scatter_valid, sift_sbbf_blocks_for, sift_sbbf_fpr, sift_sbbf_hash_bytes,
    sift_sbbf_hash_i64, sift_sbbf_init, sift_sbbf_insert, sift_sbbf_insert_atomic,
    sift_sbbf_insert_scalar, sift_sbbf_nblocks, sift_sbbf_ops_for, sift_sbbf_probe,
    sift_sbbf_probe_all, sift_sbbf_probe_any, sift_sbbf_probe_batch_at, sift_sbbf_probe_scalar,
};
use sift_pg_runtime::sift_rs_cpu_rebind;
use sift_rs::sift_rs_init;

// Minimal C-host allocator stubs for testing KLL FFI without PostgreSQL/SQLite.
// Stores `(size, align)` in a 16-byte header right before the returned pointer.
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
    // SAFETY: `total >= a >= 16`, layout is valid.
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
    // SAFETY: header fits inside the leading `a >= 16` bytes.
    unsafe {
        let user = raw.add(a);
        ptr::write(user.sub(16).cast::<usize>(), total);
        ptr::write(user.sub(8).cast::<usize>(), a);
        user.cast()
    }
}

/// # Safety
/// Test-only C-ABI deallocator stub for pointers returned by `sift_host_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(ptr_arg: *mut c_void) {
    if ptr_arg.is_null() {
        return;
    }
    // SAFETY: `ptr_arg` was returned by `sift_host_alloc` above.
    unsafe {
        let user = ptr_arg.cast::<u8>();
        let total = ptr::read(user.sub(16).cast::<usize>());
        let a = ptr::read(user.sub(8).cast::<usize>());
        let raw = user.sub(a);
        let layout = Layout::from_size_align(total, a).unwrap();
        dealloc(raw, layout);
    }
}

fn init_cpu_auto() -> SiftRsCpu {
    let cpu = sift_simd::detect_cpu();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: valid stack `cpu` and `eb`.
    let st = unsafe { sift_rs_init(&cpu, &mut eb) };
    assert_eq!(st, SiftStatus::Ok);
    sift_sbbf_init();
    sift_like_simd_init();
    cpu
}

#[test]
fn bitscatter_ffi_parity_scalar_and_auto() {
    let cpu = init_cpu_auto();
    let valid = [0xAA55_F00F_1234_5678u64, u64::MAX, 0x0F0F_00FF_0000_FFFF];
    let dense = [
        0xDEAD_BEEF_CAFE_BABEu64,
        0x0123_4567_89AB_CDEF,
        0x55AA_55AA_FFFF_0000,
        0,
    ];
    for &nrows in &[0u32, 1, 7, 64, 65, 128, 177, 192] {
        let mut row_auto = [0xFFFF_FFFF_FFFF_FFFFu64; 3];
        let mut row_scalar = [0xFFFF_FFFF_FFFF_FFFFu64; 3];
        // SAFETY: buffers hold 3 words >= ceil(192 / 64).
        unsafe {
            sift_rs_cpu_rebind(&cpu);
            sift_bits_scatter_valid(row_auto.as_mut_ptr(), dense.as_ptr(), valid.as_ptr(), nrows);
            let sc = SiftRsCpu {
                flags: 0,
                detected: SIFT_SIMD_SCALAR,
                active: SIFT_SIMD_SCALAR,
            };
            sift_rs_cpu_rebind(&sc);
            sift_bits_scatter_valid(
                row_scalar.as_mut_ptr(),
                dense.as_ptr(),
                valid.as_ptr(),
                nrows,
            );
            sift_rs_cpu_rebind(&cpu);
        }
        assert_eq!(row_auto, row_scalar, "nrows={nrows}");
    }
}

#[test]
fn sbbf_ffi_parity_across_levels() {
    let cpu = init_cpu_auto();
    let nb = sift_sbbf_blocks_for(256, 10);
    assert_eq!(nb, sift_sbbf_nblocks(256, 10));
    assert!(sift_sbbf_fpr(256, nb) > 0.0 && sift_sbbf_fpr(256, nb) < 0.05);

    let mut blocks = vec![0u8; (nb as usize) * 32];
    let mut blocks_atomic = vec![0u32; (nb as usize) * 8];
    let mut hashes = Vec::new();
    for i in 0..128i64 {
        // SAFETY: pure integer hash.
        let h = unsafe { sift_sbbf_hash_i64(i * 17 - 3) };
        hashes.push(h);
        // SAFETY: `blocks` and `blocks_atomic` hold `nb` 32-byte blocks.
        unsafe {
            sift_sbbf_insert(blocks.as_mut_ptr().cast(), nb, h);
            sift_sbbf_insert_atomic(blocks_atomic.as_mut_ptr().cast(), nb, h);
        }
    }
    let key = b"hospitality-analytics";
    // SAFETY: valid byte slice.
    let hb = unsafe { sift_sbbf_hash_bytes(key.as_ptr().cast(), key.len() as u32) };
    // SAFETY: valid block buffers.
    unsafe {
        sift_sbbf_insert_scalar(blocks.as_mut_ptr().cast(), nb, hb);
        sift_sbbf_insert_atomic(blocks_atomic.as_mut_ptr().cast(), nb, hb);
    }
    hashes.push(hb);

    let atomic_bytes: Vec<u8> = blocks_atomic.iter().flat_map(|w| w.to_le_bytes()).collect();
    assert_eq!(blocks, atomic_bytes);

    for level in [SIFT_SIMD_SCALAR, SIFT_SIMD_AVX2, SIFT_SIMD_AVX512] {
        let ops = sift_sbbf_ops_for(level);
        let mut mask = [u64::MAX; 3];
        // SAFETY: valid ops, blocks, hashes, and mask.
        unsafe {
            assert!(sift_sbbf_probe_scalar(blocks.as_ptr().cast(), nb, hb));
            assert!(sift_sbbf_probe(blocks.as_ptr().cast(), nb, hb));
            assert!(sift_sbbf_probe_any(
                blocks.as_ptr().cast(),
                nb,
                hashes.as_ptr(),
                hashes.len() as u32
            ));
            assert!(sift_sbbf_probe_all(
                blocks.as_ptr().cast(),
                nb,
                hashes.as_ptr(),
                hashes.len() as u32
            ));
            let left = sift_sbbf_probe_batch_at(
                ops,
                blocks.as_ptr().cast(),
                nb,
                hashes.as_ptr(),
                mask.as_mut_ptr(),
                hashes.len() as u16,
            );
            assert_eq!(usize::from(left), hashes.len());
        }
    }
    let _ = cpu;
}

#[test]
fn kll_ffi_roundtrip_merge_section_and_spec() {
    let mut a = MaybeUninit::<SiftKll>::uninit();
    let mut b = MaybeUninit::<SiftKll>::uninit();
    // SAFETY: exercises KLL init, add, merge, quantiles, wire encode/decode, sec build/find, spec parse.
    unsafe {
        assert!(sift_kll_init(a.as_mut_ptr(), 200, ptr::null_mut()));
        assert!(sift_kll_init_seeded(
            b.as_mut_ptr(),
            200,
            42,
            ptr::null_mut()
        ));
        let a_ptr = a.as_mut_ptr();
        let b_ptr = b.as_mut_ptr();

        assert!(!sift_kll_add(a_ptr, f64::NAN));
        for i in 1..=500 {
            assert!(sift_kll_add(a_ptr, f64::from(i)));
            assert!(sift_kll_add(b_ptr, f64::from(i + 500)));
        }
        assert_eq!(sift_kll_weight(a_ptr), 500);
        assert!(sift_kll_size(a_ptr) > 0);
        assert!(sift_kll_dirty_ok(1000, 10, 10_000));
        assert!(!sift_kll_dirty_ok(1000, 11, 10_000));

        let wlen = sift_kll_wire_size(b_ptr);
        let mut wire = vec![0u8; wlen as usize];
        assert_eq!(sift_kll_encode(b_ptr, wire.as_mut_ptr(), wlen), wlen);
        assert!(sift_kll_check(wire.as_ptr(), wlen));

        let mut decoded = MaybeUninit::<SiftKll>::uninit();
        assert!(sift_kll_decode(
            decoded.as_mut_ptr(),
            wire.as_ptr(),
            wlen,
            ptr::null_mut()
        ));
        assert_eq!(sift_kll_weight(decoded.as_ptr()), 500);
        sift_kll_free(decoded.as_mut_ptr());

        assert!(sift_kll_merge_wire(a_ptr, wire.as_ptr(), wlen));
        assert_eq!(sift_kll_weight(a_ptr), 1000);

        let ps = [0.0, 0.5, 1.0];
        let mut q = [0.0; 3];
        assert!(sift_kll_quantiles(a_ptr, ps.as_ptr(), 3, q.as_mut_ptr()));
        assert_eq!(q[0], 1.0);
        assert!((q[1] - 500.0).abs() <= 25.0);
        assert_eq!(q[2], 1000.0);

        let sec_in = [SiftKllSecIn {
            col: 3,
            granule: u32::MAX,
            sketch: a_ptr,
        }];
        let mut sec_len = 0u32;
        let sec_ptr = sift_kll_sec_build(
            opt_slice(sec_in.as_ptr(), 1),
            1,
            ptr::null_mut(),
            &mut sec_len,
        );
        assert!(!sec_ptr.is_null() && sec_len > 0);
        assert!(sift_kll_sec_check(sec_ptr, sec_len));
        let (mut found_blob, mut found_len, mut found_n) = (ptr::null(), 0u32, 0u64);
        assert!(sift_kll_sec_find(
            sec_ptr,
            sec_len,
            3,
            u32::MAX,
            &mut found_blob,
            &mut found_len,
            &mut found_n
        ));
        assert_eq!(found_n, 1000);
        assert!(sift_kll_check(found_blob, found_len));
        sift_host_free(sec_ptr.cast());

        let mut merged = MaybeUninit::<SiftKll>::uninit();
        assert!(sift_kll_init(merged.as_mut_ptr(), 100, ptr::null_mut()));
        sift_kll_merge(merged.as_mut_ptr(), a_ptr);
        assert_eq!(sift_kll_weight(merged.as_ptr()), 1000);
        sift_kll_free(merged.as_mut_ptr());
        sift_kll_free(a_ptr);
        sift_kll_free(b_ptr);

        let opt = c"hll(tenant); kll(price, \"a\"\"b\"(k=128))";
        let mut cols = [SiftKllSpecCol {
            name: ptr::null(),
            len: 0,
            k: 0,
            kll: false,
            quoted: false,
        }; 8];
        let mut n = 0u32;
        assert!(sift_kll_spec_parse(opt.as_ptr(), cols.as_mut_ptr(), 8, &mut n).is_null());
        assert_eq!(n, 3);
        assert!(sift_kll_spec_col_is(&cols[2], c"a\"b".as_ptr()));
        assert_eq!(cols[2].k, 128);
    }
}

#[test]
fn kll_spec_parse_enforce_cap_parity() {
    let kll_names: Vec<String> = (0..257).map(|i| format!("c{i}")).collect();
    let kll_spec = std::ffi::CString::new(format!("kll({})", kll_names.join(", "))).unwrap();
    let empty_col = SiftKllSpecCol {
        name: ptr::null(),
        len: 0,
        k: 0,
        kll: false,
        quoted: false,
    };

    // SAFETY: valid CString and writable buffers/output counters.
    unsafe {
        // cols != NULL: enforce_cap == false -> parses all 257 kll cols without error.
        let mut cols = vec![empty_col; 512];
        let mut n = 0u32;
        assert!(sift_kll_spec_parse(kll_spec.as_ptr(), cols.as_mut_ptr(), 512, &mut n).is_null());
        assert_eq!(n, 257);
        assert!(sift_kll_spec_col_is(&cols[0], c"c0".as_ptr()));
        assert!(sift_kll_spec_col_is(&cols[256], c"c256".as_ptr()));

        // cols != NULL with smaller cap writes up to cap entries and still reports total n.
        let mut small = [empty_col; 4];
        let mut n_small = 0u32;
        assert!(
            sift_kll_spec_parse(kll_spec.as_ptr(), small.as_mut_ptr(), 4, &mut n_small).is_null()
        );
        assert_eq!(n_small, 257);
        assert!(sift_kll_spec_col_is(&small[3], c"c3".as_ptr()));

        // cols == NULL: enforce_cap == true -> rejects >256 kll columns.
        let mut n_null = 0u32;
        let err = sift_kll_spec_parse(kll_spec.as_ptr(), ptr::null_mut(), 0, &mut n_null);
        assert!(!err.is_null());
        assert_eq!(
            core::ffi::CStr::from_ptr(err).to_str().unwrap(),
            "sketches names too many kll columns"
        );

        // 513 hll columns: cols != NULL returns NULL with *n == 513; cols == NULL returns error.
        let hll_names: Vec<String> = (0..513).map(|i| format!("h{i}")).collect();
        let hll_spec = std::ffi::CString::new(format!("hll({})", hll_names.join(", "))).unwrap();
        let mut n_hll = 0u32;
        assert!(
            sift_kll_spec_parse(hll_spec.as_ptr(), cols.as_mut_ptr(), 512, &mut n_hll).is_null()
        );
        assert_eq!(n_hll, 513);

        let err_total = sift_kll_spec_parse(hll_spec.as_ptr(), ptr::null_mut(), 0, &mut n_null);
        assert!(!err_total.is_null());
        assert_eq!(
            core::ffi::CStr::from_ptr(err_total).to_str().unwrap(),
            "sketches names too many columns"
        );
    }
}

#[test]
fn fsst_ffi_train_encode_table_and_decode_roundtrip() {
    let raw: Vec<String> = (0..128)
        .map(|i| {
            format!(
                "https://hotel.example.com/reviews/property-{:03}/room-{}",
                i % 17,
                i
            )
        })
        .collect();
    let ptrs: Vec<*const c_char> = raw.iter().map(|s| s.as_ptr().cast()).collect();
    let lens: Vec<u32> = raw.iter().map(|s| s.len() as u32).collect();

    let mut tbl = MaybeUninit::<SiftFsst>::zeroed();
    let mut tbl2 = MaybeUninit::<SiftFsst>::zeroed();
    let mut permille = 0u32;
    // SAFETY: valid pointers and sizes for FSST train/encode/table/decode.
    unsafe {
        sift_fsst_train(
            tbl.as_mut_ptr(),
            ptrs.as_ptr(),
            lens.as_ptr(),
            raw.len() as u32,
            &mut permille,
        );
        assert!(permille < 1000);
        let t = tbl.assume_init_ref();
        assert!(t.nsym > 0);

        let mut tbuf = [0u8; 2304];
        let tlen = sift_fsst_encode_table(t, tbuf.as_mut_ptr(), tbuf.len() as u32);
        assert!(tlen > 0 && tlen.is_multiple_of(8));
        assert_eq!(
            sift_fsst_read_table(tbl2.as_mut_ptr(), tbuf.as_ptr(), tlen),
            tlen
        );
        let t2 = tbl2.assume_init_ref();
        assert_eq!(t2.nsym, t.nsym);

        let mut enc = Vec::new();
        let mut offs = vec![0u32];
        let mut one = vec![0u8; 4096];
        for s in &raw {
            let mut tmp = vec![0u8; s.len() * 2 + 2];
            let clen = sift_fsst_encode(t2, s.as_ptr().cast(), s.len() as u32, tmp.as_mut_ptr());
            enc.extend_from_slice(&tmp[..clen as usize]);
            offs.push(enc.len() as u32);

            let dlen = sift_fsst_decode(t2, tmp.as_ptr(), clen, one.as_mut_ptr());
            assert_eq!(&one[..dlen as usize], s.as_bytes());
        }

        let total_raw: usize = raw.iter().map(String::len).sum();
        let mut out = vec![0u8; total_raw + 16];
        let mut outoff = vec![0u32; raw.len() + 1];
        assert!(sift_fsst_decode_strs(
            t2,
            enc.as_ptr(),
            offs.as_ptr(),
            raw.len() as u32,
            out.as_mut_ptr(),
            out.len() as u64,
            outoff.as_mut_ptr(),
        ));
        for (i, s) in raw.iter().enumerate() {
            assert_eq!(
                &out[outoff[i] as usize..outoff[i + 1] as usize],
                s.as_bytes()
            );
        }

        let pref = b"https://hotel.example.com/reviews/";
        let mut pbuf = vec![0u8; pref.len() * 2];
        let mut raw_len = 0u32;
        let plen = sift_fsst_encode_safe_prefix(
            t2,
            pref.as_ptr().cast(),
            pref.len() as u32,
            pbuf.as_mut_ptr(),
            &mut raw_len,
        );
        assert!(raw_len > 0 && plen > 0);
        assert!(enc[..offs[1] as usize].starts_with(&pbuf[..plen as usize]));
    }
}

#[test]
fn like_ffi_simd_and_dict_parity() {
    let _cpu = init_cpu_auto();
    let pat = b"%Hospital%";
    let mut lit = [0u8; 32];
    let mut litlen = 0u32;
    // SAFETY: valid buffers for LIKE parse, fold (in-place!), needle, find, test, dict.
    unsafe {
        let shape = sift_like_parse(
            pat.as_ptr(),
            pat.len() as u32,
            lit.as_mut_ptr(),
            &mut litlen,
        );
        assert_eq!(shape, SiftLikeShape::Contains);
        assert_eq!(&lit[..litlen as usize], b"Hospital");
        assert!(!sift_like_fold_ascii(
            lit.as_ptr(),
            lit.as_mut_ptr(),
            litlen as usize
        ));
        assert_eq!(&lit[..litlen as usize], b"hospital");

        let mut nd = MaybeUninit::<SiftLikeNeedle>::uninit();
        sift_like_needle_borrow(nd.as_mut_ptr(), lit.as_ptr(), litlen, true);
        let nd = nd.assume_init();
        assert!(nd.has_ik);

        let hay = b"Welcome to the Grand HOSPITALITY Resort and Spa!";
        assert_eq!(sift_like_find(&nd, hay.as_ptr(), hay.len()), 21);
        assert_eq!(sift_like_find_scalar(&nd, hay.as_ptr(), hay.len()), 21);
        assert_eq!(sift_like_find_twoway(&nd, hay.as_ptr(), hay.len()), 21);
        assert_eq!(
            sift_like_test(&nd, hay.as_ptr(), hay.len() as u32),
            SiftLikeVerdict::Yes
        );

        let uni = "HOSP\u{0130}TAL".as_bytes();
        assert!(sift_like_has_high(uni.as_ptr(), uni.len()));
        assert_eq!(
            sift_like_test(&nd, uni.as_ptr(), uni.len() as u32),
            SiftLikeVerdict::Maybe
        );

        let mut exact_nd = MaybeUninit::<SiftLikeNeedle>::uninit();
        sift_like_needle_borrow(exact_nd.as_mut_ptr(), b"abc".as_ptr(), 3, false);
        let exact_nd = exact_nd.assume_init();
        assert!(sift_like_shape_holds(
            SiftLikeShape::Prefix,
            &exact_nd,
            b"abcdef".as_ptr(),
            6
        ));
        assert!(sift_like_shape_holds(
            SiftLikeShape::Suffix,
            &exact_nd,
            b"zzabc".as_ptr(),
            5
        ));

        let dict = b"alphaHOSPITALbetaHOSP\xc4\xb0TALgamma";
        let offs = [0u32, 13, 26, 31];
        let mut m = [0u64; 1];
        let mut mb = [0u64; 1];
        let found = sift_like_dict(
            &nd,
            3,
            offs.as_ptr(),
            dict.as_ptr(),
            m.as_mut_ptr(),
            mb.as_mut_ptr(),
        );
        assert_eq!(found, 2);
        assert_eq!(m[0], 0b001);
        assert_eq!(mb[0], 0b010);
    }
}

fn check_bm25_kernel_table(k: &SiftKernels) {
    let bytes: Vec<u8> = (0..192u8)
        .map(|i| i.wrapping_mul(37).wrapping_add(11))
        .collect();
    let expected_pc: u64 = bytes.iter().map(|b| u64::from(b.count_ones())).sum();
    // SAFETY: `k` is a valid kernel table and all buffers are properly sized.
    unsafe {
        assert_eq!((k.popcount)(bytes.as_ptr(), bytes.len()), expected_pc);

        let a_off = [0x0Fu8, 0xF0, 0xAA, 0x55];
        let b_off = [0x33u8, 0x0F, 0xFF];
        let ga = SiftGrp {
            gid: 7,
            w: 1,
            base: 10,
            n: 0,
            pages: [0b10111, 0, 0, 0],
            off: a_off.as_ptr(),
        };
        let gb = SiftGrp {
            gid: 7,
            w: 1,
            base: 0,
            n: 0,
            pages: [0b10101, 0, 0, 0],
            off: b_off.as_ptr(),
        };
        assert_eq!((k.and_count)(&ga, &gb), 8);

        let mut out_buf = [0u8; 256 * 64];
        let mut go = MaybeUninit::<SiftGrp>::zeroed();
        (k.and2)(&ga, &gb, ptr::null(), go.as_mut_ptr(), out_buf.as_mut_ptr());
        let go = go.assume_init();
        assert_eq!(go.pages[0], 0b10101);
        assert_eq!((k.count_mask)(&go, ptr::null()), 8);

        let mut tids = [0u64; 64];
        let nt = (k.tids)(&go, ptr::null(), tids.as_mut_ptr());
        assert_eq!(nt, 8);

        let mut ranks = [0u32; 64];
        let nr = (k.ranks)(&ga, &go, ranks.as_mut_ptr());
        assert_eq!(nr, 8);

        let mut vout = [0xAAAA_5555_0F0F_F0F0u64; 16];
        let vb = [0xFFFF_0000_FFFF_0000u64; 16];
        (k.vop)(vout.as_mut_ptr(), vout.as_ptr(), vb.as_ptr(), 16, 0);
        assert_eq!(vout[0], 0xAAAA_0000_0F0F_0000);

        let sorted_tids: Vec<u64> = (1..=40u64)
            .map(|i| ((7u64 << 8 | (i / 5)) << 16) | ((i % 5) + 1))
            .collect();
        assert_eq!(
            (k.tids_below)(sorted_tids.as_ptr(), 40, sorted_tids[17]),
            17
        );
        assert_eq!((k.max_off)(sorted_tids.as_ptr(), 40), 5);

        let (mut cnt, mut npages, mut maxoff) = (0u32, 0u32, 0u32);
        (k.grp_scan)(
            sorted_tids.as_ptr(),
            40,
            7,
            &mut cnt,
            &mut npages,
            &mut maxoff,
        );
        assert_eq!((cnt, npages, maxoff), (40, 9, 5));

        let bound: Vec<u8> = (0..80u8).collect();
        let tf: Vec<u8> = (0..80u8).map(|i| (i % 20) + 1).collect();
        let dl: Vec<u16> = (0..80u16).map(|i| 100 - i).collect();
        let (mut mb, mut nnib, mut nesc) = (0u8, 0u32, 0u32);
        (k.postw_stats)(
            bound.as_ptr(),
            tf.as_ptr(),
            80,
            &mut mb,
            &mut nnib,
            &mut nesc,
        );
        assert_eq!(mb, 79);
        assert_eq!(nnib, 76);
        assert_eq!(nesc, 16);

        let (mut mtf, mut mdl) = (0u8, 0u16);
        (k.bmw_minmax)(tf.as_ptr(), dl.as_ptr(), 80, 0, &mut mtf, &mut mdl);
        assert_eq!((mtf, mdl), (20, 21));
    }
}

#[test]
fn bm25_simd_tables_work() {
    let _cpu = init_cpu_auto();
    let cpu = sift_simd::cpu_state();
    if cpu.use_avx2() {
        check_bm25_kernel_table(&sift_kern_avx2);
    }
    if cpu.use_avx512()
        && cpu.has_flag(sift_abi::SIFT_CPU_AVX512_VBMI2)
        && cpu.has_flag(sift_abi::SIFT_CPU_AVX512_VPOPCNT)
    {
        check_bm25_kernel_table(&sift_kern_avx512);
    }
    if cfg!(any(feature = "simd-none", not(target_arch = "aarch64"))) {
        check_bm25_kernel_table(&sift_kern_neon);
    }
}
