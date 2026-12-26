//! Rust-backed SQL test harnesses for `sift._test_radix_par`, `sift._test_store_*`,
//! and `sift._test_agg_{guards,query_rls,filter,check,card}` (`#[cfg(feature = "testing")]`),
//! replacing `agg_exec_tests_c.c` and `agg_exec_tests_bridge.c`.

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_ht::{hash_bytes, hash1};

use crate::agg::exec::abi::vec::{CSiftAggSlot64, CSiftRadixShape, CSiftSaltedHT};
use crate::agg::exec::group::dist_tiered::sift_ht_ext_ptr;
use crate::agg::exec::hash::dist::sift_dist_count;
use crate::agg::exec::hash::table::{sift_ht_destroy, sift_rs_ht_init_ex};
use crate::agg::exec::par::exec_bridges::{
    CRadixOutRec, CSiftI128Radix, CSiftStateSum128, sift_rs_radix_test_gen_row,
    sift_rs_radix_test_verify, sift_rs_radix_test_wide_key,
};

use crate::agg::exec::test::pg_host::{
    SiftTestPgArgs, TestResult, fc_i32, fc_i64, form_tuple, pg_op,
};

const MODE_WIDE: u32 = 1;
const MODE_DISTINCT: u32 = 2;
const MODE_UNGROUPED: u32 = 3;
use crate::agg::exec::abi::vec::{SIFT_HT_MIN_SLOTS, SIFT_HT_NO_EXT};
use sift_abi::format::SIFT_GRANULE_ROWS;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct RadixParams {
    seed: u64,
    groups: u32,
    mode: u32,
    granules: u32,
}

#[repr(C, align(16))]
#[derive(Copy, Clone, Default)]
struct RadixExt {
    sum: CSiftStateSum128,
    dist: *mut c_void,
    pad: i64,
}

#[repr(C)]
struct CRecMerge {
    shape: *const CSiftRadixShape,
    ht: *mut CSiftSaltedHT,
    dist_bytes: u64,
    ext_copy: u64,
}

use crate::agg::exec::par::radix::{sift_par_budget_chunks, sift_par_coord_size};

#[inline]
unsafe fn sift_par_next_morsel(c: *mut c_void, first: *mut u32, n: *mut u32) -> bool {
    unsafe { crate::agg::exec::par::radix::sift_par_next_morsel(c.cast(), first, n) }
}
#[inline]
unsafe fn sift_par_next_part(c: *mut c_void, part: *mut u32) -> bool {
    unsafe { crate::agg::exec::par::radix::sift_par_next_part(c.cast(), part) }
}
#[inline]
unsafe fn sift_radix_join(c: *mut c_void) -> c_int {
    unsafe { crate::agg::exec::par::radix::sift_radix_join(c.cast()) }
}
#[inline]
unsafe fn sift_radix_scan_done(c: *mut c_void) {
    unsafe { crate::agg::exec::par::radix::sift_radix_scan_done(c.cast()) }
}
#[inline]
unsafe fn sift_radix_leave(c: *mut c_void) {
    unsafe { crate::agg::exec::par::radix::sift_radix_leave(c.cast()) }
}
#[inline]
unsafe fn sift_radix_local_new(c: *mut c_void, sh: *const CSiftRadixShape) -> *mut c_void {
    unsafe { crate::agg::exec::par::radix_io::sift_radix_local_new(c.cast(), sh.cast()) }.cast()
}
#[inline]
unsafe fn sift_radix_local_upsert(
    l: *mut c_void,
    h: u64,
    k: *const [u64; 2],
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    unsafe {
        crate::agg::exec::par::radix_io::sift_radix_local_upsert(l.cast(), h, k.cast(), found)
    }
}
#[inline]
unsafe fn sift_radix_local_upsert_wide(
    l: *mut c_void,
    h: u64,
    key: *const u8,
    len: u32,
    nulls: u64,
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    unsafe {
        crate::agg::exec::par::radix_io::sift_radix_local_upsert_wide(
            l.cast(),
            h,
            key.cast(),
            len,
            nulls,
            found,
        )
    }
}
#[inline]
unsafe fn sift_radix_local_ext(l: *mut c_void, s: *mut CSiftAggSlot64) -> *mut u8 {
    unsafe { crate::agg::exec::par::radix_io::sift_radix_local_ext(l.cast(), s) }
}
#[inline]
unsafe fn sift_radix_local_dist_add(l: *mut c_void, s: *mut CSiftAggSlot64, v: u64) {
    unsafe { crate::agg::exec::par::radix_io::sift_radix_local_dist_add(l.cast(), s, v) }
}
#[inline]
unsafe fn sift_radix_local_finish(l: *mut c_void) {
    unsafe { crate::agg::exec::par::radix_io::sift_radix_local_finish(l.cast()) }
}
unsafe extern "C" fn noop_radix_consume(_: *mut c_void, _: *const c_void, _: u32) {}

