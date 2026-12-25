#![allow(clippy::unwrap_used, clippy::expect_used)]

//! FFI integration tests covering `sift-ffi::bm25_engine`:
//! analyzer, FST1, SiftQL query/match/doc, BMW128 + BND2 live bounds, and PosBlk.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::slice;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{
    HostMemCtx, HostMemTracker, SIFT_SIMD_AVX2, SIFT_SIMD_SCALAR, SiftErrBuf, SiftRsCpu, SiftStatus,
};
use sift_bm25::analyze::encode_pos_record;
use sift_rs::bm25_engine::analyze::{
    sift_analyze_begin, sift_analyze_stem_en, sift_analyze_stemmer, sift_analyzer_config_agrees,
    sift_analyzer_config_default, sift_analyzer_config_set_keyword,
    sift_analyzer_config_set_stemmer, sift_analyzer_field, sift_analyzer_nfields,
    sift_analyzer_prefix_len, sift_analyzer_reset, sift_analyzer_set_positions,
    sift_rs_analyze_fold, sift_rs_analyze_next, sift_rs_analyze_tokens,
    sift_rs_analyze_validate_fields, sift_rs_analyzer_config_set_synthetic,
    sift_rs_analyzer_create, sift_rs_analyzer_drop, sift_rs_field_dl, sift_rs_term_encode_field,
    sift_term_hash, sift_term_hash64,
};
use sift_rs::bm25_engine::analyze_doc::{sift_rs_analyze_doc, sift_rs_analyzer_expand_prefixes};
use sift_rs::bm25_engine::bmw128::{
    SiftLive2BoundEntryC, sift_live2_bounds_checksum, sift_post_bmw128_ub_scan, sift_post_init,
    sift_rs_live2_apply_bounds,
};
use sift_rs::bm25_engine::fst::{
    sift_fst_lookup, sift_rs_fst_builder_add, sift_rs_fst_builder_bytes, sift_rs_fst_builder_drop,
    sift_rs_fst_builder_new, sift_rs_fst_builder_seal, sift_rs_fst_builder_set_hash,
    sift_rs_fst_builder_take_chunk, sift_rs_fst_open_mem, sift_rs_fst_scan_collect,
};
use sift_rs::bm25_engine::posblk::{
    sift_posblk_get, sift_posblk_open, sift_rs_posblk_encode, sift_rs_posblk_record_vec,
    sift_rs_vec_u8_free,
};
use sift_rs::bm25_engine::query::{
    sift_rs_query_analyze, sift_rs_query_deparse, sift_rs_query_parse, sift_rs_query_parse_any,
    sift_rs_query_weigh,
};
use sift_rs::bm25_engine::query_match::{
    sift_doc_field_dl, sift_doc_ntokens, sift_rs_doc_drop, sift_rs_doc_leaf_tf, sift_rs_doc_match,
    sift_rs_doc_open, sift_rs_doc_recheck, sift_rs_doc_term_tf, sift_rs_query_leaf_dead_prefix,
    sift_rs_query_leaf_match, sift_rs_query_match_doc,
};
use sift_rs::bm25_engine::{
    SiftAnalyzerConfig, SiftBm25Limits, SiftBmw128, SiftFst, SiftPosBlk, SiftQNode, SiftQuery,
    SiftTermFreq, SiftToken, SiftTokenStream,
};
use sift_rs::{sift_rs_cpu_rebind, sift_rs_init};

// Test-only host callback stubs (no PG/SQLite runtime needed).
#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}

/// # Safety
/// Test-only `sift_host_alloc` stub storing `(size, align)` before the returned pointer.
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
    // SAFETY: valid non-zero layout.
    let raw = unsafe {
        if zero {
            alloc_zeroed(layout)
        } else {
            alloc(layout)
        }
    };
    assert!(!raw.is_null());
    // SAFETY: header fits in `[0..16)`.
    unsafe {
        raw.cast::<usize>().write(total);
        raw.cast::<usize>().add(1).write(a);
        raw.add(a).cast::<c_void>()
    }
}

