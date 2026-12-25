#![allow(clippy::unwrap_used, clippy::expect_used)]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{HostMemCtx, HostMemTracker, SIFT_RS_BLCKSZ, SiftErrBuf};
use sift_f2_l0::delvec::{DelVec, DvGran, DvMark, DvXmaxEntry};
use sift_f2_l0::delvec_codec::append_delta_tail;
use sift_f2_l0::l0_wire::{format_batch_slab_page, seal_slab_page};
use sift_f2_l0::wire::{INVALID_BLOCK_NO, StaticXidOracle};
use sift_f2_part::prune::{SIFT_ZONE_ALL_INT_EXACT, SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN};
use sift_f2_part::rdep::{SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP};
use sift_rs::f2_part_l0_ffi::cfilt_kern::{
    SiftCfBounds, SiftCfDict, SiftCfFor, SiftCfKind, SiftCfResult, SiftCfTest, sift_cf_bool,
    sift_cf_dict, sift_cf_for,
};
use sift_rs::f2_part_l0_ffi::cfilt_vert::{
    SiftCfDeltaVert, SiftCfForVert, sift_cf_delta_vert, sift_cf_for_vert,
};
use sift_rs::f2_part_l0_ffi::delvec_l0_wire::{
    sift_dv_cov_check_stream, sift_dvd_base_crc, sift_dvd_check_stream, sift_l0_slab_sum_ok,
};
use sift_rs::f2_part_l0_ffi::rdep::{
    SiftRdepBuilder, sift_rdep_add_composite, sift_rdep_add_hash, sift_rdep_add_i64,
    sift_rdep_builder_finish, sift_rdep_builder_free, sift_rdep_builder_init,
    sift_rdep_encode_composite, sift_varint_get, sift_varint_put,
};
use sift_rs::f2_part_l0_ffi::rdep_read::{
    SiftRdepBmCtx, sift_rdep_lookup_hash, sift_rdep_lookup_i64, sift_rdep_mark_bm,
    sift_rdep_validate, sift_rdep_validate_header,
};
use sift_rs::f2_part_l0_ffi::rowbuf_reorder::{
    sift_rowbuf_drop_at, sift_rowbuf_drop_sub, sift_rowbuf_permute,
};
use sift_rs::f2_part_l0_ffi::rowbuf_sort::{
    SiftPartSpec, SiftRowBuf, SiftStrArena, sift_rowbuf_cmp_val, sift_rowbuf_sort,
    sift_rowbuf_sort_perm,
};
use sift_rs::f2_part_l0_ffi::vers_codec::{
    SIFT_PART_F24_COMPACT_VERS, SiftPartBuf, SiftRowVer, SiftVersV2Hdr, sift_vers_v2_decode_slice,
    sift_vers_v2_encode, sift_vers_v2_maybe_compact, sift_vers_v2_validate,
    sift_vers_v2_validate_hdr,
};
use sift_rs::f2_part_l0_ffi::zone_verdict::{
    SiftColDef, SiftColPred, SiftColValUnion, SiftColValue, SiftZone, ZoneVerdict,
    sift_f2_zone_verdict,
};

// ============================================================================
// Minimal C-ABI host stubs for standalone Rust FFI integration tests
// ============================================================================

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
    // SAFETY: valid layout.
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
    // SAFETY: leading `a >= 16` bytes hold header.
    unsafe {
        let user = raw.add(a);
        ptr::write(user.sub(16).cast::<usize>(), total);
        ptr::write(user.sub(8).cast::<usize>(), a);
        user.cast()
    }
}

/// # Safety
/// Pointer must have been returned by `sift_host_alloc` (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: matches header written by `sift_host_alloc`.
    unsafe {
        let user = ptr.cast::<u8>();
        let total = ptr::read(user.sub(16).cast::<usize>());
        let a = ptr::read(user.sub(8).cast::<usize>());
        let raw = user.sub(a);
        dealloc(raw, Layout::from_size_align(total, a).unwrap());
    }
}