#[inline]
unsafe fn sift_radix_sink_new(
    mqh: *mut c_void,
    consume: Option<unsafe extern "C" fn(*mut c_void, *const c_void, u32)>,
    arg: *mut c_void,
) -> *mut c_void {
    unsafe {
        crate::agg::exec::par::radix_io::sift_radix_sink_new(
            mqh,
            consume.unwrap_or(noop_radix_consume),
            arg,
        )
    }
    .cast()
}
#[inline]
unsafe fn sift_radix_sink_put(s: *mut c_void, rec: *const c_void, len: u32) {
    unsafe { crate::agg::exec::par::radix_io::sift_radix_sink_put(s.cast(), rec, len) }
}
#[inline]
unsafe fn sift_radix_sink_finish(s: *mut c_void) {
    unsafe { crate::agg::exec::par::radix_io::sift_radix_sink_finish(s.cast()) }
}
#[inline]
unsafe fn sift_radix_scan_part(
    c: *mut c_void,
    part: u32,
    keep: bool,
    cb: unsafe extern "C" fn(*mut c_void, *const u8, u32),
    arg: *mut c_void,
) {
    unsafe { crate::agg::exec::par::radix_io::sift_radix_scan_part(c.cast(), part, keep, cb, arg) }
}
#[inline]
unsafe fn sift_rec_merge(m: *mut CRecMerge, rec: *const u8) {
    unsafe { crate::agg::exec::vexpr::host::sift_rec_merge(m.cast(), rec) }
}

#[inline]
fn wide_hash(buf: &[u8; 24], nulls: u64) -> u64 {
    hash_bytes(buf) ^ nulls.wrapping_mul(0xBF58_476D_1CE4_E5B9)
}

#[inline]
unsafe fn slot_cmsm_init(s: *mut CSiftAggSlot64) {
    // SAFETY: `s.agg_raw` is 32 bytes aligned to 8.
    unsafe {
        let p = (*s).agg_raw.as_mut_ptr().cast::<i64>();
        *p.add(0) = 0;
        *p.add(1) = 0;
        *p.add(2) = i64::MAX;
        *p.add(3) = i64::MIN;
    }
}

#[inline]
unsafe fn slot_cmsm_add(s: *mut CSiftAggSlot64, v: i64) {
    // SAFETY: `s.agg_raw` holds `[count, sum, min, max]`.
    unsafe {
        let p = (*s).agg_raw.as_mut_ptr().cast::<i64>();
        *p.add(0) = (*p.add(0)).wrapping_add(1);
        *p.add(1) = (*p.add(1)).wrapping_add(v);
        if v < *p.add(2) {
            *p.add(2) = v;
        }
        if v > *p.add(3) {
            *p.add(3) = v;
        }
    }
}

unsafe extern "C" fn radix_shape_init(
    _sh: *const CSiftRadixShape,
    s: *mut CSiftAggSlot64,
    _ext: *mut u8,
) {
    // SAFETY: `s` is a valid slot pointer.
    unsafe { slot_cmsm_init(s) };
}

