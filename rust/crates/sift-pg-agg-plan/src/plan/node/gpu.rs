use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::common::write_opt;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_agg_vexpr::gpu::{
    CpuGranule, DeviceShapeOkArgs, TopkItemInput, bin_shift_base, build_device_topk,
    cmp_op_from_strategy, compare_vec_type, dedup_covered_gens, device_shape_ok, domain_of,
    in_list_domain_ok, is_text_oid, lookup_cpu_granule, partition_covered_rows, slot_of_leaf,
    topn_forced, topn_shape_ok, vec_type_of, zone_domain,
};
use sift_gpu::vk_types::SIFT_VK_RETRY_WORDS;
pub use sift_pg_agg_exec::shared::plan::node_gpu::{CGpuRawGranule, CGpuTopkItem, CGpuVkTopk};
static EMPTY_RETRY_MASK: [u64; SIFT_VK_RETRY_WORDS] = [0u64; SIFT_VK_RETRY_WORDS];
#[derive(Debug)]
pub struct SiftRsGpuDeviceShapeArgs {
    pub gpu_mode: c_int,
    pub nderive: c_int,
    pub has_vqual: bool,
    pub nsets: c_int,
    pub nfuncs: c_int,
    pub naggs: c_int,
    pub has_jsonqual: bool,
    pub all_keys_plain: bool,
    pub all_aggs_plain: bool,
}
pub fn sift_rs_gpu_device_shape(
    SiftRsGpuDeviceShapeArgs {
        gpu_mode,
        nderive,
        has_vqual,
        nsets,
        nfuncs,
        naggs,
        has_jsonqual,
        all_keys_plain,
        all_aggs_plain,
    }: SiftRsGpuDeviceShapeArgs,
) -> bool {
    device_shape_ok(DeviceShapeOkArgs {
        gpu_mode,
        nderive,
        has_vqual,
        nsets,
        nfuncs,
        naggs,
        has_jsonqual,
        all_keys_plain,
        all_aggs_plain,
    })
}
pub fn sift_rs_gpu_topn_shape(nkeys: c_int, with_ties: bool, key0_typid: u32) -> bool {
    topn_shape_ok(nkeys, with_ties, key0_typid)
}
pub fn sift_rs_gpu_topn_forced(
    gpu_mode: c_int,
    nkeys: c_int,
    with_ties: bool,
    key0_typid: u32,
) -> bool {
    topn_forced(gpu_mode, nkeys, with_ties, key0_typid)
}
pub fn sift_rs_gpu_vec_type(typid: u32) -> u32 {
    vec_type_of(typid)
}
pub fn sift_rs_gpu_zone_domain(typid: u32) -> bool {
    zone_domain(domain_of(typid))
}
pub fn sift_rs_gpu_is_text(typid: u32) -> bool {
    is_text_oid(typid)
}
pub fn sift_rs_gpu_cmp_op(strat: c_int, neg_strat: c_int) -> c_int {
    cmp_op_from_strategy(strat, neg_strat)
}
pub unsafe fn sift_rs_gpu_compare_type(
    var_typid: u32,
    const_typid: u32,
    cmp: c_int,
    type_out: *mut u32,
) -> bool {
    let Some(vt) = compare_vec_type(var_typid, const_typid, cmp) else {
        return false;
    };
    unsafe { write_opt(type_out, vt) };
    true
}
pub fn sift_rs_gpu_in_list_ok(var_typid: u32, elem_typid: u32, nin: c_int) -> bool {
    in_list_domain_ok(var_typid, elem_typid, nin.max(0) as usize)
}
pub unsafe fn sift_rs_gpu_bin_base(
    date_source: bool,
    stride_us: i64,
    origin: i64,
    base_out: *mut i64,
) -> bool {
    let Some(base) = bin_shift_base(date_source, stride_us, origin) else {
        return false;
    };
    unsafe { write_opt(base_out, base) };
    true
}
pub unsafe fn sift_rs_gpu_slot_of_leaf(
    leaves: *mut c_int,
    ncols: *mut c_int,
    max_cols: c_int,
    leaf: c_int,
) -> c_int {
    unsafe {
        let Some(nc_ref) = ncols.as_mut() else {
            return -1;
        };
        let cap = max_cols.max(0) as usize;
        let buf = opt_slice_mut(leaves, cap);
        let mut n = (*nc_ref).max(0) as usize;
        let Some(slot) = slot_of_leaf(buf, &mut n, leaf) else {
            return -1;
        };
        *nc_ref = n as c_int;
        slot as c_int
    }
}
#[derive(Debug)]
pub struct SiftRsGpuDeviceTopkArgs {
    pub having: bool,
    pub topk: u32,
    pub ntopk: c_int,
    pub nkeys: c_int,
    pub naggs: c_int,
    pub items: *const CGpuTopkItem,
    pub nitems: c_int,
    pub out: *mut CGpuVkTopk,
}
pub unsafe fn sift_rs_gpu_device_topk(
    SiftRsGpuDeviceTopkArgs {
        having,
        topk,
        ntopk,
        nkeys,
        naggs,
        items,
        nitems,
        out,
    }: SiftRsGpuDeviceTopkArgs,
) {
    unsafe {
        let n = nitems.max(0) as usize;
        let raw = opt_slice(items, n);
        let safe_items: Vec<TopkItemInput> = raw.iter().copied().map(TopkItemInput::from).collect();
        let res = build_device_topk(having, topk, ntopk, nkeys, naggs, &safe_items);
        write_opt(
            out,
            CGpuVkTopk {
                k: res.k,
                ncomp: res.ncomp,
                comp: res.comp,
                cover: res.cover,
            },
        );
    }
}
pub unsafe fn sift_rs_gpu_dedup_gens(gens: *mut u64, ngran: u32) -> c_int {
    let n = ngran as usize;
    let buf = unsafe { opt_slice_mut(gens, n) };
    let mut v = buf.to_vec();
    dedup_covered_gens(&mut v);
    buf[..v.len()].copy_from_slice(&v);
    v.len() as c_int
}
pub unsafe fn sift_rs_gpu_build_cpu_rows(
    raw: *const CGpuRawGranule,
    ngran: u32,
    skip_out: *mut u64,
    nskip_out: *mut c_int,
) -> *mut sift_abi::PgNode {
    unsafe {
        let n = ngran as usize;
        let (src, dst) = (opt_slice(raw, n), opt_slice_mut(skip_out, n));
        let grans: Vec<CpuGranule> = src
            .iter()
            .map(|g| CpuGranule {
                gen_id: g.gen_id,
                granule: g.granule,
                mask_ptr: g.mask as usize,
            })
            .collect();
        let (skip, partial) = partition_covered_rows(grans);
        let copy_n = skip.len().min(dst.len());
        dst[..copy_n].copy_from_slice(&skip[..copy_n]);
        write_opt(nskip_out, copy_n as c_int);
        Box::into_raw(Box::new(partial)).cast()
    }
}
pub unsafe extern "C" fn sift_rs_gpu_drop_cpu_rows(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe { drop(Box::from_raw(ptr.cast::<Vec<CpuGranule>>())) };
    }
}
pub unsafe extern "C" fn sift_rs_gpu_cpu_rows_cb(
    arg: *const c_void,
    gen_id: u64,
    granule: u32,
) -> *const u64 {
    if arg.is_null() {
        return ptr::null();
    }
    let partial = unsafe { &*arg.cast::<Vec<CpuGranule>>() };
    match lookup_cpu_granule(partial, gen_id, granule) {
        None => ptr::null(),
        Some(0) => EMPTY_RETRY_MASK.as_ptr(),
        Some(p) => p as *const u64,
    }
}
