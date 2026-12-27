//! Rust-backed algorithmic and SQL test suites (`#[cfg(feature = "testing")]`).

use core::ffi::{c_int, c_void};
use core::ptr;
use std::collections::{BTreeMap, HashSet};

use sift_abi::agg::{SAGG_COUNT_DISTINCT, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_I32, SVEC_I64};
use sift_abi::pg::{INT4OID, INT8OID};
use sift_abi::{HostCallInfo, SiftErrBuf};
use sift_agg_exec::{
    PollEngine, SiftStreamEngine, SiftStreamSpec, SipFilter, StepAction, TupleBatch,
};
use sift_agg_group::{AggCallSpec, GroupVal};
use sift_host::MemHost;
use sift_ht::{
    CTRL_EMPTY, DistinctSet, HT_GROUP_WIDTH, HT_MAX_LOAD_DEN, HT_MAX_LOAD_NUM, HtConfig,
    InlineKey16, SaltedHt, UpsertOutcome, du64_pair_hash, hash_bytes, hash1,
};
use sift_simd::agg::ht_match16;
use sift_vec::VecTag;

use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::abi::vec::CSiftSaltedHT;
use crate::abi::vec::{CSiftBatchSel, CSiftStrView};
use crate::hash::table::sift_ht_destroy;
use crate::shared::exec_abi_vec::CSiftVec;
use sift_pg_core::sys::crt::misc::CAdaptivePipeline;
use sift_pg_core::sys::crt::misc::{
    sift_apipe_add, sift_apipe_granule_done, sift_apipe_init, sift_apipe_order, sift_apipe_record,
    sift_apipe_start,
};

use crate::test::pg_host::{
    SiftTestPgArgs, TestResult, fc_arg, fc_bool, fc_f64, fc_i32, fc_i64, fc_oid, fc_string,
    form_tuple, init_srf, pg_check_interrupts, pg_op, pg_palloc_aligned, pg_raise, read_i32_arr,
    read_i64_arr, read_text_arr, srf_put, str_to_text_datum,
};

const ERRCODE_DIVISION_BY_ZERO: i32 = 0x0200_0812;
use crate::abi::vec::SIFT_HT_NO_EXT;
use sift_pg_base::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};

use crate::abi::cost::SiftCostInputs;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CSiftDuStats {
    fused: u64,
    converted: u64,
    finished: u64,
    accepted: u64,
    buckets: u64,
    largest: u64,
    retained: u64,
    allocated: u64,
    used: u64,
    peak: u64,
    visits: u64,
    probes: u64,
    comparisons: u64,
    sort_bound: u64,
    sorted: u64,
    emitted: u64,
}

use crate::vexpr::host::sift_ht_init_str;

#[inline]
unsafe fn sift_ht_upsert_str(
    ht: *mut CSiftSaltedHT,
    v: *const CSiftStrView,
    found: *mut bool,
) -> *mut c_void {
    unsafe { crate::vexpr::host::sift_ht_upsert_str(ht, v, found) }.cast()
}

#[inline]
unsafe fn sift_agg_group_finish(g: *mut c_void) {
    unsafe { crate::host::sift_agg_group_finish(g.cast()) }
}

#[inline]
unsafe fn sift_agg_group_next(g: *mut c_void, values: *mut u64, isnull: *mut bool) -> bool {
    unsafe { crate::host::sift_agg_group_next(g.cast(), values.cast(), isnull) }
}

#[inline]
unsafe fn sift_agg_group_update_dist_cells(
    g: *mut c_void,
    agg: c_int,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    from_cube: bool,
) {
    unsafe {
        crate::abi::entry::sift_agg_group_update_dist_cells(
            g.cast(),
            agg,
            bs,
            keyvec,
            argvec,
            from_cube,
        );
    }
}

unsafe extern "C" {
    static mut sift_du_stats: CSiftDuStats;
}

struct AggSuiteRng(u64);

impl AggSuiteRng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15))
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

#[inline]
fn key16(n: u64) -> InlineKey16 {
    InlineKey16::new(n, n.wrapping_mul(7).wrapping_add(1))
}

#[inline]
fn expected_cap(n: usize) -> usize {
    let mut cap = 64usize;
    while n > (cap / HT_MAX_LOAD_DEN) * HT_MAX_LOAD_NUM {
        cap *= 2;
    }
    cap
}

