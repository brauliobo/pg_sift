#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

mod common;
#[path = "common/try_call.rs"]
mod try_call;

use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;

#[unsafe(no_mangle)]
static CurrentMemoryContext: usize = 0;

#[unsafe(no_mangle)]
unsafe extern "C" fn sift_pwt_try_call(
    f: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: the bridge passes its callback with the corresponding context.
    unsafe { f(arg) };
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
extern "C" fn MemoryContextAllocAligned(_: *mut c_void, _: usize, _: usize, _: i32) -> *mut c_void {
    panic!("worker arena exhausted")
}

#[unsafe(no_mangle)]
extern "C" fn MemoryContextAllocExtended(_: *mut c_void, _: usize, _: i32) -> *mut c_void {
    panic!("worker arena exhausted")
}

#[unsafe(no_mangle)]
extern "C" fn repalloc_huge(_: *mut c_void, _: usize) -> *mut c_void {
    panic!("worker arena exhausted")
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_limit_get(_name: *const c_char, def: i64) -> i64 {
    def
}

/// # Safety
/// Test-only no-op free stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(_ptr: *mut c_void) {}

use sift_pg_agg_exec::distinct::dict_seen::{
    CSiftDictSrc, sift_dictseen_fits, sift_rs_dictseen_batch, sift_rs_dictseen_count, sift_rs_dictseen_create,
    sift_rs_dictseen_drain, sift_rs_dictseen_drop, sift_rs_dictseen_exact, sift_rs_dictseen_next_emit,
};
use sift_pg_agg_exec::distinct::key::{sift_distinct_f64_bits, sift_distinct_type_ok, sift_dkey_datum_type};
use sift_pg_agg_exec::f2::bridge_stream::sift_f2_tid_range_excludes;
use sift_pg_agg_exec::f2::prefetch::{sift_pf_survivor_spans, sift_pf_window_wanted};
use sift_pg_agg_exec::group::cmp::CSiftArena;
use sift_pg_agg_exec::group::compact_table::{CompactLayout, CompactTable};
use sift_pg_agg_exec::group::table_mem::TableMem;
use sift_pg_agg_exec::hash::table::{sift_hash_bytes, sift_ht_match16, sift_ht_match16_scalar};
use sift_pg_agg_exec::par::keytab::{
    CSiftKeyShape, CSiftKeyTab, CSiftTabKey, sift_key_hash, sift_keytab_init, sift_keytab_intern_hashed,
};
use sift_pg_agg_exec::par::plan::{CSiftAggParInput, sift_agg_par_choose_strategy};
use sift_pg_agg_exec::scan::gather::{gather_rows, sift_gather_width};
use sift_pg_agg_exec::{CSiftVec, CSiftVecParts, SVEC_BOOL, SVEC_I32, SVEC_I64, SVEC_NUM128, SVEC_NUM256};
use sift_vec::VEC_WORDS;

#[test]
fn gather_width_and_rows() {
    assert_eq!(sift_gather_width(SVEC_BOOL), 1);
    assert_eq!(sift_gather_width(SVEC_I32), 4);
    assert_eq!(sift_gather_width(SVEC_I64), 8);
    assert_eq!(sift_gather_width(SVEC_NUM128), 16);
    assert_eq!(sift_gather_width(SVEC_NUM256), 32);

    let mut src_vals = [10i64, 20, 30, 40];
    // SAFETY: `src_vals` outlives `src` and covers 4 `i64` lanes.
    let src = unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            data: src_vals.as_mut_ptr().cast(),
            valid: ptr::null_mut(),
            sel: ptr::null_mut(),
            len: 4,
            all_valid: true,
            dense: true,
            r#type: SVEC_I64,
            scale: 0,
            dict: ptr::null(),
            nan: ptr::null(),
            typid: 20,
            typlen: 8,
            typbyval: true,
        })
        .unwrap()
    };
    let idx = [3u32, u32::MAX, 1, 0];
    let mut out_vals = [0i64; 4];
    let mut out_valid = [0u64; VEC_WORDS];
    // SAFETY: all buffers are stack-allocated and valid for 4 elements.
    let out =
        unsafe { gather_rows(out_valid.as_mut_ptr(), out_vals.as_mut_ptr().cast(), &src, idx.as_ptr(), 4) }.unwrap();
    assert_eq!(out_vals, [40, 0, 20, 10]);
    assert_eq!(out_valid[0], 0b1101);
    assert_eq!(out.len(), 4);
}

