use crate::abi::consts::SIFT_CD_ATT_TID_REMAP;
use crate::c::sift_host_free;
use crate::f2::consts::{SIFT_CMAP_DIRECT, SIFT_DICT_KIND_STR, SIFT_KEY_PLAN_EMPTY};
use crate::f2::storage::abi::base::{CColValue, CPartDesc};
use crate::f2::storage::abi::consts::VISIBILITYMAP_ALL_VISIBLE;
use crate::f2::storage::abi::granule::{CGranuleView, CZone};
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftF2Rel};
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::build::metadata_hooks::{sift_f2d_pdel_idx_has, sift_f2d_pdel_idx_may_hit};
use crate::f2::storage::granule::core::sift_rs_granule_open_part;
use crate::f2::storage::granule::part::read_exports::{
    part_read_gdesc, sift_r3_lazy_granule_load, sift_r3_lazy_granule_open_desc, sift_r3_part_dict_load,
};
use crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids;
use crate::f2::storage::granule::part::{CLazyGranule, SEC_ZONES, part_ngranules};
use crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_free;
use crate::f2::storage::l0::gbuf::CSiftF2PartPin;
use crate::f2::storage::l0::gbuf::gbuf::sift_f2_pin_tidx;
use crate::f2::storage::l0::gbuf::pin_cache::{sift_f2_pin_open, sift_f2_pin_release};
use crate::f2::storage::l0::uniq::CF2KeySet;
use crate::f2::storage::part::base::api::{sift_part_section, sift_r3_part_read_section_bytes};
use crate::f2::storage::part::base::part_ncols;
use crate::f2::storage::part::marks::sift_f2_key_plan;
use crate::f2::storage::part::prune::{sift_f2_key_set, sift_f2_part_overlaps};
use crate::f2::storage::root::stor::gbuf::{
    CGbufPinSlot, pin_slot_attach, pin_slot_detach, sift_f2_pin_disown, sift_f2_pin_hold, sift_f2_pin_unhold,
};
use crate::f2::storage::root::stor::{
    ColumnProjection, PartitionTier, StorageMetadata, StoreLayout, stor_mcxt_alloc_zero,
};
use crate::f2::storage::store::store_open_impl;
use crate::host::{CR3AdmittedPart, CSiftGpuDictView};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SCMP_EQ, SCMP_GT, SCMP_LE, SCMP_LT};
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
};
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_col::f2::gpu_plan::{GpuColumn, GpuColumns};
use sift_pg_table::types::CSiftPlanSnapshot;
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
    guard: [u64; 13],
}
#[repr(C)]
struct PlanWalk {
    q: *const GpuColumns<'static>,
    store: *mut sift_pg_table::types::CSiftF2Store,
    view: *const CSiftPlanSnapshot,
    current: *mut crate::abi::sift_types::CSiftPartDesc,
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
pub unsafe fn sift_r3_gpu_release_pin(slot_ptr: *mut c_void) {
    unsafe {
        if slot_ptr.is_null() {
            return;
        }
        let slot = slot_ptr.cast::<CGbufPinSlot>();
        let pin = (*slot).pin;
        if !pin.is_null() {
            pin_slot_detach(&mut *slot);
            {
                let _p = pin.add(112).cast::<i32>();
                _p.write_unaligned(_p.read_unaligned() - (1));
            }
            sift_f2_pin_release(pin.cast());
        }
    }
}
pub unsafe fn sift_r3_gpu_key_prune_begin(
    q: *const GpuColumns<'_>,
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
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(plan_cx);
        let res = (|| -> Result<(), SiftError> {
            let q = &*q;
            let rel = q.rel.as_ptr();
            let store = store_open_impl(sift_pg_base::pg::held(rel))?;
            let s0 = &*store;
            let kp = { stor_mcxt_alloc_zero(plan_cx.as_ref(), size_of::<KeyPrune>())? }.cast::<KeyPrune>();
            let mut fr = ColumnProjection {
                kind: 7,
                relation: store.cast(),
                index: (ptr::addr_of_mut!((*kp).f)).cast(),
                ..Default::default()
            };
            fr.buffer_result()?;
            let mut preds: Vec<CColPred> = Vec::with_capacity(q.zones.len() + q.lists.len());
            let value = |bits: i64| {
                let mut value: CColValue = sift_pg_base::zero::FromZeros::new_zeroed();
                value.v_bits = bits as u64;
                value
            };
            let zvals: Vec<CColValue> = q.zones.iter().map(|test| value(test.value)).collect();
            let in_vecs: Vec<Vec<CColValue>> =
                q.lists.iter().map(|list| list.values.iter().copied().map(value).collect()).collect();
            for (test, value) in q.zones.iter().zip(&zvals) {
                preds.push(CColPred {
                    col: q.columns[test.slot].leaf,
                    op: col_op_of(test.op),
                    nvals: 1,
                    _pad0: 0,
                    vals: value,
                    collid: 0,
                    exc_pass: false,
                    _pad1: [0; 3],
                });
            }
            for (list, values) in q.lists.iter().zip(&in_vecs) {
                preds.push(CColPred {
                    col: q.columns[list.slot].leaf,
                    op: SIFT_COL_CMP_IN as c_int,
                    nvals: values.len() as c_int,
                    _pad0: 0,
                    vals: values.as_ptr(),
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
                    schema.cols_ptr().cast(),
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
                *nkey_out = (*kp).f.nkey() as i32;
                *kp_out = kp.cast();
            }
            drop(in_vecs);
            Ok(())
        })();
        drop(_mcxt);
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_gpu_needs_heap_vet(
    q: *const GpuColumns<'_>,
    vet_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *vet_out = false;
        let res = (|| -> Result<(), SiftError> {
            let q = &*q;
            let rel = q.rel.as_ptr();
            let store = store_open_impl(sift_pg_base::pg::held(rel))?;
            let s0 = &*store;
            if !s0.host.is_null() && (*s0.host).needs_heap_vet.is_some() {
                let mut meta = core::mem::MaybeUninit::<sift_f2_manifest::wire::SiftColMetaPageData>::uninit();
                let mut mr = ColumnProjection { index: meta.as_mut_ptr().cast(), ..ColumnProjection::new(6, 0, rel) };
                mr.buffer_result()?;
                let mut vr = PartitionTier {
                    partition: store.cast(),
                    data: meta.as_mut_ptr().cast(),
                    ..PartitionTier::new(5, 0, rel)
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
        while last >= b {
            let page_end = (u64::from(last))
                .min((u64::from(b) / u64::from(VM_BLOCKS_PER_PAGE) + 1) * u64::from(VM_BLOCKS_PER_PAGE) - 1)
                as u32;
            if (b & 0xFFFF) == 0 {
                sift_pg_base::pg::check_interrupts()?;
            }
            let mut vr = ColumnProjection { oid: b, ..ColumnProjection::new(2, vm.vmbuf, vm.heap) };
            vr.buffer_result()?;
            vm.vmbuf = vr.mode;
            if (vr.block & VISIBILITYMAP_ALL_VISIBLE as u32) == 0 || vr.index.is_null() {
                return Ok(false);
            }
            let map = vr.index.cast::<u8>();
            while page_end >= b {
                let at = b % VM_BLOCKS_PER_PAGE;
                if at % VM_WORD_BLOCKS == 0 && b + VM_WORD_BLOCKS - 1 <= page_end {
                    let w = u64::from_ne_bytes(*(map.add((at / VM_BLOCKS_PER_BYTE) as usize).cast::<[u8; 8]>()));
                    if (w & VM_VISIBLE_BITS) != VM_VISIBLE_BITS {
                        return Ok(false);
                    }
                    b += VM_WORD_BLOCKS - 1;
                } else {
                    let byte = *map.add((at / VM_BLOCKS_PER_BYTE) as usize);
                    if ((u32::from(byte) >> (2 * (at % VM_BLOCKS_PER_BYTE))) & VISIBILITYMAP_ALL_VISIBLE as u32) == 0 {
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
pub struct SiftR3GpuPlanBeginWalkArgs<'a> {
    pub q: *const GpuColumns<'a>,
    pub mcxt: *mut HostMemCtx,
    pub plan_cx: *mut HostMemCtx,
    pub vet: bool,
    pub walk_out: *mut *mut c_void,
    pub view_out: *mut *const sift_abi::handles::SiftPlanSnapshot,
    pub manifest_out: *mut u64,
    pub npartitions_out: *mut c_int,
    pub xmin_out: *mut u64,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_gpu_plan_begin_walk(
    SiftR3GpuPlanBeginWalkArgs {
        q,
        mcxt,
        plan_cx,
        vet,
        walk_out,
        view_out,
        manifest_out,
        npartitions_out,
        xmin_out,
        err,
    }: SiftR3GpuPlanBeginWalkArgs<'_>,
) -> SiftStatus {
    unsafe {
        {
            *walk_out = ptr::null_mut();
            *manifest_out = 0;
            *npartitions_out = 0;
            *xmin_out = 0;
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(plan_cx);
        let res = (|| -> Result<(), SiftError> {
            let q = &*q;
            let rel = q.rel.as_ptr();
            let snap = q.snap.as_ptr();
            let w = { stor_mcxt_alloc_zero(plan_cx.as_ref(), size_of::<PlanWalk>())? }.cast::<PlanWalk>();
            let store = store_open_impl(sift_pg_base::pg::held(rel))?;
            let mut pr = ColumnProjection { index: mcxt.cast(), ..ColumnProjection::new(8, 0, rel) };
            pr.buffer_result()?;
            let mut view = &*pr.predicate.cast::<CSiftPlanSnapshot>();
            if !view.has_tails() {
                let mut hr = ColumnProjection { index: plan_cx.cast(), ..ColumnProjection::new(8, 1, rel) };
                hr.buffer_result()?;
                view = &*hr.predicate.cast::<CSiftPlanSnapshot>();
            }
            let ver = view.manifest_version;
            let mut si = StorageMetadata::new(4, 0, snap);
            si.inspect();
            {
                (*w).q = ptr::from_ref(q).cast();
                (*w).store = store;
                (*w).view = view;
                (*w).current =
                    stor_mcxt_alloc_zero(plan_cx.as_ref(), size_of::<crate::abi::sift_types::CSiftPartDesc>())?.cast();
                (*w).has_vm = vet;
                (*w).vm.vmbuf = INVALID_BUFFER;
            }
            if vet {
                {
                    (*w).vm.heap = q.heap.map_or(ptr::null_mut(), HostRel::as_ptr);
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
            for &GpuColumn { leaf, .. } in &q.columns {
                let att = { crate::f2::storage::root::stor::compact_prune::sift_f2d_store_delta_attnum(&*store, leaf) };
                let mut br = StoreLayout { kind: 8, mode: 10, result_code: i32::from(att), ..Default::default() };
                br.inspect();
                bloom |= br.value;
            }
            {
                (*w).att_bloom = bloom;
                *walk_out = w.cast();
                *view_out = ptr::from_ref(view).cast();
                *manifest_out = ver;
                *npartitions_out = view.npartitions() as c_int;
                *xmin_out = crate::f2::storage::part::vis::sift_vis_snap_xmin(snap);
            }
            Ok(())
        })();
        drop(_mcxt);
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
        let e = &(*w.view).partitions()[idx];
        let tv = &(*w.view).tails()[idx];
        let part_id = (*e).part_id;
        let pd_head = (*tv).pd_head;
        let q = &*w.q;
        let mut pr = ColumnProjection {
            kind: 3,
            mode: i32::from(q.heap.is_some()),
            relation: q.rel.as_ptr().cast(),
            index: q.snap.as_ptr().cast(),
            value: part_id,
            oid: pd_head,
            ..Default::default()
        };
        let st = pr.buffer(&mut *err);
        if st == SiftStatus::Ok {
            w.cur_pdel = pr.predicate;
            let has_cd = (*tv).has_col_delta;
            {
                *nparts_out = (*w.view).partition_nparts(idx) as c_int;
                *has_l0_out = (*tv).l0_head != INVALID_BLOCK_NUMBER;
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
            sift_pdel_idx_free(core::ptr::NonNull::new(w.cur_pdel.cast()));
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
        crate::guard::run_ffi(_err, || {
            let d = (*w.view)
                .part_at(&*(*w.q).rel, part_idx as usize, j as usize)?
                .ok_or_else(|| SiftError::invariant("the GPU plan lost a partition descriptor"))?;
            *w.current = d;
            *desc_out = w.current.cast();
            *skip_out =
                d.nrows == 0 || (has_in_vals && !has_cd && !sift_f2_part_overlaps(w.current.cast(), &raw const kp.ks));
            Ok(())
        })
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
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(plan_cx);
        let res = (|| -> Result<(), SiftError> {
            let w = &mut *walk_p.cast::<PlanWalk>();
            let q = &*w.q;
            let rel = q.rel.as_ptr();
            let idx = part_idx as usize;
            let e = &(*w.view).partitions()[idx];
            let tv = &(*w.view).tails()[idx];
            let part_id = (*e).part_id;
            if w.has_vm {
                let sd = &*d.cast::<crate::f2::storage::abi::structs::CSiftPartDesc>();
                let tid_min = sd.tid_min;
                let tid_max = sd.tid_max;
                let mut clean = false;
                if w.vm.mvcc && tid_max != 0 {
                    let mut pr = ColumnProjection {
                        index: (w.vm.guard.as_mut_ptr()).cast(),
                        predicate: crate::host::input_ptr(e),
                        context: crate::host::input_ptr(d),
                        ..ColumnProjection::new(5, 1, rel)
                    };
                    pr.buffer_result()?;
                    if heap_vm_clean(&mut w.vm, (tid_min >> 16) as u32, (tid_max >> 16) as u32)? {
                        let mut cr = ColumnProjection { kind: 5, mode: 2, ..Default::default() };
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
            let pin = sift_f2_pin_hold(&*(sift_f2_pin_open(rel, w.store, d, part_id as u32)).cast());
            let pp = &*pin.cast::<CSiftF2PartPin>();
            let part = pp.part_ptr();
            let ng = part_ngranules(&*part.cast());
            let has_cd = (*tv).has_col_delta;
            let mut ok = true;
            if has_cd {
                let mut bloom = w.att_bloom;
                if (!w.cur_pdel.is_null() || w.has_vm) && q.heap.is_some() {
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
                    index: crate::host::input_ptr(e),
                    predicate: crate::host::input_ptr(tv),
                    context: q.snap.as_ptr().cast(),
                    value: pp.part_gen,
                    size: (*w.view).manifest_version,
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
            let (map, o) = (
                (*pin.cast::<sift_pg_col::host::types::CSiftF2PartPin>()).col_map.cast::<u8>().cast_const(),
                &mut *out,
            );
            let ncols = q.columns.len();
            for c in 0..ncols {
                if !ok {
                    break;
                }
                let l = q.columns[c].leaf;
                let text = q.columns[c].is_text();
                o.phys[c] = l as u32;
                if !map.is_null() {
                    let (cur_nc, phys_arr, mode_arr) =
                        { (*map.cast::<c_int>(), *map.add(16).cast::<*const i16>(), *map.add(24).cast::<*const u8>()) };
                    if l >= cur_nc || { *mode_arr.add(l as usize) } != SIFT_CMAP_DIRECT || { *phys_arr.add(l as usize) }
                        < 0
                    {
                        *why_out = c"the part was written before a column was added or changed".as_ptr();
                        ok = false;
                        break;
                    }
                    o.phys[c] = { *phys_arr.add(l as usize) } as u32;
                }
                if text {
                    let reader = sift_pg_col::host::types::PartReader::borrow(&*rel, part.cast())?;
                    let Some(pd) = sift_r3_part_dict_load(reader, o.phys[c] as c_int, SIFT_DICT_KIND_STR)? else {
                        *why_out = c"a text column of the part has no dictionary of codes".as_ptr();
                        ok = false;
                        break;
                    };
                    let pdu = core::ptr::from_ref(pd).cast::<u8>();
                    o.dict[c] = CSiftGpuDictView {
                        n: pdu.add(4).cast::<u32>().read_unaligned(),
                        off: *pdu.add(8).cast::<*const u32>(),
                        bytes: *pdu.add(16).cast::<*const c_char>(),
                    };
                }
            }
            let p_ncols = part_ncols(&*part.cast());
            let zone_len = u64::from(p_ncols) * u64::from(ng) * size_of::<CZone>() as u64;
            let zones = ok.then(|| sift_part_section(part.cast(), SEC_ZONES).as_ref()).flatten();
            if let Some(zs) = zones.filter(|section| section.len == zone_len) {
                for c in 0..ncols {
                    let zbytes = (ng as usize) * size_of::<CZone>();
                    let zbuf = { stor_mcxt_alloc_zero(plan_cx.as_ref(), zbytes.max(1))? }.cast::<CZone>();
                    o.zone[c] = zbuf;
                    sift_r3_part_read_section_bytes(
                        &*rel,
                        sift_pg_col::host::types::OpenPart::borrow(part.cast())?,
                        zs,
                        u64::from(o.phys[c]) * (zbytes as u64),
                        sift_pg_base::guard::opt_slice_mut(zbuf.cast(), (zbytes) as usize),
                    )?;
                }
                if !w.cur_pdel.is_null() {
                    let masks =
                        { stor_mcxt_alloc_zero(plan_cx.as_ref(), (ng.max(1) as usize) * size_of::<*mut u64>())? }
                            .cast::<*mut u64>();
                    let tidx = sift_f2_pin_tidx(rel, pin);
                    let gdir = pp.granules();
                    for g in 0..ng {
                        if !{ sift_f2d_pdel_idx_may_hit(w.cur_pdel, (tidx.byte_add((g as usize) * 24)).cast()) } {
                            continue;
                        }
                        let tids = sift_r3_part_read_tids(
                            sift_pg_col::host::types::GranuleReader {
                                reader: sift_pg_col::host::types::PartReader::borrow(&*rel, part.cast())?,
                                dir: gdir,
                            },
                            g,
                        )?;
                        let mask = { stor_mcxt_alloc_zero(plan_cx.as_ref(), SIFT_DV_MASK_WORDS * 8)? }.cast::<u64>();
                        let nrows = usize::from(gdir[g as usize].nrows);
                        for r in 0..nrows {
                            if sift_f2d_pdel_idx_has(w.cur_pdel, tids[r]) {
                                *mask.add(r >> 6) |= 1u64 << (r & 63);
                            }
                        }
                        if sift_pg_base::guard::opt_slice(mask, SIFT_DV_MASK_WORDS).iter().any(|&word| word != 0) {
                            *masks.add(g as usize) = mask;
                        } else {
                            sift_host_free(mask);
                        }
                    }
                    o.pend = masks;
                }
                let pslot =
                    { stor_mcxt_alloc_zero(plan_cx.as_ref(), size_of::<CGbufPinSlot>())? }.cast::<CGbufPinSlot>();
                {
                    pin_slot_attach(&*pin.cast(), &mut *pslot, None);
                    (*pin.cast::<sift_pg_col::host::types::CSiftF2PartPin>()).ext_holds += 1;
                    sift_f2_pin_disown(&*pin.cast());
                }
                o.pin = pin.cast();
                o.pin_slot = pslot.cast();
                o.part = part.cast();
                o.gdir = pp.granules().as_ptr().cast_mut();
                o.part_id = part_id as u32;
                o.part_gen = (*d).part_gen;
                o.ng = ng;
                o.part_ncols = p_ncols;
                o.has_col_map = !map.is_null();
                *ok_out = true;
            } else {
                if ok {
                    *why_out = c"the part keeps no zones".as_ptr();
                }
                sift_f2_pin_unhold(pin);
            }
            Ok(())
        })();
        drop(_mcxt);
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_gpu_plan_walk_end(walk_p: *mut c_void) {
    unsafe {
        let w = &mut *walk_p.cast::<PlanWalk>();
        if !w.cur_pdel.is_null() {
            sift_pdel_idx_free(core::ptr::NonNull::new(w.cur_pdel.cast()));
            w.cur_pdel = ptr::null_mut();
        }
        if w.vm.vmbuf != INVALID_BUFFER {
            let mut r = StoreLayout { kind: 8, mode: 6, result_code: w.vm.vmbuf, ..Default::default() };
            r.inspect();
            w.vm.vmbuf = INVALID_BUFFER;
        }
    }
}
pub unsafe fn sift_r3_gpu_part_spans(
    q: *const GpuColumns<'_>,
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
            let q = &*q;
            let rel = q.rel;
            let kp = &*kp_p.cast::<KeyPrune>();
            let mut sp = core::mem::MaybeUninit::<crate::f2::storage::part::prune::CF2Spans>::uninit();
            let n = crate::f2::storage::part::prune::sift_f2_granule_spans(
                rel,
                part,
                (&raw const kp.f).cast(),
                (&raw const kp.ks),
                kp.plan.as_ptr().cast(),
                sp.as_mut_ptr(),
                plan_cx,
            );
            *nspans_out = n;
            if n > 0 {
                let bytes = (n as usize) * size_of::<[u32; 2]>();
                let arr = stor_mcxt_alloc_zero(plan_cx.as_ref(), bytes)?;
                {
                    sift_pg_base::guard::copy_opt((*sp.as_ptr()).items.cast::<u8>(), arr.cast::<u8>(), bytes);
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