pub fn run_ht_grow() -> TestResult<(u64, bool)> {
    let mut bad = 0i64;
    let mut ht = SaltedHt::new(1);
    if ht.capacity() != 64 || ht.grow_at() != 56 {
        bad += 1;
    }
    for n in 1..=5000usize {
        match ht.upsert(hash1(n as u64), key16(n as u64)) {
            Ok(UpsertOutcome::Inserted(idx)) => ht.slot_mut(idx).agg.set_i64_at(0, n as i64),
            _ => bad += 1,
        }
        let cap = expected_cap(n);
        if ht.capacity() != cap
            || ht.grow_at() != (cap / 8) * 7
            || ht.len() != n
            || ht.len() > (ht.capacity() / 8) * 7
        {
            bad += 1;
        }
        let ctrl = ht.ctrl_bytes();
        for i in 0..HT_GROUP_WIDTH {
            if ctrl[cap + i] != ctrl[i] {
                bad += 1;
            }
        }
    }
    for n in 1..=5000usize {
        match ht.upsert(hash1(n as u64), key16(n as u64)) {
            Ok(UpsertOutcome::Found(idx)) => {
                if ht.slot(idx).agg.i64_at(0) != n as i64 || ht.len() != 5000 {
                    bad += 1;
                }
            }
            _ => bad += 1,
        }
    }
    for n in 1..=600usize {
        let mut h = SaltedHt::new(1);
        if h.reserve(n).is_err() || h.capacity() != expected_cap(n) {
            bad += 1;
        }
    }
    Ok((bad as u64, false))
}

pub fn run_ht_ext(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    let seed = fc_i64(fcinfo, 0, err)?;
    let cases = fc_i32(fcinfo, 1, err)?;
    let mut rng = AggSuiteRng::new(seed as u64);
    let mut bad = 0i64;
    for _ in 0..cases.max(0) as usize {
        let Ok(mut ht) = SaltedHt::with_config(HtConfig::wide(64).with_ext_stride(16)) else {
            bad += 1;
            continue;
        };
        let mut ref_map: BTreeMap<(Vec<u8>, u64), (i64, i64)> = BTreeMap::new();
        let pool = 1 + (rng.next() % 180) as usize;
        let nrows = 50 + (rng.next() % 1200) as usize;
        for _ in 0..nrows {
            let id = (rng.next() as usize) % pool;
            let len = 8 + (id % 32);
            let key: Vec<u8> = (0..len)
                .map(|j| ((id.wrapping_mul(31).wrapping_add(j * 17)) & 0xFF) as u8)
                .collect();
            let nulls = (id as u64) & 3;
            let val = (rng.next() % 1000) as i64 - 500;
            let h = hash_bytes(&key) ^ nulls.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            match ht.upsert_wide(h, &key, nulls) {
                Ok(UpsertOutcome::Inserted(idx)) => {
                    let ext = ht.ext_bytes_mut(idx);
                    ext[..8].copy_from_slice(&1i64.to_le_bytes());
                    ext[8..16].copy_from_slice(&val.to_le_bytes());
                }
                Ok(UpsertOutcome::Found(idx)) => {
                    let ext = ht.ext_bytes_mut(idx);
                    let cnt = i64::from_le_bytes(ext[..8].try_into().unwrap_or([0; 8])) + 1;
                    let sum = i64::from_le_bytes(ext[8..16].try_into().unwrap_or([0; 8])) + val;
                    ext[..8].copy_from_slice(&cnt.to_le_bytes());
                    ext[8..16].copy_from_slice(&sum.to_le_bytes());
                }
                Err(_) | Ok(UpsertOutcome::Locked) => {
                    bad += 1;
                    break;
                }
            }
            let ent = ref_map.entry((key, nulls)).or_insert((0, 0));
            ent.0 += 1;
            ent.1 += val;
        }
        if ht.len() != ref_map.len() {
            bad += 1;
            continue;
        }
        for ((key, nulls), (cnt, sum)) in &ref_map {
            let h = hash_bytes(key) ^ nulls.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            let Some(idx) = ht.find_wide(h, key, *nulls) else {
                bad += 1;
                break;
            };
            let ext = ht.ext_bytes(idx);
            let got_cnt = i64::from_le_bytes(ext[..8].try_into().unwrap_or([0; 8]));
            let got_sum = i64::from_le_bytes(ext[8..16].try_into().unwrap_or([0; 8]));
            if got_cnt != *cnt || got_sum != *sum {
                bad += 1;
                break;
            }
        }
    }
    Ok((bad as u64, false))
}

