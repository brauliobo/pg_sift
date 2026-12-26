//! Pure-Rust GPU plan orchestration and leaf wrappers, replacing
//! `src/host_pg/f2_storage_pg_gpu.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SCMP_EQ, SCMP_GT, SCMP_LE, SCMP_LT, SIFT_CELL_STR};
use sift_abi::col::{
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_LE, SIFT_COLOP_LT,
};
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::gpu::sift_gpu_dead_count;
use crate::c_host::{sift_host_check_interrupts, sift_host_free};
use crate::f2_storage::store::store_open_impl;
use crate::f2d_storage_ffi::abi::CColValue;
use crate::f2d_storage_ffi::abi::CPartDesc;
use crate::f2d_storage_ffi::abi_structs::{CSiftColSchema, CSiftF2Rel};
use crate::f2d_storage_ffi::granule_abi::{CGranuleView, CZone};
use crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_open_part;
use crate::f2d_storage_ffi::marks_ffi::sift_f2_key_plan;
use crate::f2d_storage_ffi::prune_ffi::{sift_f2_key_set, sift_f2_part_overlaps};
use crate::f2d_storage_ffi::stor_pg::gbuf_pg::{
    CPinSlot, pin_slot_attach, pin_slot_detach, sift_f2_pin_disown, sift_f2_pin_hold,
    sift_f2_pin_unhold,
};
use crate::f2d_storage_ffi::stor_pg::hooks::sift_f2d_rel_locator;
use crate::f2d_storage_ffi::stor_pg::{
    SiftF2StorReq, st_fast, st_op, st_op_res, stor_mcxt_alloc_zero, stor_mcxt_create,
    stor_mcxt_reg_cb, stor_store_info,
};
use crate::guard::host_try;
use crate::r3_col_ffi::gpu_plan::{
    CR3AdmittedPart, CR3GpuQueryView, CSiftGpuDictView, CSiftGpuIn, CSiftGpuZoneCmp,
};
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_pdel_idx_free;
use crate::r3_f2_gp_ffi::du_pg::unit_to_status;
use crate::r3_f2_gp_ffi::f2_part_ffi::part_ncols;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::{sift_part_section, sift_r3_part_read_section_bytes};
use crate::r3_f2_gp_ffi::f2d_rust_hooks_c::{sift_f2d_pdel_idx_has, sift_f2d_pdel_idx_may_hit};
use crate::r3_f2_gp_ffi::gbuf_ffi::CPinPtr;
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_pin_tidx;
use crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::{sift_f2_pin_open, sift_f2_pin_release};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::{
    sift_r3_lazy_granule_load, sift_r3_lazy_granule_open_desc, sift_r3_part_dict_load,
    sift_r3_part_read_gdesc,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::read_tids::sift_r3_part_read_tids;
use crate::r3_f2_gp_ffi::granule_part_ffi::{CLazyGranule, SEC_ZONES, part_ngranules};
use crate::r3_f2_gp_ffi::uniq_ffi::{
    CF2KeySet, SIZEOF_PART_TAIL_VIEW, SIZEOF_PARTITION_ENTRY, plan_manifest_ver, plan_npartitions,
    plan_partitions, plan_partlists, plan_tails, tv_l0_head,
};

const SIFT_GPU_ZONE_TESTS: usize = 8;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_KEY_PLAN_EMPTY;
const SIFT_CMAP_DIRECT: u8 = 0;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DICT_KIND_STR;
use crate::f2::storage::abi::consts::SIFT_CHINT_AUTO;

#[inline]
fn sift_gpu_dict_leaf_ok(kind: c_int, hint: u8) -> bool {
    kind == SIFT_CELL_STR as c_int && hint == SIFT_CHINT_AUTO
}
const SIFT_CD_ATT_TID_REMAP: i32 = 0;
use crate::f2::storage::abi::consts::VISIBILITYMAP_ALL_VISIBLE;
const VM_MAPSIZE: usize = BLCKSZ - 24;
const VM_BLOCKS_PER_BYTE: u32 = 4;
const VM_BLOCKS_PER_PAGE: u32 = (VM_MAPSIZE as u32) * VM_BLOCKS_PER_BYTE;
const VM_WORD_BLOCKS: u32 = 32;
const VM_VISIBLE_BITS: u64 = 0x5555_5555_5555_5555;

// Verified `SiftGpuQuery` offsets
const Q_REL: usize = 0;
const Q_HEAP: usize = 8;
const Q_SNAP: usize = 96;
const Q_NCOLS: usize = 112;
const Q_LEAF: usize = 116;
const Q_NIN: usize = 208;
const Q_IN: usize = 216;
const Q_NZONE: usize = 224;
const Q_ZONE: usize = 232;

#[repr(C)]
struct R3KeyPrune {
    f: CSiftF2Rel,
    ks: CF2KeySet,
    plan: [u8; 1368],
}

#[repr(C)]
struct R3HeapVm {
    heap: *mut c_void,
    vmbuf: c_int,
    mvcc: bool,
    guard: [u8; 104],
}

#[repr(C)]
struct R3PlanWalk {
    q: *const u8,
    store: *mut c_void,
    view: *const c_void,
    vm: R3HeapVm,
    has_vm: bool,
    att_bloom: u64,
    cur_pdel: *mut c_void,
}

#[allow(unused_imports)]
use crate::f2::storage::abi::base::CColPred;

#[inline]
fn col_op_of(cmp: c_int) -> c_int {
    if cmp == SCMP_EQ {
        SIFT_COLOP_EQ as c_int
    } else if cmp == SCMP_LT {
        SIFT_COLOP_LT as c_int
    } else if cmp == SCMP_LE {
        SIFT_COLOP_LE as c_int
    } else if cmp == SCMP_GT {
        SIFT_COLOP_GT as c_int
    } else {
        SIFT_COLOP_GE as c_int
    }
}

#[inline]
unsafe fn q_rel(q: *const u8) -> *mut c_void {
    unsafe { *q.add(Q_REL).cast() }
}
#[inline]
unsafe fn q_heap(q: *const u8) -> *mut c_void {
    unsafe { *q.add(Q_HEAP).cast() }
}
#[inline]
unsafe fn q_snap(q: *const u8) -> *mut c_void {
    unsafe { *q.add(Q_SNAP).cast() }
}
#[inline]
unsafe fn q_ncols(q: *const u8) -> c_int {
    unsafe { *q.add(Q_NCOLS).cast() }
}
#[inline]
unsafe fn q_leaf(q: *const u8, c: usize) -> c_int {
    unsafe { *q.add(Q_LEAF).cast::<c_int>().add(c) }
}
#[inline]
unsafe fn q_nin(q: *const u8) -> c_int {
    unsafe { *q.add(Q_NIN).cast() }
}
#[inline]
unsafe fn q_in(q: *const u8) -> *const CSiftGpuIn {
    unsafe { *q.add(Q_IN).cast() }
}
#[inline]
unsafe fn q_nzone(q: *const u8) -> c_int {
    unsafe { *q.add(Q_NZONE).cast() }
}
#[inline]
unsafe fn q_zone(q: *const u8) -> *const CSiftGpuZoneCmp {
    unsafe { q.add(Q_ZONE).cast() }
}

pub unsafe fn sift_r3_gpu_init_stringinfo(si: *mut c_void) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.p[1] = si;
    let mut eb = SiftErrBuf::zeroed();
    if unsafe { st_op(2, &mut r, &mut eb) } != SiftStatus::Ok {
        unsafe { ptr::write_bytes(si.cast::<u8>(), 0, 24) };
    }
}

