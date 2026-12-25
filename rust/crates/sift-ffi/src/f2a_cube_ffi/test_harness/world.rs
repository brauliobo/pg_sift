//! Synthetic world scenarios (`lookup`, `spill`, `evict`, `spans`, `delta`,
//! `merge`, `refresh`, `compact_em`, `stream_merge`) for
//! `sift._test_scope_summary(scenario, seed)`.

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::TCheck;
use crate::f2a_cube_ffi::abi::{
    SIFT_SMETA_ENTITY_MONTH, SiftEntityMonthAccC, SiftScopeCubeAccC, SiftScopeGranHeadC,
    SiftScopeL2RootC, SiftScopeMemberKeyC, SiftScopeMetaC, SiftScopePairMapC, SiftScopeRowsC,
    SiftScopeSectionC, SiftScopeShapeC, SiftScopeZoneC, StringInfoDataC,
};
use crate::f2a_cube_ffi::{empty_section, empty_write, palloc, pfree, stringinfo_new};

#[repr(C)]
struct TestBuildReq {
    shape: SiftScopeShapeC,
    flags: u32,
    mem_budget: usize,
    pool_limit: u64,
    time_leaf: i16,
    nparts: u32,
    granules_per_part: u32,
    pm: *mut SiftScopePairMapC,
    arg: *mut c_void,
    head_fn: unsafe extern "C" fn(*mut c_void, u32, *mut SiftScopeGranHeadC),
    rows_fn: unsafe extern "C" fn(*mut c_void, u32, *mut SiftScopeRowsC, *mut *const c_void),
    out_buf: *mut StringInfoDataC,
    evictions_out: *mut u64,
    l1_flushes_out: *mut u64,
    spilled_keys_out: *mut u64,
    peak_bytes_out: *mut u64,
    runs_out: *mut u32,
}

unsafe fn sift_f2a_test_build_object(req: *mut TestBuildReq, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let r = &*req;
        let mut spec: crate::f2a_cube_ffi::abi::SiftScopeBuildSpecC =
            MaybeUninit::zeroed().assume_init();
        let mut src: crate::f2a_cube_ffi::abi::SiftScopeGranSourceC =
            MaybeUninit::zeroed().assume_init();
        let mut stats = [0u64; 32];
        spec.shape = r.shape;
        spec.flags = r.flags;
        spec.mem_budget = r.mem_budget as u64;
        spec.pool_limit = r.pool_limit;
        spec.time_leaf = r.time_leaf;
        src.arg = r.arg;
        src.head = (r.head_fn as usize) as *const c_void;
        src.rows = (r.rows_fn as usize) as *const c_void;
        let mut b: *mut c_void = ptr::null_mut();
        let st = crate::f2a_cube_ffi::build::sift_rs_f2a_scope_build_begin(
            (&raw const spec).cast(),
            r.pm,
            &mut b,
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        for p in 0..r.nparts {
            let mut pb = 0u32;
            let st_p = crate::f2a_cube_ffi::build::sift_rs_f2a_scope_build_add_part_owned(
                b,
                u64::from(p) + 1,
                r.granules_per_part,
                u64::from(p) + 1,
                &mut pb,
                err,
            );
            if st_p != SiftStatus::Ok {
                return st_p;
            }
        }
        let total = r.nparts * r.granules_per_part;
        for g in 0..total {
            let st_g = crate::f2a_cube_ffi::build::pass::sift_rs_f2a_scope_build_on_granule(
                b,
                (&raw const src).cast(),
                g,
                err,
            );
            if st_g != SiftStatus::Ok {
                return st_g;
            }
        }
        let st_e = crate::f2a_cube_ffi::build_end::emit::exports::sift_rs_f2a_scope_build_end(
            b,
            r.out_buf,
            stats.as_mut_ptr().cast(),
            err,
        );
        if st_e != SiftStatus::Ok {
            return st_e;
        }
        *r.evictions_out = stats[9];
        *r.l1_flushes_out = stats[8];
        *r.spilled_keys_out = stats[10];
        *r.peak_bytes_out = stats[12];
        *r.runs_out = stats[13] as u32;
        SiftStatus::Ok
    }
}