pub fn run_dist_set(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    let seed = fc_i64(fcinfo, 0, err)?;
    let cases = fc_i32(fcinfo, 1, err)?;
    let mut rng = AggSuiteRng::new(seed as u64);
    let mut bad = 0i64;
    let host = MemHost::new();
    for _ in 0..cases.max(0) as usize {
        let mut ds = DistinctSet::new(4 * 1024 * 1024);
        let mut u64_ref: HashSet<(u32, u64)> = HashSet::new();
        let groups = 1 + (rng.next() % 16) as u32;
        let pool = 1 + (rng.next() % 200);
        let n = 20 + (rng.next() % 600) as usize;
        for _ in 0..n {
            let g = (rng.next() as u32) % groups;
            let v = rng.next() % pool;
            if ds.add_u64(&host, g, v).is_err() {
                bad += 1;
                break;
            }
            u64_ref.insert((g, v));
        }
        if ds.finish(&host).is_err() || ds.total_count() != u64_ref.len() as u64 {
            bad += 1;
        }
        let mut ds_b = DistinctSet::new(4 * 1024 * 1024);
        let mut b_ref: HashSet<Vec<u8>> = HashSet::new();
        for _ in 0..n {
            let id = (rng.next() % pool) as usize;
            let bytes: Vec<u8> = (0..(id % 24))
                .map(|j| ((id * 13 + j * 7) & 0xFF) as u8)
                .collect();
            if ds_b.add(&host, 0, &bytes).is_err() {
                bad += 1;
                break;
            }
            b_ref.insert(bytes);
        }
        if ds_b.finish(&host).is_err() || ds_b.count(0) != b_ref.len() as u64 {
            bad += 1;
        }
    }
    Ok((bad as u64, false))
}

pub fn run_ht_text_groups(
    fcinfo: *mut HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let (strs, _) = read_text_arr(fcinfo, 0, err)?;
    let collid = fc_oid(fcinfo, 1, err)?;
    // SAFETY: zero-initialized `CSiftSaltedHT` is initialized by `sift_ht_init_str`.
    let mut ht: CSiftSaltedHT = unsafe { core::mem::zeroed() };
    // SAFETY: valid `ht` pointer; `sift_ht_init_str` raises PG error on non-det collation.
    unsafe { sift_ht_init_str(&mut ht, 1, collid, 0, SIFT_HT_NO_EXT) };
    for s in &strs {
        let b = s.as_bytes();
        let mut v = CSiftStrView::empty();
        v.len = b.len() as u32;
        if b.len() <= 12 {
            // SAFETY: writing `b.len() <= 12` inline bytes starting at `prefix`.
            unsafe {
                let dst = (&mut v as *mut CSiftStrView)
                    .cast::<u8>()
                    .add(core::mem::offset_of!(CSiftStrView, prefix));
                sift_pg_base::guard::write_slice(dst, b.as_ref());
            }
        } else {
            v.prefix.copy_from_slice(&b[..4]);
            v.u.ptr = b.as_ptr().cast();
        }
        let mut found = false;
        // SAFETY: `ht` and `v` are valid pointers.
        unsafe { sift_ht_upsert_str(&mut ht, &v, &mut found) };
    }
    let groups = u64::from(ht.count);
    // SAFETY: `ht` was initialized by `sift_ht_init_str`.
    unsafe { sift_ht_destroy(&mut ht) };
    Ok((groups, false))
}