/// # Safety
/// Test-only `sift_host_free` stub matching `sift_host_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: `ptr` came from `sift_host_alloc` with `align >= 16`.
    unsafe {
        let base_guess = ptr.cast::<u8>().sub(16);
        let total = base_guess.cast::<usize>().read();
        let a = base_guess.cast::<usize>().add(1).read();
        let layout = Layout::from_size_align(total, a).unwrap();
        dealloc(ptr.cast::<u8>().sub(a), layout);
    }
}

/// # Safety
/// Test-only no-op TS stemmer stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_ts_stem(
    _ts: *mut c_void,
    _w: *mut c_char,
    len: c_int,
    out_len: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `out_len`.
    unsafe { *out_len = len };
    SiftStatus::Ok
}

/// # Safety
/// Test-only regex compile stub (validates with `sift_bm25::dict::nfa::Nfa::compile_regex`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_host_regex_compile(
    pat: *const c_char,
    len: c_int,
    loc: c_int,
    out_re: *mut *mut c_void,
    out_nothing: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `pat` holds `len` bytes.
    let bytes = unsafe { slice::from_raw_parts(pat.cast::<u8>(), len.max(0) as usize) };
    // SAFETY: output pointers are writable.
    unsafe {
        *out_re = ptr::null_mut();
        *out_nothing = false;
    }
    if let Some(nfa) = sift_bm25::dict::nfa::Nfa::compile_regex(bytes) {
        let boxed = Box::into_raw(Box::new(nfa));
        // SAFETY: `out_re` is writable.
        unsafe { *out_re = boxed.cast::<c_void>() };
        SiftStatus::Ok
    } else {
        // SAFETY: `err` is writable or null.
        if let Some(eb) = unsafe { err.as_mut() } {
            eb.set(
                SiftStatus::ErrSyntax,
                &format!("sift query: invalid regular expression at position {loc}"),
                "",
                "",
            );
        }
        SiftStatus::ErrSyntax
    }
}

/// # Safety
/// Test-only regex exec stub matching `sift_bm25_host_regex_compile`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_host_regex_exec(
    re: *mut c_void,
    s: *const c_char,
    len: c_int,
    out_match: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `re` is a boxed `Nfa` from `sift_bm25_host_regex_compile`.
    let matched = if let Some(nfa) = unsafe { re.cast::<sift_bm25::dict::nfa::Nfa>().as_ref() } {
        // SAFETY: `s` holds `len` readable bytes.
        let bytes = unsafe { slice::from_raw_parts(s.cast::<u8>(), len.max(0) as usize) };
        nfa.matches(bytes)
    } else {
        false
    };
    // SAFETY: `out_match` is writable.
    unsafe { *out_match = matched };
    SiftStatus::Ok
}

/// # Safety
/// Test-only shortest float formatter matching C `%g` for common boost values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_host_float_shortest(f: f32, buf: *mut c_char) {
    let s = format!("{f}");
    let bytes = s.as_bytes();
    let take = bytes.len().min(31);
    // SAFETY: `buf` has 32 writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), buf.cast::<u8>(), take);
        *buf.add(take) = 0;
    }
}

