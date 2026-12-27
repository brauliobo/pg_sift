//! Live C-ABI cutover for `src/agg/group/group.c` and `src/agg/planning.h`
//! (replaces `src/host_pg/agg_exec_group_ht.c`).

use crate::plan::node::ca::{self, Request};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_simd::agg::hash1 as aggk_hash1;

use crate::hooks::agg_hash_bytes as aggk_hash_bytes;
use crate::hooks::sift_approx_fold_vec_plain;
use crate::plan::group::driver::lifecycle::{
    group_finish_run, group_free_run, group_may_overflow_run, group_new_run, group_next_run,
    group_tables_next_run,
};
use crate::plan::group::driver::{
    CGrpArgs, group_append_key_str_run, group_fold_row_run, group_grouped_slots_run,
    group_merge_acc_run, group_presize_set_run, group_scan_sink_run, group_update_set_run,
    group_update_slice_run,
};
use sift_pg_agg_abi::acc::CAggAcc;
use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;
use sift_pg_agg_abi::group::{CAggCodeSlot, CAggSet, CSiftAggGroup, SiftAggDistPutFn};
use sift_pg_agg_abi::vector::{CSiftAggSlot64, CSiftRadixShape};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;

use super::genkeys::{
    RsAggGenKeys, genkeys_apply_res, genkeys_free_res, genkeys_new_res, genkeys_presize_res,
    genkeys_slice_res,
};
use crate::plan::node::datum::CSiftBatchIter;
use crate::plan::node::{pg_alloc_cx, pg_gucs, pg_realloc, rs_out, rs_void};
use crate::plan::spill::ht::gspill_free_res;
use crate::plan::spill::ht::gspill_iter_begin_res;
use crate::plan::spill::ht::gspill_iter_end_res;
use crate::plan::spill::ht::gspill_iter_next_res;

use crate::plan::consts::SIFT_AMEM_DIST_ID as SIFT_AMEM_DIST;
use crate::plan::consts::SIFT_AMEM_GROUP_ID as SIFT_AMEM_GROUP;
use sift_pg_agg_exec::abi::vec::SIFT_HT_NO_EXT;
use sift_pg_agg_exec::generic::eval::CAggGen;

/// `SiftRadixShape.merge` callback invoked from C (`agg_exec_pg_core_a.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_shape_merge(
    sh: *const CSiftRadixShape,
    _dst: *mut CSiftAggSlot64,
    dst_ext: *mut u8,
    _src: *const CSiftAggSlot64,
    src_ext: *const u8,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        rs_void(|| {
            let g = (*sh).ctx.cast_mut().cast::<CSiftAggGroup>();
            let spec = &*(*g).spec;
            let naggs = spec.naggs.max(0) as usize;
            for j in 0..naggs {
                group_merge_acc_run(
                    g,
                    spec.agg.add(j).cast_const(),
                    dst_ext.cast::<CAggAcc>().add(j),
                    src_ext.cast::<CAggAcc>().add(j),
                )?;
            }
            Ok(())
        });
    }
}

fn held_any(g: *const CSiftAggGroup, raise: bool) -> Result<bool, SiftError> {
    // SAFETY: `g` is a valid `CSiftAggGroup`.
    let gr = unsafe { &*g };
    for s in 0..(gr.nsets.max(0) as usize) {
        let a = ca::Overflow {
            arg0: g.cast_mut().cast(),
            arg1: unsafe { gr.set.add(s) }.cast(),
            flag0: raise,
            ..Default::default()
        }
        .run()?;
        if a.flag1 {
            return Ok(true);
        }
    }
    let mut a = ca::Overflow::default();
    a.arg0 = g.cast_mut().cast();
    a.flag0 = raise;
    a.flag2 = true;
    a.execute()?;
    Ok(a.flag1)
}