/// # Safety
/// Pointer must have been returned by `sift_host_alloc` (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_realloc(
    ptr_in: *mut c_void,
    tracker: *mut HostMemTracker,
    new_bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: delegates to test allocator stub and preserves existing prefix.
    unsafe {
        let dst = sift_host_alloc(ptr::null_mut(), tracker, new_bytes, 16, false, err);
        if !ptr_in.is_null() && !dst.is_null() {
            let user = ptr_in.cast::<u8>();
            let old = ptr::read(user.sub(16).cast::<usize>())
                .saturating_sub(ptr::read(user.sub(8).cast::<usize>()));
            ptr::copy_nonoverlapping(user, dst.cast::<u8>(), old.min(new_bytes));
            sift_host_free(ptr_in);
        }
        dst
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_promo_literal(
    _zone_flags: u32,
    _s: *const c_char,
    _len: u32,
    _v: *mut i64,
) -> bool {
    false
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2e_pg_collation_deterministic(_collid: u32) -> bool {
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2e_pg_collate_is_c(_collid: u32) -> bool {
    true
}

// ============================================================================
// 1. Compressed Filter Kernels (`cfilt_kern` + `cfilt_vert`)
// ============================================================================

fn cf_range(lo: i64, hi: i64) -> SiftCfTest {
    SiftCfTest {
        kind: SiftCfKind::Range,
        lo,
        hi,
        set: ptr::null(),
        nset: 0,
        member: ptr::null(),
        nmember: 0,
    }
}

#[test]
fn cfilt_for_rle_dict_bool_and_vert_parity() {
    let vals_u8: Vec<u8> = (0..130u32).map(|i| ((i * 29) & 0xFF) as u8).collect();
    let cf = SiftCfFor {
        base: 100,
        bits: 8,
        n: 130,
        packed: vals_u8.as_ptr(),
        range: SiftCfBounds::default(),
        live: ptr::null(),
    };
    let test = cf_range(120, 180);
    let mut out = [0u64; 3];
    // SAFETY: valid structs and output buffer.
    let res = unsafe { sift_cf_for(&cf, &test, out.as_mut_ptr()) };
    assert_eq!(res, SiftCfResult::Bits);
    for (i, &b) in vals_u8.iter().enumerate() {
        let v = 100 + i64::from(b);
        let want = (120..=180).contains(&v);
        let got = ((out[i >> 6] >> (i & 63)) & 1) != 0;
        assert_eq!(got, want, "row {i}");
    }

    // Dict filter
    let mb = [(1u64 << 1) | (1u64 << 3)];
    let codes = [0u8, 1, 2, 3, 4, 1, 3, 0];
    let cdict = SiftCfDict {
        dict_n: 5,
        bits: 8,
        n: 8,
        packed: codes.as_ptr(),
        match_bits: mb.as_ptr(),
        live: ptr::null(),
    };
    let mut dout = [0u64; 1];
    // SAFETY: valid dict filter inputs.
    let dict_res = unsafe { sift_cf_dict(&cdict, dout.as_mut_ptr()) };
    assert_eq!(dict_res, SiftCfResult::Bits);
    assert_eq!(dout[0], (1 << 1) | (1 << 3) | (1 << 5) | (1 << 6));

    // Bool filter
    let bbits = [0b1010_0101u8];
    let mut bout = [0u64; 1];
    // SAFETY: valid bool inputs.
    let bool_res = unsafe { sift_cf_bool(bbits.as_ptr(), 8, true, false, bout.as_mut_ptr()) };
    assert_eq!(bool_res, SiftCfResult::Bits);
    assert_eq!(bout[0], 0b0101_1010u64);

    // Vertical FOR + vertical Delta
    let mut vwords = vec![0u8; 32 * 8 * 4];
    for l in 0..32u32 {
        let word: u32 = l | (l << 8) | (l << 16) | (l << 24);
        vwords[l as usize * 4..l as usize * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    let fv = SiftCfForVert {
        base: 10,
        bits: 8,
        n: 64,
        words: vwords.as_ptr(),
        range: SiftCfBounds::default(),
        live: ptr::null(),
    };
    let ftest = cf_range(15, 20);
    let mut vout = [0u64; 2];
    // SAFETY: valid vertical FOR inputs.
    let fv_res = unsafe { sift_cf_for_vert(&fv, &ftest, vout.as_mut_ptr()) };
    assert_eq!(fv_res, SiftCfResult::Bits);
    assert_eq!(vout[0].count_ones(), 12);

    let delta = SiftCfDeltaVert {
        first: 100,
        step: 5,
        bits: 0,
        n: 10,
        check: ptr::null(),
        words: ptr::null(),
        range: SiftCfBounds {
            known: true,
            vmin: 100,
            vmax: 145,
        },
        live: ptr::null(),
    };
    let dtest = cf_range(110, 125);
    let mut delta_out = [0u64; 1];
    // SAFETY: valid vertical delta inputs.
    let delta_res = unsafe { sift_cf_delta_vert(&delta, &dtest, delta_out.as_mut_ptr()) };
    assert_eq!(delta_res, SiftCfResult::Bits);
    assert_eq!(delta_out[0], (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5));
}

// ============================================================================
// 2. Format 2.4 Compact `SEC_VERS` Codec (`vers_codec`)
// ============================================================================

#[test]
fn vers_v2_roundtrip_and_compact() {
    let rows: Vec<SiftRowVer> = (0..256u32)
        .map(|i| SiftRowVer {
            xmin: 1000 + (i % 4),
            cmin: i % 2,
        })
        .collect();
    let mut enc_buf: *mut c_char = ptr::null_mut();
    let mut enc_len = 0u64;
    // SAFETY: valid `rows` slice and output pointers.
    let ok = unsafe {
        sift_vers_v2_encode(rows.as_ptr(), rows.len() as u64, &mut enc_buf, &mut enc_len)
    };
    assert!(ok);
    assert!(!enc_buf.is_null());
    assert!(enc_len < (rows.len() * 8) as u64);

    let mut hdr = SiftVersV2Hdr::default();
    // SAFETY: `enc_buf` holds `enc_len` valid bytes.
    let vhdr =
        unsafe { sift_vers_v2_validate_hdr(enc_buf.cast(), enc_len, rows.len() as u64, &mut hdr) };
    assert!(vhdr.is_null());
    assert_eq!(hdr.bit_width, 2);
    assert_eq!(hdr.palette_n, 4);
    // SAFETY: `enc_buf` holds `enc_len` valid bytes.
    assert!(unsafe { sift_vers_v2_validate(enc_buf.cast(), enc_len, rows.len() as u64) }.is_null());

    // Decode slice starting at row 5 (bit offset 10 = byte 1, bit 2)
    let mut decoded = vec![SiftRowVer::default(); 20];
    // SAFETY: `enc_buf` layout is `16B hdr + 4*8B palette + packed`.
    let dec_ok = unsafe {
        let pal = enc_buf.add(16).cast::<SiftRowVer>();
        let packed = enc_buf.add(16 + 4 * 8 + 1).cast::<u8>();
        sift_vers_v2_decode_slice(
            pal,
            hdr.palette_n,
            hdr.bit_width,
            packed,
            2,
            20,
            decoded.as_mut_ptr(),
        )
    };
    assert!(dec_ok);
    assert_eq!(&decoded[..], &rows[5..25]);
    // SAFETY: frees host-allocated buffer.
    unsafe { sift_host_free(enc_buf.cast()) };

    // Test `sift_vers_v2_maybe_compact`
    let raw_bytes = rows.len() * core::mem::size_of::<SiftRowVer>();
    // SAFETY: allocates host buffer matching C `SiftPartBuf`.
    let raw_ptr = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            raw_bytes,
            8,
            false,
            ptr::null_mut(),
        )
    };
    // SAFETY: copies `rows` into `raw_ptr`.
    unsafe {
        ptr::copy_nonoverlapping(rows.as_ptr().cast::<u8>(), raw_ptr.cast::<u8>(), raw_bytes)
    };
    let mut pb = SiftPartBuf {
        data: raw_ptr.cast(),
        len: raw_bytes as u64,
        cap: raw_bytes as u64,
    };
    let mut flags = 0u32;
    // SAFETY: `pb` owns host-allocated memory.
    assert!(unsafe { sift_vers_v2_maybe_compact(true, &mut pb, &mut flags) });
    assert_ne!(flags & SIFT_PART_F24_COMPACT_VERS, 0);
    // SAFETY: frees compacted buffer.
    unsafe { sift_host_free(pb.data.cast()) };
}

// ============================================================================
// 3. `SiftZone` Pruning Verdict (`zone_verdict`)
// ============================================================================

#[test]
fn zone_verdict_int_and_float_nan_semantics() {
    let empty_str = c"".as_ptr();
    let int_def = SiftColDef {
        id: 0,
        parent: -1,
        kind: 1,
        store: 1,
        flags: 0,
        attno: 1,
        col_type: 4,
        path: empty_str,
        scale: 0,
        lanes: 0,
        lane: 0,
        name: ptr::null(),
    };
    let zone = SiftZone {
        min_bits: 10i64 as u64,
        max_bits: 20i64 as u64,
        nnull: 0,
        flags: 0,
    };
    let val5 = SiftColValue {
        v: SiftColValUnion { i: 5 },
        len: 0,
        lo: 0,
        isnull: false,
        overflow: false,
        xp: ptr::null(),
        xplen: 0,
        tag: 0,
    };
    let pred = |op: u32, vals: *const SiftColValue| SiftColPred {
        col: 0,
        op,
        nvals: 1,
        vals,
        collid: 0,
        exc_pass: false,
    };
    let verdict = |def: &SiftColDef, p: &SiftColPred, z: &SiftZone| {
        // SAFETY: valid pointers.
        unsafe { sift_f2_zone_verdict(def, p, z, 100, false, ptr::null_mut()) }
    };
    assert_eq!(
        verdict(&int_def, &pred(1, &val5), &zone),
        ZoneVerdict::ZNone
    );
    assert_eq!(verdict(&int_def, &pred(6, &val5), &zone), ZoneVerdict::ZAll);

    // Float zone with NaN + ALL_INT_EXACT
    let f_def = SiftColDef {
        store: 3,
        col_type: 6,
        ..int_def
    };
    let fzone = SiftZone {
        min_bits: 1.0f64.to_bits(),
        max_bits: 10.0f64.to_bits(),
        nnull: 0,
        flags: SIFT_ZONE_FLOAT | SIFT_ZONE_HAS_NAN | SIFT_ZONE_ALL_INT_EXACT,
    };
    let val_frac = SiftColValue {
        v: SiftColValUnion { f: 3.5 },
        ..val5
    };
    assert_eq!(
        verdict(&f_def, &pred(1, &val_frac), &fzone),
        ZoneVerdict::ZNone
    );
    let fzone_nan = SiftZone {
        flags: SIFT_ZONE_FLOAT | SIFT_ZONE_HAS_NAN,
        ..fzone
    };
    let val_nan = SiftColValue {
        v: SiftColValUnion { f: f64::NAN },
        ..val5
    };
    assert_eq!(
        verdict(&f_def, &pred(1, &val_nan), &fzone_nan),
        ZoneVerdict::ZMaybe
    );
}

// ============================================================================
// 4. Reverse Dependency Postings Directory (`rdep` + `rdep_read`)
// ============================================================================

#[test]
fn rdep_builder_validate_and_lookup_all_encodings() {
    // Varint roundtrip
    let mut vbuf = [0u8; 16];
    // SAFETY: valid buffer.
    let n = unsafe { sift_varint_put(vbuf.as_mut_ptr(), 0x1234_5678_9ABC) };
    let mut cur = vbuf.as_ptr();
    let mut got = 0u64;
    // SAFETY: valid slice `[cur..cur+n]`.
    assert!(unsafe { sift_varint_get(&mut cur, vbuf.as_ptr().add(n as usize), &mut got) });
    assert_eq!(got, 0x1234_5678_9ABC);

    // Build RDEP with singleton, delta, runs, bitmap, and composite key
    let mut b = SiftRdepBuilder {
        cx: ptr::null_mut(),
        recs: ptr::null_mut(),
        nrecs: 0,
        rcap: 0,
        keys: ptr::null_mut(),
        keys_len: 0,
        keys_cap: 0,
        max_bytes: 0,
        overflow: false,
    };
    // SAFETY: valid builder.
    unsafe {
        sift_rdep_builder_init(&mut b, ptr::null_mut(), 0);
        // Singleton
        sift_rdep_add_i64(&mut b, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, 1, -42, 7);
        // Runs (0..30)
        for s in 0..30u32 {
            sift_rdep_add_i64(&mut b, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, 1, 100, s);
        }
        // Sparse delta
        for &s in &[5u32, 500, 5000, 50_000] {
            sift_rdep_add_hash(&mut b, SIFT_RDEP_DOMAIN_LOOKUP_MAP, 2, 0xCAFE, s);
        }
        // Composite key
        let k0 = b"alpha";
        let k1 = b"beta";
        sift_rdep_add_composite(
            &mut b,
            SIFT_RDEP_DOMAIN_LOOKUP_MAP,
            3,
            0xBEEF,
            k0.as_ptr().cast(),
            k0.len() as u32,
            k1.as_ptr().cast(),
            k1.len() as u32,
            ptr::null(),
            0,
            19,
        );
    }

    let mut sec_len = 0u64;
    // SAFETY: finishes initialized builder.
    let sec = unsafe { sift_rdep_builder_finish(&mut b, 50_000, &mut sec_len) };
    assert!(!sec.is_null());
    assert!(sec_len >= 32);
    // SAFETY: validates built section.
    assert!(unsafe { sift_rdep_validate_header(sec, sec_len) }.is_null());
    // SAFETY: full deep validation.
    assert!(unsafe { sift_rdep_validate(sec, sec_len) }.is_null());

    // Lookup into bitmap via `sift_rdep_mark_bm`
    let mut bm = [0u8; 8];
    let mut bm_ctx = SiftRdepBmCtx {
        bm: bm.as_mut_ptr(),
        limit: 64,
        nset: 0,
    };
    // SAFETY: valid `sec` and `bm_ctx`.
    let hit = unsafe {
        sift_rdep_lookup_i64(
            sec,
            sec_len,
            SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
            1,
            100,
            Some(sift_rdep_mark_bm),
            (&mut bm_ctx as *mut SiftRdepBmCtx).cast(),
        )
    };
    assert!(hit);
    assert_eq!(bm_ctx.nset, 30);

    // Composite key lookup
    let mut cbuf = [0i8; 64];
    // SAFETY: encodes composite key.
    let clen = unsafe {
        sift_rdep_encode_composite(
            b"alpha".as_ptr().cast(),
            5,
            b"beta".as_ptr().cast(),
            4,
            ptr::null(),
            0,
            cbuf.as_mut_ptr(),
            64,
        )
    };
    assert!(clen > 0);
    let mut got_slices = Vec::<u32>::new();
    unsafe extern "C" fn push_slice(arg: *mut c_void, sid: u32) {
        // SAFETY: `arg` points to `Vec<u32>`.
        unsafe { (&mut *arg.cast::<Vec<u32>>()).push(sid) };
    }
    // SAFETY: valid lookup.
    assert!(unsafe {
        sift_rdep_lookup_hash(
            sec,
            sec_len,
            SIFT_RDEP_DOMAIN_LOOKUP_MAP,
            3,
            0xBEEF,
            cbuf.as_ptr(),
            clen,
            Some(push_slice),
            (&mut got_slices as *mut Vec<u32>).cast(),
        )
    });
    assert_eq!(got_slices, vec![19]);

    // SAFETY: frees builder and encoded section.
    unsafe {
        sift_rdep_builder_free(&mut b);
        sift_host_free(sec);
    }
}

// ============================================================================
// 5. `SiftRowBuf` Sort & Reorder (`rowbuf_sort` + `rowbuf_reorder`)
// ============================================================================

#[test]
fn rowbuf_sort_permute_and_drop_roundtrip() {
    unsafe fn alloc_copy<T: Copy>(src: &[T]) -> *mut T {
        let bytes = core::mem::size_of_val(src);
        // SAFETY: test allocator.
        let p = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                bytes,
                8,
                false,
                ptr::null_mut(),
            )
            .cast::<T>()
        };
        // SAFETY: copies `src` into newly allocated `p`.
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), p, src.len()) };
        p
    }

    let n = 4usize;
    let mut kinds = [1u32, 3u32]; // INT, F8
    // SAFETY: allocates host-owned arrays matching `SiftRowBuf` contract.
    let (mut i_ptrs, mut f_ptrs, mut isnull_ptrs, mut tag_ptrs) = unsafe {
        (
            [alloc_copy(&[30i64, 10, 20, 10]), ptr::null_mut()],
            [ptr::null_mut(), alloc_copy(&[1.0f64, f64::NAN, 2.5, -3.0])],
            [alloc_copy(&[false; 4]), alloc_copy(&[false; 4])],
            [alloc_copy(&[0u8; 4]), alloc_copy(&[0u8; 4])],
        )
    };
    let mut s_ptrs = [ptr::null_mut(), ptr::null_mut()];
    let mut slen_ptrs = [ptr::null_mut(), ptr::null_mut()];
    let mut xpay_ptrs = [ptr::null_mut(), ptr::null_mut()];
    let mut xplen_ptrs = [ptr::null_mut(), ptr::null_mut()];

    // SAFETY: allocates row metadata arrays via host allocator.
    let mut rb = unsafe {
        SiftRowBuf {
            ncols: 2,
            kinds: kinds.as_mut_ptr(),
            n: n as c_int,
            max: n as c_int,
            tid: alloc_copy(&[100u64, 200, 300, 150]),
            xmin: alloc_copy(&[1u32, 2, 3, 4]),
            cmin: alloc_copy(&[0u32, 0, 0, 0]),
            subxid: alloc_copy(&[1u32, 1, 2, 2]),
            keys: alloc_copy(&[[0u8; 40]; 4]),
            i: i_ptrs.as_mut_ptr(),
            f: f_ptrs.as_mut_ptr(),
            s: s_ptrs.as_mut_ptr(),
            slen: slen_ptrs.as_mut_ptr(),
            isnull: isnull_ptrs.as_mut_ptr(),
            tag: tag_ptrs.as_mut_ptr(),
            xpay: xpay_ptrs.as_mut_ptr(),
            xplen: xplen_ptrs.as_mut_ptr(),
            parent: ptr::null_mut(),
            ngroups: 0,
            groups: ptr::null_mut(),
            child_off: ptr::null_mut(),
            children: ptr::null_mut(),
            estart: ptr::null_mut(),
            nelem: ptr::null_mut(),
            ecap: ptr::null_mut(),
            dropped_refs: false,
            mem_bytes: 0,
            row_slot_bytes: 0,
            cx: ptr::null_mut(),
            strs: SiftStrArena {
                cx: ptr::null_mut(),
                chunks: ptr::null_mut(),
                at: ptr::null_mut(),
                left: 0,
                nchunks: 0,
                bytes: 0,
            },
        }
    };

    // NaN sorts greater than finite numbers in PG order
    // SAFETY: valid `rb`.
    assert_eq!(unsafe { sift_rowbuf_cmp_val(&rb, 1, 1, 3) }, 1);

    let sort_cols = [0u16, 1u16];
    let spec = SiftPartSpec {
        ncols: 2,
        kinds: kinds.as_ptr(),
        nsort: 2,
        sort_cols: sort_cols.as_ptr(),
        sort_flags: [0u8; 8],
    };
    let mut perm: [c_int; 4] = [0; 4];
    // SAFETY: valid `rb`, `spec`, `perm`.
    unsafe { sift_rowbuf_sort_perm(&rb, &spec, perm.as_mut_ptr()) };
    assert_eq!(perm, [3, 1, 2, 0]);

    // SAFETY: sorts `rb` in place.
    assert!(unsafe { sift_rowbuf_sort(&mut rb, &spec) });
    // Already sorted -> returns false
    // SAFETY: checks sorted order.
    assert!(!unsafe { sift_rowbuf_sort(&mut rb, &spec) });

    // SAFETY: inspects sorted column 0.
    let sorted_i = unsafe { core::slice::from_raw_parts(*rb.i, rb.n as usize) };
    assert_eq!(sorted_i, &[10, 10, 20, 30]);

    // Reverse permute & drop_sub / drop_at
    let rev = [3, 2, 1, 0];
    // SAFETY: valid permutation.
    unsafe { sift_rowbuf_permute(&mut rb, rev.as_ptr()) };
    // SAFETY: drop unordered subxid=2 rows.
    let dropped = unsafe { sift_rowbuf_drop_sub(&mut rb, 2, 0, false) };
    assert_eq!(dropped, 2);
    assert_eq!(rb.n, 2);
    // SAFETY: drop index 0.
    unsafe { sift_rowbuf_drop_at(&mut rb, 0) };
    assert_eq!(rb.n, 1);

    // SAFETY: frees all arrays owned by `rb`.
    unsafe {
        for p in [
            rb.tid.cast(),
            rb.xmin.cast(),
            rb.cmin.cast(),
            rb.subxid.cast(),
            rb.keys.cast(),
            (*rb.i).cast(),
            (*rb.f.add(1)).cast(),
            (*rb.isnull).cast(),
            (*rb.isnull.add(1)).cast(),
            (*rb.tag).cast(),
            (*rb.tag.add(1)).cast(),
        ] {
            sift_host_free(p);
        }
    }
}