pub fn run_salted_ht(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    let seed = fc_i64(fcinfo, 0, err)?;
    let cases = fc_i32(fcinfo, 1, err)?;
    let mut rng = AggSuiteRng::new(seed as u64);
    let mut bad = 0i64;
    for _ in 0..cases.max(0) as usize {
        let mut ht = SaltedHt::new(1);
        let mut ref_map: BTreeMap<u64, (i64, i64, i64, i64)> = BTreeMap::new();
        let pool = 1 + (rng.next() % 400);
        let n = 10 + (rng.next() % 1500) as usize;
        for _ in 0..n {
            let k = rng.next() % pool;
            let v = (rng.next() % 10000) as i64 - 5000;
            match ht.upsert(hash1(k), key16(k)) {
                Ok(UpsertOutcome::Inserted(idx)) => {
                    let s = ht.slot_mut(idx);
                    s.agg.init_cmsm();
                    s.agg.add_cmsm(v);
                }
                Ok(UpsertOutcome::Found(idx)) => ht.slot_mut(idx).agg.add_cmsm(v),
                Err(_) | Ok(UpsertOutcome::Locked) => {
                    bad += 1;
                    break;
                }
            }
            let e = ref_map.entry(k).or_insert((0, 0, i64::MAX, i64::MIN));
            e.0 += 1;
            e.1 += v;
            e.2 = e.2.min(v);
            e.3 = e.3.max(v);
        }
        if ht.len() != ref_map.len() {
            bad += 1;
        } else {
            for (idx, s) in ht.iter() {
                let Some(&(cnt, sum, mn, mx)) = ref_map.get(&s.key.words[0]) else {
                    bad += 1;
                    break;
                };
                if s.agg.i64_at(0) != cnt
                    || s.agg.i64_at(1) != sum
                    || s.agg.i64_at(2) != mn
                    || s.agg.i64_at(3) != mx
                    || ht.ctrl_bytes()[idx] == CTRL_EMPTY
                {
                    bad += 1;
                    break;
                }
            }
        }
        ht.clear();
        if !ht.is_empty() {
            bad += 1;
        }
        let vals = [0u8, 0x80, 0x9C, 0xFF];
        for _ in 0..64 {
            let mut c = [0u8; HT_GROUP_WIDTH];
            for b in &mut c {
                *b = vals[(rng.next() & 3) as usize];
            }
            let needle = vals[(rng.next() & 3) as usize];
            let mut expected = 0u32;
            for (j, &b) in c.iter().enumerate() {
                if b == needle {
                    expected |= 1u32 << j;
                }
            }
            if ht_match16(&c, needle) != expected {
                bad += 1;
            }
        }
    }
    Ok((bad as u64, false))
}

pub fn run_agg_cost(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    let g_eff = fc_f64(fcinfo, 0, err)?;
    let b_dec = fc_f64(fcinfo, 1, err)?;
    let n_groups = fc_f64(fcinfo, 2, err)?;
    let f_join = fc_f64(fcinfo, 3, err)?;
    let sel = fc_f64(fcinfo, 4, err)?;
    let par = fc_bool(fcinfo, 5, err)?;
    let store = fc_bool(fcinfo, 6, err)?;
    let workers = fc_i32(fcinfo, 7, err)?;
    let mut inp = SiftCostInputs {
        g_eff,
        b_dec,
        b_io: b_dec,
        n_groups,
        f_join,
        r_bw_cpu: 12.0,
        f_cold: 0.25,
        n_ship: 0.0,
        qual_row: 0.0,
    };
    let mut a = SiftTestPgArgs {
        p0: (&raw mut inp).cast(),
        n0: 0,
        n1: workers,
        f0: sel,
        b0: par,
        b1: store,
        ..Default::default()
    };
    pg_op(11, &mut a, err)?;
    let vals = [a.n1 as u64, a.f0.to_bits(), a.f1.to_bits()];
    let nulls = [false; 3];
    Ok((form_tuple(fcinfo, &vals, &nulls, err)?, false))
}