#[test]
fn dictseen_pull_emit_cycle() {
    let off = [0u32, 3, 6, 9];
    let bytes = b"fooBarBaz";
    let src = CSiftDictSrc { gen_id: 7, n: 3, off: off.as_ptr(), bytes: bytes.as_ptr().cast::<c_char>() };
    // SAFETY: `src` points to valid static dictionary slices.
    assert!(unsafe { sift_dictseen_fits(&src) });

    let d = sift_rs_dictseen_create(1024 * 1024);
    let codes = [0u32, 2, 0, 1];
    let take = [0b1011u64]; // rows 0, 1, 3 -> codes 0, 2, 1
    // SAFETY: `d` is live and all slices match `n_raw = 4`.
    assert!(unsafe { sift_rs_dictseen_batch(d, &src, codes.as_ptr(), take.as_ptr(), ptr::null(), 4) });

    let mut cnt = 0u64;
    // SAFETY: `d` and `cnt` are valid.
    assert!(unsafe { sift_rs_dictseen_exact(d, &mut cnt) });
    assert_eq!(cnt, 3);
    // SAFETY: `d` is valid.
    assert_eq!(unsafe { sift_rs_dictseen_count(d) }, 3);

    // SAFETY: drains all 3 resident strings into pull queue.
    unsafe { sift_rs_dictseen_drain(d) };
    let mut drained = Vec::new();
    let mut p = ptr::null();
    let mut len = 0u32;
    // SAFETY: pulls every emitted string from `d`.
    while unsafe { sift_rs_dictseen_next_emit(d, &mut p, &mut len) } {
        // SAFETY: `p` is valid for `len` bytes while queue has not been reset.
        let s = unsafe { core::slice::from_raw_parts(p, len as usize) };
        drained.push(s.to_vec());
    }
    drained.sort();
    assert_eq!(drained, vec![b"Bar".to_vec(), b"Baz".to_vec(), b"foo".to_vec()]);
    // SAFETY: drops `d` once.
    unsafe { sift_rs_dictseen_drop(d.cast()) };
}

#[test]
fn ht_match16_and_distinct_helpers() {
    let ctrl = [0u8, 0x85, 0x80, 0x85, 0, 0, 0, 0, 0x85, 0, 0, 0, 0, 0, 0, 0xFF];
    // SAFETY: `ctrl` has 16 readable bytes.
    let s = unsafe { sift_ht_match16_scalar(ctrl.as_ptr(), 0x85) };
    // SAFETY: `ctrl` has 16 readable bytes.
    let f = unsafe { sift_ht_match16(ctrl.as_ptr(), 0x85) };
    assert_eq!(s, 0b0000_0001_0000_1010);
    assert_eq!(f, s);
    // SAFETY: hashes static bytes.
    let h1 = unsafe { sift_hash_bytes(b"hello".as_ptr().cast(), 5) };
    // SAFETY: hashes identical bytes deterministically.
    let h2 = unsafe { sift_hash_bytes(b"hello".as_ptr().cast(), 5) };
    assert_eq!(h1, h2);

    assert!(sift_distinct_type_ok(23));
    assert!(!sift_distinct_type_ok(999_999));
    assert!(sift_dkey_datum_type(1700));
    assert!(!sift_dkey_datum_type(23));
    assert_eq!(sift_distinct_f64_bits(-0.0), 0);
    assert_eq!(sift_distinct_f64_bits(f64::NAN), 0x7FF8_0000_0000_0000);
}