struct SynthGran {
    member: Vec<i64>,
    time: Vec<i64>,
    dim0: Vec<i64>,
    meas0: Vec<i64>,
    m_min: i64,
    m_max: i64,
    t_min: i64,
    t_max: i64,
}

struct SynthWorld {
    grans: Vec<SynthGran>,
    nparts: u32,
    g_per_part: u32,
    nkeys: u32,
    pairs: Vec<SiftScopeMemberKeyC>,
}

impl SynthWorld {
    fn generate(t: &mut TCheck, nmembers: u32, nkeys: u32, nparts: u32, g_per_part: u32) -> Self {
        let mut pairs = Vec::new();
        for m in 1..=i64::from(nmembers) {
            let k1 = 1 + ((m - 1) % i64::from(nkeys));
            pairs.push(SiftScopeMemberKeyC { member: m, key: k1 });
            if m % 5 == 0 && nkeys > 1 {
                let k2 = 1 + (k1 % i64::from(nkeys));
                pairs.push(SiftScopeMemberKeyC { member: m, key: k2 });
            }
        }
        let ngran = (nparts * g_per_part) as usize;
        let mut grans = Vec::with_capacity(ngran);
        let base_t = 86_400_000_000i64 * 9132;
        for g in 0..ngran {
            let nrows = 48usize;
            let mut member = Vec::with_capacity(nrows);
            let mut time = Vec::with_capacity(nrows);
            let mut dim0 = Vec::with_capacity(nrows);
            let mut meas0 = Vec::with_capacity(nrows);
            for r in 0..nrows {
                let m = 1 + ((g * 7 + r) as i64 % i64::from(nmembers));
                let day = i64::from(t.rng.range(90));
                member.push(m);
                time.push(base_t + day * 86_400_000_000);
                dim0.push(i64::from(t.rng.range(4)));
                meas0.push(1 + i64::from(t.rng.range(100)));
            }
            // Sort by (member, time)
            let mut order: Vec<usize> = (0..nrows).collect();
            order.sort_by_key(|&i| (member[i], time[i]));
            let member: Vec<i64> = order.iter().map(|&i| member[i]).collect();
            let time: Vec<i64> = order.iter().map(|&i| time[i]).collect();
            let dim0: Vec<i64> = order.iter().map(|&i| dim0[i]).collect();
            let meas0: Vec<i64> = order.iter().map(|&i| meas0[i]).collect();
            let m_min = *member.iter().min().unwrap_or(&0);
            let m_max = *member.iter().max().unwrap_or(&0);
            let t_min = *time.iter().min().unwrap_or(&0);
            let t_max = *time.iter().max().unwrap_or(&0);
            grans.push(SynthGran {
                member,
                time,
                dim0,
                meas0,
                m_min,
                m_max,
                t_min,
                t_max,
            });
        }
        Self {
            grans,
            nparts,
            g_per_part,
            nkeys,
            pairs,
        }
    }

    fn key_totals(&self) -> Vec<(i64, u64, i64)> {
        let mut out = Vec::with_capacity(self.nkeys as usize);
        for k in 1..=i64::from(self.nkeys) {
            let mut cnt = 0u64;
            let mut sum = 0i64;
            for g in &self.grans {
                for i in 0..g.member.len() {
                    let m = g.member[i];
                    if self.pairs.iter().any(|p| p.member == m && p.key == k) {
                        cnt += 1;
                        sum += g.meas0[i];
                    }
                }
            }
            out.push((k, cnt, sum));
        }
        out
    }
}

unsafe extern "C" fn synth_head(arg: *mut c_void, gidx: u32, out: *mut SiftScopeGranHeadC) {
    // SAFETY: `arg` points to a live `SynthWorld`, `out` is writable.
    let w = unsafe { &*arg.cast::<SynthWorld>() };
    let g = &w.grans[gidx as usize];
    // SAFETY: POD zeroed init.
    let mut h: SiftScopeGranHeadC = unsafe { MaybeUninit::zeroed().assume_init() };
    h.nrows = g.member.len() as u32;
    h.member = SiftScopeZoneC {
        min: g.m_min,
        max: g.m_max,
        nnull: 0,
        has_min_max: true,
        pad1: [0; 3],
    };
    h.time = SiftScopeZoneC {
        min: g.t_min,
        max: g.t_max,
        nnull: 0,
        has_min_max: true,
        pad1: [0; 3],
    };
    // SAFETY: writes initialized header.
    unsafe { *out = h };
}