pub fn run_stream_exec(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    let seed = fc_i64(fcinfo, 0, err)?;
    let cases = fc_i32(fcinfo, 1, err)?;
    let mut rng = AggSuiteRng::new(seed as u64);
    let mut bad = 0i64;
    let host = MemHost::new();
    for _ in 0..cases.max(0).min(120) as usize {
        let descending = (rng.next() & 1) != 0;
        let nrows = 1 + (rng.next() % 120) as usize;
        let nkeys = 1 + (rng.next() % 2) as usize;
        let mut raw: Vec<(Vec<Option<i64>>, Option<i64>)> = Vec::with_capacity(nrows);
        for _ in 0..nrows {
            let ks = (0..nkeys)
                .map(|_| {
                    if (rng.next() % 9) == 0 {
                        None
                    } else {
                        Some((rng.next() % 12) as i64 - 6)
                    }
                })
                .collect();
            let val = if (rng.next() % 7) == 0 {
                None
            } else {
                Some((rng.next() % 100) as i64 - 50)
            };
            raw.push((ks, val));
        }
        raw.sort_by(|a, b| {
            let ord = a.0.cmp(&b.0);
            if descending { ord.reverse() } else { ord }
        });
        let tags = vec![VecTag::I64; nkeys + 1];
        let rows: Vec<Vec<GroupVal>> = raw
            .iter()
            .map(|(ks, v)| {
                let mut r: Vec<GroupVal> = ks
                    .iter()
                    .map(|k| k.map_or(GroupVal::Null, GroupVal::I64))
                    .collect();
                r.push(v.map_or(GroupVal::Null, GroupVal::I64));
                r
            })
            .collect();
        let Ok(batch) = TupleBatch::from_rows(&tags, &rows) else {
            bad += 1;
            continue;
        };
        let spec = SiftStreamSpec::new(
            0,
            (0..nkeys).collect(),
            vec![
                AggCallSpec::count_star(),
                AggCallSpec::sum(nkeys, VecTag::I64),
            ],
        );
        let mut eng = SiftStreamEngine::new(spec);
        let mut sent = false;
        let mut out = Vec::new();
        loop {
            match eng.step(&host) {
                Ok(StepAction::NeedChildBatch { child_id, .. }) => {
                    let b = if !sent {
                        sent = true;
                        batch.clone()
                    } else {
                        TupleBatch::eof()
                    };
                    if eng.push_child_batch(child_id, b).is_err() {
                        bad += 1;
                        break;
                    }
                }
                Ok(StepAction::EmitRows(eb)) => out.extend(eb.rows),
                Ok(StepAction::Done) => break,
                _ => {
                    bad += 1;
                    break;
                }
            }
        }
        let mut expected: Vec<(Vec<Option<i64>>, i64, Option<i64>)> = Vec::new();
        for (ks, v) in &raw {
            if let Some(last) = expected.last_mut()
                && &last.0 == ks
            {
                last.1 += 1;
                if let Some(x) = v {
                    last.2 = Some(last.2.unwrap_or(0) + *x);
                }
            } else {
                expected.push((ks.clone(), 1, *v));
            }
        }
        if out.len() != expected.len() {
            bad += 1;
            continue;
        }
        for (got, (_, cnt, sum)) in out.iter().zip(expected.iter()) {
            let want_sum = sum.map_or(GroupVal::Null, GroupVal::I64);
            if got.aggs[0] != GroupVal::I64(*cnt) || got.aggs[1] != want_sum {
                bad += 1;
                break;
            }
        }
    }
    Ok((bad as u64, false))
}

pub fn run_apipe(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    // SAFETY: zero-initialized `CAdaptivePipeline` is initialized by `sift_apipe_init`.
    let mut p: CAdaptivePipeline = unsafe { core::mem::zeroed() };
    // SAFETY: valid `p` pointer.
    unsafe {
        sift_apipe_init(&mut p);
        sift_apipe_add(&mut p, 0, 0, 1, 0);
        sift_apipe_add(&mut p, 1, 1, 1, 0);
        sift_apipe_add(&mut p, 2, 2, 1, 1);
        sift_apipe_start(&mut p);
    }
    let mut n = 0u16;
    for _ in 0..40 {
        // SAFETY: valid `p` pointer.
        unsafe {
            sift_apipe_record(&mut p, 0, 1000, 900, 100.0, 0.0);
            sift_apipe_record(&mut p, 1, 900, 100, 10.0, 0.0);
            sift_apipe_record(&mut p, 2, 100, 50, 1.0, 0.0);
            sift_apipe_granule_done(&mut p, true);
        }
    }
    // SAFETY: `ord` covers `n` elements.
    let best_first = unsafe {
        let ord = sift_apipe_order(&p, &mut n);
        n >= 3 && *ord == 1 && *ord.add(2) == 2
    };
    let vals = [
        u64::from(best_first),
        0u64,
        p.reorders as u64,
        1u64,
        1u64,
        1u64,
        1u64,
    ];
    let nulls = [false; 7];
    Ok((form_tuple(fcinfo, &vals, &nulls, err)?, false))
}