#[test]
fn arena_compact_and_keytab() {
    let mut backing = vec![0u8; 64 * 1024 + 64];
    let align_off = backing.as_ptr().align_offset(64);
    // SAFETY: `align_off < 64`, leaving 64 KiB aligned to 64.
    let mut arena = unsafe { CSiftArena::from_raw(backing.as_mut_ptr().add(align_off), 64 * 1024) };

    // Test `SiftKeyTab` in arena mode.
    let sh = CSiftKeyShape { kw: 1, str_col: true, npay: 2 };
    // SAFETY: integers, booleans and nullable pointers only.
    let mut kt: CSiftKeyTab = unsafe { common::zeroed() };
    // SAFETY: initializes `kt` in `arena`.
    assert!(unsafe { sift_keytab_init(&mut kt, &mut arena, sh, false) });
    let w = [42u64];
    // SAFETY: hashes `(42, "abc")`.
    let h = unsafe { sift_key_hash(&sh, w.as_ptr(), b"abc".as_ptr(), 3) };
    let k = CSiftTabKey { h, w: w.as_ptr(), p: b"abc".as_ptr(), len: 3 };
    // SAFETY: interns key twice and checks same ID.
    let a = unsafe { sift_keytab_intern_hashed(&mut kt, &k) };
    // SAFETY: second intern returns existing ID.
    let b = unsafe { sift_keytab_intern_hashed(&mut kt, &k) };
    assert_eq!(a, 0);
    assert_eq!(b, 0);
}

#[test]
fn par_plan_prefetch_and_bridge() {
    let inp = CSiftAggParInput {
        parallel_scan: true,
        has_rls: false,
        hazard: ptr::null(),
        exact_float: false,
        float_sum_avg: false,
        has_distinct: false,
        force: true,
        max_workers: 4,
        nkeys: 1,
        nsets: 0,
        _pad0: [0; 8],
        est_rows: 1_000_000.0,
        granule_workers: 8.0,
        est_groups: 100.0,
        state_bytes: 64.0,
        hash_limit: 64.0 * 1024.0 * 1024.0,
        cost_workers: None,
        cost_arg: ptr::null_mut(),
    };
    let mut nw = 0;
    let mut why = ptr::null();
    // SAFETY: `inp`, `nw`, and `why` are valid.
    let strat = unsafe { sift_agg_par_choose_strategy(&inp, &mut nw, &mut why) };
    assert_eq!(strat, 1); // SAGG_P_TWO_STAGE
    assert_eq!(nw, 4);
    assert!(why.is_null());

    let skipped = [false, false, true, false, false, false];
    let mut spans = [[0u32; 2]; 4];
    // SAFETY: `skipped` and `spans` are valid stack arrays.
    let ns = unsafe { sift_pf_survivor_spans(opt_slice(skipped.as_ptr(), 6), 10, 6, spans.as_mut_ptr()) };
    assert_eq!(ns, 2);
    assert_eq!(spans[0], [10, 12]);
    assert_eq!(spans[1], [13, 16]);
    assert!(sift_pf_window_wanted(0, false));
    assert!(!sift_pf_window_wanted(1, false));
    assert!(sift_pf_window_wanted(1, true));

    assert!(sift_f2_tid_range_excludes(10 << 16, 20 << 16, false, 1 << 16, 5 << 16));
    assert!(!sift_f2_tid_range_excludes(10 << 16, 20 << 16, false, 12 << 16, 15 << 16));
}

/// An arena over `bytes` bytes that live as long as the test.
fn arena(bytes: usize) -> sift_pg_agg_exec::group::cmp::CSiftArena {
    let base = vec![0u64; bytes / 8].leak().as_mut_ptr().cast();
    // SAFETY: leaked backing buffer of `bytes` bytes lives for the test.
    unsafe { sift_pg_agg_exec::group::cmp::CSiftArena::from_raw(base, bytes) }
}

/// A record: a number that chooses the partition, how many words follow, and those words, all equal to the number.
fn scattered(i: u64) -> (u64, usize) {
    (i.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(31), if i % 5 == 0 { (i % 40) as usize } else { 0 })
}