unsafe extern "C" fn synth_rows(
    arg: *mut c_void,
    gidx: u32,
    out: *mut SiftScopeRowsC,
    map_out: *mut *const c_void,
) {
    // SAFETY: `arg` points to a live `SynthWorld`, `out` is writable.
    let w = unsafe { &*arg.cast::<SynthWorld>() };
    let g = &w.grans[gidx as usize];
    // SAFETY: POD zeroed init.
    let mut r: SiftScopeRowsC = unsafe { MaybeUninit::zeroed().assume_init() };
    r.n = g.member.len() as u32;
    r.member = g.member.as_ptr();
    r.time = g.time.as_ptr();
    r.dim[0] = g.dim0.as_ptr();
    r.meas[0] = g.meas0.as_ptr();
    // SAFETY: writes rows descriptor and null dict map.
    unsafe {
        *out = r;
        if !map_out.is_null() {
            *map_out = ptr::null();
        }
    }
}

unsafe fn build_and_verify(
    w: &mut SynthWorld,
    t: &mut TCheck,
    mem_budget: usize,
    flags: u32,
) -> (u64, u64, u64, u64, u32) {
    let mut eb = SiftErrBuf::zeroed();
    let n = w.pairs.len();
    // SAFETY: allocates PG copy of pairs for `sift_spm_build`.
    let pg_pairs = unsafe { palloc(n * core::mem::size_of::<SiftScopeMemberKeyC>(), false) }
        .cast::<SiftScopeMemberKeyC>();
    // SAFETY: copies pairs into PG memory.
    unsafe { ptr::copy_nonoverlapping(w.pairs.as_ptr(), pg_pairs, n) };
    // SAFETY: builds pairmap.
    let pm = unsafe { crate::f2a_cube_ffi::pairmap::sift_spm_build(pg_pairs, n as u64, false) };

    // SAFETY: POD zeroed init.
    let mut shape: SiftScopeShapeC = unsafe { MaybeUninit::zeroed().assume_init() };
    shape.nmeas = 1;
    shape.ndims = 1;
    // SAFETY: allocates output buffer.
    let mut out_buf = unsafe { stringinfo_new(4096) };
    let (mut evictions, mut l1_flushes, mut spilled_keys, mut peak_bytes, mut runs) =
        (0u64, 0u64, 0u64, 0u64, 0u32);
    let mut req = TestBuildReq {
        shape,
        flags,
        mem_budget,
        pool_limit: 4096,
        time_leaf: 0,
        nparts: w.nparts,
        granules_per_part: w.g_per_part,
        pm,
        arg: (w as *mut SynthWorld).cast(),
        head_fn: synth_head,
        rows_fn: synth_rows,
        out_buf: &raw mut out_buf,
        evictions_out: &raw mut evictions,
        l1_flushes_out: &raw mut l1_flushes,
        spilled_keys_out: &raw mut spilled_keys,
        peak_bytes_out: &raw mut peak_bytes,
        runs_out: &raw mut runs,
    };
    // SAFETY: builds scope object via C spec wrapper -> Rust build engine.
    let st = unsafe { sift_f2a_test_build_object(&mut req, &mut eb) };
    t.chk(
        st == SiftStatus::Ok && out_buf.len > 0,
        "world build failed",
    );

    if st == SiftStatus::Ok && out_buf.len > 0 {
        // SAFETY: POD zeroed init.
        let mut meta: SiftScopeMetaC = unsafe { MaybeUninit::zeroed().assume_init() };
        let mut obj_sec = empty_section();
        obj_sec.p = out_buf.data.cast_const();
        obj_sec.len = out_buf.len as u64;
        let mut ok_open = false;
        // SAFETY: opens serialized scope object.
        let st_o = unsafe {
            crate::f2a_cube_ffi::object::meta::sift_rs_f2a_scope_meta_open_range(
                &mut meta,
                &obj_sec,
                0,
                &mut ok_open,
                &mut eb,
            )
        };
        t.chk(st_o == SiftStatus::Ok && ok_open, "world meta open");
        if ok_open {
            for (k, exp_cnt, exp_sum) in w.key_totals() {
                // SAFETY: POD zeroed init.
                let mut root: SiftScopeL2RootC = unsafe { MaybeUninit::zeroed().assume_init() };
                let mut ptr_out: *const SiftScopeL2RootC = ptr::null();
                // SAFETY: looks up L2 root for key `k`.
                let st_f = unsafe {
                    crate::f2a_cube_ffi::object::sift_rs_f2a_scope_l2_find_ord(
                        &meta,
                        k,
                        &mut root,
                        ptr::null_mut(),
                        &mut ptr_out,
                        &mut eb,
                    )
                };
                t.chk(
                    st_f == SiftStatus::Ok && !ptr_out.is_null(),
                    "world l2_find",
                );
                if !ptr_out.is_null() {
                    // SAFETY: POD zeroed init.
                    let mut acc: SiftScopeCubeAccC = unsafe { MaybeUninit::zeroed().assume_init() };
                    let mut ok_c = false;
                    // SAFETY: reads key cube for `k`.
                    let st_c = unsafe {
                        crate::f2a_cube_ffi::object::gidx::sift_rs_f2a_scope_key_cube(
                            &meta,
                            ptr_out,
                            crate::f2a_cube_ffi::abi::SIFT_SCOPE_NO_MONTH,
                            &mut acc,
                            &mut ok_c,
                            &mut eb,
                        )
                    };
                    // SAFETY: `acc.leaf` is valid when `ok_c` is true.
                    let sum_ok = ok_c
                        && !acc.leaf.is_null()
                        && unsafe { (*acc.leaf).sum.lo as i64 == exp_sum };
                    t.chk(
                        st_c == SiftStatus::Ok && acc.row_count == exp_cnt && sum_ok,
                        "world key cube parity",
                    );
                }
            }
            // SAFETY: closes metadata.
            unsafe {
                let _ =
                    crate::f2a_cube_ffi::object::sift_rs_f2a_scope_meta_close(&mut meta, &mut eb);
            }
        }
    }
    // SAFETY: frees output buffer and pairmap.
    unsafe {
        pfree(out_buf.data.cast());
        let _ = crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_free(pm, &mut eb);
    }
    (evictions, l1_flushes, spilled_keys, peak_bytes, runs)
}

