use crate::c::{sift_host_check_interrupts, sift_host_free};
use crate::f2::consts::{SIFT_CMAP_DIRECT, SIFT_DICT_KIND_STR, SIFT_KEY_PLAN_EMPTY};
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
    ColumnProjection, PartitionTier, StorageAccess, StorageMetadata, StoreLayout,
    stor_mcxt_alloc_zero, stor_mcxt_create, stor_mcxt_reg_cb, stor_store_info,
};
use crate::f2::storage::store::store_open_impl;
use crate::host::{CR3AdmittedPart, CR3GpuQueryView, CSiftGpuDictView, sift_gpu_dead_count};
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
use sift_pg_col::f2::gpu_plan::CSiftGpuQueryFull;
#[inline]
fn sift_gpu_dict_leaf_ok(kind: c_int, hint: u8) -> bool {
    kind == SIFT_CELL_STR as c_int && hint == SIFT_CHINT_AUTO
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
    match cmp {
        SCMP_EQ => SIFT_COL_CMP_EQ as c_int,
        SCMP_LT => SIFT_COL_CMP_LT as c_int,
        SCMP_LE => SIFT_COL_CMP_LE as c_int,
        SCMP_GT => SIFT_COL_CMP_GT as c_int,
        _ => SIFT_COL_CMP_GE as c_int,
    }
}
pub unsafe fn sift_r3_gpu_init_stringinfo(si: *mut c_void) {
    unsafe {
        let mut r = StorageAccess {
            kind: 8,
            ..Default::default()
        };
        r.context = si.cast();
        let mut eb = SiftErrBuf::zero();
        if { r.open(&mut eb) } != SiftStatus::Ok {
            sift_pg_base::guard::opt_slice_mut(si.cast::<u8>(), 24).fill(0);
        }
    }
}
pub unsafe fn sift_r3_gpu_query_view(q_raw: *const c_void, out: *mut CR3GpuQueryView) {
    unsafe {
        let q = &*q_raw.cast::<CSiftGpuQueryFull>();
        let rel = q.rel;
        let Ok(store) = store_open_impl(rel) else {
            sift_pg_base::guard::opt_slice_mut(
                out.cast::<u8>(),
                core::mem::size_of::<CR3GpuQueryView>(),
            )
            .fill(0);
            return;
        };
        let s0 = stor_store_info(store.cast(), 0);
        let kinds = s0.kinds.cast::<i32>();
        let hints = s0.columns.cast::<u8>();
        let o = &mut *out;
        sift_pg_base::guard::opt_slice_mut(
            (o as *mut CR3GpuQueryView).cast::<u8>(),
            core::mem::size_of::<CR3GpuQueryView>(),
        )
        .fill(0);
        o.rel = rel;
        o.heap = q.heap;
        o.store = store.cast();
        o.snap = q.snap;
        sift_f2d_rel_locator(rel, &raw mut o.loc);
        o.ncols = q.ncols;
        for c in 0..o.ncols as usize {
            let l = q.leaf[c];
            o.leaf[c] = l;
            o.kinds[c] = *kinds.add(l as usize);
            o.hints[c] = *hints.add(l as usize);
        }
        o.nin = q.nin;
        o.in_arr = q.r#in;
        o.nzone = q.nzone;
        let nz = (o.nzone as usize).min(o.zone.len());
        o.zone[..nz].copy_from_slice(&q.zone[..nz]);
        o.ops = crate::f2::storage::root::stor::stor_sift_globals()
            .name
            .cast();
    }
}
pub unsafe fn sift_r3_gpu_plan_cx_create(
    mcxt: *mut HostMemCtx,
    priv_ptr: *mut c_void,
    plan_cx_out: *mut *mut HostMemCtx,
    load_cx_out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            *plan_cx_out = ptr::null_mut();
            *load_cx_out = ptr::null_mut();
        }
        let res = (|| -> Result<(), SiftError> {
            let pcx = stor_mcxt_create(mcxt, c"sift gpu plan".as_ptr(), 0)?;
            let lcx = stor_mcxt_create(pcx, c"sift gpu chunks".as_ptr(), 0)?;
            let cb_fn = crate::host::sift_rs_gpu_f2_drop_priv as *mut u8;
            stor_mcxt_reg_cb(mcxt, cb_fn.cast(), priv_ptr, ptr::null_mut())?;
            {
                *plan_cx_out = pcx;
                *load_cx_out = lcx;
            }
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
            {
                let _p = pin.add(112).cast::<i32>();
                _p.write_unaligned(_p.read_unaligned() - (1));
            }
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
        {
            *kp_out = ptr::null_mut();
            *possible_out = false;
            *has_in_vals_out = false;
            *nkey_out = 0;
        }
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(plan_cx);
        let res = (|| -> Result<(), SiftError> {
            let q = &*q_raw.cast::<CSiftGpuQueryFull>();
            let rel = q.rel;
            let store = store_open_impl(rel)?;
            let s0 = stor_store_info(store, 0);
            let kp = { stor_mcxt_alloc_zero(plan_cx, size_of::<KeyPrune>())? }.cast::<KeyPrune>();
            let mut fr = ColumnProjection {
                kind: 7,
                relation: store.cast(),
                index: (ptr::addr_of_mut!((*kp).f)).cast(),
                ..Default::default()
            };
            fr.buffer_result()?;
            let nz = q.nzone as usize;
            let nin = q.nin as usize;
            let mut preds: Vec<CColPred> = Vec::with_capacity(nz + nin + 1);
            let mut zvals: Vec<CColValue> =
                vec![sift_pg_base::zero::FromZeros::new_zeroed(); nz + 1];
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
                let mut iv =
                    vec![<CColValue as sift_pg_base::zero::FromZeros>::new_zeroed(); ii.n as usize];
                let values = sift_pg_base::guard::opt_slice(ii.vals, iv.len());
                for (dst, &value) in iv.iter_mut().zip(values) {
                    dst.v_bits = value as u64;
                }
                let ptr_v = iv.as_ptr();
                in_vecs.push(iv);
                preds.push(CColPred {
                    col: q.leaf[ii.col as usize],
                    op: SIFT_COL_CMP_IN as c_int,
                    nvals: ii.n as c_int,
                    _pad0: 0,
                    vals: ptr_v,
                    collid: 0,
                    exc_pass: false,
                    _pad1: [0; 3],
                });
            }
            let schema = &*s0.schema.cast::<CSiftColSchema>();
            let poss = {
                sift_f2_key_set(
                    rel.cast(),
                    ptr::addr_of!((*kp).f).cast(),
                    preds.as_ptr(),
                    preds.len() as c_int,
                    ptr::addr_of_mut!((*kp).ks),
                )
            };
            {
                sift_f2_key_plan(
                    ptr::addr_of!((*kp).f).cast(),
                    schema.cols.cast(),
                    preds.as_ptr(),
                    preds.len() as c_int,
                    ptr::addr_of_mut!((*kp).ks),
                    (*kp).plan.as_mut_ptr().cast(),
                );
            }
            let kp_ref = &*kp;
            let plan_state = i32::from_ne_bytes(kp_ref.plan[0..4].try_into().unwrap_or([0; 4]));
            let n_in_vals = kp_ref.ks.n_in_vals as c_int;
            {
                *possible_out = poss && plan_state != SIFT_KEY_PLAN_EMPTY;
                *has_in_vals_out = n_in_vals > 0;
                *nkey_out = (*kp).f.nkey;
                *kp_out = kp.cast();
            }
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
            if s0.status != 0 {
                let mut meta = [0u8; 384];
                let mut mr = ColumnProjection {
                    index: (meta.as_mut_ptr()).cast(),
                    ..ColumnProjection::new(6, 0, rel.cast())
                };
                mr.buffer_result()?;
                let mut vr = PartitionTier {
                    partition: store.cast(),
                    data: (meta.as_mut_ptr()).cast(),
                    ..PartitionTier::new(5, 0, rel.cast())
                };
                vr.partition_result()?;
                *vet_out = vr.value != 0;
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
                if { sift_host_check_interrupts(&mut eb) } != SiftStatus::Ok {
                    return Err(crate::f2::storage::common::err_from_buf(
                        SiftStatus::ErrCanceled,
                        &eb,
                    ));
                }
            }
            let mut vr = ColumnProjection {
                oid: b,
                ..ColumnProjection::new(2, vm.vmbuf, vm.heap.cast())
            };
            vr.buffer_result()?;
            vm.vmbuf = vr.mode;
            if (vr.block & VISIBILITYMAP_ALL_VISIBLE as u32) == 0 || vr.index.is_null() {
                return Ok(false);
            }
            let map = vr.index.cast::<u8>();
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
        {
            *walk_out = ptr::null_mut();
            *manifest_out = 0;
            *npartitions_out = 0;
            *xmin_out = 0;
        }
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(plan_cx);
        let res = (|| -> Result<(), SiftError> {
            let q = &*q_raw.cast::<CSiftGpuQueryFull>();
            let rel = q.rel;
            let snap = q.snap;
            let w = { stor_mcxt_alloc_zero(plan_cx, size_of::<PlanWalk>())? }.cast::<PlanWalk>();
            let store = store_open_impl(rel)?;
            let mut pr = ColumnProjection {
                index: mcxt.cast(),
                ..ColumnProjection::new(8, 0, rel.cast())
            };
            pr.buffer_result()?;
            let mut view = pr.predicate;
            if plan_tails(view).is_null() {
                let mut hr = ColumnProjection {
                    index: plan_cx.cast(),
                    ..ColumnProjection::new(8, 1, rel.cast())
                };
                hr.buffer_result()?;
                view = hr.predicate;
            }
            let ver = plan_manifest_ver(view);
            let mut si = StorageMetadata::new(4, 0, snap.cast());
            si.inspect();
            {
                (*w).q = q;
                (*w).store = store;
                (*w).view = view;
                (*w).has_vm = vet;
                (*w).vm.vmbuf = INVALID_BUFFER;
            }
            if vet {
                {
                    (*w).vm.heap = q.heap;
                    (*w).vm.mvcc = si.result_code != 0;
                }
                let mut vr = ColumnProjection {
                    kind: 5,
                    relation: rel.cast(),
                    index: ((*w).vm.guard.as_mut_ptr()).cast(),
                    value: ver,
                    ..Default::default()
                };
                vr.buffer_result()?;
            }
            let mut bloom = 0u64;
            for &leaf in &q.leaf[..q.ncols as usize] {
                let att = {
                    crate::f2::storage::root::stor::compact_prune::sift_f2d_store_delta_attnum(
                        store, leaf,
                    )
                };
                let mut br = StoreLayout {
                    kind: 8,
                    mode: 10,
                    result_code: i32::from(att),
                    ..Default::default()
                };
                br.inspect();
                bloom |= br.value;
            }
            {
                (*w).att_bloom = bloom;
                *walk_out = w.cast();
                *manifest_out = ver;
                *npartitions_out = plan_npartitions(view);
                *xmin_out = si.value;
            }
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
        {
            *nparts_out = 0;
            *has_l0_out = false;
            *has_cd_out = false;
        }
        let w = &mut *walk_p.cast::<PlanWalk>();
        let idx = part_idx as usize;
        let e = plan_partitions(w.view).add(idx * SIZEOF_PARTITION_ENTRY);
        let tv = plan_tails(w.view).add(idx * SIZEOF_PART_TAIL_VIEW);
        let part_id = e.cast::<u64>().read_unaligned();
        let pd_head = u32::from_ne_bytes(*(tv.add(48).cast::<[u8; 4]>()));
        let q = &*w.q;
        let mut pr = ColumnProjection {
            kind: 3,
            mode: i32::from(!q.heap.is_null()),
            relation: q.rel.cast(),
            index: q.snap.cast(),
            value: part_id,
            oid: pd_head,
            ..Default::default()
        };
        let st = pr.buffer(err);
        if st == SiftStatus::Ok {
            w.cur_pdel = pr.predicate;
            let has_cd = *tv.add(217).cast::<bool>();
            {
                *nparts_out = (*plan_partlists(w.view).add(idx)).nparts;
                *has_l0_out = tv_l0_head(tv) != INVALID_BLOCK_NUMBER;
                *has_cd_out = has_cd;
            }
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
        let d = {
            (*plan_partlists(w.view).add(part_idx as usize))
                .parts
                .add(j as usize)
        };
        let nrows = (*d).nrows;
        let skip = nrows == 0
            || (has_in_vals && !has_cd && !{ sift_f2_part_overlaps(d.cast(), (&raw const kp.ks)) });
        {
            *desc_out = d.cast();
            *skip_out = skip;
        }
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
        {
            *ok_out = false;
            *why_out = ptr::null();
        }
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(plan_cx);
        let res = (|| -> Result<(), SiftError> {
            let w = &mut *walk_p.cast::<PlanWalk>();
            let q = &*w.q;
            let rel = q.rel;
            let idx = part_idx as usize;
            let e = plan_partitions(w.view).add(idx * SIZEOF_PARTITION_ENTRY);
            let tv = plan_tails(w.view).add(idx * SIZEOF_PART_TAIL_VIEW);
            let part_id = e.cast::<u64>().read_unaligned();
            if w.has_vm {
                let sd = &*d.cast::<crate::f2::storage::abi::structs::CSiftPartDesc>();
                let tid_min = sd.tid_min;
                let tid_max = sd.tid_max;
                let mut clean = false;
                if w.vm.mvcc && tid_max != 0 {
                    let mut pr = ColumnProjection {
                        index: (w.vm.guard.as_mut_ptr()).cast(),
                        predicate: e.cast_mut().cast(),
                        context: d.cast_mut().cast(),
                        ..ColumnProjection::new(5, 1, rel.cast())
                    };
                    pr.buffer_result()?;
                    if heap_vm_clean(&mut w.vm, (tid_min >> 16) as u32, (tid_max >> 16) as u32)? {
                        let mut cr = ColumnProjection {
                            kind: 5,
                            mode: 2,
                            ..Default::default()
                        };
                        cr.index = w.vm.guard.as_mut_ptr().cast();
                        cr.buffer_result()?;
                        clean = cr.result_code != 0;
                    }
                }
                if !clean {
                    *why_out = c"the heap blocks of the part are not all visible".as_ptr();
                    return Ok(());
                }
            }
            let pin = sift_f2_pin_hold((sift_f2_pin_open(rel, w.store, d, part_id as u32)).cast());
            let pp = CPinPtr(pin.cast());
            let part = pp.part();
            let ng = part_ngranules(part.cast());
            let has_cd = *tv.add(217).cast::<bool>();
            let mut ok = true;
            if has_cd {
                let mut bloom = w.att_bloom;
                if (!w.cur_pdel.is_null() || w.has_vm) && !q.heap.is_null() {
                    let mut br = StoreLayout {
                        kind: 8,
                        mode: 10,
                        result_code: i32::from(SIFT_CD_ATT_TID_REMAP),
                        ..Default::default()
                    };
                    br.inspect();
                    bloom |= br.value;
                }
                let mut cr = ColumnProjection {
                    kind: 4,
                    relation: rel.cast(),
                    index: e.cast_mut().cast(),
                    predicate: tv.cast_mut().cast(),
                    context: q.snap.cast(),
                    value: pp.part_gen(),
                    size: plan_manifest_ver(w.view),
                    offset: bloom,
                    oid: ng,
                    ..Default::default()
                };
                cr.buffer_result()?;
                if cr.mode != 0 {
                    *why_out = c"the part has column deltas on a column the query reads".as_ptr();
                    ok = false;
                }
            }
            let s0 = stor_store_info(w.store, 0);
            let kinds = s0.kinds.cast::<i32>();
            let hints = s0.columns.cast::<u8>();
            let (map, o) = (
                (*pin.cast::<sift_pg_col::host::types::CSiftF2PartPin>())
                    .col_map
                    .cast::<u8>()
                    .cast_const(),
                &mut *out,
            );
            let ncols = q.ncols as usize;
            for c in 0..ncols {
                if !ok {
                    break;
                }
                let l = q.leaf[c];
                let text = sift_gpu_dict_leaf_ok(*kinds.add(l as usize), *hints.add(l as usize));
                o.phys[c] = l as u32;
                if !map.is_null() {
                    let (cur_nc, phys_arr, mode_arr) = {
                        (
                            *map.cast::<c_int>(),
                            *map.add(16).cast::<*const i16>(),
                            *map.add(24).cast::<*const u8>(),
                        )
                    };
                    if l >= cur_nc || { *mode_arr.add(l as usize) } != SIFT_CMAP_DIRECT || {
                        *phys_arr.add(l as usize)
                    } < 0
                    {
                        *why_out =
                            c"the part was written before a column was added or changed".as_ptr();
                        ok = false;
                        break;
                    }
                    o.phys[c] = { *phys_arr.add(l as usize) } as u32;
                }
                if text {
                    let pd = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                        sift_r3_part_dict_load(
                            rel,
                            part.cast(),
                            o.phys[c] as c_int,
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
                        n: pdu.add(4).cast::<u32>().read_unaligned(),
                        off: *pdu.add(8).cast::<*const u32>(),
                        bytes: *pdu.add(16).cast::<*const c_char>(),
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
                && (zs.is_null() || { (*zs).len }
                    != u64::from(p_ncols) * u64::from(ng) * (size_of::<CZone>() as u64))
            {
                *why_out = c"the part keeps no zones".as_ptr();
                ok = false;
            }
            if ok {
                for c in 0..ncols {
                    let zbytes = (ng as usize) * size_of::<CZone>();
                    let zbuf = { stor_mcxt_alloc_zero(plan_cx, zbytes.max(1))? }.cast::<CZone>();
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
                    let masks = {
                        stor_mcxt_alloc_zero(plan_cx, (ng.max(1) as usize) * size_of::<*mut u64>())?
                    }
                    .cast::<*mut u64>();
                    let tidx = sift_f2_pin_tidx(rel, pin);
                    let gdir = pp.gdir();
                    for g in 0..ng {
                        if !{
                            sift_f2d_pdel_idx_may_hit(
                                w.cur_pdel,
                                (tidx.byte_add((g as usize) * 24)).cast(),
                            )
                        } {
                            continue;
                        }
                        let tids = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                            sift_r3_part_read_tids(rel, part.cast(), gdir, g, output, eb)
                        })?;
                        let mask = { stor_mcxt_alloc_zero(plan_cx, SIFT_DV_MASK_WORDS * 8)? }
                            .cast::<u64>();
                        let nrows = usize::from((*gdir.add(g as usize)).nrows);
                        for r in 0..nrows {
                            if sift_f2d_pdel_idx_has(w.cur_pdel, *tids.add(r)) {
                                *mask.add(r >> 6) |= 1u64 << (r & 63);
                            }
                        }
                        if { sift_gpu_dead_count(mask) } > 0 {
                            *masks.add(g as usize) = mask;
                        } else {
                            sift_host_free(mask);
                        }
                        sift_host_free(tids);
                    }
                    o.pend = masks;
                }
                let pslot = { stor_mcxt_alloc_zero(plan_cx, size_of::<CGbufPinSlot>())? }
                    .cast::<CGbufPinSlot>();
                {
                    pin_slot_attach(pin.cast(), pslot, ptr::null_mut());
                    (*pin.cast::<sift_pg_col::host::types::CSiftF2PartPin>()).ext_holds += 1;
                    sift_f2_pin_disown(pin.cast());
                }
                o.pin = pin.cast();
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
            let mut r = StoreLayout {
                kind: 8,
                mode: 6,
                result_code: w.vm.vmbuf,
                ..Default::default()
            };
            r.inspect();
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
        {
            *spans_out = ptr::null_mut();
            *nspans_out = 0;
        }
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
                {
                    sift_pg_base::guard::copy_opt(sp.as_ptr(), arr.cast::<u8>(), bytes);
                    *spans_out = arr.cast();
                }
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
mod granule;
pub use granule::{SiftR3GpuLoadGranuleViewArgs, sift_r3_gpu_load_granule_view};