unsafe extern "C" fn radix_shape_merge(
    _sh: *const CSiftRadixShape,
    dst: *mut CSiftAggSlot64,
    dst_ext: *mut u8,
    src: *const CSiftAggSlot64,
    src_ext: *const u8,
) {
    // SAFETY: `dst`, `src`, `dst_ext`, `src_ext` are valid pointers.
    unsafe {
        let dp = (*dst).agg_raw.as_mut_ptr().cast::<i64>();
        let sp = (*src).agg_raw.as_ptr().cast::<i64>();
        *dp.add(0) = (*dp.add(0)).wrapping_add(*sp.add(0));
        *dp.add(1) = (*dp.add(1)).wrapping_add(*sp.add(1));
        if *sp.add(2) < *dp.add(2) {
            *dp.add(2) = *sp.add(2);
        }
        if *sp.add(3) > *dp.add(3) {
            *dp.add(3) = *sp.add(3);
        }
        let de = &mut *dst_ext.cast::<RadixExt>();
        let se = &*src_ext.cast::<RadixExt>();
        let a = ((de.sum.sum.hi as u64 as u128) << 64) | u128::from(de.sum.sum.lo);
        let b = ((se.sum.sum.hi as u64 as u128) << 64) | u128::from(se.sum.sum.lo);
        let sum = a.wrapping_add(b);
        de.sum.sum.lo = sum as u64;
        de.sum.sum.hi = (sum >> 64) as i64;
        de.sum.n = de.sum.n.wrapping_add(se.sum.n);
    }
}

fn make_radix_shape(mode: u32) -> CSiftRadixShape {
    // SAFETY: zero-initialized `CSiftRadixShape` is valid.
    let mut sh: CSiftRadixShape = unsafe { MaybeUninit::zeroed().assume_init() };
    sh.wide_key = mode == MODE_WIDE;
    sh.ext_dist_off = SIFT_HT_NO_EXT;
    if mode != MODE_UNGROUPED {
        sh.ext_stride = size_of::<RadixExt>() as u32;
        sh.init = (radix_shape_init as *const ()) as *const c_void;
        sh.merge = (radix_shape_merge as *const ()) as *const c_void;
    }
    if mode == MODE_DISTINCT {
        sh.ext_dist_off = offset_of!(RadixExt, dist) as u32;
    }
    sh
}

unsafe fn radix_scan_morsels(c: *mut c_void, sh: &CSiftRadixShape, p: &RadixParams) {
    // SAFETY: `c` and `sh` are valid; runs inside PG backend/worker.
    unsafe {
        let l = sift_radix_local_new(c, sh);
        let mut first = 0u32;
        let mut n = 0u32;
        let mut rows = 0u64;
        while sift_par_next_morsel(c, &mut first, &mut n) {
            let start = u64::from(first) * (SIFT_GRANULE_ROWS as u64);
            let end = u64::from(first + n) * (SIFT_GRANULE_ROWS as u64);
            for r in start..end {
                rows += 1;
                let mut gid = 0u64;
                let mut gv = 0i64;
                let mut gd = 0u64;
                sift_rs_radix_test_gen_row(p.seed, p.groups, p.mode, r, &mut gid, &mut gv, &mut gd);
                let mut found = false;
                if p.mode == MODE_UNGROUPED {
                    let k = [gd, gd.wrapping_mul(7).wrapping_add(1)];
                    sift_radix_local_upsert(l, hash1(gd), &k, &mut found);
                    continue;
                }
                let s = if p.mode == MODE_WIDE {
                    let mut kb = [0u8; 24];
                    let mut nulls = 0u64;
                    sift_rs_radix_test_wide_key(gid, kb.as_mut_ptr(), &mut nulls);
                    sift_radix_local_upsert_wide(
                        l,
                        wide_hash(&kb, nulls),
                        kb.as_ptr(),
                        24,
                        nulls,
                        &mut found,
                    )
                } else {
                    let k = [gid, gid.wrapping_mul(7).wrapping_add(1)];
                    sift_radix_local_upsert(l, hash1(gid), &k, &mut found)
                };
                slot_cmsm_add(s, gv);
                let ext = &mut *sift_radix_local_ext(l, s).cast::<RadixExt>();
                let a = ((ext.sum.sum.hi as u64 as u128) << 64) | u128::from(ext.sum.sum.lo);
                let delta_lo = (gv as u64) << 40;
                let delta_hi = (gv >> 24) as u64;
                let b = (u128::from(delta_hi) << 64) | u128::from(delta_lo);
                let sum = a.wrapping_add(b);
                ext.sum.sum.lo = sum as u64;
                ext.sum.sum.hi = (sum >> 64) as i64;
                ext.sum.n = ext.sum.n.wrapping_add(1);
                if p.mode == MODE_DISTINCT {
                    sift_radix_local_dist_add(l, s, gd);
                }
            }
        }
        let mut a = SiftTestPgArgs {
            p0: c,
            u0: rows,
            n0: 5,
            ..Default::default()
        };
        let mut eb = SiftErrBuf::default();
        let _ = pg_op(12, &mut a, &mut eb);
        sift_radix_local_finish(l);
    }
}

