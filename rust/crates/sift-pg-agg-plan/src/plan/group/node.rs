use super::genkeys::{
    RsAggGenKeys, genkeys_apply_res, genkeys_free_res, genkeys_new_res, genkeys_presize_res,
    genkeys_slice_res,
};
use crate::hooks::{agg_hash_bytes as aggk_hash_bytes, sift_approx_fold_vec_plain};
use crate::plan::consts::{
    SIFT_AMEM_DIST_ID as SIFT_AMEM_DIST, SIFT_AMEM_GROUP_ID as SIFT_AMEM_GROUP,
};
use crate::plan::group::driver::lifecycle::{
    group_finish_run, group_free_run, group_may_overflow_run, group_new_run, group_next_run,
};
use crate::plan::group::driver::{
    CGrpArgs, group_append_key_str_run, group_fold_row_run, group_merge_acc_run,
    group_scan_sink_run, group_update_set_run, group_update_slice_run,
};
use crate::plan::node::ca::{self, Request};
use crate::plan::node::datum::CSiftBatchIter;
use crate::plan::node::{pg_alloc_cx, pg_gucs, pg_realloc, rs_out, rs_void};
use crate::plan::spill::ht::{
    gspill_free_res, gspill_iter_begin_res, gspill_iter_end_res, gspill_iter_next_res,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CAggAcc;
use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;
use sift_pg_agg_abi::group::{CAggCodeSlot, CAggSet, CSiftAggGroup, SiftAggDistPutFn};
use sift_pg_agg_abi::vector::{CSiftAggSlot64, CSiftRadixShape};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_agg_exec::abi::vec::SIFT_HT_NO_EXT;
use sift_pg_agg_exec::generic::eval::CAggGen;
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_simd::agg::hash1 as aggk_hash1;
pub unsafe extern "C" fn sift_ca_shape_merge(
    sh: *const CSiftRadixShape,
    _dst: *mut CSiftAggSlot64,
    dst_ext: *mut u8,
    _src: *const CSiftAggSlot64,
    src_ext: *const u8,
) {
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
    unsafe {
        let gr = &*g;
        for s in 0..(gr.nsets.max(0) as usize) {
            let a = ca::Overflow {
                arg0: g.cast_mut().cast(),
                arg1: gr.set.add(s).cast(),
                flag0: raise,
                ..Default::default()
            }
            .run()?;
            if a.flag1 {
                return Ok(true);
            }
        }
        let a =
            sift_pg_base::req!(ca::Overflow; arg0: g.cast_mut().cast(), flag0: raise, flag2: true)
                .run()?;
        Ok(a.flag1)
    }
}
pub fn host_float_overflow() -> Result<(), SiftError> {
    crate::plan::node::direct::overflow_error(false)
}
pub fn host_gid_fold_slice(a: &mut CGrpArgs) -> Result<(), SiftError> {
    crate::plan::node::direct::group_gid_fold(
        a.g.cast(),
        a.set.cast(),
        a.u32_a as u16,
        a.ptr_a.cast(),
    )
}
pub fn host_compact_batch(a: &mut CGrpArgs) -> Result<(), SiftError> {
    a.flag_a = crate::plan::node::direct::group_compact_batch_run(
        a.g.cast(),
        a.set.cast(),
        a.ptr_a.cast(),
        a.ptr_b.cast(),
        a.ptr_c.cast(),
    )?;
    Ok(())
}
pub fn host_genkeys_apply(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
        let g_ptr = a.g;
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
}
pub fn host_update_genkeys_loop(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
        let g_ptr = a.g;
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
}
pub fn host_hbytes_put_str(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
        let g_ptr = a.g;
        let kbuf = (&raw mut (*g_ptr).kbuf).cast::<c_void>();
        let len_v = a.u32_a;
        crate::plan::node::hbytes_put(kbuf.cast(), (&raw const len_v).cast(), 4)?;
        crate::plan::node::hbytes_put(kbuf.cast(), a.ptr_a.cast_const().cast(), len_v)
    }
}
pub fn host_wide_overflow() -> Result<(), SiftError> {
    crate::plan::node::direct::overflow_error(true)
}
pub fn host_code_upsert_slot(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
        let (g_ptr, set_ptr) = (a.g, a.set);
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
            crate::guard::opt_slice(kdata, klen as usize)
        };
        let h = aggk_hash1(aggk_hash_bytes(kslice) ^ u64::from(null));
        a.u64_a = h;
        let (slot, _) = crate::plan::node::direct::ht_upsert_wide_lazy(
            set_ptr.cast(),
            h,
            kdata.cast(),
            klen,
            null,
        )?;
        a.ptr_b = slot.cast();
        Ok(())
    }
}
pub fn host_code_grow(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
        let g_ptr = a.g;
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
                sift_pg_base::guard::opt_slice_mut(g.code_epoch.add(old_cap), n - old_cap).fill(0);
            }
            g.code_cap = a.u32_a;
        }
        if a.flag_b && !g.code_epoch.is_null() {
            sift_pg_base::guard::opt_slice_mut(g.code_epoch, g.code_cap as usize).fill(0);
        }
        Ok(())
    }
}
pub fn host_wide_upsert(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
        let g_ptr = a.g;
        let g = &*g_ptr;
        if g.wb.buf.is_null() {
            crate::plan::node::direct::wide_batch_init(g_ptr.cast(), a.u32_a.max(64) as u16)?;
        }
        if crate::plan::node::direct::wide_dict_upsert(
            g_ptr.cast(),
            a.set.cast(),
            a.ptr_a.cast(),
            a.u32_a as u16,
        )? {
            a.ptr_b = (*g_ptr).hash.as_mut_ptr().cast();
        } else {
            crate::plan::node::direct::wide_batch_build_upsert(
                g_ptr.cast(),
                a.set.cast(),
                a.ptr_a.cast(),
                a.u32_a as u16,
            )?;
            a.ptr_b = (*g_ptr).wb.hash.cast();
        }
        Ok(())
    }
}
pub fn host_scan_sink(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
        let g_ptr = a.g;
        let _ = ca::Phase::default().run()?;
        if !(*g_ptr).r#gen.is_null() {
            crate::plan::node::direct::group_gen_cleanup(g_ptr.cast(), false)?;
        }
        Ok(())
    }
}
pub fn host_new_group(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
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
            g.desc = a.ptr_c.cast();
            g.budget = a.u64_a;
            crate::plan::node::direct::budget_reset((&raw mut g.local_budget).cast(), a.u64_a);
            g.exec_budget = &raw mut g.local_budget;
            g.tx.cx = cx.cast::<HostMemCtx>();
            g.dist_off = SIFT_HT_NO_EXT;
            crate::plan::node::direct::group_init_extras(ng.cast())?;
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
}
pub fn host_set_init_alloc(a: &mut CGrpArgs) -> Result<(), SiftError> {
    let (g_ptr, set_ptr) = (a.g, a.set);
    let mut ca = ca::Shape::default();
    ca.arg0 = g_ptr.cast();
    ca.arg1 = set_ptr.cast();
    ca.execute()
}
pub fn host_finish_cparts(a: &mut CGrpArgs) -> Result<(), SiftError> {
    crate::plan::node::direct::group_finish(a.g.cast(), a.flag_a)
}
pub fn host_held_any_overflow(a: &mut CGrpArgs) -> Result<(), SiftError> {
    let g_ptr = a.g;
    a.flag_a = held_any(g_ptr, false)?;
    Ok(())
}
pub fn host_raise_overflow(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
        let g_ptr = a.g;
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
                let it = gspill_iter_begin_res(sp.cast(), g.budget / 4 * 3, false)?;
                loop {
                    let ht = gspill_iter_next_res(it)?;
                    if ht.is_null() {
                        break;
                    }
                    sift_pg_base::req!(ca::Overflow; flag0: true, arg0: g_ptr.cast(), arg1: g.set.add(s).cast(), arg2: ht.cast_mut().cast()).execute()?;
                }
                gspill_iter_end_res(it);
            }
        }
        Ok(())
    }
}
pub fn host_free_host(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
        let g_ptr = a.g;
        let g = &mut *g_ptr;
        if !g.r#gen.is_null() {
            crate::plan::node::direct::group_gen_cleanup(g_ptr.cast(), true)?;
        }
        for s in 0..(g.nsets.max(0) as usize) {
            let set = &mut *g.set.add(s);
            if !set.spill.is_null() {
                if !set.it.is_null() {
                    gspill_iter_end_res(set.it.cast());
                }
                gspill_free_res(set.spill.cast());
            }
        }
        if !g.gkeys.is_null() {
            genkeys_free_res(g.gkeys.cast::<RsAggGenKeys>());
        }
        for (comp, tracked) in [
            (SIFT_AMEM_GROUP, (&raw mut g.tracked_group).cast::<c_void>()),
            (SIFT_AMEM_DIST, (&raw mut g.tracked_dist).cast::<c_void>()),
        ] {
            crate::plan::node::direct::budget_track(g.exec_budget.cast(), tracked.cast(), comp, 0);
        }
        Ok(())
    }
}
pub fn host_new_tail(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
        let g_ptr = a.g;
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
            crate::plan::node::direct::group_init_gen(g_ptr.cast(), a.ptr_a.cast())?;
        }
        let g = &*g_ptr;
        if !g.gkeys.is_null() {
            let est = u64::from((*g.spec).groups_est);
            let rem = g.budget.saturating_sub(g.dist_budget);
            genkeys_presize_res(g.gkeys.cast::<RsAggGenKeys>(), est, rem);
        }
        Ok(())
    }
}
pub fn host_gen_plain(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
        let g_ptr = a.g;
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
            ca.arg1 = a.ptr_a.cast();
            ca.arg2 = a.ptr_b.cast();
            ca.arg3 = a.ptr_c.cast();
            ca.index0 = a.i32_a;
            ca.oid1 = a.u32_a;
            ca.execute()
        }
    }
}
use super::genkeys::sift_agg_genkeys_spec as sift_agg_genkeys_spec_ref;
pub fn host_gen_combine(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
        let g_ptr = a.g;
        let idx = a
            .ptr_a
            .cast::<CSiftAggCall>()
            .offset_from((*(*g_ptr).spec).agg) as i32;
        crate::plan::node::direct::group_gen_combine(
            g_ptr.cast(),
            idx,
            a.ptr_b.cast(),
            a.ptr_c.cast(),
        )
    }
}
pub fn host_gen_reset_tmp(a: &mut CGrpArgs) -> Result<(), SiftError> {
    unsafe {
        let g_ptr = a.g;
        let ga = ca::GenInfo {
            oid0: 8,
            arg0: (*g_ptr).r#gen.cast(),
            flag1: true,
            ..Default::default()
        }
        .run()?;
        crate::plan::node::reset_expr(ga.arg2)
    }
}

