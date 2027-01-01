//! FFI integration tests covering `sift-ffi::bm25_engine`:
//! analyzer, FST1, SiftQL query/match/doc, BMW128 + BND2 live bounds, and PosBlk.

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_bm25::dict::fst::FstView;
use sift_pg_base::abi::consts_shared::SIFT_BLKS_PER_SB;
use sift_pg_base::zero::FromZeros;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{HostMemCtx, HostMemTracker, SIFT_SIMD_AVX2, SIFT_SIMD_SCALAR, SiftErrBuf, SiftRsCpu, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_bm25::analyze::{encode_pos_record, term_encode_field_lim};
use sift_pg_bm25::analyze::{RsAnalyzer, field_lengths};
use sift_pg_bm25::analyze_api::validate_fields;
use sift_pg_bm25::bmw128::{
    SiftLive2BoundEntryC, sift_live2_bounds_checksum, sift_post_bmw128_ub_scan, sift_post_init,
    sift_rs_live2_apply_bounds,
};
use sift_pg_bm25::fst::{
    sift_rs_fst_builder_add, sift_rs_fst_builder_bytes, sift_rs_fst_builder_drop, sift_rs_fst_builder_new,
    sift_rs_fst_builder_seal, sift_rs_fst_builder_set_hash, sift_rs_fst_builder_take_chunk,
};
use sift_pg_bm25::posblk::{
    sift_posblk_get, sift_posblk_open, sift_rs_posblk_encode, sift_rs_posblk_record_vec, sift_rs_vec_u8_free,
};
use sift_pg_bm25::query::{
    sift_rs_query_analyze, sift_rs_query_deparse, sift_rs_query_parse, sift_rs_query_parse_any, sift_rs_query_weigh,
};
use sift_pg_bm25::query_match::{
    sift_doc_field_dl, sift_doc_ntokens, sift_rs_doc_drop, sift_rs_doc_leaf_tf, sift_rs_doc_match, sift_rs_doc_open,
    sift_rs_doc_recheck, sift_rs_doc_term_tf, sift_rs_query_leaf_dead_prefix, sift_rs_query_leaf_match,
    sift_rs_query_match_doc,
};
use sift_pg_bm25::{SiftAnalyzerConfig, SiftBm25Limits, SiftBmw128, SiftPosBlk, SiftQNode, SiftQuery};
use sift_pg_runtime::sift_rs_cpu_rebind;
use sift_rs::sift_rs_init;

// Test-only host callback stubs (no PG/SQLite runtime needed).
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
    let raw = unsafe { if zero { alloc_zeroed(layout) } else { alloc(layout) } };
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

#[unsafe(no_mangle)]
extern "C" fn sift_host_limit_get(_name: *const c_char, def: i64) -> i64 {
    def
}

#[unsafe(no_mangle)]
extern "C" fn bm25a_ts_register_hooks(
    _inval: unsafe extern "C" fn(u64, c_int, u32),
    _oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    _evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
    _bytes: unsafe extern "C" fn(*mut c_void) -> usize,
) {
}

#[unsafe(no_mangle)]
extern "C" fn sift_bm25_raise_err(status: SiftStatus, _err: *const SiftErrBuf) -> ! {
    panic!("the server would raise {status:?}")
}

#[unsafe(no_mangle)]
extern "C" fn bm25_pg_lexize(_request: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    SiftStatus::ErrUnsupported
}

#[unsafe(no_mangle)]
extern "C" fn bm25_pg_config_map(_request: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    SiftStatus::ErrUnsupported
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pfree(ptr: *mut c_void) {
    unsafe { sift_host_free(ptr) };
}

/// The `PG_TRY` frame of the server: without one, a thunk cannot raise.
#[unsafe(no_mangle)]
unsafe extern "C" fn sift_bm25_host_try(
    thunk: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: the caller passes a thunk with its own argument.
    unsafe { thunk(arg) };
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
extern "C" fn check_stack_depth() {}

#[unsafe(no_mangle)]
extern "C" fn sift_bm25_pg_regex(
    _op: i64,
    _len: *mut i64,
    _input: *mut c_void,
    _output: *mut *mut c_void,
    _code: *mut i64,
    _backref: *mut bool,
    _message: *mut c_void,
    _capacity: u64,
    _matched: *mut bool,
    _prefix_len: *mut i64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    SiftStatus::ErrUnsupported
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sift_bm25_pg_float(value: f64, output: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    let buf = output.cast::<c_char>();
    let s = format!("{}", value as f32);
    let bytes = s.as_bytes();
    let take = bytes.len().min(31);
    // SAFETY: `buf` has 32 writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), buf.cast::<u8>(), take);
        *buf.add(take) = 0;
    }
    SiftStatus::Ok
}

fn analyzer(prefix_len: u8, fields: &[u8]) -> RsAnalyzer {
    let mut config = SiftAnalyzerConfig::default();
    config.set_prefix_len(prefix_len);
    config.set_fields(fields, 14).unwrap();
    RsAnalyzer::new(config, true, None)
}

#[test]
fn bm25_analyzer_options() {
    let config = SiftAnalyzerConfig::default();
    assert!(config.case_fold && config.accent_fold && config.stemmer_name().is_empty());

    let mut stemmed = config;
    stemmed.set_stemmer(b"english");
    assert_eq!(stemmed.stemmer_name(), b"en");
    assert!(!stemmed.agrees(&config));
    let mut keyword = config;
    keyword.set_keyword(true);
    assert!(!keyword.agrees(&config));
    keyword.set_keyword(false);
    assert!(keyword.agrees(&config) && keyword.hash == config.hash);
    stemmed.set_stemmer(b"my_config");
    assert_eq!(stemmed.text_search_config(), Some(&b"my_config"[..]));
}

#[test]
fn bm25_field_names() {
    const FOURTEEN: &str = "f1,f2,f3,f4,f5,f6,f7,f8,f9,f10,f11,f12,f13,f14";
    for (names, valid) in [
        ("a,b", true),
        ("a", true),
        ("a,b,", false),
        (",a", false),
        ("a,,b", false),
        ("a,a", false),
        ("BadName", false),
        (FOURTEEN, true),
        (&format!("{FOURTEEN},"), false),
    ] {
        assert_eq!(validate_fields(names.as_bytes()).is_ok(), valid, "{names}");
    }
    assert!(SiftAnalyzerConfig::default().set_fields(format!("{FOURTEEN},").as_bytes(), 14).is_err());
}

#[test]
fn bm25_analyzer_reads_a_document() {
    let mut analyzer = analyzer(3, b"title,body");
    analyzer.set_positions(true);
    let text = "Caf\u{e9} Stra\u{df}e\x1DRunning fast".as_bytes();
    let tokens = analyzer.tokens(text).unwrap();
    assert_eq!(
        tokens.iter().map(|token| token.term.as_slice()).collect::<Vec<_>>(),
        [&b"cafe"[..], b"strasse", b"running", b"fast"]
    );
    assert_eq!(analyzer.fold("Caf\u{e9}".as_bytes()).unwrap(), b"cafe");

    let mut expander = self::analyzer(3, b"title,body");
    let document = analyzer.document(text, None).unwrap().unwrap();
    assert_eq!(document.length, 4);
    let mut lengths = [0; 2];
    field_lengths(document.terms, &mut lengths);
    assert_eq!(lengths, [2, 2]);
    let count = document.terms.len();
    assert_eq!(expander.expand_prefixes(document.terms).unwrap().len(), count);
}

#[test]
fn bm25_analyzer_adds_the_unique_term() {
    let mut analyzer = analyzer(0, b"");
    let document = analyzer.document(b"", Some(42)).unwrap().unwrap();
    assert_eq!((document.length, document.terms.len()), (1, 1));
    assert_eq!(document.terms[0].term(), [0, 0, 0, 0, 0, 0, 0, 0, 42]);
    let document = analyzer.document(b"one two", Some(7)).unwrap().unwrap();
    assert_eq!((document.length, document.terms.len()), (2, 3));
    assert!(document.terms.is_sorted_by_key(|term| (term.hash, term.term())));
}

#[test]
fn bm25_analyzer_budget() {
    let mut analyzer = analyzer(0, b"");
    analyzer.set_budget(100);
    assert!(analyzer.document(&[b'x'; 101], None).unwrap().is_none());
    assert!(analyzer.document(b"one two three four five", None).unwrap().is_none());
    assert_eq!(analyzer.document(b"one", None).unwrap().unwrap().terms.len(), 1);
}

#[test]
fn bm25_long_words_of_fields_stay_apart() {
    let mut analyzer = analyzer(0, b"a,b");
    let text = [&[b'x'; 300][..], b"\x1D", &[b'y'; 300]].concat();
    let long = analyzer.tokens(&text[..300]).unwrap().remove(0).term;
    assert_eq!(long.len(), SIFT_MAX_TERM_BYTES);
    let encode = |field, word: &[u8]| term_encode_field_lim(field, word, true, SIFT_MAX_TERM_BYTES);
    let encoded = encode(1, &long);
    let document = analyzer.document(&text, None).unwrap().unwrap();
    assert!(document.terms.iter().any(|term| term.term() == encoded));
    let mut lengths = [0; 2];
    field_lengths(document.terms, &mut lengths);
    assert_eq!(lengths, [1, 1]);
    let other = [&[b'x'; 299][..], b"z"].concat();
    assert_eq!(encode(1, &other).len(), SIFT_MAX_TERM_BYTES);
    assert_ne!(encode(1, &other), encoded);
    assert_eq!(encode(2, b"ab"), b"\x11ab");
}

#[test]
fn bm25_word_that_folds_past_the_limit_is_hashed() {
    let analyzer = analyzer(0, b"");
    let folded = |c: char| analyzer.fold(c.to_string().as_bytes()).unwrap().len();
    let growing = ('\u{80}'..'\u{30000}')
        .find(|&c| {
            let text = c.to_string();
            (5..=9).contains(&folded(c))
                && folded(c) >= text.len() + 3
                && matches!(&analyzer.tokens(text.as_bytes()).unwrap()[..], [token] if token.term.len() == folded(c))
        })
        .unwrap();
    let term = |tail: &str| {
        let word = "a".repeat(256 - folded(growing)) + &growing.to_string() + &tail.repeat(10);
        let mut tokens = analyzer.tokens(word.as_bytes()).unwrap();
        assert_eq!(tokens.len(), 1);
        tokens.remove(0).term
    };
    let (first, second) = (term("b"), term("c"));
    assert!(first[..first.len() - 16].ends_with("\u{ffff}".as_bytes()));
    assert_ne!(first, second);
}

#[test]
fn bm25_fst_streaming_build_lookup_and_scan() {
    fn const_hash(_p: *const u8, _n: usize) -> u64 {
        42
    }

    let b = sift_rs_fst_builder_new();
    let mut payload = Vec::new();
    let items: &[(&[u8], u64)] = &[(b"apple", 1), (b"apply", 2), (b"banana", 3), (b"cat", 4), (b"caterpillar", 5)];
    // SAFETY: valid FST builder pointer and static slices.
    unsafe {
        sift_rs_fst_builder_set_hash(b, Some(const_hash));
        for &(t, v) in items {
            assert!(sift_rs_fst_builder_add(b, t.as_ptr().cast::<c_char>(), t.len() as i32, v).is_ok());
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

    let fst = FstView::open_slice(&payload).unwrap();
    for &(term, expected) in items {
        assert_eq!(fst.lookup(term), Some(expected));
    }
    assert_eq!(fst.lookup(b"zebra"), None);
    let mut blocks = Vec::new();
    fst.scan_prefix(b"app", None, &mut |block| {
        blocks.push(block);
        true
    });
    assert_eq!(blocks, [1, 2]);
}

#[test]
fn bm25_query_parse_analyze_weigh_deparse_and_doc_match() {
    let mut eb = SiftErrBuf::default();
    let lim = SiftBm25Limits::default();
    let mut an = analyzer(0, b"title,body");
    let an = &raw mut an;

    let qtext = r#"title:"fast search"^2 AND body:eng* AND NOT legacy~1"#;
    let mut raw: *mut SiftQuery = ptr::null_mut();
    let mut analyzed: *mut SiftQuery = ptr::null_mut();
    // SAFETY: valid pointers and active allocator stubs.
    unsafe {
        assert!(sift_rs_query_parse(qtext.as_ptr().cast::<c_char>(), qtext.len() as i32, &lim, true, &mut raw).is_ok());
        assert!(sift_rs_query_analyze(raw, an, &lim, &mut analyzed).is_ok());
        assert!((*analyzed).analyzed && (*analyzed).needs_recheck);

        let mut dep: *mut c_char = ptr::null_mut();
        assert!(sift_rs_query_deparse(analyzed, true, &mut dep).is_ok());
        let dep_s = CStr::from_ptr(dep).to_str().unwrap();
        assert!(dep_s.contains("title:\"fast search\"^2"));

        let ok_doc = "Fast Search\x1Dengine";
        let bad_doc = "Fast Search\x1Dengine legacx";
        let mut matched = false;
        assert!(
            sift_rs_query_match_doc(
                analyzed,
                an,
                ok_doc.as_ptr().cast::<c_char>(),
                ok_doc.len() as i32,
                &lim,
                &mut matched
            )
            .is_ok()
        );
        assert!(matched);
        assert!(
            sift_rs_query_match_doc(
                analyzed,
                an,
                bad_doc.as_ptr().cast::<c_char>(),
                bad_doc.len() as i32,
                &lim,
                &mut matched
            )
            .is_ok()
        );
        assert!(!matched);

        // SiftDoc open/recheck/term_tf/field_dl/leaf_tf
        let mut doc_ptr = ptr::null_mut();
        assert!(sift_rs_doc_open(an, ok_doc.as_ptr().cast::<c_char>(), ok_doc.len() as i32, &mut doc_ptr).is_ok());
        assert_eq!(sift_doc_ntokens(doc_ptr), 3);
        assert_eq!(sift_doc_field_dl(doc_ptr, 1), 2);
        assert_eq!(sift_doc_field_dl(doc_ptr, 2), 1);
        assert_eq!(sift_rs_doc_term_tf(doc_ptr, c"fast".as_ptr(), 4, 255), 1);
        assert_eq!(sift_rs_doc_recheck(analyzed, doc_ptr, 255, &mut matched, &mut eb), SiftStatus::Ok);
        assert!(matched);
        assert_eq!(sift_rs_doc_match(doc_ptr, (*analyzed).root, 255, &mut matched, &mut eb), SiftStatus::Ok);
        assert!(matched);
        let mut ltf = 0;
        let first_child = *(*(*analyzed).root).child;
        assert_eq!(sift_rs_doc_leaf_tf(doc_ptr, first_child, 255, &mut ltf, &mut eb), SiftStatus::Ok);
        sift_rs_doc_drop(doc_ptr.cast::<c_void>());

        // parse_any + weigh + fuzzy_prepare + leaf_match + dead_prefix
        let qs = [c"alpha".as_ptr(), c"beta".as_ptr()];
        let qlens: [c_int; 2] = [5, 4];
        let mut any_q: *mut SiftQuery = ptr::null_mut();
        assert!(sift_rs_query_parse_any(qs.as_ptr(), qlens.as_ptr(), 2, &lim, true, &mut any_q).is_ok());
        let fnames = [c"title".as_ptr(), c"body".as_ptr()];
        let fweights = [3.0f64, 1.0f64];
        assert_eq!(
            sift_rs_query_weigh(any_q, 2, fnames.as_ptr(), fweights.as_ptr(), &lim, true, &mut eb),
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
        assert_eq!(sift_rs_query_leaf_match(&fz, c"serch".as_ptr(), 5, true, &mut matched, &mut eb), SiftStatus::Ok);
        assert!(matched);
        assert!(sift_rs_query_leaf_dead_prefix(&fz, c"szzzzzz".as_ptr(), 7, true) > 0);
    }
}

#[test]
fn bm25_bmw128_live2_and_posblk_roundtrip() {
    let mut eb = SiftErrBuf::default();
    let cpu_scalar = SiftRsCpu { flags: 0, detected: SIFT_SIMD_SCALAR, active: SIFT_SIMD_SCALAR };
    let arr: Vec<SiftBmw128> =
        (0..19u16).map(|i| SiftBmw128 { max_tf: ((i % 7) + 1) as u8, flags: 0, min_dl: 10 + i * 5 }).collect();
    // SAFETY: valid CPU & BMW128 slice.
    let scalar_ub = unsafe {
        assert_eq!(sift_rs_init(&cpu_scalar, &mut eb), SiftStatus::Ok);
        sift_post_init();
        sift_post_bmw128_ub_scan(arr.as_ptr(), arr.len() as u32, 0.3, 0.015, 2.5)
    };
    let cpu_avx2 = SiftRsCpu { flags: sift_abi::SIFT_CPU_AVX2, detected: SIFT_SIMD_AVX2, active: SIFT_SIMD_AVX2 };
    if std::is_x86_feature_detected!("avx2") {
        // SAFETY: `cpu_avx2` is a valid stack snapshot and AVX2 is verified present.
        let avx2_ub = unsafe {
            sift_rs_cpu_rebind(&cpu_avx2);
            sift_post_bmw128_ub_scan(arr.as_ptr(), arr.len() as u32, 0.3, 0.015, 2.5)
        };
        assert_eq!(scalar_ub.to_bits(), avx2_ub.to_bits());
    }

    // Live2 BND2 checksum + apply_bounds
    let entry = SiftLive2BoundEntryC { post_off: 4096, sb: 7, pad: 0, blk: [100; SIFT_BLKS_PER_SB] };
    let disk = [120u8; SIFT_BLKS_PER_SB];
    let mut out_blk = [0u8; SIFT_BLKS_PER_SB];
    // SAFETY: valid stack structs.
    unsafe {
        let cksum = sift_live2_bounds_checksum(&entry, 1);
        assert_ne!(cksum, 0);
        assert!(sift_rs_live2_apply_bounds(&entry, 1, 4096, 7, disk.as_ptr(), out_blk.as_mut_ptr()));
        assert_eq!(out_blk, [100u8; SIFT_BLKS_PER_SB]);
        assert!(!sift_rs_live2_apply_bounds(&entry, 1, 4096, 8, disk.as_ptr(), out_blk.as_mut_ptr()));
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

        let mut bk = core::mem::MaybeUninit::new(<SiftPosBlk as FromZeros>::new_zeroed()).assume_init();
        assert!(sift_posblk_open(&mut bk, padded.as_ptr(), enc_len as u32, postings.len() as u32));
        let mut rebuilt = Vec::new();
        for (i, &exp) in postings.iter().enumerate() {
            assert_eq!(bk.cnt[i] as usize, exp.len());
            let mut got = vec![0u32; exp.len()];
            assert!(sift_posblk_get(&mut bk, i as u32, got.as_mut_ptr()));
            assert_eq!(got, exp);

            let mut rp: *mut u8 = ptr::null_mut();
            let mut rl = 0usize;
            let mut rc = 0usize;
            assert!(sift_rs_posblk_record_vec(&mut bk, i as u32, &mut rp, &mut rl, &mut rc));
            rebuilt.extend_from_slice(slice::from_raw_parts(rp, rl));
            sift_rs_vec_u8_free(rp, rl, rc);
        }
        assert_eq!(rebuilt, raw);
    }
}
