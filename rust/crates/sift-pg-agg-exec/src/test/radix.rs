use crate::abi::vec::{CSiftAggSlot64, CSiftRadixShape, CSiftSaltedHT};
use crate::group::dist_tiered::sift_ht_ext_ptr;
use crate::hash::dist::sift_dist_count;
use crate::hash::table::sift_ht_destroy;
use crate::par::exec_bridges::{
    CRadixOutRec, CSiftI128Radix, CSiftStateSum128, sift_rs_radix_test_gen_row,
    sift_rs_radix_test_verify, sift_rs_radix_test_wide_key,
};
use crate::test::leaves::{
    check_attach, check_detach, check_drain, check_finish, check_groups_out, check_launch,
    check_rows_scanned,
};
use crate::test::pg::{TestResult, fc_i32, fc_i64, form_tuple};
use crate::vexpr::host::sift_ht_init_ex;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_ht::{hash_bytes, hash1};
const MODE_WIDE: u32 = 1;
const MODE_DISTINCT: u32 = 2;
const MODE_UNGROUPED: u32 = 3;
use crate::abi::vec::{SIFT_HT_MIN_SLOTS, SIFT_HT_NO_EXT};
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
use crate::abi::par::CSiftParCoord;
use crate::par::radix::{
    sift_par_budget_chunks, sift_par_coord_size, sift_par_next_morsel, sift_par_next_part,
    sift_radix_join, sift_radix_leave, sift_radix_scan_done,
};
use crate::par::radix_io::{
    CSiftRadixSink, sift_radix_local_dist_add, sift_radix_local_ext, sift_radix_local_finish,
    sift_radix_local_new, sift_radix_local_upsert, sift_radix_local_upsert_wide,
    sift_radix_scan_part, sift_radix_sink_finish, sift_radix_sink_new, sift_radix_sink_put,
};
unsafe extern "C" fn noop_radix_consume(_: *mut c_void, _: *const c_void, _: u32) {}
#[inline]
unsafe fn sift_rec_merge(m: *mut CRecMerge, rec: *const u8) {
    unsafe { crate::vexpr::host::sift_rec_merge(m.cast(), rec) }
}
#[inline]
fn wide_hash(buf: &[u8; 24], nulls: u64) -> u64 {
    hash_bytes(buf) ^ nulls.wrapping_mul(0xBF58_476D_1CE4_E5B9)
}
#[inline]
fn slot_cmsm_init(s: &mut CSiftAggSlot64) {
    unsafe {
        let p = s.agg_raw.as_mut_ptr().cast::<i64>();
        *p = 0;
        *p.add(1) = 0;
        *p.add(2) = i64::MAX;
        *p.add(3) = i64::MIN;
    }
}
#[inline]
fn slot_cmsm_add(s: &mut CSiftAggSlot64, v: i64) {
    unsafe {
        let p = s.agg_raw.as_mut_ptr().cast::<i64>();
        *p = (*p).wrapping_add(1);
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
    unsafe { slot_cmsm_init(&mut *(s)) };
}
unsafe extern "C" fn radix_shape_merge(
    _sh: *const CSiftRadixShape,
    dst: *mut CSiftAggSlot64,
    dst_ext: *mut u8,
    src: *const CSiftAggSlot64,
    src_ext: *const u8,
) {
    unsafe {
        let dp = (*dst).agg_raw.as_mut_ptr().cast::<i64>();
        let sp = (*src).agg_raw.as_ptr().cast::<i64>();
        *dp = (*dp).wrapping_add(*sp);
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
    let mut sh = CSiftRadixShape {
        wide_key: mode == MODE_WIDE,
        ext_dist_off: SIFT_HT_NO_EXT,
        ..Default::default()
    };
    if mode != MODE_UNGROUPED {
        sh.ext_stride = size_of::<RadixExt>() as u32;
        sh.init = ((radix_shape_init as *const ()) as *const u8).cast();
        sh.merge = ((radix_shape_merge as *const ()) as *const u8).cast();
    }
    if mode == MODE_DISTINCT {
        sh.ext_dist_off = offset_of!(RadixExt, dist) as u32;
    }
    sh
}
unsafe fn radix_scan_morsels(c: *mut CSiftParCoord, sh: &CSiftRadixShape, p: &RadixParams) {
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
                    sift_radix_local_upsert(l, hash1(gd), k.as_ptr().cast(), &mut found);
                    continue;
                }
                let s = if p.mode == MODE_WIDE {
                    let mut kb = [0u8; 24];
                    let mut nulls = 0u64;
                    sift_rs_radix_test_wide_key(gid, kb.as_mut_ptr(), &mut nulls);
                    sift_radix_local_upsert_wide(
                        l,
                        wide_hash(&kb, nulls),
                        kb.as_ptr().cast(),
                        24,
                        nulls,
                        &mut found,
                    )
                } else {
                    let k = [gid, gid.wrapping_mul(7).wrapping_add(1)];
                    sift_radix_local_upsert(l, hash1(gid), k.as_ptr().cast(), &mut found)
                };
                slot_cmsm_add(&mut *(s), gv);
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
        check_rows_scanned(c.cast(), rows);
        sift_radix_local_finish(l);
    }
}
unsafe extern "C" fn radix_merge_block_cb(arg: *mut c_void, block: *const u8, len: u32) {
    let mut rem = unsafe { crate::guard::opt_slice(block, len as usize) };
    while !rem.is_empty() {
        let rec = rem.as_ptr();
        let rlen = unsafe { ptr::read_unaligned(rec.cast::<u32>()) };
        unsafe { sift_rec_merge(arg.cast(), rec) };
        let step = (rlen.max(4) as usize).min(rem.len());
        rem = &rem[step..];
    }
}
unsafe fn radix_merge_parts(
    c: *mut CSiftParCoord,
    sh: &CSiftRadixShape,
    p: &RadixParams,
    sink: *mut CSiftRadixSink,
) {
    unsafe {
        let mut part = 0u32;
        while sift_par_next_part(c, &mut part) {
            let mut ht = CSiftSaltedHT::default();
            let mut m = CRecMerge {
                shape: sh,
                ht: &mut ht,
                dist_bytes: 0,
                ext_copy: 0,
            };
            sift_ht_init_ex(
                &mut ht,
                SIFT_HT_MIN_SLOTS,
                sh.wide_key,
                sh.ext_stride,
                sh.ext_dist_off,
            );
            ht.inline_ext = sh.inline_ext;
            sift_radix_scan_part(c, part, false, radix_merge_block_cb, (&raw mut m).cast());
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
                sift_radix_sink_put(
                    sink.cast(),
                    (&raw const o).cast(),
                    size_of::<CRadixOutRec>() as u32,
                );
            } else {
                for i in 0..(ht.capacity as usize) {
                    if ((*ht.ctrl.add(i)) & 0x80) == 0 {
                        continue;
                    }
                    let s = &*ht.slots.add(i);
                    let e = if ht.ext_stride != 0 {
                        &*sift_ht_ext_ptr(&ht, s).cast::<RadixExt>()
                    } else {
                        continue;
                    };
                    let (id, key_ok) = if p.mode == MODE_WIDE {
                        {
                            let ref_ptr = crate::abi::pg_leaves::u64_p::<u8>(s.key[0]).cast_const();
                            let klen = ptr::read_unaligned(ref_ptr.cast::<u32>());
                            let kbytes = ref_ptr.add(4);
                            let id = ptr::read_unaligned(kbytes.cast::<u64>());
                            let mut kb = [0u8; 24];
                            let mut nulls = 0u64;
                            sift_rs_radix_test_wide_key(id, kb.as_mut_ptr(), &mut nulls);
                            let ok = klen == 24
                                && crate::guard::opt_slice(kbytes, 24) == kb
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
                    let agg = {
                        let ptr: *const i64 = s.agg_raw.as_ptr().cast();
                        crate::guard::opt_slice(ptr, 4)
                    };
                    let dist = if p.mode == MODE_DISTINCT && !e.dist.is_null() {
                        sift_dist_count(e.dist.cast())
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
                    sift_radix_sink_put(
                        sink.cast(),
                        (&raw const o).cast(),
                        size_of::<CRadixOutRec>() as u32,
                    );
                }
            }
            check_groups_out(c.cast(), u64::from(ht.count));
            sift_ht_destroy(&mut ht);
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_radix_test_worker(
    seg: *mut c_void,
    toc: *mut c_void,
) -> sift_abi::SiftStatus {
    let res = (|| -> TestResult<()> {
        let (coord, data, queue) = check_attach(seg, toc)?;
        let c: *mut CSiftParCoord = coord.cast();
        let p = unsafe { *data.cast::<RadixParams>() };
        let mqh = core::ptr::with_exposed_provenance_mut(queue as usize);
        let sh = make_radix_shape(p.mode);
        unsafe {
            if sift_radix_join(c) == 0 {
                radix_scan_morsels(c, &sh, &p);
                sift_radix_scan_done(c);
            }
            let sink = sift_radix_sink_new(mqh, noop_radix_consume, ptr::null_mut());
            radix_merge_parts(c, &sh, &p, sink);
            sift_radix_sink_finish(sink);
            sift_radix_leave(c);
        }
        check_detach(mqh as usize as u64)
    })();
    res.map_or_else(|e| e.status(), |()| sift_abi::SiftStatus::Ok)
}
unsafe extern "C" fn collect_out_rec_cb(arg: *mut c_void, rec: *const c_void, len: u32) {
    if (len as usize) != size_of::<CRadixOutRec>() {
        return;
    }
    let out = unsafe { &mut *arg.cast::<Vec<CRadixOutRec>>() };
    out.push(unsafe { ptr::read_unaligned(rec.cast::<CRadixOutRec>()) });
}
pub fn run_radix_par(fcinfo: *mut sift_abi::HostCallInfo) -> TestResult<(u64, bool)> {
    unsafe {
        let seed = fc_i64(fcinfo, 0)? as u64;
        let workers = fc_i32(fcinfo, 1)?;
        let granules = fc_i32(fcinfo, 2)? as u32;
        let groups = fc_i32(fcinfo, 3)? as u32;
        let mode = fc_i32(fcinfo, 4)? as u32;
        let local_cap = fc_i32(fcinfo, 5)?;
        let arg6 = fc_i32(fcinfo, 6)?;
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
        let coord_sz = sift_par_coord_size(max_chunks, workers);
        let (pcxt, coord, queues, launched) = check_launch(
            workers,
            coord_sz as u64,
            size_of::<RadixParams>() as u64,
            u64::from(max_chunks),
            i64::from(granules),
            i64::from(local_cap),
            (&raw mut p).cast(),
        )?;
        let c: *mut CSiftParCoord = coord.cast();
        let t0 = std::time::Instant::now();
        let mut got: Vec<CRadixOutRec> = Vec::new();
        {
            if sift_radix_join(c) == 0 {
                radix_scan_morsels(c, &sh, &p);
                sift_radix_scan_done(c);
            }
            let sink = sift_radix_sink_new(
                ptr::null_mut(),
                collect_out_rec_cb,
                (&mut got as *mut Vec<CRadixOutRec>).cast(),
            );
            radix_merge_parts(c, &sh, &p, sink);
            sift_radix_sink_finish(sink);
            sift_radix_leave(c);
        }
        let scan_us = t0.elapsed().as_micros() as i64;
        check_drain(
            queues,
            launched,
            ((collect_out_rec_cb as *const ()) as *mut u8).cast(),
            (&mut got as *mut Vec<CRadixOutRec>).cast(),
        )?;
        let (total_rows, total_groups, chunks_used, n_parts, spilled) =
            check_finish(pcxt, c.cast())?;
        let total_us = t0.elapsed().as_micros() as i64;
        let chunks_used = chunks_used as i32;
        let n_parts = n_parts as u32;
        let spilled = spilled as i32;
        let nrows = granules.wrapping_mul(SIFT_GRANULE_ROWS as u32);
        let bad =
            sift_rs_radix_test_verify(p.seed, p.groups, p.mode, nrows, n_parts, total_rows, &got);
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
        Ok((form_tuple(fcinfo, &vals, &nulls)?, false))
    }
}