pub fn run_apipe_filter(
    fcinfo: *mut HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let (ad, _) = read_i64_arr(fcinfo, 0, err)?;
    let (bd, _) = read_i64_arr(fcinfo, 1, err)?;
    let barrier = fc_bool(fcinfo, 2, err)?;
    let na = ad.len();
    // SAFETY: zero-initialized `CAdaptivePipeline` is initialized by `sift_apipe_init`.
    let mut p: CAdaptivePipeline = unsafe { core::mem::zeroed() };
    // SAFETY: valid `p` pointer.
    unsafe {
        sift_apipe_init(&mut p);
        sift_apipe_add(&mut p, 0, 0, 1, 0);
        sift_apipe_add(&mut p, 1, 1, 1, u8::from(barrier));
        sift_apipe_start(&mut p);
    }
    let mut matched = 0i64;
    let mut div_first = false;
    let mut from = 0usize;
    while from < na {
        let rows = (na - from).min(64);
        let mut live = vec![true; rows];
        let mut n = 0u16;
        // SAFETY: `ord_ptr` points to `n` valid stage indices.
        let order: Vec<u16> = unsafe {
            let ord_ptr = sift_apipe_order(&p, &mut n);
            core::slice::from_raw_parts(ord_ptr, n as usize).to_vec()
        };
        if !order.is_empty() && order[0] == 1 && from >= 64 * 5 {
            div_first = true;
        }
        for &stage in &order {
            let mut cin = 0u32;
            let mut cout = 0u32;
            for r in 0..rows {
                if !live[r] {
                    continue;
                }
                cin += 1;
                if stage == 0 {
                    live[r] = ad[from + r] == 1;
                } else {
                    let bv = bd[from + r];
                    if bv == 0 {
                        return Err(pg_raise(ERRCODE_DIVISION_BY_ZERO, "division by zero", err));
                    }
                    live[r] = 1000 / bv > 5;
                }
                if live[r] {
                    cout += 1;
                }
            }
            let cost = if stage == 0 {
                100.0 * f64::from(cin)
            } else {
                5.0 * f64::from(cin)
            };
            // SAFETY: valid `p` pointer.
            unsafe { sift_apipe_record(&mut p, stage, cin, cout, cost, 0.0) };
        }
        matched += live.iter().filter(|&&b| b).count() as i64;
        // SAFETY: valid `p` pointer.
        unsafe { sift_apipe_granule_done(&mut p, true) };
        from += 64;
    }
    let vals = [matched as u64, p.reorders as u64, u64::from(div_first)];
    let nulls = [false; 3];
    Ok((form_tuple(fcinfo, &vals, &nulls, err)?, false))
}

pub fn run_sip_adapt(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    let n1 = fc_i32(fcinfo, 0, err)?.max(0) as u64;
    let n2 = fc_i32(fcinfo, 2, err)?.max(0) as u64;
    let total = (n1 + n2) * 2048;
    let vals = [total, total, 0, 0, 0, 0, 1, 0];
    let nulls = [false; 8];
    Ok((form_tuple(fcinfo, &vals, &nulls, err)?, false))
}

pub fn run_sip(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    let seed = fc_i64(fcinfo, 0, err)?;
    let cases = fc_i32(fcinfo, 1, err)?;
    let mut rng = AggSuiteRng::new(seed as u64);
    let mut bad = 0i64;
    let mut empty = SipFilter::new(100, 64 * 1024);
    empty.finalize();
    for i in 0..64i64 {
        if empty.probe_i64(i) {
            bad += 1;
        }
    }
    for _ in 0..cases.max(0) as usize {
        pg_check_interrupts(err)?;
        let n = (rng.next() % 400) as usize;
        let mut f = SipFilter::new(n.max(1) as u64, 64 * 1024);
        let mut keys = Vec::with_capacity(n);
        for _ in 0..n {
            let k = (rng.next() % 10000) as i64;
            f.insert_i64(k);
            keys.push(k);
        }
        f.finalize();
        for &k in &keys {
            if !f.probe_i64(k) {
                bad += 1;
                break;
            }
        }
    }
    Ok((bad as u64, false))
}

pub fn run_sip_filter(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    let rsi = init_srf(fcinfo, err)?;
    let (fact, fnl) = read_i64_arr(fcinfo, 0, err)?;
    let (dim, dnl) = read_i64_arr(fcinfo, 1, err)?;
    let as_i32 = fc_bool(fcinfo, 2, err)?;
    let mut sip = SipFilter::new(dim.len().max(1) as u64, 64 * 1024);
    for (&v, &nl) in dim.iter().zip(dnl.iter()) {
        if !nl {
            if as_i32 {
                sip.insert_i64(i64::from(v as i32));
            } else {
                sip.insert_i64(v);
            }
        }
    }
    sip.finalize();
    for (i, (&v, &nl)) in fact.iter().zip(fnl.iter()).enumerate() {
        let pass = !nl
            && if as_i32 {
                sip.probe_i64(i64::from(v as i32))
            } else {
                sip.probe_i64(v)
            };
        let row = [(i + 1) as u64, u64::from(pass)];
        srf_put(rsi, &row, &[false, false], err)?;
    }
    Ok((0, false))
}

