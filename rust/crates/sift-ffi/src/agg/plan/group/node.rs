//! Live C-ABI cutover for `src/agg/group/group.c`, `src/agg/ht/generic.h`, and `src/agg/ht/spill.h`
//! (replaces `src/host_pg/agg_exec_group_ht.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_simd::agg::hash1 as aggk_hash1;

use crate::agg::plan::group::driver::lifecycle::{
    group_finish_run, group_free_run, group_may_overflow_run, group_new_run, group_next_run,
    group_tables_next_run,
};
use crate::agg::plan::group::driver::{
    CGrpArgs, group_append_key_str_run, group_fold_row_run, group_grouped_slots_run,
    group_merge_acc_run, group_presize_set_run, group_scan_sink_run, group_update_set_run,
    group_update_slice_run,
};
use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::agg1_exec_ffi::CAggAcc;
use crate::flip5_agg_exec::{CSiftAggSlot64, CSiftGranuleDict, CSiftRadixShape};
use crate::r3_aex_ffi::agg_abi::{CSiftAggCall, CSiftAggSpec};
use crate::r3_aex_ffi::group_abi::{CAggSet, CSiftAggGroup, SiftAggDistPutFn};
use crate::r3_aex_ffi::sift_r3_mcxt_switch;
use crate::r3_agv_ffi::cube_approx::sift_approx_fold_vec_plain;
use crate::simd_ffi::agg_kern::agg_hash_bytes as aggk_hash_bytes;

use super::genkeys::{
    RsAggGenKeys, genkeys_apply_res, genkeys_free_res, genkeys_new_res, genkeys_presize_res,
    genkeys_slice_res,
};
use crate::agg::plan::node::datum::CSiftBatchIter;
use crate::agg::plan::node::{CoreAArgs, ca_op, pg_alloc_cx, pg_gucs, pg_realloc, rs_out, rs_void};
use crate::agg::plan::spill::ht_pg::{
    gspill_free_res, gspill_iter_begin_res, gspill_iter_end_res, gspill_iter_next_res,
};

const SIFT_HT_NO_EXT: u32 = u32::MAX;
const SIFT_AMEM_GROUP: u32 = 0;
const SIFT_AMEM_DIST: u32 = 1;

/// `SiftRadixShape.merge` callback invoked from C (`agg_exec_pg_core_a.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_shape_merge(
    sh: *const CSiftRadixShape,
    _dst: *mut CSiftAggSlot64,
    dst_ext: *mut u8,
    _src: *const CSiftAggSlot64,
    src_ext: *const u8,
) {
    rs_void(|| {
        // SAFETY: `sh` and `sh.ctx` are valid `SiftAggGroup`.
        let g = unsafe { (*sh).ctx.cast_mut().cast::<CSiftAggGroup>() };
        let spec = unsafe { &*(*g).spec };
        let naggs = spec.naggs.max(0) as usize;
        for j in 0..naggs {
            // SAFETY: `spec.agg`, `dst_ext`, `src_ext` cover `naggs` accumulators.
            unsafe {
                group_merge_acc_run(
                    g,
                    spec.agg.add(j).cast_const(),
                    dst_ext.cast::<CAggAcc>().add(j),
                    src_ext.cast::<CAggAcc>().add(j),
                )?;
            }
        }
        Ok(())
    });
}

fn held_any(g: *const CSiftAggGroup, raise: bool) -> Result<bool, SiftError> {
    // SAFETY: `g` is a valid `CSiftAggGroup`.
    let gr = unsafe { &*g };
    for s in 0..(gr.nsets.max(0) as usize) {
        let a = crate::agg::plan::node::ca_call_b(
            34,
            8,
            0,
            g.cast_mut().cast(),
            unsafe { gr.set.add(s) }.cast(),
            raise,
            false,
        )?;
        if a.b[1] {
            return Ok(true);
        }
    }
    let mut a = CoreAArgs::default();
    a.w[0] = 8;
    a.p[0] = g.cast_mut().cast();
    a.b[0] = raise;
    a.b[2] = true;
    ca_op(34, &mut a)?;
    Ok(a.b[1])
}