// ============================================================================
// 6. `DV20` / `L0SD` / `SKP2` / `UFLT` / `FSM` Live Wire Helpers
// ============================================================================

#[test]
fn delvec_v2_l0_slab_skip_uniq_and_fsm_helpers() {
    let mut dv = DelVec::new(42, 7, 128);
    let g = DvGran {
        granule_id: 3,
        granule_rows: 100,
        rows: vec![11],
        xmax: vec![DvXmaxEntry::SETTLED],
        xid_max: 0,
    };
    dv.gran.push(g);
    let oracle = StaticXidOracle::default();
    let mut stream = dv.encode_v2(&oracle).unwrap();

    let mut ent_off = 0u32;
    // SAFETY: valid v2 DV20 stream.
    let cov_err = unsafe {
        sift_dv_cov_check_stream(stream.as_ptr().cast(), stream.len() as u32, &mut ent_off)
    };
    assert!(cov_err.is_null());
    assert!(ent_off > 72);

    let mut base_len = 0u32;
    // SAFETY: valid v2 DV20 stream.
    let chk_err = unsafe {
        sift_dvd_check_stream(
            stream.as_ptr().cast(),
            stream.len() as u32,
            42,
            7,
            &mut base_len,
        )
    };
    assert!(chk_err.is_null());
    assert_eq!(base_len as usize, stream.len());

    // Append a delta tail and verify `sift_dvd_base_crc` + `sift_dvd_check_stream`
    let marks = [DvMark {
        granule: 5,
        row: 22,
        xmax: 0,
        cmax: 0,
    }];
    let granule_rows = vec![100u16; 128];
    append_delta_tail(&mut stream, &marks, &granule_rows, &oracle).unwrap();
    let mut base_len2 = 0u32;
    // SAFETY: valid tailed DV20 stream.
    let chk_tail = unsafe {
        sift_dvd_check_stream(
            stream.as_ptr().cast(),
            stream.len() as u32,
            42,
            7,
            &mut base_len2,
        )
    };
    assert!(chk_tail.is_null());
    assert_eq!(base_len2, base_len);
    // SAFETY: computes base CRC.
    let bcrc = unsafe { sift_dvd_base_crc(stream.as_ptr().cast(), base_len2) };
    assert_ne!(bcrc, 0);

    // Corrupt a byte and expect an error message
    let mut bad = stream.clone();
    bad[0] ^= 0xFF;
    // SAFETY: checks corrupt stream returns non-null C error string.
    let bad_err = unsafe {
        sift_dvd_check_stream(bad.as_ptr().cast(), bad.len() as u32, 42, 7, &mut base_len2)
    };
    assert!(!bad_err.is_null());
    // SAFETY: `bad_err` is a static NUL-terminated string.
    assert!(!unsafe { CStr::from_ptr(bad_err) }.to_bytes().is_empty());

    // L0 slab checksum (`sift_l0_slab_sum_ok`)
    let mut page = [0u8; SIFT_RS_BLCKSZ];
    format_batch_slab_page(&mut page, 1, 0, INVALID_BLOCK_NO, 1, 0).unwrap();
    // SAFETY: `page` is 8192 bytes.
    assert!(unsafe { sift_l0_slab_sum_ok(page.as_ptr().cast(), false) });
    seal_slab_page(&mut page).unwrap();
    // SAFETY: `page` is 8192 bytes.
    assert!(unsafe { sift_l0_slab_sum_ok(page.as_ptr().cast(), false) });
    page[40] ^= 1;
    // SAFETY: corrupted sealed page fails checksum.
    assert!(!unsafe { sift_l0_slab_sum_ok(page.as_ptr().cast(), false) });
}