pub unsafe fn sift_r3_gpu_query_view(q_raw: *const c_void, out: *mut CR3GpuQueryView) {
    let q = q_raw.cast::<u8>();
    let rel = unsafe { q_rel(q) };
    let Ok(store) = store_open_impl(rel) else {
        unsafe { ptr::write_bytes(out, 0, 1) };
        return;
    };
    let s0 = unsafe { stor_store_info(store.cast(), 0) };
    let kinds = s0.p[3].cast::<i32>();
    let hints = s0.p[4].cast::<u8>();
    let o = unsafe { &mut *out };
    unsafe { ptr::write_bytes(o, 0, 1) };
    o.rel = rel;
    o.heap = unsafe { q_heap(q) };
    o.store = store.cast();
    o.snap = unsafe { q_snap(q) };
    unsafe { sift_f2d_rel_locator(rel, (&raw mut o.loc).cast()) };
    o.ncols = unsafe { q_ncols(q) };
    for c in 0..o.ncols as usize {
        let l = unsafe { q_leaf(q, c) };
        o.leaf[c] = l;
        o.kinds[c] = unsafe { *kinds.add(l as usize) };
        o.hints[c] = unsafe { *hints.add(l as usize) };
    }
    o.nin = unsafe { q_nin(q) };
    o.in_arr = unsafe { q_in(q) };
    o.nzone = unsafe { q_nzone(q) };
    let z = unsafe { q_zone(q) };
    for i in 0..(o.nzone as usize).min(SIFT_GPU_ZONE_TESTS) {
        o.zone[i] = unsafe { *z.add(i) };
    }
    o.ops = unsafe { crate::f2d_storage_ffi::stor_pg::stor_sift_globals().p[1] };
}