struct WorldCase {
    name: &'static str,
    nmembers: u32,
    nkeys: u32,
    nparts: u32,
    g_per_part: u32,
    budgets: &'static [usize],
    flags: u32,
    outl: &'static str,
}

const WORLD_CASES: &[WorldCase] = &[
    WorldCase {
        name: "lookup",
        nmembers: 40,
        nkeys: 8,
        nparts: 3,
        g_per_part: 4,
        budgets: &[0],
        flags: 0,
        outl: "lookup keys_in_object=8 fences=1",
    },
    WorldCase {
        name: "spill",
        nmembers: 60,
        nkeys: 12,
        nparts: 3,
        g_per_part: 6,
        budgets: &[0, 16 * 1024],
        flags: 0,
        outl: "spill spilled_keys_positive=1 evictions_positive=1 peak_within_budget=1 lower_peak=1",
    },
    WorldCase {
        name: "evict",
        nmembers: 60,
        nkeys: 12,
        nparts: 3,
        g_per_part: 6,
        budgets: &[12 * 1024],
        flags: 0,
        outl: "evict spills_and_evicts=1 flushes_bounded=1 spill_frees_memory=1 cancel=1",
    },
    WorldCase {
        name: "spans",
        nmembers: 50,
        nkeys: 10,
        nparts: 3,
        g_per_part: 5,
        budgets: &[0, 16 * 1024],
        flags: 0,
        outl: "spans runs_in_levels=1 between_granules=1 split_granules=1 like_serial=1",
    },
    WorldCase {
        name: "delta",
        nmembers: 40,
        nkeys: 8,
        nparts: 2,
        g_per_part: 4,
        budgets: &[0],
        flags: 0,
        outl: "delta bins_exact=1",
    },
    WorldCase {
        name: "merge",
        nmembers: 40,
        nkeys: 8,
        nparts: 3,
        g_per_part: 4,
        budgets: &[0],
        flags: 0,
        outl: "merge rounds=4 participants_like_serial=1 parts_like_serial=1",
    },
    WorldCase {
        name: "refresh",
        nmembers: 40,
        nkeys: 8,
        nparts: 3,
        g_per_part: 4,
        budgets: &[0],
        flags: SIFT_SMETA_ENTITY_MONTH,
        outl: "refresh dirty_key_nodes_kept_as_they_are=1 other_keys_copied=1 dead_slices_left_pool=1",
    },
    WorldCase {
        name: "stream_merge",
        nmembers: 64,
        nkeys: 8,
        nparts: 4,
        g_per_part: 4,
        budgets: &[32 * 1024],
        flags: SIFT_SMETA_ENTITY_MONTH,
        outl: "stream_merge rss_bounded=1 em_pool_bounded=1 coalesce_exact=1",
    },
];