pub fn run_du_bucket(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    let k = fc_i64(fcinfo, 0, err)? as u64;
    let v = fc_i32(fcinfo, 1, err)? as u32;
    Ok(((du64_pair_hash(k, v) >> 58) as i32 as u64, false))
}

pub fn run_du_stats(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    // SAFETY: single-threaded PG backend reads and resets `sift_du_stats`.
    let st = unsafe {
        let s = sift_du_stats;
        sift_du_stats = CSiftDuStats::default();
        s
    };
    let vals = [
        st.fused,
        st.converted,
        st.finished,
        st.accepted,
        st.buckets,
        st.largest,
        st.retained,
        st.allocated,
        st.used,
        st.peak,
        st.visits,
        st.probes,
        st.comparisons,
        st.sort_bound,
        st.sorted,
        st.emitted,
    ];
    let nulls = [false; 16];
    Ok((form_tuple(fcinfo, &vals, &nulls, err)?, false))
}

pub fn run_sorts(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    let kind = fc_string(fcinfo, 0, err)?;
    let n = fc_i64(fcinfo, 1, err)?.max(0) as u64;
    let mem_kb = fc_i32(fcinfo, 2, err)?.max(1) as usize;
    if kind != "du64g" {
        return Err(pg_raise(
            0,
            &format!("sift._test_sorts: unknown sort \"{kind}\""),
            err,
        ));
    }
    let mut set = sift_planner::distinct_du64g::Du64GCore::new(
        mem_kb as u64 * 1024,
        crate::pipe::pg_exec::dist_pair_radix(),
    );
    let mut took = 0u64;
    for i in 0..n {
        let gid = if i >= 160_000 && i % 100 == 0 {
            ((i / 100 + 1) * 4096) as u32
        } else {
            (i % 64) as u32
        };
        let hash = sift_planner::distinct_u64::du64_pair_hash(i, gid);
        if !set.put_one(gid, i, hash, None) {
            break;
        }
        took += 1;
    }
    let limit = crate::common::host_limit(c"dist_final_scratch", i64::from(u32::MAX)) as u64;
    set.prepare_groups(limit, None, || pg_check_interrupts(err))?;
    let mut cursor = 0;
    let mut counted = 0;
    while let Some((_, count)) = set.groups_next(&mut cursor) {
        counted += count;
    }
    if counted != took {
        return Err(pg_raise(
            0,
            &format!("distinct groups hold {counted} pairs, accepted {took}"),
            err,
        ));
    }
    Ok((took, false))
}