#[test]
fn radix_partitions_give_every_record_of_every_thread_once() {
    use sift_pg_agg_exec::par::radix_out::{RadixOut, SIFT_RADIX_PARTS, publish, radix_part};
    const EACH: u64 = 10_000;
    let outs: Vec<Box<RadixOut>> = std::thread::scope(|s| {
        let write = |t: u64| {
            let mut out = Box::new(RadixOut::new_zeroed());
            // SAFETY: the memory of the arena is never freed, and only this thread uses it.
            unsafe { out.init(Box::leak(Box::new(arena(8 << 20)))) };
            for i in t * EACH..(t + 1) * EACH {
                let (v, n) = scattered(i);
                assert!(out.put(radix_part(v), 2 + n, |rec| {
                    rec.words(&[v, n as u64]);
                    (0..n).for_each(|_| rec.word(v));
                }));
            }
            publish();
            Box::into_raw(out) as usize
        };
        let threads: Vec<_> = (0..4).map(|t| s.spawn(move || write(t))).collect();
        // SAFETY: each address comes from `Box::into_raw` of its thread.
        threads.into_iter().map(|t| unsafe { Box::from_raw(t.join().unwrap() as *mut RadixOut) }).collect()
    });
    let mut got = Vec::new();
    for (part, out) in (0..SIFT_RADIX_PARTS).flat_map(|part| outs.iter().map(move |out| (part, out))) {
        let before = got.len();
        for mut chunk in out.chunks(part) {
            while let [v, n, rest @ ..] = chunk {
                let (payload, rest) = rest.split_at(*n as usize);
                assert!(radix_part(*v) as usize == part && payload.iter().all(|word| word == v));
                got.push((*v, *n as usize));
                chunk = rest;
            }
        }
        assert_eq!((got.len() - before) as u64, out.records(part));
    }
    let mut expected: Vec<_> = (0..4 * EACH).map(scattered).collect();
    got.sort_unstable();
    expected.sort_unstable();
    assert!(got == expected);
}

#[test]
fn a_full_radix_arena_refuses_a_record_and_a_refused_batch_leaves_nothing() {
    use sift_pg_agg_exec::par::radix_out::RadixOut;
    let mut arena = arena(8192);
    let mut out = RadixOut::new_zeroed();
    // SAFETY: the arena outlives `out`, and nothing else uses it.
    unsafe { out.init(&raw mut arena) };
    for i in 0..9 {
        assert!(out.put(3, 1, |rec| rec.word(i)));
    }
    assert!(!out.put(3, 7500, |_| ()) && out.records(3) == 9);
    let kept = |out: &RadixOut| out.chunks(3).flatten().copied().collect::<Vec<_>>();
    assert!(!out.all_or_nothing(|out| (0..100_000).all(|i| out.put(3 + i % 2, 3, |rec| rec.text(b"0123456789")))));
    assert_eq!((kept(&out), out.records(3), out.records(4)), ((0..9).collect(), 9, 0));
    assert!(out.all_or_nothing(|out| out.put(3, 3, |rec| rec.text(b"0123456789"))));
    let text = [u64::from_ne_bytes(*b"01234567"), u64::from_ne_bytes(*b"89\0\0\0\0\0\0"), 0];
    assert_eq!(kept(&out)[9..], text);
}

/// A table in an arena of `bytes` bytes that live as long as the test.
fn compact_table(bytes: usize, layout: CompactLayout) -> CompactTable {
    // SAFETY: the memory of the arena is never freed, and only this test uses it.
    let mem = unsafe { TableMem::arena(Box::leak(Box::new(arena(bytes)))) };
    CompactTable::new(mem, layout, 4).unwrap()
}