/* ---- 15 SiftAggGroup public C-ABI entrypoints ---- */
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
pub unsafe extern "C" fn sift_agg_group_new(
    spec: *const CSiftAggSpec,
    cx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
) -> *mut CSiftAggGroup {
    let desc: *mut sift_abi::PgNode = desc.cast();
    rs_out(|| unsafe { group_new_run(spec, cx, desc, 0, true) })
}
pub unsafe extern "C" fn sift_agg_group_new_within(
    spec: *const CSiftAggSpec,
    cx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    budget: u64,
) -> *mut CSiftAggGroup {
    let desc: *mut sift_abi::PgNode = desc.cast();
    rs_out(|| unsafe { group_new_run(spec, cx, desc, budget, false) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_finish(g: *mut CSiftAggGroup) {
    rs_void(|| unsafe { group_finish_run(g) });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_next(
    g: *mut CSiftAggGroup,
    values: *mut usize,
    isnull: *mut bool,
) -> bool {
    rs_out(|| unsafe { group_next_run(g, values, isnull) })
}
pub unsafe extern "C" fn group_tables_next(
    g: *mut CSiftAggGroup,
    values: *mut usize,
    isnull: *mut bool,
) -> bool {
    rs_out(|| unsafe {
        crate::plan::group::driver::lifecycle::tables_next_inner(g, values.cast::<u64>(), isnull)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_free(g: *mut CSiftAggGroup) {
    rs_void(|| unsafe { group_free_run(g) });
}
pub fn host_ht_reserve_batch(a: &mut CGrpArgs) -> Result<(), SiftError> {
    crate::plan::node::direct::ht_reserve_batch(a.set.cast(), a.u32_a)
}
pub fn host_ht_upsert_batch(a: &mut CGrpArgs) -> Result<(), SiftError> {
    crate::plan::node::direct::ht_upsert_batch(a.g.cast(), a.set.cast(), a.u32_a as u16)
}
pub fn host_str_batch_upsert(a: &mut CGrpArgs) -> Result<(), SiftError> {
    crate::plan::node::direct::str_batch_upsert(
        a.g.cast(),
        a.set.cast(),
        a.ptr_a.cast(),
        a.u32_a as u16,
    )
}
pub fn host_ht_presize(a: &mut CGrpArgs) -> Result<(), SiftError> {
    crate::plan::node::direct::ht_presize(a.set.cast(), a.u32_a)
}
pub fn host_hash_mem_limit(a: &mut CGrpArgs) -> Result<(), SiftError> {
    a.u64_a = pg_gucs()?.value2;
    Ok(())
}
pub unsafe fn fold_row(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *mut CAggAcc,
    v: *const CSiftVec,
    v2: *const CSiftVec,
    r: u16,
) {
    rs_void(|| unsafe { group_fold_row_run(g, a, acc, v, v2, r) });
}
pub unsafe fn group_grouped_slots(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    n: u16,
    keyvec: *const *const CSiftVec,
) -> *const u64 {
    rs_out(|| unsafe {
        crate::plan::group::driver::batch::grouped_slots_inner(
            g,
            set,
            n,
            keyvec.cast::<*mut CSiftVec>(),
        )
    })
}
pub unsafe fn group_merge_acc(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    d: *mut CAggAcc,
    s: *const CAggAcc,
) {
    rs_void(|| unsafe { group_merge_acc_run(g, a, d, s) });
}
pub unsafe fn group_presize_set(g: *mut CSiftAggGroup, set: *mut CAggSet) {
    rs_void(|| unsafe { crate::plan::group::driver::batch::presize_set_inner(g, set) });
}
pub unsafe fn sift_agg_group_scan_sink(
    g: *mut CSiftAggGroup,
    put: SiftAggDistPutFn,
    arg: *mut sift_abi::PgNode,
) {
    rs_void(|| unsafe { group_scan_sink_run(g, put, arg) });
}
pub unsafe fn sift_agg_group_may_overflow(g: *const CSiftAggGroup) -> bool {
    rs_out(|| unsafe { group_may_overflow_run(g) })
}