/// Direct Rust host dispatcher for `group::driver` (replaces the C host switch).
pub(crate) fn grp_host(op: u32, a: &mut CGrpArgs) -> Result<(), SiftError> {
    let g_ptr = a.g;
    let set_ptr = a.set;
    match op {
        1 | 2 => {
            let mut ca = CoreAArgs::default();
            ca.w[0] = 1;
            ca.b[0] = op == 2;
            ca_op(34, &mut ca)
        }
        6 => {
            // Read `ga->hll_vec`, `ga->col[ga->arg[0].col].vec` via op 31; if hll_vec call Rust directly.
            let mut ga = CoreAArgs::default();
            ga.w[0] = 8;
            ga.s[0] = 0;
            ga.s[1] = a.i32_a;
            ga.p[0] = unsafe { (*g_ptr).r#gen };
            crate::agg::plan::node::ca_op(31, &mut ga)?;
            if ga.b[0] {
                let av = a.ptr_b.cast::<*const CSiftVec>();
                // SAFETY: `av` covers `ga.s[1]`.
                let vec = unsafe { *av.add(ga.s[1] as usize) };
                unsafe {
                    sift_approx_fold_vec_plain(
                        ga.p[1],
                        a.ptr_a.cast(),
                        vec,
                        a.ptr_c.cast::<u64>(),
                        a.u32_a as u16,
                    );
                }
                Ok(())
            } else {
                let mut ca = CoreAArgs::default();
                ca.w[0] = 2;
                ca.p[0] = g_ptr.cast();
                ca.p[1] = a.ptr_a;
                ca.p[2] = a.ptr_b;
                ca.p[3] = a.ptr_c;
                ca.s[0] = a.i32_a;
                ca.w[1] = a.u32_a;
                ca_op(34, &mut ca)
            }
        }
        7 => {
            // SAFETY: `a.ptr_a` points into `g->spec->agg`.
            let idx = unsafe {
                a.ptr_a
                    .cast::<CSiftAggCall>()
                    .offset_from((*(*g_ptr).spec).agg) as i32
            };
            let mut ca = CoreAArgs::default();
            ca.w[0] = 3;
            ca.p[0] = g_ptr.cast();
            ca.p[1] = a.ptr_b;
            ca.p[2] = a.ptr_c;
            ca.s[0] = idx;
            ca_op(34, &mut ca)
        }
        8 => {
            let ga = crate::agg::plan::node::ca_call_b(
                31,
                8,
                0,
                unsafe { (*g_ptr).r#gen },
                ptr::null_mut(),
                false,
                true,
            )?;
            let mut ra = CoreAArgs::default();
            ra.w[0] = 6;
            ra.s[0] = 2;
            ra.p[0] = ga.p[2];
            ca_op(30, &mut ra)
        }
        11 => {
            let _ = crate::agg::plan::node::ca_call_w1(
                34,
                15,
                1,
                a.u32_a,
                g_ptr.cast(),
                set_ptr.cast(),
                a.ptr_a,
            )?;
            Ok(())
        }
        12 => {
            let mut ca = CoreAArgs::default();
            ca.w[0] = 15;
            ca.s[0] = 0;
            ca.p[0] = g_ptr.cast();
            ca.p[1] = set_ptr.cast();
            ca.p[2] = a.ptr_a;
            ca.p[3] = a.ptr_b;
            ca.p[4] = a.ptr_c;
            ca_op(34, &mut ca)?;
            a.flag_a = ca.b[0];
            Ok(())
        }
        17 => {
            // SAFETY: `g_ptr` is valid.
            let (gk, frozen) = unsafe { ((*g_ptr).gkeys.cast::<RsAggGenKeys>(), (*g_ptr).frozen) };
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
            // SAFETY: `bs_ptr` and `g_ptr` are valid.
            let bs = unsafe { &*bs_ptr };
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
            let gk = unsafe { (*g_ptr).gkeys.cast::<RsAggGenKeys>() };
            while genkeys_slice_res(
                gk,
                bs_ptr,
                a.ptr_b.cast::<*const CSiftVec>(),
                a.u64_a,
                &mut it,
                &mut slice,
            )? {
                // SAFETY: all pointers are valid.
                unsafe {
                    group_update_slice_run(
                        g_ptr,
                        a.i32_a,
                        &slice,
                        a.ptr_b.cast::<*const CSiftVec>(),
                        a.ptr_c.cast::<*const CSiftVec>(),
                    )?;
                }
            }
            Ok(())
        }
        19 => {
            // SAFETY: `g_ptr` is valid; append u32 length + bytes onto `g->kbuf`.
            let kbuf = unsafe { (&raw mut (*g_ptr).kbuf).cast::<c_void>() };
            let len_v = a.u32_a;
            crate::agg::plan::node::hbytes_put(kbuf, (&raw const len_v).cast(), 4)?;
            crate::agg::plan::node::hbytes_put(kbuf, a.ptr_a, len_v)
        }
        20 => {
            // SAFETY: `a.ptr_a` is a valid `CSiftGranuleDict`, `g_ptr` is valid.
            let d = unsafe { &*a.ptr_a.cast::<CSiftGranuleDict>() };
            let null = a.u32_a == d.n;
            unsafe { (*g_ptr).kbuf.len = 0 };
            if !null {
                let o0 = unsafe { *d.off.add(a.u32_a as usize) };
                let o1 = unsafe { *d.off.add(a.u32_a as usize + 1) };
                let p = unsafe { d.bytes.add(o0 as usize) };
                unsafe { group_append_key_str_run(g_ptr, p, o1 - o0)? };
            }
            let (kdata, klen) = unsafe {
                let kb = &(*g_ptr).kbuf;
                (kb.buf.cast::<u8>(), kb.len as u32)
            };
            let kslice = if klen == 0 {
                &[]
            } else {
                // SAFETY: `kdata` covers `klen` bytes.
                unsafe { core::slice::from_raw_parts(kdata, klen as usize) }
            };
            let h = aggk_hash1(aggk_hash_bytes(kslice) ^ u64::from(null));
            a.u64_a = h;
            let mut ca = CoreAArgs::default();
            ca.w[0] = 16;
            ca.s[0] = 0;
            ca.p[0] = g_ptr.cast();
            ca.p[1] = set_ptr.cast();
            ca.u[0] = h;
            ca.p[2] = kdata.cast();
            ca.w[1] = klen;
            ca.b[0] = null;
            ca_op(34, &mut ca)?;
            a.ptr_b = ca.p[3];
            Ok(())
        }
        21 => {
            // SAFETY: `g_ptr` is valid.
            let g = unsafe { &mut *g_ptr };
            if a.flag_a {
                let n = a.u32_a as usize;
                let sbytes = n * size_of::<*mut CSiftAggSlot64>();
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
                    // SAFETY: newly grown tail of `code_epoch`.
                    unsafe { ptr::write_bytes(g.code_epoch.add(old_cap), 0, n - old_cap) };
                }
                g.code_cap = a.u32_a;
            }
            if a.flag_b && !g.code_epoch.is_null() {
                // SAFETY: `code_epoch` covers `code_cap` entries.
                unsafe { ptr::write_bytes(g.code_epoch, 0, g.code_cap as usize) };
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
            let _ = crate::agg::plan::node::ca_call_w1(
                34,
                16,
                sub,
                a.u32_a,
                g_ptr.cast(),
                set_ptr.cast(),
                a.ptr_a,
            )?;
            Ok(())
        }
        25 => {
            // SAFETY: `g_ptr` is valid.
            let g = unsafe { &*g_ptr };
            if g.wb.buf.is_null() {
                let _ = crate::agg::plan::node::ca_call_w1(
                    34,
                    16,
                    5,
                    a.u32_a.max(64),
                    g_ptr.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )?;
            }
            let da = crate::agg::plan::node::ca_call_w1(
                34,
                16,
                6,
                a.u32_a,
                g_ptr.cast(),
                set_ptr.cast(),
                a.ptr_a,
            )?;
            if da.b[0] {
                a.ptr_b = unsafe { (*g_ptr).hash.as_mut_ptr().cast() };
            } else {
                let _ = crate::agg::plan::node::ca_call_w1(
                    34,
                    16,
                    7,
                    a.u32_a,
                    g_ptr.cast(),
                    set_ptr.cast(),
                    a.ptr_a,
                )?;
                a.ptr_b = unsafe { (*g_ptr).wb.hash.cast() };
            }
            Ok(())
        }
        28 => {
            let _ = crate::agg::plan::node::ca_call(18, 3, 0, ptr::null_mut(), ptr::null_mut())?;
            if !unsafe { (*g_ptr).r#gen }.is_null() {
                let _ = crate::agg::plan::node::ca_call(34, 11, 0, g_ptr.cast(), ptr::null_mut())?;
            }
            Ok(())
        }
        29 => {
            let spec = a.ptr_a.cast::<CSiftAggSpec>();
            let cx = a.ptr_b;
            let ng = pg_alloc_cx(
                cx,
                size_of::<CSiftAggGroup>(),
                align_of::<CSiftAggGroup>(),
                true,
            )?
            .cast::<CSiftAggGroup>();
            let old = unsafe { sift_r3_mcxt_switch(cx.cast::<HostMemCtx>()) };
            a.ptr_d = old.cast();
            let gk = genkeys_new_res(cx, spec, false)?;
            // SAFETY: `ng` and `spec` are valid.
            unsafe {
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
                let mut ba = CoreAArgs::default();
                ba.w[0] = 15;
                ba.s[0] = 4;
                ba.p[0] = (&raw mut g.local_budget).cast();
                ba.u[0] = a.u64_a;
                ca_op(34, &mut ba)?;
                g.exec_budget = &raw mut g.local_budget;
                g.tx.cx = cx.cast::<HostMemCtx>();
                g.dist_off = SIFT_HT_NO_EXT;
                let _ = crate::agg::plan::node::ca_call(34, 5, 0, ng.cast(), ptr::null_mut())?;
                let naggs = (*spec).naggs.max(1) as usize;
                g.off = pg_alloc_cx(ptr::null_mut(), naggs * size_of::<u32>(), 4, false)?.cast();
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
            let mut ca = CoreAArgs::default();
            ca.w[0] = 4;
            ca.p[0] = g_ptr.cast();
            ca.p[1] = set_ptr.cast();
            ca_op(34, &mut ca)
        }
        31 => {
            let mut ca = CoreAArgs::default();
            ca.w[0] = 7;
            ca.p[0] = g_ptr.cast();
            ca.b[0] = a.flag_a;
            ca_op(34, &mut ca)
        }
        32 => {
            a.flag_a = held_any(g_ptr, false)?;
            Ok(())
        }
        33 => {
            // SAFETY: `g_ptr` is valid.
            let g = unsafe { &*g_ptr };
            if g.may_overflow {
                let _ = held_any(g_ptr, true)?;
            }
            if g.spill_overflow || g.merge_raises {
                for s in 0..(g.nsets.max(0) as usize) {
                    let sp = unsafe { (*g.set.add(s)).spill };
                    if sp.is_null() {
                        continue;
                    }
                    let it = gspill_iter_begin_res(sp, g.budget / 4 * 3, false)?;
                    loop {
                        let ht = gspill_iter_next_res(it)?;
                        if ht.is_null() {
                            break;
                        }
                        let mut ca = CoreAArgs::default();
                        ca.w[0] = 8;
                        ca.b[0] = true;
                        ca.p[0] = g_ptr.cast();
                        ca.p[1] = unsafe { g.set.add(s) }.cast();
                        ca.p[2] = ht.cast_mut().cast();
                        ca_op(34, &mut ca)?;
                    }
                    gspill_iter_end_res(it);
                }
            }
            Ok(())
        }
        34 => {
            let mut ca = CoreAArgs::default();
            ca.w[0] = 9;
            ca.b[0] = true;
            ca.p[0] = g_ptr.cast();
            ca.p[2] = a.ptr_a;
            ca.p[3] = a.ptr_b;
            ca_op(34, &mut ca)?;
            a.flag_b = ca.b[1];
            Ok(())
        }
        35 => {
            if a.u32_a == 0 {
                let mut ca = CoreAArgs::default();
                ca.w[0] = 9;
                ca.p[0] = g_ptr.cast();
                ca.p[1] = set_ptr.cast();
                ca.p[2] = a.ptr_a;
                ca.p[3] = a.ptr_b;
                ca_op(34, &mut ca)?;
                a.ptr_c = ca.p[4];
            } else if a.u32_a == 2 {
                let mut ca = CoreAArgs::default();
                ca.w[0] = 10;
                ca.p[0] = g_ptr.cast();
                ca.p[1] = set_ptr.cast();
                ca.p[2] = a.ptr_a;
                ca.p[3] = a.ptr_b;
                ca.p[4] = a.ptr_c;
                ca.p[5] = a.ptr_d;
                ca_op(34, &mut ca)?;
            } else {
                // SAFETY: `g_ptr`, `set_ptr`, `a.ptr_c` are valid.
                let (spec, mask) = unsafe { (&*(*g_ptr).spec, (*set_ptr).mask) };
                let nkeys = spec.nkeys.max(0) as usize;
                let naggs = spec.naggs.max(0) as usize;
                let acc = a.ptr_c.cast::<CAggAcc>();
                let vals = a.ptr_a.cast::<usize>();
                let nulls = a.ptr_b.cast::<bool>();
                for j in 0..naggs {
                    let mut ca = CoreAArgs::default();
                    ca.w[0] = 10;
                    ca.b[1] = true;
                    ca.p[0] = g_ptr.cast();
                    ca.p[2] = unsafe { spec.agg.add(j) }.cast();
                    ca.p[3] = unsafe { acc.add(j) }.cast();
                    ca.w[1] = mask;
                    ca_op(34, &mut ca)?;
                    unsafe {
                        *vals.add(nkeys + j) = ca.u[0] as usize;
                        *nulls.add(nkeys + j) = ca.b[0];
                    }
                }
            }
            Ok(())
        }
        36 => {
            // SAFETY: `g_ptr` is valid.
            let g = unsafe { &mut *g_ptr };
            if !g.r#gen.is_null() {
                let _ = crate::agg::plan::node::ca_call_b(
                    34,
                    11,
                    0,
                    g_ptr.cast(),
                    ptr::null_mut(),
                    true,
                    false,
                )?;
            }
            for s in 0..(g.nsets.max(0) as usize) {
                let set = unsafe { &mut *g.set.add(s) };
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
                let mut ba = CoreAArgs::default();
                ba.w[0] = 15;
                ba.s[0] = 5;
                ba.p[0] = g.exec_budget.cast();
                ba.p[1] = tracked;
                ba.w[1] = comp;
                ca_op(34, &mut ba)?;
            }
            Ok(())
        }
        37 => {
            a.u64_a = pg_gucs()?.u[2];
            Ok(())
        }
        38 => {
            // Check `sift_agg_spec_has_gen` in pure Rust (`SAGG_GEN_PG=16 | SAGG_OSA=17`).
            let spec = unsafe { &*a.ptr_a.cast::<CSiftAggSpec>() };
            let mut has_gen = false;
            for j in 0..(spec.naggs.max(0) as usize) {
                let k = unsafe { (*spec.agg.add(j)).kind };
                if k == 16 || k == 17 {
                    has_gen = true;
                    break;
                }
            }
            if has_gen {
                let mut ca = CoreAArgs::default();
                ca.w[0] = 6;
                ca.p[0] = g_ptr.cast();
                ca.p[2] = a.ptr_a;
                ca_op(34, &mut ca)?;
            }
            let g = unsafe { &*g_ptr };
            if !g.gkeys.is_null() {
                let est = u64::from(unsafe { (*g.spec).groups_est });
                let rem = g.budget.saturating_sub(g.dist_budget);
                genkeys_presize_res(g.gkeys.cast::<RsAggGenKeys>(), est, rem);
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[inline]
unsafe fn sift_agg_genkeys_spec_ref(gk: *const RsAggGenKeys) -> *const CSiftAggSpec {
    unsafe { super::genkeys::sift_agg_genkeys_spec(gk) }
}

/* ---- 15 SiftAggGroup public C-ABI entrypoints ---- */

#[unsafe(no_mangle)]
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_append_key_str(g: *mut CSiftAggGroup, p: *const c_char, len: u32) {
    rs_void(|| unsafe { group_append_key_str_run(g, p, len) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_grouped_slots(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    n: u16,
    keyvec: *const *const CSiftVec,
) -> *const u64 {
    rs_out(|| unsafe { group_grouped_slots_run(g, set, n, keyvec) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_update_set(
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_merge_acc(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    d: *mut CAggAcc,
    s: *const CAggAcc,
) {
    rs_void(|| unsafe { group_merge_acc_run(g, a, d, s) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_presize_set(g: *mut CSiftAggGroup, set: *mut CAggSet) {
    rs_void(|| unsafe { group_presize_set_run(g, set) });
}

#[unsafe(no_mangle)]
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
    cx: *mut c_void,
    desc: *mut c_void,
) -> *mut CSiftAggGroup {
    rs_out(|| unsafe { group_new_run(spec, cx, desc, 0, true) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_new_within(
    spec: *const CSiftAggSpec,
    cx: *mut c_void,
    desc: *mut c_void,
    budget: u64,
) -> *mut CSiftAggGroup {
    rs_out(|| unsafe { group_new_run(spec, cx, desc, budget, false) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_finish(g: *mut CSiftAggGroup) {
    rs_void(|| unsafe { group_finish_run(g) });
}

#[unsafe(no_mangle)]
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