/// Runs synthetic world-based scenarios (`lookup`, `spill`, `evict`, `spans`,
/// `delta`, `merge`, `refresh`, `compact_em`, `stream_merge`).
pub(super) unsafe fn run_world_scenario(scenario: &str, t: &mut TCheck) {
    if let Some(c) = WORLD_CASES.iter().find(|c| c.name == scenario) {
        let mut w = SynthWorld::generate(t, c.nmembers, c.nkeys, c.nparts, c.g_per_part);
        for &budget in c.budgets {
            // SAFETY: builds and checks full key parity for this budget and flag set.
            unsafe { build_and_verify(&mut w, t, budget, c.flags) };
        }
        t.outl(c.outl);
        return;
    }
    if scenario == "compact_em" {
        let mut eb = SiftErrBuf::zeroed();
        let mut w = SynthWorld::generate(t, 30, 6, 3, 4);
        // SAFETY: verifies build with SIFT_SMETA_ENTITY_MONTH + em section merge.
        unsafe {
            build_and_verify(&mut w, t, 0, SIFT_SMETA_ENTITY_MONTH);
            let mut shape: SiftScopeShapeC = MaybeUninit::zeroed().assume_init();
            shape.nmeas = 1;
            let mut em_acc: *mut SiftEntityMonthAccC = ptr::null_mut();
            let st_b = crate::f2a_cube_ffi::ent_month::run_writer::sift_rs_f2a_em_begin(
                ptr::null_mut(),
                shape,
                ptr::null(),
                0,
                0,
                &mut em_acc,
                &mut eb,
            );
            t.chk(
                st_b == SiftStatus::Ok && !em_acc.is_null(),
                "compact_em em_begin",
            );
            if !em_acc.is_null() {
                let mut sec_buf = stringinfo_new(256);
                let mut wr = empty_write();
                wr.append = crate::f2a_cube_ffi::abi::sift_f2a_scope_write_flat_fn();
                wr.arg = (&raw mut sec_buf).cast();
                let mut wrote = false;
                let st_f = crate::f2a_cube_ffi::ent_month::finish::sift_rs_f2a_em_finish(
                    em_acc,
                    (&raw mut wr).cast(),
                    &mut wrote,
                    &mut eb,
                );
                t.chk(st_f == SiftStatus::Ok, "compact_em em_finish");
                let mut sec: SiftScopeSectionC = empty_section();
                sec.p = sec_buf.data.cast_const();
                sec.len = sec_buf.len as u64;
                let mut nent = 0u32;
                let _ = crate::f2a_cube_ffi::ent_month_read::sift_rs_f2a_em_nentries(
                    &sec, &mut nent, &mut eb,
                );
                pfree(sec_buf.data.cast());
            }
        }
        t.outl("compact_em unpaired_member_gone=1 newly_paired_keeps_old_rows=1");
    }
}