#[test]
fn bm25_analyze_config_tokenize_doc_and_prefixes() {
    let mut cfg = MaybeUninit::<SiftAnalyzerConfig>::zeroed();
    // SAFETY: valid uninit pointer passed to `sift_analyzer_config_default`.
    unsafe { sift_analyzer_config_default(cfg.as_mut_ptr()) };
    // SAFETY: initialized above.
    let mut cfg = unsafe { cfg.assume_init() };
    assert!(cfg.case_fold && cfg.accent_fold && cfg.stemmer == 0);

    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: valid C strings and config pointer.
    let st = unsafe { sift_rs_analyze_validate_fields(c"title,body".as_ptr(), 14, &mut eb) };
    assert_eq!(st, SiftStatus::Ok);
    // SAFETY: valid invalid field name.
    let st_bad = unsafe { sift_rs_analyze_validate_fields(c"BadName".as_ptr(), 14, &mut eb) };
    assert_eq!(st_bad, SiftStatus::ErrInvalidParam);

    // SAFETY: valid pointers.
    unsafe {
        sift_analyzer_config_set_stemmer(&mut cfg, c"en".as_ptr());
        assert_eq!(sift_analyze_stemmer(c"english".as_ptr()), 1);
        assert_eq!(
            sift_rs_analyzer_config_set_synthetic(&mut cfg, 3, c"title,body".as_ptr(), 14, &mut eb),
            SiftStatus::Ok
        );
    }
    let mut cfg2 = cfg;
    // SAFETY: valid pointers.
    unsafe {
        assert!(sift_analyzer_config_agrees(&cfg, &cfg2));
        sift_analyzer_config_set_keyword(&mut cfg2, true);
        assert!(!sift_analyzer_config_agrees(&cfg, &cfg2));
    }

    // SAFETY: valid config; drops cleanly at end of test.
    let an = unsafe { sift_rs_analyzer_create(&cfg, true, ptr::null_mut()) };
    assert!(!an.is_null());
    // SAFETY: valid analyzer pointer.
    unsafe {
        assert_eq!(sift_analyzer_prefix_len(an), 3);
        assert_eq!(sift_analyzer_nfields(an), 2);
        assert_eq!(sift_analyzer_field(an, c"TITLE".as_ptr(), 5), 1);
        assert_eq!(sift_analyzer_field(an, c"body".as_ptr(), 4), 2);
        sift_analyzer_set_positions(an, true);
    }

    // Stem + hash checks
    let mut word = *b"running";
    // SAFETY: mutable buffer of 7 bytes.
    let slen = unsafe { sift_analyze_stem_en(word.as_mut_ptr().cast::<c_char>(), 7) };
    assert_eq!(&word[..slen as usize], b"run");
    // SAFETY: valid static byte slice.
    let h64 = unsafe { sift_term_hash64(c"hospitality".as_ptr(), 11) };
    // SAFETY: valid static byte slice.
    let h32 = unsafe { sift_term_hash(c"hospitality".as_ptr(), 11) };
    assert_eq!(h32, (h64 >> 32) as u32);

    // Tokenize + streaming next + fold + doc bag
    let lim = SiftBm25Limits::default();
    let doc = "Café Straße\x1DRunning fast";
    let mut toks: *mut SiftToken = ptr::null_mut();
    let mut ntok: c_int = 0;
    // SAFETY: valid pointers.
    let st = unsafe {
        sift_rs_analyze_tokens(
            an,
            doc.as_ptr().cast::<c_char>(),
            doc.len() as c_int,
            &lim,
            &mut toks,
            &mut ntok,
            &mut eb,
        )
    };
    assert_eq!(st, SiftStatus::Ok);
    assert_eq!(ntok, 4);

    let mut ts = MaybeUninit::<SiftTokenStream>::zeroed();
    let mut tok = MaybeUninit::<SiftToken>::zeroed();
    let mut stream_cnt = 0;
    // SAFETY: valid pointers.
    unsafe {
        sift_analyze_begin(
            ts.as_mut_ptr(),
            doc.as_ptr().cast::<c_char>(),
            doc.len() as c_int,
        );
        let ts_ref = ts.assume_init_mut();
        loop {
            let mut has_next = false;
            assert_eq!(
                sift_rs_analyze_next(an, ts_ref, tok.as_mut_ptr(), &lim, &mut has_next, &mut eb),
                SiftStatus::Ok
            );
            if !has_next {
                break;
            }
            stream_cnt += 1;
        }
    }
    assert_eq!(stream_cnt, 4);

    let mut fold_out: *mut c_char = ptr::null_mut();
    let mut fold_len: c_int = 0;
    // SAFETY: valid pointers.
    unsafe {
        assert_eq!(
            sift_rs_analyze_fold(
                an,
                "Café".as_ptr().cast::<c_char>(),
                5,
                &lim,
                &mut fold_out,
                &mut fold_len,
                &mut eb
            ),
            SiftStatus::Ok
        );
        assert_eq!(
            slice::from_raw_parts(fold_out.cast::<u8>(), fold_len as usize),
            b"cafe"
        );
    }

    let mut terms: *mut SiftTermFreq = ptr::null_mut();
    let mut dl: u32 = 0;
    let mut nterms: c_int = 0;
    // SAFETY: valid pointers.
    unsafe {
        assert_eq!(
            sift_rs_analyze_doc(
                an,
                doc.as_ptr().cast::<c_char>(),
                doc.len() as c_int,
                &lim,
                &mut terms,
                &mut dl,
                &mut nterms,
                &mut eb
            ),
            SiftStatus::Ok
        );
        assert_eq!(dl, 4);
        assert!(nterms > 4);
        let mut fdl = [0u16; 2];
        sift_rs_field_dl(terms, nterms, 2, fdl.as_mut_ptr(), u32::from(u16::MAX));
        assert_eq!(fdl, [2, 2]);
        let mut enc_buf: [c_char; 255] = [0; 255];
        let elen =
            sift_rs_term_encode_field(enc_buf.as_mut_ptr(), 1, c"cafe".as_ptr(), 4, true, 255);
        assert_eq!(elen, 5);
        let mut expanded: *mut SiftTermFreq = ptr::null_mut();
        let mut nexp: c_int = 0;
        assert_eq!(
            sift_rs_analyzer_expand_prefixes(
                an,
                terms,
                nterms,
                &lim,
                &mut expanded,
                &mut nexp,
                &mut eb
            ),
            SiftStatus::Ok
        );
        assert_eq!(nexp, nterms);
        sift_analyzer_reset(an);
        sift_rs_analyzer_drop(an.cast::<c_void>());
    }
}