unsafe extern "C" fn radix_merge_block_cb(arg: *mut c_void, block: *const u8, len: u32) {
    let mut off = 0u32;
    while off < len {
        // SAFETY: record starts with `u32` total length at offset 0.
        let rec = unsafe { block.add(off as usize) };
        let rlen = unsafe { ptr::read_unaligned(rec.cast::<u32>()) };
        // SAFETY: `arg` is `*mut CRecMerge`.
        unsafe { sift_rec_merge(arg.cast(), rec) };
        off = off.wrapping_add(rlen.max(4));
    }
}

unsafe fn radix_merge_parts(
    c: *mut c_void,
    sh: &CSiftRadixShape,
    p: &RadixParams,
    sink: *mut c_void,
) {
    let mut part = 0u32;
    // SAFETY: `c`, `sh`, `sink` are valid pointers.
    while unsafe { sift_par_next_part(c, &mut part) } {
        let mut ht: CSiftSaltedHT = unsafe { MaybeUninit::zeroed().assume_init() };
        let mut m = CRecMerge {
            shape: sh,
            ht: &mut ht,
            dist_bytes: 0,
            ext_copy: 0,
        };
        unsafe {
            let mut err = SiftErrBuf::default();
            let _ = sift_rs_ht_init_ex(
                &mut ht,
                SIFT_HT_MIN_SLOTS,
                sh.wide_key,
                sh.ext_stride,
                sh.ext_dist_off,
                &mut err,
            );
            ht.inline_ext = sh.inline_ext;
            sift_radix_scan_part(
                c,
                part,
                false,
                radix_merge_block_cb,
                (&mut m as *mut CRecMerge).cast(),
            );
        }
        if p.mode == MODE_UNGROUPED {
            let o = CRadixOutRec {
                id: 0,
                cnt: i64::from(ht.count),
                sum: 0,
                mn: 0,
                mx: 0,
                s: CSiftStateSum128::default(),
                dist: 0,
                key_ok: false,
            };
            unsafe {
                sift_radix_sink_put(
                    sink,
                    (&o as *const CRadixOutRec).cast(),
                    size_of::<CRadixOutRec>() as u32,
                );
            }
        } else {
            for i in 0..(ht.capacity as usize) {
                // SAFETY: `i < ht.capacity`.
                if (unsafe { *ht.ctrl.add(i) } & 0x80) == 0 {
                    continue;
                }
                // SAFETY: `i` is an occupied slot.
                let s = unsafe { &*ht.slots.add(i) };
                let e = if ht.ext_stride != 0 {
                    // SAFETY: slot has ext block.
                    unsafe { &*sift_ht_ext_ptr(&ht, s).cast::<RadixExt>() }
                } else {
                    continue;
                };
                let (id, key_ok) = if p.mode == MODE_WIDE {
                    // SAFETY: wide key pointer at `s.key[0]` (`len: u32, bytes[]`) and `key_nulls` at `s.key[1]`.
                    unsafe {
                        let ref_ptr = s.key[0] as usize as *const u8;
                        let klen = ptr::read(ref_ptr.cast::<u32>());
                        let kbytes = ref_ptr.add(4);
                        let id = ptr::read_unaligned(kbytes.cast::<u64>());
                        let mut kb = [0u8; 24];
                        let mut nulls = 0u64;
                        sift_rs_radix_test_wide_key(id, kb.as_mut_ptr(), &mut nulls);
                        let ok = klen == 24
                            && core::slice::from_raw_parts(kbytes, 24) == kb
                            && s.key[1] == nulls
                            && s.hash64 == wide_hash(&kb, nulls);
                        (id, ok)
                    }
                } else {
                    let id = s.key[0];
                    let ok =
                        s.key[1] == id.wrapping_mul(7).wrapping_add(1) && s.hash64 == hash1(id);
                    (id, ok)
                };
                // SAFETY: `s.agg_raw` holds 4 `i64`s.
                let agg =
                    unsafe { core::slice::from_raw_parts(s.agg_raw.as_ptr().cast::<i64>(), 4) };
                let dist = if p.mode == MODE_DISTINCT && !e.dist.is_null() {
                    // SAFETY: `e.dist` is a valid `CSiftDistSet`.
                    unsafe { sift_dist_count(e.dist.cast()) }
                } else {
                    0
                };
                let o = CRadixOutRec {
                    id,
                    cnt: agg[0],
                    sum: agg[1],
                    mn: agg[2],
                    mx: agg[3],
                    s: CSiftStateSum128 {
                        sum: CSiftI128Radix {
                            lo: e.sum.sum.lo,
                            hi: e.sum.sum.hi,
                        },
                        n: e.sum.n,
                        pad: 0,
                    },
                    dist,
                    key_ok,
                };
                unsafe {
                    sift_radix_sink_put(
                        sink,
                        (&o as *const CRadixOutRec).cast(),
                        size_of::<CRadixOutRec>() as u32,
                    );
                }
            }
        }
        // SAFETY: update atomic `total_groups_out` and destroy local HT.
        unsafe {
            let mut a = SiftTestPgArgs {
                p0: c,
                u0: u64::from(ht.count),
                n0: 6,
                ..Default::default()
            };
            let mut eb = SiftErrBuf::default();
            let _ = pg_op(12, &mut a, &mut eb);
            sift_ht_destroy(&mut ht);
        }
    }
}