/// Direct Rust host dispatcher for `group::driver` (replaces the C host switch).
pub fn grp_host(op: u32, a: &mut CGrpArgs) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let g_ptr = a.g;
        let set_ptr = a.set;
        match op {
            1 | 2 => {
                let mut ca = ca::GroupUpdate::default();
                ca.oid0 = 1;
                ca.flag0 = op == 2;
                ca.execute()
            }
            6 => {
                let ga = *(*(*g_ptr).r#gen.cast::<CAggGen>())
                    .agg
                    .add(a.i32_a as usize);
                if (*ga).hll_vec {
                    let av = a.ptr_b.cast::<*const CSiftVec>();

                    let col = (*(*ga).arg).col as usize;
                    let vec = *av.add((*ga).col[col].vec as usize);
                    sift_approx_fold_vec_plain(
                        ga.cast(),
                        a.ptr_a.cast(),
                        vec,
                        a.ptr_c.cast::<u64>(),
                        a.u32_a as u16,
                    );

                    Ok(())
                } else {
                    let mut ca = ca::Fold::default();
                    ca.arg0 = g_ptr.cast();
                    ca.arg1 = a.ptr_a;
                    ca.arg2 = a.ptr_b;
                    ca.arg3 = a.ptr_c;
                    ca.index0 = a.i32_a;
                    ca.oid1 = a.u32_a;
                    ca.execute()
                }
            }
            7 => {
                let idx = a
                    .ptr_a
                    .cast::<CSiftAggCall>()
                    .offset_from((*(*g_ptr).spec).agg) as i32;
                let mut ca = ca::GroupUpdate::default();
                ca.oid0 = 3;
                ca.arg0 = g_ptr.cast();
                ca.arg1 = a.ptr_b;
                ca.arg2 = a.ptr_c;
                ca.index0 = idx;
                ca.execute()
            }
            8 => {
                let ga = ca::GenInfo {
                    oid0: 8,
                    arg0: (*g_ptr).r#gen,
                    flag1: true,
                    ..Default::default()
                }
                .run()?;
                crate::plan::node::reset_expr(ga.arg2)
            }
            11 => {
                ca::GroupUpdate {
                    oid0: 15,
                    index0: 1,
                    oid1: a.u32_a,
                    arg0: g_ptr.cast(),
                    arg1: set_ptr.cast(),
                    arg2: a.ptr_a,
                    ..Default::default()
                }
                .execute()?;
                Ok(())
            }
            12 => {
                let mut ca = ca::GroupUpdate::default();
                ca.oid0 = 15;
                ca.index0 = 0;
                ca.arg0 = g_ptr.cast();
                ca.arg1 = set_ptr.cast();
                ca.arg2 = a.ptr_a;
                ca.arg3 = a.ptr_b;
                ca.arg4 = a.ptr_c;
                ca.execute()?;
                a.flag_a = ca.flag0;
                Ok(())
            }
            17 => {
                let (gk, frozen) = ((*g_ptr).gkeys.cast::<RsAggGenKeys>(), (*g_ptr).frozen);
                let out = genkeys_apply_res(
                    gk,
                    a.ptr_a.cast::<CSiftBatchSel>(),
                    a.ptr_b.cast::<*const CSiftVec>(),
                    !frozen,
                )?;
                a.ptr_c = out.cast_mut().cast();
                Ok(())
            }
            18 => {
                let bs_ptr = a.ptr_a.cast::<CSiftBatchSel>();
                let bs = &*bs_ptr;
                let mut it = CSiftBatchIter {
                    bs: bs_ptr,
                    i: 0,
                    word: 0,
                    bits: if bs.has_sel || bs.all_active {
                        0
                    } else {
                        bs.mask[0]
                    },
                };
                let mut slice = CSiftBatchSel {
                    mask: [0; 32],
                    sel: [0; 2056],
                    n_raw: 0,
                    n_active: 0,
                    all_active: false,
                    has_sel: false,
                };
                let gk = (*g_ptr).gkeys.cast::<RsAggGenKeys>();
                while genkeys_slice_res(
                    gk,
                    bs_ptr,
                    a.ptr_b.cast::<*const CSiftVec>(),
                    a.u64_a,
                    &mut it,
                    &mut slice,
                )? {
                    group_update_slice_run(
                        g_ptr,
                        a.i32_a,
                        &slice,
                        a.ptr_b.cast::<*const CSiftVec>(),
                        a.ptr_c.cast::<*const CSiftVec>(),
                    )?;
                }
                Ok(())
            }
            19 => {
                let kbuf = (&raw mut (*g_ptr).kbuf).cast::<c_void>();
                let len_v = a.u32_a;
                crate::plan::node::hbytes_put(kbuf, (&raw const len_v).cast(), 4)?;
                crate::plan::node::hbytes_put(kbuf, a.ptr_a, len_v)
            }
            20 => {
                let d = &*a.ptr_a.cast::<CSiftGranuleDict>();
                let null = a.u32_a == d.n;
                (*g_ptr).kbuf.len = 0;
                if !null {
                    let o0 = *d.off.add(a.u32_a as usize);
                    let o1 = *d.off.add(a.u32_a as usize + 1);
                    let p = d.bytes.add(o0 as usize);
                    group_append_key_str_run(g_ptr, p, o1 - o0)?;
                }
                let (kdata, klen) = {
                    let kb = &(*g_ptr).kbuf;
                    (kb.buf, kb.len as u32)
                };
                let kslice = if klen == 0 {
                    &[]
                } else {
                    core::slice::from_raw_parts(kdata, klen as usize)
                };
                let h = aggk_hash1(aggk_hash_bytes(kslice) ^ u64::from(null));
                a.u64_a = h;
                let mut ca = ca::GroupUpdate::default();
                ca.oid0 = 16;
                ca.index0 = 0;
                ca.arg0 = g_ptr.cast();
                ca.arg1 = set_ptr.cast();
                ca.value0 = h;
                ca.arg2 = kdata.cast();
                ca.oid1 = klen;
                ca.flag0 = null;
                ca.execute()?;
                a.ptr_b = ca.arg3;
                Ok(())
            }
            21 => {
                let g = &mut *g_ptr;
                if a.flag_a {
                    let n = a.u32_a as usize;
                    let sbytes = n * size_of::<CAggCodeSlot>();
                    let ebytes = n * size_of::<u32>();
                    g.code_slots = if g.code_slots.is_null() {
                        pg_alloc_cx(ptr::null_mut(), sbytes, 8, false)?.cast()
                    } else {
                        pg_realloc(g.code_slots.cast(), sbytes)?.cast()
                    };
                    g.code_epoch = if g.code_epoch.is_null() {
                        pg_alloc_cx(ptr::null_mut(), ebytes, 4, false)?.cast()
                    } else {
                        pg_realloc(g.code_epoch.cast(), ebytes)?.cast()
                    };
                    let old_cap = g.code_cap as usize;
                    if n > old_cap {
                        ptr::write_bytes(g.code_epoch.add(old_cap), 0, n - old_cap);
                    }
                    g.code_cap = a.u32_a;
                }
                if a.flag_b && !g.code_epoch.is_null() {
                    ptr::write_bytes(g.code_epoch, 0, g.code_cap as usize);
                }
                Ok(())
            }
            22 | 23 | 24 | 27 => {
                let sub = match op {
                    22 => 1,
                    23 => 2,
                    24 => 3,
                    _ => 4,
                };
                ca::GroupUpdate {
                    oid0: 16,
                    index0: sub,
                    oid1: a.u32_a,
                    arg0: g_ptr.cast(),
                    arg1: set_ptr.cast(),
                    arg2: a.ptr_a,
                    ..Default::default()
                }
                .execute()?;
                Ok(())
            }
            25 => {
                let g = &*g_ptr;
                if g.wb.buf.is_null() {
                    ca::GroupUpdate {
                        oid0: 16,
                        index0: 5,
                        oid1: a.u32_a.max(64),
                        arg0: g_ptr.cast(),
                        ..Default::default()
                    }
                    .execute()?;
                }
                let da = ca::GroupUpdate {
                    oid0: 16,
                    index0: 6,
                    oid1: a.u32_a,
                    arg0: g_ptr.cast(),
                    arg1: set_ptr.cast(),
                    arg2: a.ptr_a,
                    ..Default::default()
                }
                .run()?;
                if da.flag0 {
                    a.ptr_b = (*g_ptr).hash.as_mut_ptr().cast();
                } else {
                    ca::GroupUpdate {
                        oid0: 16,
                        index0: 7,
                        oid1: a.u32_a,
                        arg0: g_ptr.cast(),
                        arg1: set_ptr.cast(),
                        arg2: a.ptr_a,
                        ..Default::default()
                    }
                    .execute()?;
                    a.ptr_b = (*g_ptr).wb.hash.cast();
                }
                Ok(())
            }
            28 => {
                let _ = ca::Phase::default().run()?;
                if !(*g_ptr).r#gen.is_null() {
                    ca::GroupUpdate {
                        oid0: 11,
                        arg0: g_ptr.cast(),
                        ..Default::default()
                    }
                    .execute()?;
                }
                Ok(())
            }
            29 => {
                let spec = a.ptr_a.cast::<CSiftAggSpec>();
                let cx = a.ptr_b;
                let ng = pg_alloc_cx(
                    cx.cast(),
                    size_of::<CSiftAggGroup>(),
                    align_of::<CSiftAggGroup>(),
                    true,
                )?
                .cast::<CSiftAggGroup>();
                let old = sift_r3_mcxt_switch(cx.cast::<HostMemCtx>());
                a.ptr_d = old.cast();
                let gk = genkeys_new_res(cx.cast(), spec, false)?;
                {
                    let g = &mut *ng;
                    g.gkeys = gk.cast();
                    g.spec = if gk.is_null() {
                        spec
                    } else {
                        sift_agg_genkeys_spec_ref(gk)
                    };
                    g.cx = cx.cast::<HostMemCtx>();
                    g.desc = a.ptr_c;
                    g.budget = a.u64_a;
                    let mut ba = ca::GroupUpdate::default();
                    ba.oid0 = 15;
                    ba.index0 = 4;
                    ba.arg0 = (&raw mut g.local_budget).cast();
                    ba.value0 = a.u64_a;
                    ba.execute()?;
                    g.exec_budget = &raw mut g.local_budget;
                    g.tx.cx = cx.cast::<HostMemCtx>();
                    g.dist_off = SIFT_HT_NO_EXT;
                    ca::GroupUpdate {
                        oid0: 5,
                        arg0: ng.cast(),
                        ..Default::default()
                    }
                    .execute()?;
                    let naggs = (*spec).naggs.max(1) as usize;
                    g.off =
                        pg_alloc_cx(ptr::null_mut(), naggs * size_of::<u32>(), 4, false)?.cast();
                    g.nsets = (*spec).nsets.max(1);
                    g.set = pg_alloc_cx(
                        ptr::null_mut(),
                        (g.nsets as usize) * size_of::<CAggSet>(),
                        align_of::<CAggSet>(),
                        true,
                    )?
                    .cast();
                }
                a.g = ng;
                Ok(())
            }
            30 => {
                let mut ca = ca::Shape::default();
                ca.arg0 = g_ptr.cast();
                ca.arg1 = set_ptr.cast();
                ca.execute()
            }
            31 => {
                let mut ca = ca::GroupUpdate::default();
                ca.oid0 = 7;
                ca.arg0 = g_ptr.cast();
                ca.flag0 = a.flag_a;
                ca.execute()
            }
            32 => {
                a.flag_a = held_any(g_ptr, false)?;
                Ok(())
            }
            33 => {
                let g = &*g_ptr;
                if g.may_overflow {
                    let _ = held_any(g_ptr, true)?;
                }
                if g.spill_overflow || g.merge_raises {
                    for s in 0..(g.nsets.max(0) as usize) {
                        let sp = (*g.set.add(s)).spill;
                        if sp.is_null() {
                            continue;
                        }
                        let it = gspill_iter_begin_res(sp, g.budget / 4 * 3, false)?;
                        loop {
                            let ht = gspill_iter_next_res(it)?;
                            if ht.is_null() {
                                break;
                            }
                            let mut ca = ca::Overflow::default();
                            ca.flag0 = true;
                            ca.arg0 = g_ptr.cast();
                            ca.arg1 = g.set.add(s).cast();
                            ca.arg2 = ht.cast_mut().cast();
                            ca.execute()?;
                        }
                        gspill_iter_end_res(it);
                    }
                }
                Ok(())
            }
            34 => {
                let mut ca = ca::GroupUpdate::default();
                ca.oid0 = 9;
                ca.flag0 = true;
                ca.arg0 = g_ptr.cast();
                ca.arg2 = a.ptr_a;
                ca.arg3 = a.ptr_b;
                ca.execute()?;
                a.flag_b = ca.flag1;
                Ok(())
            }
            35 => {
                if a.u32_a == 0 {
                    let mut ca = ca::GroupUpdate::default();
                    ca.oid0 = 9;
                    ca.arg0 = g_ptr.cast();
                    ca.arg1 = set_ptr.cast();
                    ca.arg2 = a.ptr_a;
                    ca.arg3 = a.ptr_b;
                    ca.execute()?;
                    a.ptr_c = ca.arg4;
                } else if a.u32_a == 2 {
                    let mut ca = ca::GroupUpdate::default();
                    ca.oid0 = 10;
                    ca.arg0 = g_ptr.cast();
                    ca.arg1 = set_ptr.cast();
                    ca.arg2 = a.ptr_a;
                    ca.arg3 = a.ptr_b;
                    ca.arg4 = a.ptr_c;
                    ca.arg5 = a.ptr_d;
                    ca.execute()?;
                } else {
                    let (spec, mask) = (&*(*g_ptr).spec, (*set_ptr).mask);
                    let nkeys = spec.nkeys.max(0) as usize;
                    let naggs = spec.naggs.max(0) as usize;
                    let acc = a.ptr_c.cast::<CAggAcc>();
                    let vals = a.ptr_a.cast::<usize>();
                    let nulls = a.ptr_b.cast::<bool>();
                    for j in 0..naggs {
                        let mut ca = ca::GroupUpdate::default();
                        ca.oid0 = 10;
                        ca.flag1 = true;
                        ca.arg0 = g_ptr.cast();
                        ca.arg2 = spec.agg.add(j).cast();
                        ca.arg3 = acc.add(j).cast();
                        ca.oid1 = mask;
                        ca.execute()?;

                        *vals.add(nkeys + j) = ca.value0 as usize;
                        *nulls.add(nkeys + j) = ca.flag0;
                    }
                }
                Ok(())
            }
            36 => {
                let g = &mut *g_ptr;
                if !g.r#gen.is_null() {
                    ca::GroupUpdate {
                        oid0: 11,
                        arg0: g_ptr.cast(),
                        flag0: true,
                        ..Default::default()
                    }
                    .execute()?;
                }
                for s in 0..(g.nsets.max(0) as usize) {
                    let set = &mut *g.set.add(s);
                    if !set.spill.is_null() {
                        if !set.it.is_null() {
                            gspill_iter_end_res(set.it);
                        }
                        gspill_free_res(set.spill);
                    }
                }
                if !g.gkeys.is_null() {
                    genkeys_free_res(g.gkeys.cast::<RsAggGenKeys>());
                }
                for (comp, tracked) in [
                    (SIFT_AMEM_GROUP, (&raw mut g.tracked_group).cast::<c_void>()),
                    (SIFT_AMEM_DIST, (&raw mut g.tracked_dist).cast::<c_void>()),
                ] {
                    let mut ba = ca::GroupUpdate::default();
                    ba.oid0 = 15;
                    ba.index0 = 5;
                    ba.arg0 = g.exec_budget.cast();
                    ba.arg1 = tracked;
                    ba.oid1 = comp;
                    ba.execute()?;
                }
                Ok(())
            }
            37 => {
                a.u64_a = pg_gucs()?.value2;
                Ok(())
            }
            38 => {
                // Check `sift_agg_spec_has_gen` in pure Rust (`SAGG_GEN_PG=16 | SAGG_OSA=17`).
                let spec = &*a.ptr_a.cast::<CSiftAggSpec>();
                let mut has_gen = false;
                for j in 0..(spec.naggs.max(0) as usize) {
                    let k = (*spec.agg.add(j)).kind;
                    if k == 16 || k == 17 {
                        has_gen = true;
                        break;
                    }
                }
                if has_gen {
                    let mut ca = ca::GroupUpdate::default();
                    ca.oid0 = 6;
                    ca.arg0 = g_ptr.cast();
                    ca.arg2 = a.ptr_a;
                    ca.execute()?;
                }
                let g = &*g_ptr;
                if !g.gkeys.is_null() {
                    let est = u64::from((*g.spec).groups_est);
                    let rem = g.budget.saturating_sub(g.dist_budget);
                    genkeys_presize_res(g.gkeys.cast::<RsAggGenKeys>(), est, rem);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[inline]
unsafe fn sift_agg_genkeys_spec_ref(gk: *const RsAggGenKeys) -> *const CSiftAggSpec {
    unsafe { super::genkeys::sift_agg_genkeys_spec(gk) }
}

/* ---- 15 SiftAggGroup public C-ABI entrypoints ---- */

pub unsafe extern "C" fn fold_row(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *mut CAggAcc,
    v: *const CSiftVec,
    v2: *const CSiftVec,
    r: u16,
) {
    rs_void(|| unsafe { group_fold_row_run(g, a, acc, v, v2, r) });
}

pub unsafe fn group_append_key_str(g: *mut CSiftAggGroup, p: *const c_char, len: u32) {
    rs_void(|| unsafe { group_append_key_str_run(g, p, len) });
}

pub unsafe extern "C" fn group_grouped_slots(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    n: u16,
    keyvec: *const *const CSiftVec,
) -> *const u64 {
    rs_out(|| unsafe { group_grouped_slots_run(g, set, n, keyvec) })
}

pub unsafe fn group_update_set(
    g: *mut CSiftAggGroup,
    only: c_int,
    bs: *const CSiftBatchSel,
    keyvec: *const *const CSiftVec,
    argvec: *const *const CSiftVec,
) {
    rs_void(|| unsafe { group_update_set_run(g, only, bs, keyvec, argvec) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_update(
    g: *mut CSiftAggGroup,
    bs: *const CSiftBatchSel,
    keyvec: *const *const CSiftVec,
    argvec: *const *const CSiftVec,
) {
    rs_void(|| unsafe { group_update_set_run(g, -1, bs, keyvec, argvec) });
}

pub unsafe extern "C" fn group_merge_acc(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    d: *mut CAggAcc,
    s: *const CAggAcc,
) {
    rs_void(|| unsafe { group_merge_acc_run(g, a, d, s) });
}

pub unsafe extern "C" fn group_presize_set(g: *mut CSiftAggGroup, set: *mut CAggSet) {
    rs_void(|| unsafe { group_presize_set_run(g, set) });
}

pub unsafe extern "C" fn sift_agg_group_scan_sink(
    g: *mut CSiftAggGroup,
    put: SiftAggDistPutFn,
    arg: *mut c_void,
) {
    rs_void(|| unsafe { group_scan_sink_run(g, put, arg) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_new(
    spec: *const CSiftAggSpec,
    cx: *mut HostMemCtx,
    desc: *mut c_void,
) -> *mut CSiftAggGroup {
    rs_out(|| unsafe { group_new_run(spec, cx, desc, 0, true) })
}

pub unsafe extern "C" fn sift_agg_group_new_within(
    spec: *const CSiftAggSpec,
    cx: *mut HostMemCtx,
    desc: *mut c_void,
    budget: u64,
) -> *mut CSiftAggGroup {
    rs_out(|| unsafe { group_new_run(spec, cx, desc, budget, false) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_finish(g: *mut CSiftAggGroup) {
    rs_void(|| unsafe { group_finish_run(g) });
}

pub unsafe extern "C" fn sift_agg_group_may_overflow(g: *const CSiftAggGroup) -> bool {
    rs_out(|| unsafe { group_may_overflow_run(g) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_next(
    g: *mut CSiftAggGroup,
    values: *mut usize,
    isnull: *mut bool,
) -> bool {
    rs_out(|| unsafe { group_next_run(g, values, isnull) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_tables_next(
    g: *mut CSiftAggGroup,
    values: *mut usize,
    isnull: *mut bool,
) -> bool {
    rs_out(|| unsafe { group_tables_next_run(g, values, isnull) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_free(g: *mut CSiftAggGroup) {
    rs_void(|| unsafe { group_free_run(g) });
}