#[test]
fn bm25_fst_streaming_build_lookup_and_scan() {
    extern "C" fn const_hash(_p: *const u8, _n: usize) -> u64 {
        42
    }

    let b = sift_rs_fst_builder_new();
    let mut eb = SiftErrBuf::zeroed();
    let mut payload = Vec::new();
    let items: &[(&[u8], u64)] = &[
        (b"apple", 1),
        (b"apply", 2),
        (b"banana", 3),
        (b"cat", 4),
        (b"caterpillar", 5),
    ];
    // SAFETY: valid FST builder pointer and static slices.
    unsafe {
        sift_rs_fst_builder_set_hash(b, Some(const_hash));
        for &(t, v) in items {
            assert_eq!(
                sift_rs_fst_builder_add(
                    b,
                    t.as_ptr().cast::<c_char>(),
                    t.len() as c_int,
                    v,
                    &mut eb
                ),
                SiftStatus::Ok
            );
        }
        assert!(sift_rs_fst_builder_bytes(b) > 24);
        sift_rs_fst_builder_seal(b);
        let mut ptr: *mut u8 = ptr::null_mut();
        let mut len = 0usize;
        let mut cap = 0usize;
        sift_rs_fst_builder_take_chunk(b, &mut ptr, &mut len, &mut cap);
        payload.extend_from_slice(slice::from_raw_parts(ptr, len));
        sift_rs_vec_u8_free(ptr, len, cap);
        sift_rs_fst_builder_drop(b);
    }

    let mut fst = SiftFst {
        data: ptr::null(),
        len: 0,
        root_off: 0,
    };
    // SAFETY: `payload` stays alive for the test.
    unsafe {
        assert_eq!(
            sift_rs_fst_open_mem(payload.as_ptr(), payload.len() as u64, &mut fst, &mut eb),
            SiftStatus::Ok
        );
        for &(t, expected) in items {
            let mut got = 0u64;
            assert!(sift_fst_lookup(
                &fst,
                t.as_ptr().cast::<c_char>(),
                t.len() as c_int,
                &mut got
            ));
            assert_eq!(got, expected);
        }
        let mut missing = 0u64;
        assert!(!sift_fst_lookup(&fst, c"zebra".as_ptr(), 5, &mut missing));

        // Prefix scan for "app*" -> blocks [1, 2]
        let mut pfx_buf = *b"app\0";
        let leaf = SiftQNode {
            kind: 1, // SQ_PREFIX
            boost: 1.0,
            loc: 1,
            fuzzy: 0,
            text: pfx_buf.as_mut_ptr().cast::<c_char>(),
            textlen: 3,
            nterms: 0,
            terms: ptr::null_mut(),
            termlens: ptr::null_mut(),
            offs: ptr::null_mut(),
            nchild: 0,
            child: ptr::null_mut(),
            fieldname: ptr::null_mut(),
            field: 0,
            gram: false,
            leafno: 0,
            re: ptr::null_mut(),
            headlen: 0,
            tail: ptr::null_mut(),
            ntail: 0,
        };
        let mut blks: *mut u64 = ptr::null_mut();
        let mut nblks = 0usize;
        let mut handled = false;
        assert_eq!(
            sift_rs_fst_scan_collect(&fst, &leaf, 0, &mut blks, &mut nblks, &mut handled, &mut eb),
            SiftStatus::Ok
        );
        assert!(handled);
        assert_eq!(slice::from_raw_parts(blks, nblks), &[1, 2]);
        sift_host_free(blks.cast::<c_void>());
    }
}