#[test]
fn a_compact_table_sums_its_groups_like_a_map_while_it_grows() {
    for (kw, key1_u32) in [(1, false), (2, false), (2, true), (3, false)] {
        // with two sums a count that shares the last key word makes the slot shorter
        let layout = CompactLayout::new(kw, if key1_u32 { 2 } else { 1 }, false, key1_u32, 32).unwrap();
        assert_eq!(layout.cnt_hi, key1_u32);
        let mut table = compact_table(16 << 20, layout);
        let mut expected = std::collections::BTreeMap::<Vec<u64>, (u64, u64)>::new();
        for i in 0..20_000u64 {
            let (value, _) = scattered(i % 3_000);
            let key: Vec<_> = (0..kw as u64).map(|j| u64::from((value >> j) as u32)).collect();
            assert!(table.reserve(1, u64::MAX));
            let slot = table.find(table.layout.key_hash(&key), &key);
            let sum0 = table.layout.sum0;
            table.add_rows(slot, 1);
            table.slot_mut(slot)[sum0] += i;
            let group = expected.entry(key).or_default();
            (group.0, group.1) = (group.0 + 1, group.1 + i);
        }
        let null_group = table.null_group();
        table.add_rows(null_group, 7);
        assert_eq!(table.len(), expected.len());
        assert!(table.reserve(table.cap() as u64, u64::MAX), "{kw} words, {key1_u32}");
        let null_group = table.null_group();
        assert_eq!(table.count_at(null_group), 7);
        let (layout, mut got) = (table.layout, std::collections::BTreeMap::new());
        for slot in table.groups().filter(|&slot| slot != null_group) {
            let words = table.slot(slot);
            let mut key = words[..kw].to_vec();
            key[kw - 1] &= layout.last_mask;
            assert!(got.insert(key, (layout.count(words), words[layout.sum0])).is_none());
        }
        assert!(got == expected, "{kw} words, {key1_u32}");
        table.clear();
        assert!(table.len() == 0 && table.groups().next().is_none());
    }
}

#[test]
fn texts_keep_their_numbers_and_slots_while_a_compact_table_grows() {
    let text = |i: u64| vec![b'a' + (i % 26) as u8; (i % 700) as usize];
    let mut table = compact_table(16 << 20, CompactLayout::new(2, 0, false, false, 32).unwrap());
    for i in 0..4_000u64 {
        // texts with the same hash stay apart
        assert_eq!(table.intern(i % 10, &[&i.to_le_bytes()[..], &text(i)].concat()), Some(i as u32));
    }
    for i in (0..4_000u64).rev() {
        let expected = [&i.to_le_bytes()[..], &text(i)].concat();
        assert_eq!(table.intern(i % 10, &expected), Some(i as u32));
        assert!(table.text(i as u32) == expected);
    }
    let mut table = compact_table(16 << 20, CompactLayout::new(1, 0, true, false, 32).unwrap());
    for round in 1..=2 {
        for i in 0..4_000u64 {
            assert!(table.reserve(1, u64::MAX));
            let slot = table.find_text(1 + i as u32 % 50, &i.to_le_bytes()).unwrap();
            table.add_rows(slot, i + 1);
            assert!(table.count_at(slot) == round * (i + 1) && table.own_text(slot) == i.to_le_bytes());
        }
    }
    assert_eq!(table.groups().count(), 4_000);
}

#[test]
fn a_compact_table_without_memory_refuses_and_keeps_its_groups() {
    let mut table = compact_table(8192, CompactLayout::new(1, 1, false, false, 32).unwrap());
    let mut n = 0;
    while table.reserve(1, u64::MAX) {
        let slot = table.find(table.layout.key_hash(&[n]), &[n]);
        table.add_rows(slot, n + 1);
        n += 1;
    }
    assert!(n > 0 && table.groups().map(|slot| table.count_at(slot)).sum::<u64>() == n * (n + 1) / 2);
    assert!(table.intern(1, &[0; 9000]).is_none());
    let mut small = compact_table(1 << 20, CompactLayout::new(1, 1, false, false, 32).unwrap());
    assert!(!small.reserve(100, 64) && small.cap() == 4);
}

#[test]
fn invalid_gather_does_not_overwrite_the_previous_batch() {
    let src = CSiftVec::empty_typed(u32::MAX);
    let mut valid = [u64::MAX; VEC_WORDS];
    let mut data = [42i64];
    // SAFETY: the only row is a missing row and the destination covers one lane.
    unsafe {
        assert!(gather_rows(valid.as_mut_ptr(), data.as_mut_ptr().cast(), &src, &u32::MAX, 1).is_err());
    }
    assert_eq!(data, [42]);
    assert_eq!(valid, [u64::MAX; VEC_WORDS]);
}
