//! Unit tests for F2 BM25 live FFI cutover modules (`r3_bm25_ffi`).

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}

use sift_rs::r3_bm25_ffi::kernels::{
    SiftHit, SiftTopK, sift_kern_bm25_init, sift_kern_bound_u8, sift_kern_topk_init,
    sift_kern_topk_push, sift_kern_topk_sort, sift_kern_topk_theta, sift_kern_ub_weight,
};
use sift_rs::r3_bm25_ffi::rank_search::sift_rank_next_k;
use sift_rs::r3_bm25_ffi::seg_abi::{
    CItemPointerData, CSiftAttrRef, CSiftDocSBRef, CSiftFieldDlRef, CSiftSegHeaderData,
};
use sift_rs::r3_bm25_ffi::toast_decode::sift_toast_decode;
use sift_rs::simd_ffi::bm25_kern::SiftBm25;

#[test]
fn abi_struct_layouts_match_c() {
    assert_eq!(size_of::<CSiftDocSBRef>(), 16);
    assert_eq!(size_of::<CSiftAttrRef>(), 16);
    assert_eq!(size_of::<CSiftFieldDlRef>(), 16);
    assert_eq!(size_of::<CItemPointerData>(), 6);
    assert_eq!(size_of::<SiftHit>(), 16);
    // C `offsetof(SiftSegHeaderData, extents)` is `offsetof(nextents) + 4 == 132`,
    // whereas `sizeof(CSiftSegHeaderData)` is 136 due to 8-byte struct alignment.
    assert_eq!(offset_of!(CSiftSegHeaderData, nextents), 128);
    assert_eq!(size_of::<CSiftSegHeaderData>(), 136);
}

#[test]
fn bm25_init_bound_and_ub_weight() {
    let mut bm = SiftBm25 {
        k1: 0.0,
        b: 0.0,
        avgdl: 0.0,
        c0: 0.0,
        c1: 0.0,
    };
    // SAFETY: `bm` is valid.
    unsafe { sift_kern_bm25_init(&raw mut bm, 1.2, 0.75, 100.0) };
    assert!((bm.k1 - 1.2).abs() < 1e-6);
    assert!((bm.c0 - 0.3).abs() < 1e-6);
    assert!((bm.c1 - 0.009).abs() < 1e-6);

    // SAFETY: `bm` is valid.
    let b_short = unsafe { sift_kern_bound_u8(&raw const bm, 1, 10) };
    // SAFETY: `bm` is valid.
    let b_long = unsafe { sift_kern_bound_u8(&raw const bm, 1, 500) };
    // SAFETY: `bm` is valid.
    let b_high_tf = unsafe { sift_kern_bound_u8(&raw const bm, 20, 10) };
    assert!(b_short > b_long);
    assert!(b_high_tf >= b_short);

    let ub = sift_kern_ub_weight(2.0, 100.0, 100.0, 4);
    assert!(ub * 255.0 >= 2.0 && ub * 255.0 < 2.01);
    let ub_shifted = sift_kern_ub_weight(2.0, 50.0, 100.0, 4);
    assert!(ub_shifted >= ub);
}

#[test]
fn topk_heap_eviction_and_tie_order() {
    let mut buf = [SiftHit { key: 0, score: 0.0 }; 4];
    let mut tk = SiftTopK {
        hit: ptr::null_mut(),
        k: 0,
        n: 0,
        cap: 0,
        tie: ptr::null_mut(),
        ntie: 0,
        tiecap: 0,
        lazy: ptr::null_mut(),
        nlazy: 0,
        lazycap: 0,
        floor: f32::NEG_INFINITY,
    };
    // SAFETY: `tk` and `buf` are valid.
    unsafe {
        sift_kern_topk_init(&raw mut tk, buf.as_mut_ptr(), 4, 3);
        assert_eq!(sift_kern_topk_theta(&raw const tk), f32::NEG_INFINITY);

        sift_kern_topk_push(&raw mut tk, 1.5, 30);
        sift_kern_topk_push(&raw mut tk, 2.0, 10);
        sift_kern_topk_push(&raw mut tk, 2.0, 20);
        // `sift_kern_topk_theta` steps down by 1 ULP (`nextafterf`) so ties admit.
        assert_eq!(sift_kern_topk_theta(&raw const tk), 1.5f32.next_down());

        // Worse than threshold is ignored; better replaces key=30 score=1.5.
        sift_kern_topk_push(&raw mut tk, 1.0, 40);
        sift_kern_topk_push(&raw mut tk, 2.0, 5);
        assert_eq!(sift_kern_topk_theta(&raw const tk), 2.0f32.next_down());

        sift_kern_topk_sort(&raw mut tk);
    }
    assert_eq!(tk.n, 3);
    // Equal scores break ties by ascending key.
    assert_eq!([buf[0].key, buf[1].key, buf[2].key], [5, 10, 20]);
    assert_eq!([buf[0].score, buf[1].score, buf[2].score], [2.0, 2.0, 2.0]);
}