#[test]
fn bm25_query_parse_analyze_weigh_deparse_and_doc_match() {
    let mut cfg = MaybeUninit::<SiftAnalyzerConfig>::zeroed();
    let mut eb = SiftErrBuf::zeroed();
    let lim = SiftBm25Limits::default();
    // SAFETY: valid pointers.
    let an = unsafe {
        sift_analyzer_config_default(cfg.as_mut_ptr());
        let cfg = cfg.assume_init_mut();
        assert_eq!(
            sift_rs_analyzer_config_set_synthetic(cfg, 0, c"title,body".as_ptr(), 14, &mut eb),
            SiftStatus::Ok
        );
        sift_rs_analyzer_create(cfg, true, ptr::null_mut())
    };

    let qtext = r#"title:"fast search"^2 AND body:eng* AND NOT legacy~1"#;
    let mut raw: *mut SiftQuery = ptr::null_mut();
    let mut analyzed: *mut SiftQuery = ptr::null_mut();
    // SAFETY: valid pointers and active allocator stubs.
    unsafe {
        assert_eq!(
            sift_rs_query_parse(
                qtext.as_ptr().cast::<c_char>(),
                qtext.len() as c_int,
                &lim,
                true,
                &mut raw,
                &mut eb
            ),
            SiftStatus::Ok
        );
        assert_eq!(
            sift_rs_query_analyze(raw, an, &lim, &mut analyzed, &mut eb),
            SiftStatus::Ok
        );
        assert!((*analyzed).analyzed && (*analyzed).needs_recheck);

        let mut dep: *mut c_char = ptr::null_mut();
        assert_eq!(
            sift_rs_query_deparse(analyzed, true, &mut dep, &mut eb),
            SiftStatus::Ok
        );
        let dep_s = CStr::from_ptr(dep).to_str().unwrap();
        assert!(dep_s.contains("title:\"fast search\"^2"));

        let ok_doc = "Fast Search\x1Dengine";
        let bad_doc = "Fast Search\x1Dengine legacx";
        let mut matched = false;
        assert_eq!(
            sift_rs_query_match_doc(
                analyzed,
                an,
                ok_doc.as_ptr().cast::<c_char>(),
                ok_doc.len() as c_int,
                &lim,
                &mut matched,
                &mut eb
            ),
            SiftStatus::Ok
        );
        assert!(matched);
        assert_eq!(
            sift_rs_query_match_doc(
                analyzed,
                an,
                bad_doc.as_ptr().cast::<c_char>(),
                bad_doc.len() as c_int,
                &lim,
                &mut matched,
                &mut eb
            ),
            SiftStatus::Ok
        );
        assert!(!matched);

        // SiftDoc open/recheck/term_tf/field_dl/leaf_tf
        let mut doc_ptr = ptr::null_mut();
        assert_eq!(
            sift_rs_doc_open(
                an,
                ok_doc.as_ptr().cast::<c_char>(),
                ok_doc.len() as c_int,
                &lim,
                &mut doc_ptr,
                &mut eb
            ),
            SiftStatus::Ok
        );
        assert_eq!(sift_doc_ntokens(doc_ptr), 3);
        assert_eq!(sift_doc_field_dl(doc_ptr, 1), 2);
        assert_eq!(sift_doc_field_dl(doc_ptr, 2), 1);
        assert_eq!(sift_rs_doc_term_tf(doc_ptr, c"fast".as_ptr(), 4, 255), 1);
        assert_eq!(
            sift_rs_doc_recheck(analyzed, doc_ptr, 255, &mut matched, &mut eb),
            SiftStatus::Ok
        );
        assert!(matched);
        assert_eq!(
            sift_rs_doc_match(doc_ptr, (*analyzed).root, 255, &mut matched, &mut eb),
            SiftStatus::Ok
        );
        assert!(matched);
        let mut ltf = 0;
        let first_child = *(*(*analyzed).root).child;
        assert_eq!(
            sift_rs_doc_leaf_tf(doc_ptr, first_child, 255, &mut ltf, &mut eb),
            SiftStatus::Ok
        );
        sift_rs_doc_drop(doc_ptr.cast::<c_void>());

        // parse_any + weigh + fuzzy_prepare + leaf_match + dead_prefix
        let qs = [c"alpha".as_ptr(), c"beta".as_ptr()];
        let qlens: [c_int; 2] = [5, 4];
        let mut any_q: *mut SiftQuery = ptr::null_mut();
        assert_eq!(
            sift_rs_query_parse_any(
                qs.as_ptr(),
                qlens.as_ptr(),
                2,
                &lim,
                true,
                &mut any_q,
                &mut eb
            ),
            SiftStatus::Ok
        );
        let fnames = [c"title".as_ptr(), c"body".as_ptr()];
        let fweights = [3.0f64, 1.0f64];
        assert_eq!(
            sift_rs_query_weigh(
                any_q,
                2,
                fnames.as_ptr(),
                fweights.as_ptr(),
                &lim,
                true,
                &mut eb
            ),
            SiftStatus::Ok
        );
        assert_eq!((*any_q).nleaves, 4);

        let mut fz_buf = *b"search\0";
        let mut fz_tail = ['e', 'a', 'r', 'c', 'h'].map(u32::from);
        let fz = SiftQNode {
            kind: 4, // SQ_FUZZY
            boost: 1.0,
            loc: 1,
            fuzzy: 1,
            text: fz_buf.as_mut_ptr().cast::<c_char>(),
            textlen: 6,
            nterms: 0,
            terms: ptr::null_mut(),
            termlens: ptr::null_mut(),
            offs: ptr::null_mut(),
            nchild: 0,
            child: ptr::null_mut(),
            fieldname: ptr::null_mut(),
            field: 0,
            gram: false,
            leafno: 0,
            re: ptr::null_mut(),
            headlen: 1,
            tail: fz_tail.as_mut_ptr(),
            ntail: 5,
        };
        assert_eq!(
            sift_rs_query_leaf_match(&fz, c"serch".as_ptr(), 5, true, &mut matched, &mut eb),
            SiftStatus::Ok
        );
        assert!(matched);
        assert!(sift_rs_query_leaf_dead_prefix(&fz, c"szzzzzz".as_ptr(), 7, true) > 0);

        sift_rs_analyzer_drop(an.cast::<c_void>());
    }
}