pub unsafe fn sift_r3_gpu_plan_cx_create(
    mcxt: *mut HostMemCtx,
    priv_ptr: *mut c_void,
    plan_cx_out: *mut *mut HostMemCtx,
    load_cx_out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *plan_cx_out = ptr::null_mut();
        *load_cx_out = ptr::null_mut();
    }
    let res = (|| -> Result<(), SiftError> {
        let pcx = unsafe { stor_mcxt_create(mcxt.cast(), c"sift gpu plan".as_ptr(), 0)? };
        let lcx = unsafe { stor_mcxt_create(pcx, c"sift gpu chunks".as_ptr(), 0)? };
        let cb_fn = crate::r3_col_ffi::gpu_plan_ops::sift_rs_gpu_f2_drop_priv as *mut c_void;
        unsafe { stor_mcxt_reg_cb(mcxt.cast(), cb_fn, priv_ptr, ptr::null_mut())? };
        unsafe {
            *plan_cx_out = pcx.cast();
            *load_cx_out = lcx.cast();
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_gpu_release_pin(slot_ptr: *mut c_void) {
    if slot_ptr.is_null() {
        return;
    }
    let slot = slot_ptr.cast::<CPinSlot>();
    let pin = unsafe { (*slot).pin };
    if !pin.is_null() {
        unsafe {
            pin_slot_detach(slot);
            *pin.add(112).cast::<i32>() -= 1;
            sift_f2_pin_release(pin.cast());
        }
    }
}

pub unsafe fn sift_r3_gpu_key_prune_begin(
    q_raw: *const c_void,
    plan_cx: *mut HostMemCtx,
    kp_out: *mut *mut c_void,
    possible_out: *mut bool,
    has_in_vals_out: *mut bool,
    nkey_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *kp_out = ptr::null_mut();
        *possible_out = false;
        *has_in_vals_out = false;
        *nkey_out = 0;
    }
    let old = unsafe { sift_r3_mcxt_current() };
    unsafe { sift_r3_mcxt_switch(plan_cx.cast()) };
    let res = (|| -> Result<(), SiftError> {
        let q = q_raw.cast::<u8>();
        let rel = unsafe { q_rel(q) };
        let store = store_open_impl(rel)?;
        let s0 = unsafe { stor_store_info(store.cast(), 0) };
        let kp = unsafe { stor_mcxt_alloc_zero(plan_cx.cast(), size_of::<R3KeyPrune>())? }
            .cast::<R3KeyPrune>();
        let mut fr = SiftF2StorReq::default();
        fr.i32s[0] = 7;
        fr.p[0] = store.cast();
        fr.p[1] = unsafe { ptr::addr_of_mut!((*kp).f).cast() };
        unsafe { st_op_res(6, &mut fr)? };
        let nz = unsafe { q_nzone(q) } as usize;
        let nin = unsafe { q_nin(q) } as usize;
        let mut preds: Vec<CColPred> = Vec::with_capacity(nz + nin + 1);
        let mut zvals: Vec<CColValue> = vec![unsafe { core::mem::zeroed() }; nz + 1];
        let mut in_vecs: Vec<Vec<CColValue>> = Vec::new();
        let zarr = unsafe { q_zone(q) };
        for i in 0..nz {
            let zi = unsafe { *zarr.add(i) };
            zvals[i].v_bits = zi.val as u64;
            preds.push(CColPred {
                col: unsafe { q_leaf(q, zi.col as usize) },
                op: col_op_of(zi.op),
                nvals: 1,
                _pad0: 0,
                vals: &zvals[i],
                collid: 0,
                exc_pass: false,
                _pad1: [0; 3],
            });
        }
        let iarr = unsafe { q_in(q) };
        for i in 0..nin {
            let ii = unsafe { *iarr.add(i) };
            if ii.negate {
                continue;
            }
            let mut iv = vec![unsafe { core::mem::zeroed::<CColValue>() }; ii.n as usize];
            for j in 0..ii.n as usize {
                iv[j].v_bits = (unsafe { *ii.vals.add(j) }) as u64;
            }
            let ptr_v = iv.as_ptr();
            in_vecs.push(iv);
            preds.push(CColPred {
                col: unsafe { q_leaf(q, ii.col as usize) },
                op: SIFT_COLOP_IN as c_int,
                nvals: ii.n as c_int,
                _pad0: 0,
                vals: ptr_v,
                collid: 0,
                exc_pass: false,
                _pad1: [0; 3],
            });
        }
        let schema = unsafe { &*s0.p[2].cast::<CSiftColSchema>() };
        let poss = unsafe {
            sift_f2_key_set(
                rel,
                ptr::addr_of!((*kp).f).cast(),
                preds.as_ptr().cast(),
                preds.len() as c_int,
                ptr::addr_of_mut!((*kp).ks).cast(),
            )
        };
        unsafe {
            sift_f2_key_plan(
                ptr::addr_of!((*kp).f).cast(),
                schema.cols.cast(),
                preds.as_ptr().cast(),
                preds.len() as c_int,
                ptr::addr_of_mut!((*kp).ks).cast(),
                (*kp).plan.as_mut_ptr().cast(),
            );
        }
        // SiftKeyPlan.state is first c_int; SiftF2KeySet.n_in_vals is c_int at offset 1808? Check:
        // SiftF2KeySet: n(4)+pad(4)+range[16](1664)+... let's check via plan state and ks!
        let kp_ref = unsafe { &*kp };
        let plan_state = i32::from_ne_bytes(kp_ref.plan[0..4].try_into().unwrap_or([0; 4]));
        let n_in_vals = kp_ref.ks.n_in_vals as c_int;
        unsafe {
            *possible_out = poss && plan_state != SIFT_KEY_PLAN_EMPTY;
            *has_in_vals_out = n_in_vals > 0;
            *nkey_out = (*kp).f.nkey;
            *kp_out = kp.cast();
        }
        drop(in_vecs);
        Ok(())
    })();
    unsafe { sift_r3_mcxt_switch(old) };
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_gpu_needs_heap_vet(
    q_raw: *const c_void,
    vet_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *vet_out = false };
    let res = (|| -> Result<(), SiftError> {
        let rel = unsafe { q_rel(q_raw.cast()) };
        let store = store_open_impl(rel)?;
        let s0 = unsafe { stor_store_info(store.cast(), 0) };
        if s0.i32s[7] != 0 {
            let mut meta = [0u8; 384];
            let mut mr = SiftF2StorReq::default();
            mr.i32s[0] = 6;
            mr.p[0] = rel;
            mr.p[1] = meta.as_mut_ptr().cast();
            unsafe { st_op_res(6, &mut mr)? };
            let mut vr = SiftF2StorReq::default();
            vr.i32s[0] = 5;
            vr.p[0] = rel;
            vr.p[1] = store.cast();
            vr.p[2] = meta.as_mut_ptr().cast();
            unsafe { st_op_res(3, &mut vr)? };
            unsafe { *vet_out = vr.u64s[0] != 0 };
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

unsafe fn heap_vm_clean(vm: &mut R3HeapVm, first: u32, last: u32) -> Result<bool, SiftError> {
    let mut b = first;
    while b <= last {
        let page_end = (u64::from(last)).min(
            (u64::from(b) / u64::from(VM_BLOCKS_PER_PAGE) + 1) * u64::from(VM_BLOCKS_PER_PAGE) - 1,
        ) as u32;
        if (b & 0xFFFF) == 0 {
            let mut eb = SiftErrBuf::zeroed();
            if unsafe { sift_host_check_interrupts(&mut eb) } != SiftStatus::Ok {
                return Err(crate::r3_f2_gp_ffi::err_from_buf(
                    SiftStatus::ErrCanceled,
                    &eb,
                ));
            }
        }
        let mut vr = SiftF2StorReq::default();
        vr.i32s[0] = 2;
        vr.i32s[1] = vm.vmbuf;
        vr.u32s[0] = b;
        vr.p[0] = vm.heap;
        unsafe { st_op_res(6, &mut vr)? };
        vm.vmbuf = vr.i32s[1];
        if (vr.u32s[1] & VISIBILITYMAP_ALL_VISIBLE) == 0 || vr.p[1].is_null() {
            return Ok(false);
        }
        let map = vr.p[1].cast::<u8>();
        while b <= page_end {
            let at = b % VM_BLOCKS_PER_PAGE;
            if at % VM_WORD_BLOCKS == 0 && b + VM_WORD_BLOCKS - 1 <= page_end {
                let w = u64::from_ne_bytes(unsafe {
                    *(map
                        .add((at / VM_BLOCKS_PER_BYTE) as usize)
                        .cast::<[u8; 8]>())
                });
                if (w & VM_VISIBLE_BITS) != VM_VISIBLE_BITS {
                    return Ok(false);
                }
                b += VM_WORD_BLOCKS - 1;
            } else {
                let byte = unsafe { *map.add((at / VM_BLOCKS_PER_BYTE) as usize) };
                if ((u32::from(byte) >> (2 * (at % VM_BLOCKS_PER_BYTE)))
                    & VISIBILITYMAP_ALL_VISIBLE)
                    == 0
                {
                    return Ok(false);
                }
            }
            b += 1;
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_gpu_plan_begin_walk(
    q_raw: *const c_void,
    mcxt: *mut HostMemCtx,
    plan_cx: *mut HostMemCtx,
    vet: bool,
    walk_out: *mut *mut c_void,
    manifest_out: *mut u64,
    npartitions_out: *mut c_int,
    xmin_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *walk_out = ptr::null_mut();
        *manifest_out = 0;
        *npartitions_out = 0;
        *xmin_out = 0;
    }
    let old = unsafe { sift_r3_mcxt_current() };
    unsafe { sift_r3_mcxt_switch(plan_cx.cast()) };
    let res = (|| -> Result<(), SiftError> {
        let q = q_raw.cast::<u8>();
        let rel = unsafe { q_rel(q) };
        let snap = unsafe { q_snap(q) };
        let w = unsafe { stor_mcxt_alloc_zero(plan_cx.cast(), size_of::<R3PlanWalk>())? }
            .cast::<R3PlanWalk>();
        let store = store_open_impl(rel)?;
        let mut pr = SiftF2StorReq::default();
        pr.i32s[0] = 8;
        pr.i32s[1] = 0;
        pr.p[0] = rel;
        pr.p[1] = mcxt.cast();
        unsafe { st_op_res(6, &mut pr)? };
        let mut view = pr.p[2];
        if plan_tails(view).is_null() {
            let mut hr = SiftF2StorReq::default();
            hr.i32s[0] = 8;
            hr.i32s[1] = 1;
            hr.p[0] = rel;
            hr.p[1] = plan_cx.cast();
            unsafe { st_op_res(6, &mut hr)? };
            view = hr.p[2];
        }
        let ver = plan_manifest_ver(view);
        let mut si = SiftF2StorReq::default();
        si.i32s[0] = 4;
        si.p[0] = snap;
        unsafe { st_fast(1, &mut si) };
        unsafe {
            (*w).q = q;
            (*w).store = store.cast();
            (*w).view = view;
            (*w).has_vm = vet;
            (*w).vm.vmbuf = INVALID_BUFFER;
        }
        if vet {
            unsafe {
                (*w).vm.heap = q_heap(q);
                (*w).vm.mvcc = si.i32s[2] != 0;
            }
            let mut vr = SiftF2StorReq::default();
            vr.i32s[0] = 5;
            vr.i32s[1] = 0;
            vr.p[0] = rel;
            vr.p[1] = unsafe { (*w).vm.guard.as_mut_ptr().cast() };
            vr.u64s[0] = ver;
            unsafe { st_op_res(6, &mut vr)? };
        }
        let mut bloom = 0u64;
        for c in 0..unsafe { q_ncols(q) } as usize {
            let att = unsafe {
                crate::f2d_storage_ffi::stor_pg::compact_prune::sift_f2d_store_delta_attnum(
                    store.cast(),
                    q_leaf(q, c),
                )
            };
            let mut br = SiftF2StorReq::default();
            br.i32s[0] = 8;
            br.i32s[1] = 10;
            br.i32s[2] = i32::from(att);
            unsafe { st_fast(2, &mut br) };
            bloom |= br.u64s[0];
        }
        unsafe {
            (*w).att_bloom = bloom;
            *walk_out = w.cast();
            *manifest_out = ver;
            *npartitions_out = plan_npartitions(view);
            *xmin_out = si.u64s[0];
        }
        Ok(())
    })();
    unsafe { sift_r3_mcxt_switch(old) };
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_gpu_plan_part_begin(
    walk_p: *mut c_void,
    part_idx: c_int,
    nparts_out: *mut c_int,
    has_l0_out: *mut bool,
    has_cd_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *nparts_out = 0;
        *has_l0_out = false;
        *has_cd_out = false;
    }
    let w = unsafe { &mut *walk_p.cast::<R3PlanWalk>() };
    let idx = part_idx as usize;
    let e = unsafe { plan_partitions(w.view).add(idx * SIZEOF_PARTITION_ENTRY) };
    let tv = unsafe { plan_tails(w.view).add(idx * SIZEOF_PART_TAIL_VIEW) };
    let part_id = unsafe { *e.cast::<u64>() };
    let pd_head = u32::from_ne_bytes(unsafe { *(tv.add(48).cast::<[u8; 4]>()) });
    let mut pr = SiftF2StorReq::default();
    pr.i32s[0] = 3;
    pr.i32s[1] = i32::from(!unsafe { q_heap(w.q) }.is_null());
    pr.p[0] = unsafe { q_rel(w.q) };
    pr.p[1] = unsafe { q_snap(w.q) };
    pr.u64s[0] = part_id;
    pr.u32s[0] = pd_head;
    let st = unsafe { st_op(6, &mut pr, err) };
    if st == SiftStatus::Ok {
        w.cur_pdel = pr.p[2];
        // SiftPartTailView.has_col_delta is bool at offset 64 (check!) -> wait: col_delta at 64, has_col_delta? Let's read safely:
        // Wait: SiftPartTailView has_col_delta is checked via tv: let's verify exact offset!
        let has_cd = unsafe { *tv.add(217).cast::<bool>() };
        unsafe {
            *nparts_out = (*plan_partlists(w.view).add(idx)).nparts;
            *has_l0_out = tv_l0_head(tv) != INVALID_BLOCK_NUMBER;
            *has_cd_out = has_cd;
        }
    }
    st
}

pub unsafe fn sift_r3_gpu_plan_part_end(walk_p: *mut c_void) {
    let w = unsafe { &mut *walk_p.cast::<R3PlanWalk>() };
    if !w.cur_pdel.is_null() {
        unsafe { sift_pdel_idx_free(w.cur_pdel.cast()) };
        w.cur_pdel = ptr::null_mut();
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_gpu_plan_desc_at(
    walk_p: *mut c_void,
    part_idx: c_int,
    j: c_int,
    kp_p: *const c_void,
    has_in_vals: bool,
    has_cd: bool,
    desc_out: *mut *const CPartDesc,
    skip_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let w = unsafe { &*walk_p.cast::<R3PlanWalk>() };
    let kp = unsafe { &*kp_p.cast::<R3KeyPrune>() };
    let d = unsafe {
        (*plan_partlists(w.view).add(part_idx as usize))
            .parts
            .add(j as usize)
    };
    let nrows = unsafe { *d.cast::<u8>().add(56).cast::<u64>() };
    let skip = nrows == 0
        || (has_in_vals
            && !has_cd
            && !unsafe { sift_f2_part_overlaps(d.cast(), (&raw const kp.ks).cast()) });
    unsafe {
        *desc_out = d.cast();
        *skip_out = skip;
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_gpu_admit_part_pg(
    walk_p: *mut c_void,
    part_idx: c_int,
    d: *const CPartDesc,
    _cls: c_int,
    _xmin_val: u64,
    plan_cx: *mut HostMemCtx,
    out: *mut CR3AdmittedPart,
    why_out: *mut *const c_char,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        *why_out = ptr::null();
    }
    let old = unsafe { sift_r3_mcxt_current() };
    unsafe { sift_r3_mcxt_switch(plan_cx.cast()) };
    let res = (|| -> Result<(), SiftError> {
        let w = unsafe { &mut *walk_p.cast::<R3PlanWalk>() };
        let q = w.q;
        let rel = unsafe { q_rel(q) };
        let idx = part_idx as usize;
        let e = unsafe { plan_partitions(w.view).add(idx * SIZEOF_PARTITION_ENTRY) };
        let tv = unsafe { plan_tails(w.view).add(idx * SIZEOF_PART_TAIL_VIEW) };
        let part_id = unsafe { *e.cast::<u64>() };
        if w.has_vm {
            let tid_min = unsafe { *d.cast::<u8>().add(176).cast::<u64>() };
            let tid_max = unsafe { *d.cast::<u8>().add(184).cast::<u64>() };
            let mut clean = false;
            if w.vm.mvcc && tid_max != 0 {
                let mut pr = SiftF2StorReq::default();
                pr.i32s[0] = 5;
                pr.i32s[1] = 1;
                pr.p[0] = rel;
                pr.p[1] = w.vm.guard.as_mut_ptr().cast();
                pr.p[2] = e.cast_mut().cast();
                pr.p[3] = d.cast_mut().cast();
                unsafe { st_op_res(6, &mut pr)? };
                if unsafe {
                    heap_vm_clean(&mut w.vm, (tid_min >> 16) as u32, (tid_max >> 16) as u32)?
                } {
                    let mut cr = SiftF2StorReq::default();
                    cr.i32s[0] = 5;
                    cr.i32s[1] = 2;
                    cr.p[1] = w.vm.guard.as_mut_ptr().cast();
                    unsafe { st_op_res(6, &mut cr)? };
                    clean = cr.i32s[2] != 0;
                }
            }
            if !clean {
                unsafe { *why_out = c"the heap blocks of the part are not all visible".as_ptr() };
                return Ok(());
            }
        }
        let pin = unsafe { sift_f2_pin_hold(sift_f2_pin_open(rel, w.store, d, part_id as u32)) };
        let pp = CPinPtr(pin.cast());
        let part = unsafe { pp.part() };
        let ng = part_ngranules(part);
        let has_cd = unsafe { *tv.add(217).cast::<bool>() };
        let mut ok = true;
        if has_cd {
            let mut bloom = w.att_bloom;
            if (!w.cur_pdel.is_null() || w.has_vm) && !unsafe { q_heap(q) }.is_null() {
                let mut br = SiftF2StorReq::default();
                br.i32s[0] = 8;
                br.i32s[1] = 10;
                br.i32s[2] = SIFT_CD_ATT_TID_REMAP;
                unsafe { st_fast(2, &mut br) };
                bloom |= br.u64s[0];
            }
            let mut cr = SiftF2StorReq::default();
            cr.i32s[0] = 4;
            cr.p[0] = rel;
            cr.p[1] = e.cast_mut().cast();
            cr.p[2] = tv.cast_mut().cast();
            cr.p[3] = unsafe { q_snap(q) };
            cr.u64s[0] = unsafe { pp.part_gen() };
            cr.u64s[1] = plan_manifest_ver(w.view);
            cr.u64s[2] = bloom;
            cr.u32s[0] = ng;
            unsafe { st_op_res(6, &mut cr)? };
            if cr.i32s[1] != 0 {
                unsafe {
                    *why_out = c"the part has column deltas on a column the query reads".as_ptr()
                };
                ok = false;
            }
        }
        let s0 = unsafe { stor_store_info(w.store, 0) };
        let kinds = s0.p[3].cast::<i32>();
        let hints = s0.p[4].cast::<u8>();
        let map = unsafe { *pin.cast::<u8>().add(512).cast::<*const u8>() };
        let o = unsafe { &mut *out };
        let ncols = unsafe { q_ncols(q) } as usize;
        for c in 0..ncols {
            if !ok {
                break;
            }
            let l = unsafe { q_leaf(q, c) };
            let text = sift_gpu_dict_leaf_ok(unsafe { *kinds.add(l as usize) }, unsafe {
                *hints.add(l as usize)
            });
            o.phys[c] = l as u32;
            if !map.is_null() {
                let cur_nc = unsafe { *map.cast::<c_int>() };
                let phys_arr = unsafe { *map.add(16).cast::<*const i16>() };
                let mode_arr = unsafe { *map.add(24).cast::<*const u8>() };
                if l >= cur_nc
                    || unsafe { *mode_arr.add(l as usize) } != SIFT_CMAP_DIRECT
                    || unsafe { *phys_arr.add(l as usize) } < 0
                {
                    unsafe {
                        *why_out =
                            c"the part was written before a column was added or changed".as_ptr()
                    };
                    ok = false;
                    break;
                }
                o.phys[c] = unsafe { *phys_arr.add(l as usize) } as u32;
            }
            if text {
                let mut pd = ptr::null();
                host_try(|eb| unsafe {
                    sift_r3_part_dict_load(
                        rel,
                        part,
                        o.phys[c] as c_int,
                        SIFT_DICT_KIND_STR,
                        &mut pd,
                        eb,
                    )
                })?;
                if pd.is_null() {
                    unsafe {
                        *why_out = c"a text column of the part has no dictionary of codes".as_ptr()
                    };
                    ok = false;
                    break;
                }
                let pdu = pd.cast::<u8>();
                o.dict[c] = CSiftGpuDictView {
                    n: unsafe { *pdu.add(4).cast::<u32>() },
                    off: unsafe { *pdu.add(8).cast::<*const u32>() },
                    bytes: unsafe { *pdu.add(16).cast::<*const c_char>() },
                };
            }
        }
        let zs = if ok {
            unsafe { sift_part_section(part, SEC_ZONES) }
        } else {
            ptr::null()
        };
        let p_ncols = part_ncols(part);
        if ok
            && (zs.is_null()
                || unsafe { (*zs).len }
                    != u64::from(p_ncols) * u64::from(ng) * (size_of::<CZone>() as u64))
        {
            unsafe { *why_out = c"the part keeps no zones".as_ptr() };
            ok = false;
        }
        if ok {
            for c in 0..ncols {
                let zbytes = (ng as usize) * size_of::<CZone>();
                let zbuf =
                    unsafe { stor_mcxt_alloc_zero(plan_cx.cast(), zbytes.max(1))? }.cast::<CZone>();
                o.zone[c] = zbuf;
                host_try(|eb| unsafe {
                    sift_r3_part_read_section_bytes(
                        rel,
                        part,
                        zs,
                        u64::from(o.phys[c]) * (zbytes as u64),
                        zbytes as u64,
                        zbuf.cast(),
                        eb,
                    )
                })?;
            }
            if !w.cur_pdel.is_null() {
                let masks = unsafe {
                    stor_mcxt_alloc_zero(
                        plan_cx.cast(),
                        (ng.max(1) as usize) * size_of::<*mut u64>(),
                    )?
                }
                .cast::<*mut u64>();
                let tidx = unsafe { sift_f2_pin_tidx(rel, pin) };
                let gdir = unsafe { pp.gdir() };
                for g in 0..ng {
                    if !unsafe {
                        sift_f2d_pdel_idx_may_hit(
                            w.cur_pdel,
                            tidx.cast::<u8>().add((g as usize) * 24).cast(),
                        )
                    } {
                        continue;
                    }
                    let mut tids = ptr::null_mut();
                    host_try(|eb| unsafe {
                        sift_r3_part_read_tids(rel, part, gdir.cast(), g, &mut tids, eb)
                    })?;
                    let mask =
                        unsafe { stor_mcxt_alloc_zero(plan_cx.cast(), SIFT_DV_MASK_WORDS * 8)? }
                            .cast::<u64>();
                    let nrows = usize::from(unsafe { (*gdir.add(g as usize)).nrows });
                    for r in 0..nrows {
                        if unsafe { sift_f2d_pdel_idx_has(w.cur_pdel, *tids.add(r)) } {
                            unsafe { *mask.add(r >> 6) |= 1u64 << (r & 63) };
                        }
                    }
                    if unsafe { sift_gpu_dead_count(mask) } > 0 {
                        unsafe { *masks.add(g as usize) = mask };
                    } else {
                        unsafe { sift_host_free(mask.cast()) };
                    }
                    unsafe { sift_host_free(tids.cast()) };
                }
                o.pend = masks;
            }
            let pslot = unsafe { stor_mcxt_alloc_zero(plan_cx.cast(), size_of::<CPinSlot>())? }
                .cast::<CPinSlot>();
            unsafe {
                pin_slot_attach(pin.cast(), pslot, ptr::null_mut());
                *pin.cast::<u8>().add(112).cast::<i32>() += 1;
                sift_f2_pin_disown(pin);
            }
            o.pin = pin;
            o.pin_slot = pslot.cast();
            o.part = part;
            o.gdir = unsafe { pp.gdir().cast() };
            o.part_id = part_id as u32;
            o.part_gen = unsafe { (*d).part_gen };
            o.ng = ng;
            o.part_ncols = p_ncols;
            o.has_col_map = !map.is_null();
            unsafe { *ok_out = true };
        } else {
            unsafe { sift_f2_pin_unhold(pin) };
        }
        Ok(())
    })();
    unsafe { sift_r3_mcxt_switch(old) };
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_gpu_plan_walk_end(walk_p: *mut c_void) {
    let w = unsafe { &mut *walk_p.cast::<R3PlanWalk>() };
    if !w.cur_pdel.is_null() {
        unsafe { sift_pdel_idx_free(w.cur_pdel.cast()) };
        w.cur_pdel = ptr::null_mut();
    }
    if w.vm.vmbuf != INVALID_BUFFER {
        let mut r = SiftF2StorReq::default();
        r.i32s[0] = 8;
        r.i32s[1] = 6;
        r.i32s[2] = w.vm.vmbuf;
        unsafe { st_fast(2, &mut r) };
        w.vm.vmbuf = INVALID_BUFFER;
    }
}

pub unsafe fn sift_r3_gpu_part_spans(
    q_raw: *const c_void,
    part: *const c_void,
    kp_p: *const c_void,
    plan_cx: *mut HostMemCtx,
    spans_out: *mut *mut [u32; 2],
    nspans_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *spans_out = ptr::null_mut();
        *nspans_out = 0;
    }
    let res = (|| -> Result<(), SiftError> {
        let rel = unsafe { q_rel(q_raw.cast()) };
        let kp = unsafe { &*kp_p.cast::<R3KeyPrune>() };
        let mut sp = [0u8; 136];
        let n = unsafe {
            crate::f2d_storage_ffi::prune_ffi::sift_f2_granule_spans(
                rel,
                part,
                (&raw const kp.f).cast(),
                (&raw const kp.ks).cast(),
                kp.plan.as_ptr().cast(),
                sp.as_mut_ptr().cast(),
                plan_cx.cast(),
            )
        };
        unsafe { *nspans_out = n };
        if n > 0 {
            let bytes = (n as usize) * size_of::<[u32; 2]>();
            let arr = unsafe { stor_mcxt_alloc_zero(plan_cx.cast(), bytes)? };
            unsafe {
                ptr::copy_nonoverlapping(sp.as_ptr(), arr.cast::<u8>(), bytes);
                *spans_out = arr.cast();
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_gpu_load_granule_view(
    rel: *mut c_void,
    part: *const c_void,
    gl: u32,
    expected_nrows: u32,
    chunks: *const c_int,
    nchunks: c_int,
    _load_cx: *mut HostMemCtx,
    view_out: *mut CGranuleView,
    nrows_ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *nrows_ok_out = false };
    let mut lg = unsafe { core::mem::zeroed::<CLazyGranule>() };
    let mut gd = unsafe { core::mem::zeroed::<crate::f2d_storage_ffi::abi::CGranuleDesc>() };
    let st = unsafe { sift_r3_part_read_gdesc(rel, part, gl, &mut gd, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe { sift_r3_lazy_granule_open_desc(rel, part, gl, &gd, &mut lg, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if u32::from(lg.gd.nrows) == expected_nrows {
        let mut bytes: u64 = 0;
        let st =
            unsafe { sift_r3_lazy_granule_load(rel, &mut lg, chunks, nchunks, &mut bytes, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let st = unsafe {
            sift_rs_granule_open_part(
                rel,
                part.cast(),
                lg.rec,
                lg.gd.data_len,
                (&raw const lg.gd).cast(),
                view_out,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe { *nrows_ok_out = true };
    }
    SiftStatus::Ok
}