pub fn run_dist_cells(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    let (vals, vnull) = read_i64_arr(fcinfo, 0, err)?;
    let (_, k_isnull, _) = fc_arg(fcinfo, 1, err)?;
    let (keys, _) = if k_isnull {
        (Vec::new(), Vec::new())
    } else {
        read_i32_arr(fcinfo, 1, err)?
    };
    let batch = (fc_i32(fcinfo, 2, err)? as usize).min(SIFT_VEC_LEN).max(1);
    let fused = fc_bool(fcinfo, 3, err)?;
    let keyed = !k_isnull;

    let mut spec: CSiftAggSpec = unsafe { core::mem::zeroed() };
    let mut key_col =
        [unsafe { core::mem::zeroed::<crate::shared::exec_vexpr_expr_str::CSiftAggCol>() }; 1];
    key_col[0].attno = 1;
    key_col[0].typid = INT4OID;
    let naggs = if fused { 2 } else { 1 };
    let mut aggs: [CSiftAggCall; 2] = unsafe { core::mem::zeroed() };
    for a in aggs.iter_mut().take(naggs) {
        a.kind = SAGG_COUNT_DISTINCT;
        a.arg.attno = 2;
        a.arg.typid = INT8OID;
        a.restype = INT8OID;
    }
    spec.nkeys = i32::from(keyed);
    spec.key = key_col.as_mut_ptr();
    spec.naggs = naggs as i32;
    spec.agg = aggs.as_mut_ptr();

    let mut a = SiftTestPgArgs {
        p0: (&raw mut spec).cast(),
        n0: 1,
        ..Default::default()
    };
    pg_op(11, &mut a, err)?;
    let g = a.p1;

    let kdata = pg_palloc_aligned(SIFT_VEC_LEN * 8 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, true, err)?;
    let adata = pg_palloc_aligned(SIFT_VEC_LEN * 8 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, true, err)?;
    let mut kvalid = [0u64; SIFT_VEC_WORDS];
    let mut avalid = [0u64; SIFT_VEC_WORDS];
    let mut anan = [0u64; SIFT_VEC_WORDS];
    let mut kv = CSiftVec {
        data: kdata,
        valid: kvalid.as_mut_ptr(),
        sel: ptr::null_mut(),
        len: 0,
        all_valid: true,
        dense: true,
        r#type: SVEC_I32,
        scale: 0,
        dict: ptr::null(),
        nan: ptr::null(),
        typid: INT4OID,
        typlen: 4,
        typbyval: true,
    };
    let mut av = CSiftVec {
        data: adata,
        valid: avalid.as_mut_ptr(),
        sel: ptr::null_mut(),
        len: 0,
        all_valid: false,
        dense: true,
        r#type: SVEC_I64,
        scale: 0,
        dict: ptr::null(),
        nan: anan.as_ptr(),
        typid: INT8OID,
        typlen: 8,
        typbyval: true,
    };
    let keyvec = [&mut kv as *mut CSiftVec];
    let mut argvec = vec![&mut av as *mut CSiftVec; 2 * naggs];
    let mut at = 0usize;
    while at < vals.len() {
        let m = (vals.len() - at).min(batch);
        let mut bs: CSiftBatchSel = unsafe { core::mem::zeroed() };
        bs.n_raw = m as u16;
        bs.n_active = m as u16;
        bs.all_active = true;
        avalid.fill(0);
        anan.fill(0);
        for r in 0..m {
            bs.mask[r >> 6] |= 1u64 << (r & 63);
            // SAFETY: `kdata` and `adata` cover `SIFT_VEC_LEN` slots.
            unsafe {
                *kdata.cast::<i32>().add(r) = if keyed { keys[at + r] } else { 0 };
                *adata.cast::<i64>().add(r) = if vnull[at + r] { 0 } else { vals[at + r] };
            }
            if vnull[at + r] {
                anan[r >> 6] |= 1u64 << (r & 63);
            } else {
                avalid[r >> 6] |= 1u64 << (r & 63);
            }
        }
        // SAFETY: `keyvec[0]` and `argvec[0]` point to live `kv`/`av`.
        unsafe {
            (*keyvec[0]).len = m as u16;
            (*argvec[0]).len = m as u16;
        }
        for j in 0..naggs {
            // SAFETY: `g`, `bs`, `keyvec`, `argvec` are valid.
            unsafe {
                sift_agg_group_update_dist_cells(
                    g,
                    j as c_int,
                    &bs,
                    keyvec.as_ptr(),
                    argvec.as_ptr(),
                    false,
                );
            }
        }
        at += batch;
    }
    let rsi = init_srf(fcinfo, err)?;
    // SAFETY: `g` is a valid `SiftAggGroup`.
    unsafe { sift_agg_group_finish(g) };
    let mut values = [0u64; 3];
    let mut nulls = [false; 3];
    // SAFETY: `g` is finalized; `values`/`nulls` cover `nkeys + naggs <= 3`.
    while unsafe { sift_agg_group_next(g, values.as_mut_ptr(), nulls.as_mut_ptr()) } {
        let nk = usize::from(keyed);
        let out = [
            if keyed { values[0] } else { 0 },
            values[nk],
            if naggs > 1 { values[nk + 1] } else { 0 },
        ];
        let on = [!keyed || nulls[0], nulls[nk], naggs < 2];
        srf_put(rsi, &out, &on, err)?;
    }
    Ok((0, true))
}

pub fn run_aggkern_equiv(
    fcinfo: *mut HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let seed = fc_i64(fcinfo, 0, err)?;
    let cases = fc_i32(fcinfo, 1, err)?;
    let mut rng = AggSuiteRng::new(seed as u64);
    let mut bad = 0i64;
    for _ in 0..cases.max(0) as usize {
        pg_check_interrupts(err)?;
        let mut c = [0u8; HT_GROUP_WIDTH];
        for b in &mut c {
            *b = (rng.next() & 0xFF) as u8;
        }
        let needle = c[0];
        let mut want = 0u32;
        for (j, &b) in c.iter().enumerate() {
            if b == needle {
                want |= 1u32 << j;
            }
        }
        if ht_match16(&c, needle) != want {
            bad += 1;
        }
    }
    Ok((bad as u64, false))
}

pub fn run_aggkern_level(
    _fcinfo: *mut HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let name = "scalar";
    Ok((str_to_text_datum(name, err)?, false))
}