#[test]
fn rank_next_k_growth() {
    assert_eq!(sift_rank_next_k(10), 160);
    assert_eq!(sift_rank_next_k(1024), 16384);
    assert_eq!(sift_rank_next_k(4096), 16384);
}

struct SliceIn<'a> {
    data: &'a [u8],
    pos: usize,
}

unsafe extern "C" fn slice_read(arg: *mut c_void, dst: *mut u8, len: c_int) -> bool {
    // SAFETY: `arg` points to `SliceIn`.
    let inp = unsafe { &mut *arg.cast::<SliceIn<'_>>() };
    let n = len as usize;
    if n > inp.data.len() - inp.pos {
        return false;
    }
    // SAFETY: `dst` has at least `n` writable bytes.
    unsafe { ptr::copy_nonoverlapping(inp.data.as_ptr().add(inp.pos), dst, n) };
    inp.pos += n;
    true
}

unsafe extern "C" fn vec_write(arg: *mut c_void, src: *const u8, len: c_int) {
    // SAFETY: `arg` points to `Vec<u8>`.
    let out = unsafe { &mut *arg.cast::<Vec<u8>>() };
    // SAFETY: `src` has `len` readable bytes.
    let slice = unsafe { core::slice::from_raw_parts(src, len as usize) };
    out.extend_from_slice(slice);
}

#[test]
fn toast_decode_pglz_and_lz4_roundtrip_and_guards() {
    // PGLZ: 4 literals "abcd", then match dist=4 len=6 -> "abcdabcdab"
    // control byte = 0b0001_0000 (bits 0..3 literals, bit 4 match)
    // tag: dist=4 (hi=0, lo=4), count-3 = 3 => tag[0]=0x03, tag[1]=0x04
    let pglz_in: &[u8] = &[0x10, b'a', b'b', b'c', b'd', 0x03, 0x04];
    let mut history = vec![0u8; 4096];
    let mut chunk = vec![0u8; 8192];
    let mut inp = SliceIn {
        data: pglz_in,
        pos: 0,
    };
    let mut out: Vec<u8> = Vec::new();
    // SAFETY: valid buffers and callbacks.
    let ok = unsafe {
        sift_toast_decode(
            0,
            10,
            history.as_mut_ptr(),
            chunk.as_mut_ptr(),
            slice_read,
            (&raw mut inp).cast(),
            vec_write,
            (&raw mut out).cast(),
        )
    };
    assert!(ok);
    assert_eq!(out, b"abcdabcdab");

    // Trailing garbage byte must fail.
    let pglz_extra: &[u8] = &[0x10, b'a', b'b', b'c', b'd', 0x03, 0x04, 0x00];
    let mut inp2 = SliceIn {
        data: pglz_extra,
        pos: 0,
    };
    let mut out2: Vec<u8> = Vec::new();
    // SAFETY: valid buffers and callbacks.
    let ok2 = unsafe {
        sift_toast_decode(
            0,
            10,
            history.as_mut_ptr(),
            chunk.as_mut_ptr(),
            slice_read,
            (&raw mut inp2).cast(),
            vec_write,
            (&raw mut out2).cast(),
        )
    };
    assert!(!ok2);

    // LZ4: 4 literals "xyzw", match dist=4 len=4 ("xyzw"), then 5 trailing literals "12345".
    // token1 = (4 << 4) | 0 = 0x40; offset = 4,0; token2 = (5 << 4) | 0 = 0x50.
    let lz4_in: &[u8] = &[
        0x40, b'x', b'y', b'z', b'w', 4, 0, 0x50, b'1', b'2', b'3', b'4', b'5',
    ];
    let mut history_lz4 = vec![0u8; 65536];
    let mut inp3 = SliceIn {
        data: lz4_in,
        pos: 0,
    };
    let mut out3: Vec<u8> = Vec::new();
    // SAFETY: valid buffers and callbacks.
    let ok3 = unsafe {
        sift_toast_decode(
            1,
            13,
            history_lz4.as_mut_ptr(),
            chunk.as_mut_ptr(),
            slice_read,
            (&raw mut inp3).cast(),
            vec_write,
            (&raw mut out3).cast(),
        )
    };
    assert!(ok3);
    assert_eq!(out3, b"xyzwxyzw12345");
}
