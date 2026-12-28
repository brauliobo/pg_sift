use crate::c::{sift_host_check_interrupts, sift_host_free};
use crate::f2::consts::SIFT_KEY_PLAN_EMPTY;
use crate::f2::consts::{SIFT_CMAP_DIRECT, SIFT_DICT_KIND_STR};
use crate::f2::storage::abi::base::{CColValue, CPartDesc};
use crate::f2::storage::abi::consts::SIFT_CHINT_AUTO;
use crate::f2::storage::abi::granule::{CGranuleView, CZone};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftF2Rel};
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::build::metadata_hooks::{sift_f2d_pdel_idx_has, sift_f2d_pdel_idx_may_hit};
use crate::f2::storage::granule::core::sift_rs_granule_open_part;
use crate::f2::storage::granule::part::read_exports::{
    sift_r3_lazy_granule_load, sift_r3_lazy_granule_open_desc, sift_r3_part_dict_load,
    sift_r3_part_read_gdesc,
};
use crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids;
use crate::f2::storage::granule::part::{CLazyGranule, SEC_ZONES, part_ngranules};
use crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_free;
use crate::f2::storage::l0::gbuf::CPinPtr;
use crate::f2::storage::l0::gbuf::gbuf::sift_f2_pin_tidx;
use crate::f2::storage::l0::gbuf::pin_cache::{sift_f2_pin_open, sift_f2_pin_release};
use crate::f2::storage::l0::uniq::{
    CF2KeySet, SIZEOF_PART_TAIL_VIEW, SIZEOF_PARTITION_ENTRY, plan_manifest_ver, plan_npartitions,
    plan_partitions, plan_partlists, plan_tails, tv_l0_head,
};
use crate::f2::storage::part::base::part_ncols;
use crate::f2::storage::part::base::read::{sift_part_section, sift_r3_part_read_section_bytes};
use crate::f2::storage::part::marks::sift_f2_key_plan;
use crate::f2::storage::part::prune::{sift_f2_key_set, sift_f2_part_overlaps};
use crate::f2::storage::root::stor::gbuf::{
    CGbufPinSlot, pin_slot_attach, pin_slot_detach, sift_f2_pin_disown, sift_f2_pin_hold,
    sift_f2_pin_unhold,
};
use crate::f2::storage::root::stor::hooks::sift_f2d_rel_locator;
use crate::f2::storage::root::stor::{
    SiftF2StorReq, st_fast, st_op, st_op_res, stor_mcxt_alloc_zero, stor_mcxt_create,
    stor_mcxt_reg_cb, stor_store_info,
};
use crate::f2::storage::store::store_open_impl;
use crate::host::sift_gpu_dead_count;
use crate::host::{CR3AdmittedPart, CR3GpuQueryView, CSiftGpuDictView};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SCMP_EQ, SCMP_GT, SCMP_LE, SCMP_LT, SIFT_CELL_STR};
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE,
    SIFT_COL_CMP_LT,
};
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::f2::gpu_plan::CSiftGpuQueryFull;
#[inline]
fn sift_gpu_dict_leaf_ok(kind: c_int, hint: u8) -> bool {
    kind == SIFT_CELL_STR as i32 && hint == SIFT_CHINT_AUTO
}
use crate::abi::consts::SIFT_CD_ATT_TID_REMAP;
use crate::f2::storage::abi::consts::VISIBILITYMAP_ALL_VISIBLE;
const VISIBILITY_MAP_BYTES: usize = BLCKSZ - 24;
const VM_BLOCKS_PER_BYTE: u32 = 4;
const VM_BLOCKS_PER_PAGE: u32 = (VISIBILITY_MAP_BYTES as u32) * VM_BLOCKS_PER_BYTE;
const VM_WORD_BLOCKS: u32 = 32;
const VM_VISIBLE_BITS: u64 = 0x5555_5555_5555_5555;
#[repr(C)]
struct KeyPrune {
    f: CSiftF2Rel,
    ks: CF2KeySet,
    plan: [u8; 1368],
}
#[repr(C)]
struct HeapVm {
    heap: *mut HostRel,
    vmbuf: c_int,
    mvcc: bool,
    guard: [u8; 104],
}
#[repr(C)]
struct PlanWalk {
    q: *const CSiftGpuQueryFull,
    store: *mut sift_pg_table::types::CSiftF2Store,
    view: *const c_void,
    vm: HeapVm,
    has_vm: bool,
    att_bloom: u64,
    cur_pdel: *mut c_void,
}
use crate::f2::storage::abi::base::CColPred;
#[inline]
fn col_op_of(cmp: c_int) -> c_int {
    if cmp == SCMP_EQ {
        SIFT_COL_CMP_EQ as i32
    } else if cmp == SCMP_LT {
        SIFT_COL_CMP_LT as i32
    } else if cmp == SCMP_LE {
        SIFT_COL_CMP_LE as i32
    } else if cmp == SCMP_GT {
        SIFT_COL_CMP_GT as i32
    } else {
        SIFT_COL_CMP_GE as i32
    }
}
pub unsafe fn sift_r3_gpu_init_stringinfo(si: *mut c_void) {
    unsafe {
        let mut r = SiftF2StorReq::default().with_i32s([8]);
        r.p[1] = si;
        let mut eb = SiftErrBuf::default();
        if st_op(2, &mut r, &mut eb) != SiftStatus::Ok {
            ptr::write_bytes(si.cast::<u8>(), 0, 24);
        }
    }
}
pub unsafe fn sift_r3_gpu_query_view(q_raw: *const c_void, out: *mut CR3GpuQueryView) {
    let q = unsafe { &*q_raw.cast::<CSiftGpuQueryFull>() };
    let rel = q.rel;
    let Ok(store) = store_open_impl(rel) else {
        unsafe { ptr::write_bytes(out, 0, 1) };
        return;
    };
    let s0 = unsafe { stor_store_info(store, 0) };
    let kinds = s0.p[3].cast::<i32>();
    let hints = s0.p[4].cast::<u8>();
    let o = unsafe { &mut *out };
    unsafe { ptr::write_bytes(o, 0, 1) };
    o.rel = rel;
    o.heap = q.heap;
    o.store = store.cast();
    o.snap = q.snap;
    unsafe { sift_f2d_rel_locator(rel, &raw mut o.loc) };
    o.ncols = q.ncols;
    for c in 0..o.ncols as usize {
        let l = q.leaf[c];
        o.leaf[c] = l;
        o.kinds[c] = unsafe { *kinds.add(l as usize) };
        o.hints[c] = unsafe { *hints.add(l as usize) };
    }
    o.nin = q.nin;
    o.in_arr = q.r#in;
    o.nzone = q.nzone;
    let nz = (o.nzone as usize).min(o.zone.len());
    o.zone[..nz].copy_from_slice(&q.zone[..nz]);
    o.ops = crate::f2::storage::root::stor::stor_sift_globals().p[1];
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
        let res = (|| -> Result<(), SiftError> {
            let pcx = stor_mcxt_create(mcxt, c"sift gpu plan".as_ptr(), 0)?;
            let lcx = stor_mcxt_create(pcx, c"sift gpu chunks".as_ptr(), 0)?;
            let cb_fn = crate::host::sift_rs_gpu_f2_drop_priv as *mut c_void;
            stor_mcxt_reg_cb(mcxt, cb_fn, priv_ptr, ptr::null_mut())?;
            *plan_cx_out = pcx;
            *load_cx_out = lcx;
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_gpu_release_pin(slot_ptr: *mut c_void) {
    unsafe {
        if slot_ptr.is_null() {
            return;
        }
        let slot = slot_ptr.cast::<CGbufPinSlot>();
        let pin = (*slot).pin;
        if !pin.is_null() {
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
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(plan_cx);
        let res = (|| -> Result<(), SiftError> {
            let q = &*q_raw.cast::<CSiftGpuQueryFull>();
            let rel = q.rel;
            let store = store_open_impl(rel)?;
            let s0 = stor_store_info(store, 0);
            let kp = stor_mcxt_alloc_zero(plan_cx, size_of::<KeyPrune>())?.cast::<KeyPrune>();
            let mut fr = SiftF2StorReq::default()
                .with_i32s([7])
                .ptrs((store, ptr::addr_of_mut!((*kp).f)));
            st_op_res(6, &mut fr)?;
            let nz = q.nzone as usize;
            let nin = q.nin as usize;
            let mut preds: Vec<CColPred> = Vec::with_capacity(nz + nin + 1);
            let mut zvals: Vec<CColValue> = vec![FromZeros::new_zeroed(); nz + 1];
            let mut in_vecs: Vec<Vec<CColValue>> = Vec::new();
            for (i, zi) in q.zone[..nz].iter().enumerate() {
                zvals[i].v_bits = zi.val as u64;
                preds.push(CColPred {
                    col: q.leaf[zi.col as usize],
                    op: col_op_of(zi.op),
                    nvals: 1,
                    _pad0: 0,
                    vals: &zvals[i],
                    collid: 0,
                    exc_pass: false,
                    _pad1: [0; 3],
                });
            }
            for &ii in sift_pg_base::guard::opt_slice(q.r#in, nin) {
                if ii.negate {
                    continue;
                }
                let mut iv = vec![<CColValue as FromZeros>::new_zeroed(); ii.n as usize];
                let values = sift_pg_base::guard::opt_slice(ii.vals, iv.len());
                for (dst, &value) in iv.iter_mut().zip(values) {
                    dst.v_bits = value as u64;
                }
                let ptr_v = iv.as_ptr();
                in_vecs.push(iv);
                preds.push(CColPred {
                    col: q.leaf[ii.col as usize],
                    op: SIFT_COL_CMP_IN as i32,
                    nvals: ii.n as i32,
                    _pad0: 0,
                    vals: ptr_v,
                    collid: 0,
                    exc_pass: false,
                    _pad1: [0; 3],
                });
            }
            let schema = &*s0.p[2].cast::<CSiftColSchema>();
            let poss = sift_f2_key_set(
                rel,
                ptr::addr_of!((*kp).f).cast(),
                preds.as_ptr(),
                preds.len() as i32,
                ptr::addr_of_mut!((*kp).ks),
            );
            sift_f2_key_plan(
                ptr::addr_of!((*kp).f).cast(),
                schema.cols.cast(),
                preds.as_ptr(),
                preds.len() as i32,
                ptr::addr_of_mut!((*kp).ks),
                (*kp).plan.as_mut_ptr().cast(),
            );
            let kp_ref = &*kp;
            let plan_state = i32::from_ne_bytes(kp_ref.plan[0..4].try_into().unwrap_or([0; 4]));
            let n_in_vals = kp_ref.ks.n_in_vals as i32;
            *possible_out = poss && plan_state != SIFT_KEY_PLAN_EMPTY;
            *has_in_vals_out = n_in_vals > 0;
            *nkey_out = (*kp).f.nkey;
            *kp_out = kp.cast();
            drop(in_vecs);
            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_gpu_needs_heap_vet(
    q_raw: *const c_void,
    vet_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *vet_out = false;
        let res = (|| -> Result<(), SiftError> {
            let q = &*q_raw.cast::<CSiftGpuQueryFull>();
            let rel = q.rel;
            let store = store_open_impl(rel)?;
            let s0 = stor_store_info(store, 0);
            if s0.i32s[7] != 0 {
                let mut meta = [0u8; 384];
                let mut mr = SiftF2StorReq::default()
                    .with_i32s([6])
                    .ptrs((rel, meta.as_mut_ptr()));
                st_op_res(6, &mut mr)?;
                let mut vr =
                    SiftF2StorReq::default()
                        .with_i32s([5])
                        .ptrs((rel, store, meta.as_mut_ptr()));
                st_op_res(3, &mut vr)?;
                *vet_out = vr.u64s[0] != 0;
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
fn heap_vm_clean(vm: &mut HeapVm, first: u32, last: u32) -> Result<bool, SiftError> {
    unsafe {
        let mut b = first;
        while b <= last {
            let page_end = (u64::from(last)).min(
                (u64::from(b) / u64::from(VM_BLOCKS_PER_PAGE) + 1) * u64::from(VM_BLOCKS_PER_PAGE)
                    - 1,
            ) as u32;
            if (b & 0xFFFF) == 0 {
                let mut eb = SiftErrBuf::default();
                if sift_host_check_interrupts(&mut eb) != SiftStatus::Ok {
                    return Err(crate::f2::storage::common::err_from_buf(
                        SiftStatus::ErrCanceled,
                        &eb,
                    ));
                }
            }
            let mut vr = SiftF2StorReq::default()
                .with_i32s([2, vm.vmbuf])
                .with_u32s([b])
                .p(0, vm.heap);
            st_op_res(6, &mut vr)?;
            vm.vmbuf = vr.i32s[1];
            if (vr.u32s[1] & VISIBILITYMAP_ALL_VISIBLE as u32) == 0 || vr.p[1].is_null() {
                return Ok(false);
            }
            let map = vr.p[1].cast::<u8>();
            while b <= page_end {
                let at = b % VM_BLOCKS_PER_PAGE;
                if at % VM_WORD_BLOCKS == 0 && b + VM_WORD_BLOCKS - 1 <= page_end {
                    let w = u64::from_ne_bytes(
                        *(map
                            .add((at / VM_BLOCKS_PER_BYTE) as usize)
                            .cast::<[u8; 8]>()),
                    );
                    if (w & VM_VISIBLE_BITS) != VM_VISIBLE_BITS {
                        return Ok(false);
                    }
                    b += VM_WORD_BLOCKS - 1;
                } else {
                    let byte = *map.add((at / VM_BLOCKS_PER_BYTE) as usize);
                    if ((u32::from(byte) >> (2 * (at % VM_BLOCKS_PER_BYTE)))
                        & VISIBILITYMAP_ALL_VISIBLE as u32)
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
}
#[derive(Debug)]
pub struct SiftR3GpuPlanBeginWalkArgs {
    pub q_raw: *const c_void,
    pub mcxt: *mut HostMemCtx,
    pub plan_cx: *mut HostMemCtx,
    pub vet: bool,
    pub walk_out: *mut *mut c_void,
    pub manifest_out: *mut u64,
    pub npartitions_out: *mut c_int,
    pub xmin_out: *mut u64,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_gpu_plan_begin_walk(
    SiftR3GpuPlanBeginWalkArgs {
        q_raw,
        mcxt,
        plan_cx,
        vet,
        walk_out,
        manifest_out,
        npartitions_out,
        xmin_out,
        err,
    }: SiftR3GpuPlanBeginWalkArgs,
) -> SiftStatus {
    unsafe {
        *walk_out = ptr::null_mut();
        *manifest_out = 0;
        *npartitions_out = 0;
        *xmin_out = 0;
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(plan_cx);
        let res = (|| -> Result<(), SiftError> {
            let q = &*q_raw.cast::<CSiftGpuQueryFull>();
            let rel = q.rel;
            let snap = q.snap;
            let w = stor_mcxt_alloc_zero(plan_cx, size_of::<PlanWalk>())?.cast::<PlanWalk>();
            let store = store_open_impl(rel)?;
            let mut pr = SiftF2StorReq::default().with_i32s([8, 0]).ptrs((rel, mcxt));
            st_op_res(6, &mut pr)?;
            let mut view = pr.p[2];
            if plan_tails(view).is_null() {
                let mut hr = SiftF2StorReq::default()
                    .with_i32s([8, 1])
                    .ptrs((rel, plan_cx));
                st_op_res(6, &mut hr)?;
                view = hr.p[2];
            }
            let ver = plan_manifest_ver(view);
            let mut si = SiftF2StorReq::default().with_i32s([4]).p(0, snap);
            st_fast(1, &mut si);
            (*w).q = q;
            (*w).store = store;
            (*w).view = view;
            (*w).has_vm = vet;
            (*w).vm.vmbuf = INVALID_BUFFER;
            if vet {
                (*w).vm.heap = q.heap;
                (*w).vm.mvcc = si.i32s[2] != 0;
                let mut vr = SiftF2StorReq::default()
                    .with_i32s([5, 0])
                    .ptrs((rel, (*w).vm.guard.as_mut_ptr()))
                    .with_u64s([ver]);
                st_op_res(6, &mut vr)?;
            }
            let mut bloom = 0u64;
            for &leaf in &q.leaf[..q.ncols as usize] {
                let att =
                    crate::f2::storage::root::stor::compact_prune::sift_f2d_store_delta_attnum(
                        store, leaf,
                    );
                let mut br = SiftF2StorReq::default().with_i32s([8, 10, i32::from(att)]);
                st_fast(2, &mut br);
                bloom |= br.u64s[0];
            }
            (*w).att_bloom = bloom;
            *walk_out = w.cast();
            *manifest_out = ver;
            *npartitions_out = plan_npartitions(view);
            *xmin_out = si.u64s[0];
            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        unit_to_status(res, err)
    }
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
        let w = &mut *walk_p.cast::<PlanWalk>();
        let idx = part_idx as usize;
        let e = plan_partitions(w.view).add(idx * SIZEOF_PARTITION_ENTRY);
        let tv = plan_tails(w.view).add(idx * SIZEOF_PART_TAIL_VIEW);
        let part_id = *e.cast::<u64>();
        let pd_head = u32::from_ne_bytes(*(tv.add(48).cast::<[u8; 4]>()));
        let q = &*w.q;
        let mut pr = SiftF2StorReq::default()
            .with_i32s([3, i32::from(!q.heap.is_null())])
            .ptrs((q.rel, q.snap))
            .with_u64s([part_id])
            .with_u32s([pd_head]);
        let st = st_op(6, &mut pr, err);
        if st == SiftStatus::Ok {
            w.cur_pdel = pr.p[2];
            let has_cd = *tv.add(217).cast::<bool>();
            *nparts_out = (*plan_partlists(w.view).add(idx)).nparts;
            *has_l0_out = tv_l0_head(tv) != INVALID_BLOCK_NUMBER;
            *has_cd_out = has_cd;
        }
        st
    }
}
pub unsafe fn sift_r3_gpu_plan_part_end(walk_p: *mut c_void) {
    unsafe {
        let w = &mut *walk_p.cast::<PlanWalk>();
        if !w.cur_pdel.is_null() {
            sift_pdel_idx_free(w.cur_pdel.cast());
            w.cur_pdel = ptr::null_mut();
        }
    }
}
#[derive(Debug)]
pub struct SiftR3GpuPlanDescAtArgs {
    pub walk_p: *mut c_void,
    pub part_idx: c_int,
    pub j: c_int,
    pub kp_p: *const c_void,
    pub has_in_vals: bool,
    pub has_cd: bool,
    pub desc_out: *mut *const CPartDesc,
    pub skip_out: *mut bool,
    pub _err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_gpu_plan_desc_at(
    SiftR3GpuPlanDescAtArgs {
        walk_p,
        part_idx,
        j,
        kp_p,
        has_in_vals,
        has_cd,
        desc_out,
        skip_out,
        _err,
    }: SiftR3GpuPlanDescAtArgs,
) -> SiftStatus {
    unsafe {
        let (w, kp) = (&*walk_p.cast::<PlanWalk>(), &*kp_p.cast::<KeyPrune>());
        let d = (*plan_partlists(w.view).add(part_idx as usize))
            .parts
            .add(j as usize);
        let nrows = *d.byte_add(56).cast::<u64>();
        let skip = nrows == 0
            || (has_in_vals && !has_cd && !sift_f2_part_overlaps(d.cast(), (&raw const kp.ks)));
        *desc_out = d.cast();
        *skip_out = skip;
        SiftStatus::Ok
    }
}
#[derive(Debug)]
pub struct SiftR3GpuAdmitPartPgArgs {
    pub walk_p: *mut c_void,
    pub part_idx: c_int,
    pub d: *const CPartDesc,
    pub _cls: c_int,
    pub _xmin_val: u64,
    pub plan_cx: *mut HostMemCtx,
    pub out: *mut CR3AdmittedPart,
    pub why_out: *mut *const c_char,
    pub ok_out: *mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_gpu_admit_part_pg(
    SiftR3GpuAdmitPartPgArgs {
        walk_p,
        part_idx,
        d,
        _cls,
        _xmin_val,
        plan_cx,
        out,
        why_out,
        ok_out,
        err,
    }: SiftR3GpuAdmitPartPgArgs,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        *why_out = ptr::null();
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(plan_cx);
        let res = (|| -> Result<(), SiftError> {
            let w = &mut *walk_p.cast::<PlanWalk>();
            let q = &*w.q;
            let (rel, idx) = (q.rel, part_idx as usize);
            let e = plan_partitions(w.view).add(idx * SIZEOF_PARTITION_ENTRY);
            let tv = plan_tails(w.view).add(idx * SIZEOF_PART_TAIL_VIEW);
            let part_id = *e.cast::<u64>();
            if w.has_vm {
                let tid_min = *d.byte_add(176).cast::<u64>();
                let tid_max = *d.byte_add(184).cast::<u64>();
                let mut clean = false;
                if w.vm.mvcc && tid_max != 0 {
                    let mut pr = SiftF2StorReq::default().with_i32s([5, 1]).ptrs((
                        rel,
                        w.vm.guard.as_mut_ptr(),
                        e.cast_mut(),
                        d.cast_mut(),
                    ));
                    st_op_res(6, &mut pr)?;
                    if heap_vm_clean(&mut w.vm, (tid_min >> 16) as u32, (tid_max >> 16) as u32)? {
                        let mut cr = SiftF2StorReq::default().with_i32s([5, 2]);
                        cr.p[1] = w.vm.guard.as_mut_ptr().cast();
                        st_op_res(6, &mut cr)?;
                        clean = cr.i32s[2] != 0;
                    }
                }
                if !clean {
                    *why_out = c"the heap blocks of the part are not all visible".as_ptr();
                    return Ok(());
                }
            }
            let pin = sift_f2_pin_hold(sift_f2_pin_open(rel, w.store, d, part_id as u32));
            let pp = CPinPtr(pin.cast());
            let part = pp.part();
            let ng = part_ngranules(part.cast());
            let has_cd = *tv.add(217).cast::<bool>();
            let mut ok = true;
            if has_cd {
                let mut bloom = w.att_bloom;
                if (!w.cur_pdel.is_null() || w.has_vm) && !q.heap.is_null() {
                    let mut br = SiftF2StorReq::default().with_i32s([
                        8,
                        10,
                        i32::from(SIFT_CD_ATT_TID_REMAP),
                    ]);
                    st_fast(2, &mut br);
                    bloom |= br.u64s[0];
                }
                let mut cr = SiftF2StorReq::default()
                    .with_i32s([4])
                    .ptrs((rel, e.cast_mut(), tv.cast_mut(), q.snap))
                    .with_u64s([pp.part_gen(), plan_manifest_ver(w.view), bloom])
                    .with_u32s([ng]);
                st_op_res(6, &mut cr)?;
                if cr.i32s[1] != 0 {
                    *why_out = c"the part has column deltas on a column the query reads".as_ptr();
                    ok = false;
                }
            }
            let s0 = stor_store_info(w.store, 0);
            let kinds = s0.p[3].cast::<i32>();
            let hints = s0.p[4].cast::<u8>();
            let (map, o) = (*pin.byte_add(512).cast::<*const u8>(), &mut *out);
            let ncols = q.ncols as usize;
            for c in 0..ncols {
                if !ok {
                    break;
                }
                let l = q.leaf[c];
                let text = sift_gpu_dict_leaf_ok(*kinds.add(l as usize), *hints.add(l as usize));
                o.phys[c] = l as u32;
                if !map.is_null() {
                    let (cur_nc, phys_arr, mode_arr) = (
                        *map.cast::<c_int>(),
                        *map.add(16).cast::<*const i16>(),
                        *map.add(24).cast::<*const u8>(),
                    );
                    if l >= cur_nc
                        || *mode_arr.add(l as usize) != SIFT_CMAP_DIRECT
                        || *phys_arr.add(l as usize) < 0
                    {
                        *why_out =
                            c"the part was written before a column was added or changed".as_ptr();
                        ok = false;
                        break;
                    }
                    o.phys[c] = (*phys_arr.add(l as usize)) as u32;
                }
                if text {
                    let pd = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                        sift_r3_part_dict_load(
                            rel,
                            part.cast(),
                            o.phys[c] as i32,
                            SIFT_DICT_KIND_STR,
                            output,
                            eb,
                        )
                    })?;
                    if pd.is_null() {
                        *why_out = c"a text column of the part has no dictionary of codes".as_ptr();
                        ok = false;
                        break;
                    }
                    let pdu = pd.cast::<u8>();
                    o.dict[c] = CSiftGpuDictView {
                        n: *pdu.add(4).cast::<u32>(),
                        off: { *pdu.add(8).cast::<*const u32>() },
                        bytes: { *pdu.add(16).cast::<*const c_char>() },
                    };
                }
            }
            let zs = if ok {
                sift_part_section(part.cast(), SEC_ZONES)
            } else {
                ptr::null()
            };
            let p_ncols = part_ncols(part.cast());
            if ok
                && (zs.is_null()
                    || (*zs).len
                        != u64::from(p_ncols) * u64::from(ng) * (size_of::<CZone>() as u64))
            {
                *why_out = c"the part keeps no zones".as_ptr();
                ok = false;
            }
            if ok {
                for c in 0..ncols {
                    let zbytes = (ng as usize) * size_of::<CZone>();
                    let zbuf = stor_mcxt_alloc_zero(plan_cx, zbytes.max(1))?.cast::<CZone>();
                    o.zone[c] = zbuf;
                    host_result!(sift_r3_part_read_section_bytes(
                        rel,
                        part.cast(),
                        zs,
                        u64::from(o.phys[c]) * (zbytes as u64),
                        zbytes as u64,
                        zbuf.cast()
                    ))?;
                }
                if !w.cur_pdel.is_null() {
                    let masks = stor_mcxt_alloc_zero(
                        plan_cx,
                        (ng.max(1) as usize) * size_of::<*mut u64>(),
                    )?
                    .cast::<*mut u64>();
                    let tidx = sift_f2_pin_tidx(rel, pin);
                    let gdir = pp.gdir();
                    for g in 0..ng {
                        if !sift_f2d_pdel_idx_may_hit(w.cur_pdel, tidx.byte_add((g as usize) * 24))
                        {
                            continue;
                        }
                        let tids = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                            sift_r3_part_read_tids(rel, part.cast(), gdir, g, output, eb)
                        })?;
                        let mask =
                            stor_mcxt_alloc_zero(plan_cx, SIFT_DV_MASK_WORDS * 8)?.cast::<u64>();
                        let nrows = usize::from((*gdir.add(g as usize)).nrows);
                        for r in 0..nrows {
                            if sift_f2d_pdel_idx_has(w.cur_pdel, *tids.add(r)) {
                                *mask.add(r >> 6) |= 1u64 << (r & 63);
                            }
                        }
                        if sift_gpu_dead_count(mask) > 0 {
                            *masks.add(g as usize) = mask;
                        } else {
                            sift_host_free(mask);
                        }
                        sift_host_free(tids);
                    }
                    o.pend = masks;
                }
                let pslot = stor_mcxt_alloc_zero(plan_cx, size_of::<CGbufPinSlot>())?
                    .cast::<CGbufPinSlot>();
                pin_slot_attach(pin.cast(), pslot, ptr::null_mut());
                *pin.byte_add(112).cast::<i32>() += 1;
                sift_f2_pin_disown(pin);
                o.pin = pin;
                o.pin_slot = pslot.cast();
                o.part = part;
                o.gdir = pp.gdir();
                o.part_id = part_id as u32;
                o.part_gen = (*d).part_gen;
                o.ng = ng;
                o.part_ncols = p_ncols;
                o.has_col_map = !map.is_null();
                *ok_out = true;
            } else {
                sift_f2_pin_unhold(pin);
            }
            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_gpu_plan_walk_end(walk_p: *mut c_void) {
    unsafe {
        let w = &mut *walk_p.cast::<PlanWalk>();
        if !w.cur_pdel.is_null() {
            sift_pdel_idx_free(w.cur_pdel.cast());
            w.cur_pdel = ptr::null_mut();
        }
        if w.vm.vmbuf != INVALID_BUFFER {
            let mut r = SiftF2StorReq::default().with_i32s([8, 6, w.vm.vmbuf]);
            st_fast(2, &mut r);
            w.vm.vmbuf = INVALID_BUFFER;
        }
    }
}
pub unsafe fn sift_r3_gpu_part_spans(
    q_raw: *const c_void,
    part: *const sift_pg_col::host::types::CSiftPart,
    kp_p: *const c_void,
    plan_cx: *mut HostMemCtx,
    spans_out: *mut *mut [u32; 2],
    nspans_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *spans_out = ptr::null_mut();
        *nspans_out = 0;
        let res = (|| -> Result<(), SiftError> {
            let q = &*q_raw.cast::<CSiftGpuQueryFull>();
            let rel = q.rel;
            let kp = &*kp_p.cast::<KeyPrune>();
            let mut sp = [0u8; 136];
            let n = crate::f2::storage::part::prune::sift_f2_granule_spans(
                rel,
                part,
                (&raw const kp.f).cast(),
                (&raw const kp.ks),
                kp.plan.as_ptr().cast(),
                sp.as_mut_ptr().cast(),
                plan_cx,
            );
            *nspans_out = n;
            if n > 0 {
                let bytes = (n as usize) * size_of::<[u32; 2]>();
                let arr = stor_mcxt_alloc_zero(plan_cx, bytes)?;
                ptr::copy_nonoverlapping(sp.as_ptr(), arr.cast::<u8>(), bytes);
                *spans_out = arr.cast();
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
#[derive(Debug)]
pub struct SiftR3GpuLoadGranuleViewArgs {
    pub rel: *mut HostRel,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub gl: u32,
    pub expected_nrows: u32,
    pub chunks: *const c_int,
    pub nchunks: c_int,
    pub _load_cx: *mut HostMemCtx,
    pub view_out: *mut CGranuleView,
    pub nrows_ok_out: *mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_gpu_load_granule_view(
    SiftR3GpuLoadGranuleViewArgs {
        rel,
        part,
        gl,
        expected_nrows,
        chunks,
        nchunks,
        _load_cx,
        view_out,
        nrows_ok_out,
        err,
    }: SiftR3GpuLoadGranuleViewArgs,
) -> SiftStatus {
    unsafe {
        *nrows_ok_out = false;
        let mut lg = <CLazyGranule as FromZeros>::new_zeroed();
        let mut gd = <crate::f2::storage::abi::base::CGranuleDesc as FromZeros>::new_zeroed();
        let st = crate::guard::run_ffi(err, || sift_r3_part_read_gdesc(rel, part, gl, &mut gd));
        sift_pg_base::try_status!(st);
        let st = crate::guard::run_ffi(err, || {
            sift_r3_lazy_granule_open_desc(rel, part, gl, &gd, &mut lg)
        });
        sift_pg_base::try_status!(st);
        if u32::from(lg.gd.nrows) == expected_nrows {
            let mut bytes = 0u64;
            let st = crate::guard::run_ffi(err, || {
                sift_r3_lazy_granule_load(rel, &mut lg, chunks, nchunks, &mut bytes)
            });
            sift_pg_base::try_status!(st);
            let st = crate::guard::run_ffi(err, || {
                sift_rs_granule_open_part(
                    rel,
                    part,
                    lg.rec,
                    lg.gd.data_len,
                    (&raw const lg.gd),
                    view_out,
                )
            });
            sift_pg_base::try_status!(st);
            *nrows_ok_out = true;
        }
        SiftStatus::Ok
    }
}