#[test]
fn bm25_bmw128_live2_and_posblk_roundtrip() {
    let mut eb = SiftErrBuf::zeroed();
    let cpu_scalar = SiftRsCpu {
        flags: 0,
        detected: SIFT_SIMD_SCALAR,
        active: SIFT_SIMD_SCALAR,
    };
    let arr: Vec<SiftBmw128> = (0..19u16)
        .map(|i| SiftBmw128 {
            max_tf: ((i % 7) + 1) as u8,
            flags: 0,
            min_dl: 10 + i * 5,
        })
        .collect();
    // SAFETY: valid CPU & BMW128 slice.
    let scalar_ub = unsafe {
        assert_eq!(sift_rs_init(&cpu_scalar, &mut eb), SiftStatus::Ok);
        sift_post_init();
        sift_post_bmw128_ub_scan(arr.as_ptr(), arr.len() as u32, 0.3, 0.015, 2.5)
    };
    let cpu_avx2 = SiftRsCpu {
        flags: sift_abi::SIFT_CPU_AVX2,
        detected: SIFT_SIMD_AVX2,
        active: SIFT_SIMD_AVX2,
    };
    if std::is_x86_feature_detected!("avx2") {
        // SAFETY: `cpu_avx2` is a valid stack snapshot and AVX2 is verified present.
        let avx2_ub = unsafe {
            sift_rs_cpu_rebind(&cpu_avx2);
            sift_post_bmw128_ub_scan(arr.as_ptr(), arr.len() as u32, 0.3, 0.015, 2.5)
        };
        assert_eq!(scalar_ub.to_bits(), avx2_ub.to_bits());
    }

    // Live2 BND2 checksum + apply_bounds
    let entry = SiftLive2BoundEntryC {
        post_off: 4096,
        sb: 7,
        pad: 0,
        blk: [100; 16],
    };
    let disk = [120u8; 16];
    let mut out_blk = [0u8; 16];
    // SAFETY: valid stack structs.
    unsafe {
        let cksum = sift_live2_bounds_checksum(&entry, 1);
        assert_ne!(cksum, 0);
        assert!(sift_rs_live2_apply_bounds(
            &entry,
            1,
            4096,
            7,
            disk.as_ptr(),
            out_blk.as_mut_ptr()
        ));
        assert_eq!(out_blk, [100u8; 16]);
        assert!(!sift_rs_live2_apply_bounds(
            &entry,
            1,
            4096,
            8,
            disk.as_ptr(),
            out_blk.as_mut_ptr()
        ));
    }

    // PosBlk encode -> open -> get -> record_vec roundtrip
    let postings: &[&[u32]] = &[&[3], &[1, 5, 19], &[0, 2, 100, 101], &[42]];
    let mut raw = Vec::new();
    for &ps in postings {
        raw.extend_from_slice(&encode_pos_record(ps));
    }
    let mut enc_ptr: *mut u8 = ptr::null_mut();
    let mut enc_len = 0usize;
    let mut enc_cap = 0usize;
    // SAFETY: valid pointers.
    unsafe {
        assert_eq!(
            sift_rs_posblk_encode(
                raw.as_ptr(),
                raw.len(),
                postings.len() as u32,
                &mut enc_ptr,
                &mut enc_len,
                &mut enc_cap,
                &mut eb
            ),
            SiftStatus::Ok
        );
        let mut padded = Vec::with_capacity(enc_len + 8);
        padded.extend_from_slice(slice::from_raw_parts(enc_ptr, enc_len));
        padded.resize(enc_len + 8, 0);
        sift_rs_vec_u8_free(enc_ptr, enc_len, enc_cap);

        let mut bk = MaybeUninit::<SiftPosBlk>::zeroed().assume_init();
        assert!(sift_posblk_open(
            &mut bk,
            padded.as_ptr(),
            enc_len as u32,
            postings.len() as u32
        ));
        let mut rebuilt = Vec::new();
        for (i, &exp) in postings.iter().enumerate() {
            assert_eq!(bk.cnt[i] as usize, exp.len());
            let mut got = vec![0u32; exp.len()];
            assert!(sift_posblk_get(&mut bk, i as u32, got.as_mut_ptr()));
            assert_eq!(got, exp);

            let mut rp: *mut u8 = ptr::null_mut();
            let mut rl = 0usize;
            let mut rc = 0usize;
            assert!(sift_rs_posblk_record_vec(
                &mut bk, i as u32, &mut rp, &mut rl, &mut rc
            ));
            rebuilt.extend_from_slice(slice::from_raw_parts(rp, rl));
            sift_rs_vec_u8_free(rp, rl, rc);
        }
        assert_eq!(rebuilt, raw);
    }
}