/// Parallel worker entrypoint called from `sift_radix_test_worker`.
///
/// # Safety
/// `seg`, `toc`, and `err` must be valid PG parallel worker pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_radix_test_worker(
    seg: *mut c_void,
    toc: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftTestPgArgs {
        p0: seg,
        p1: toc,
        n0: 2,
        ..Default::default()
    };
    if let Err(st) = pg_op(12, &mut a, err) {
        return st;
    }
    let c = a.p2;
    // SAFETY: `a.p3` points to `RadixParams` in DSM.
    let p = unsafe { *a.p3.cast::<RadixParams>() };
    let mqh = a.u0 as usize as *mut c_void;
    let sh = make_radix_shape(p.mode);
    // SAFETY: `c`, `sh`, `mqh` are valid in this parallel worker.
    unsafe {
        if sift_radix_join(c) == 0 {
            radix_scan_morsels(c, &sh, &p);
            sift_radix_scan_done(c);
        }
        let sink = sift_radix_sink_new(mqh, None, ptr::null_mut());
        radix_merge_parts(c, &sh, &p, sink);
        sift_radix_sink_finish(sink);
        sift_radix_leave(c);
    }
    let mut det = SiftTestPgArgs {
        u0: mqh as usize as u64,
        n0: 3,
        ..Default::default()
    };
    match pg_op(12, &mut det, err) {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

unsafe extern "C" fn collect_out_rec_cb(arg: *mut c_void, rec: *const c_void, len: u32) {
    if (len as usize) != size_of::<CRadixOutRec>() {
        return;
    }
    // SAFETY: `arg` points to `Vec<CRadixOutRec>` and `rec` holds one `CRadixOutRec`.
    let out = unsafe { &mut *arg.cast::<Vec<CRadixOutRec>>() };
    out.push(unsafe { ptr::read_unaligned(rec.cast::<CRadixOutRec>()) });
}

pub(crate) fn run_radix_par(fcinfo: *mut c_void, err: *mut SiftErrBuf) -> TestResult<(u64, bool)> {
    let seed = fc_i64(fcinfo, 0, err)? as u64;
    let workers = fc_i32(fcinfo, 1, err)?;
    let granules = fc_i32(fcinfo, 2, err)? as u32;
    let groups = fc_i32(fcinfo, 3, err)? as u32;
    let mode = fc_i32(fcinfo, 4, err)? as u32;
    let local_cap = fc_i32(fcinfo, 5, err)?;
    let arg6 = fc_i32(fcinfo, 6, err)?;
    // SAFETY: pure budget query.
    let max_chunks = if arg6 != 0 {
        arg6 as u32
    } else {
        sift_par_budget_chunks()
    };
    let mut p = RadixParams {
        seed,
        groups,
        mode,
        granules,
    };
    let sh = make_radix_shape(mode);
    // SAFETY: pure size query.
    let coord_sz = sift_par_coord_size(max_chunks, workers);

    let mut la = SiftTestPgArgs {
        p0: (&mut p as *mut RadixParams).cast(),
        u0: coord_sz as u64,
        u1: size_of::<RadixParams>() as u64,
        u2: u64::from(max_chunks),
        i0: i64::from(granules),
        i1: i64::from(local_cap),
        n0: 0,
        n1: workers,
        ..Default::default()
    };
    pg_op(12, &mut la, err)?;
    let pcxt = la.p1;
    let c = la.p2;
    let queues = la.p3;
    let launched = la.n1;

    let t0 = std::time::Instant::now();
    // SAFETY: leader participates in scan and merge phases.
    let mut got: Vec<CRadixOutRec> = Vec::new();
    unsafe {
        if sift_radix_join(c) == 0 {
            radix_scan_morsels(c, &sh, &p);
            sift_radix_scan_done(c);
        }
        let sink = sift_radix_sink_new(
            ptr::null_mut(),
            Some(collect_out_rec_cb),
            (&mut got as *mut Vec<CRadixOutRec>).cast(),
        );
        radix_merge_parts(c, &sh, &p, sink);
        sift_radix_sink_finish(sink);
        sift_radix_leave(c);
    }
    let scan_us = t0.elapsed().as_micros() as i64;
    let mut dr = SiftTestPgArgs {
        p0: queues,
        p1: (collect_out_rec_cb as *const ()) as *mut c_void,
        p2: (&mut got as *mut Vec<CRadixOutRec>).cast(),
        n0: 4,
        n1: launched,
        ..Default::default()
    };
    pg_op(12, &mut dr, err)?;
    let mut fin = SiftTestPgArgs {
        p1: pcxt,
        p2: c,
        n0: 1,
        ..Default::default()
    };
    pg_op(12, &mut fin, err)?;
    let total_us = t0.elapsed().as_micros() as i64;
    let total_rows = fin.u0;
    let total_groups = fin.u1;
    let chunks_used = fin.u2 as i32;
    let n_parts = fin.i0 as u32;
    let spilled = fin.i1 as i32;

    let nrows = granules.wrapping_mul(SIFT_GRANULE_ROWS as u32);
    // SAFETY: `got` is valid for `got.len()` elements.
    let bad = unsafe {
        sift_rs_radix_test_verify(
            p.seed,
            p.groups,
            p.mode,
            nrows,
            n_parts,
            total_rows,
            got.as_ptr(),
            got.len() as u32,
        )
    };
    let vals = [
        launched as u64,
        total_groups,
        bad as u64,
        spilled as u64,
        chunks_used as u64,
        total_us as u64,
        scan_us as u64,
    ];
    let nulls = [false; 7];
    Ok((form_tuple(fcinfo, &vals, &nulls, err)?, false))
}
