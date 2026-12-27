use crate::guard::{opt_slice, opt_slice_mut};
use sift_f2_scope_store::fuse_plan::{
    FuseSpecHoldCheck, compute_flush_order, fuse_builder_budget, fuse_can_use_phase3_shards,
    fuse_header_layout, fuse_part_align, fuse_spec_holds, plan_dim_pack_layout,
    verify_fuse_parts_covered,
};
use sift_f2_scope_store::refresh_exec::{
    classify_storage_refresh_result, compute_rebuild_steps, plan_refresh_object,
    refresh_can_defer_rebuild, refresh_delta_journal_ok, refresh_overlay_skippable,
    refresh_preserve_flags, refresh_schema_compatible, stamps_differ,
};
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_fuse_plan_header_layout(
    hdr_base_off: usize,
    scope_elem_size: usize,
    n: usize,
    max_p: usize,
    pair_bytes: *const usize,
    max_alloc: usize,
    pairs_offs_out: *mut usize,
    lens_off_out: &mut usize,
    total_out: &mut usize,
) -> bool {
    unsafe {
        let pbs = opt_slice(pair_bytes, n);
        let Some((offs, lens_off, total)) =
            fuse_header_layout(hdr_base_off, scope_elem_size, n, max_p, pbs, max_alloc)
        else {
            return false;
        };
        if !offs.is_empty() {
            opt_slice_mut(pairs_offs_out, offs.len()).copy_from_slice(&offs);
        }
        *lens_off_out = lens_off;
        *total_out = total;
        true
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_fuse_plan_dim_pack(
    cur_size: usize,
    n: u32,
    ndicts: *const u32,
    plan_bytes: *const usize,
    max_alloc: usize,
    lens_offs_out: *mut usize,
    data_offs_out: *mut usize,
    total_out: &mut usize,
) -> bool {
    unsafe {
        let nu = n as usize;
        let (nds, pbs) = (opt_slice(ndicts, nu), opt_slice(plan_bytes, nu));
        let Some((total, offs)) = plan_dim_pack_layout(cur_size, nds, pbs, max_alloc) else {
            return false;
        };
        {
            let lo = opt_slice_mut(lens_offs_out, nu);
            let doff = opt_slice_mut(data_offs_out, nu);
            for (i, &(l, d)) in offs.iter().enumerate() {
                lo[i] = l;
                doff[i] = d;
            }
            *total_out = total;
        }
        true
    }
}
pub(crate) extern "C" fn sift_rs_f2b_fuse_builder_budget(
    total: u64,
    header: usize,
    nparticipants: i32,
    nscopes: i32,
    blcksz: u64,
) -> u64 {
    fuse_builder_budget(total, header, nparticipants, nscopes, blcksz)
}
pub(crate) unsafe fn sift_rs_f2b_fuse_flush_order(nkeys: *const u32, n: u32, order_out: *mut i32) {
    unsafe {
        let nu = n as usize;
        let ks = opt_slice(nkeys, nu);
        let ord = compute_flush_order(ks);
        if !ord.is_empty() {
            opt_slice_mut(order_out, ord.len()).copy_from_slice(&ord);
        }
    }
}
pub(crate) extern "C" fn sift_rs_f2b_fuse_part_align(
    ngranules: u32,
    part_align_grans: u32,
    legacy_f2: bool,
    nranges: i32,
) -> bool {
    fuse_part_align(ngranules, part_align_grans, legacy_f2, nranges)
}
pub(crate) unsafe fn sift_rs_f2b_fuse_parts_covered(
    manifest_gens: *const u64,
    manifest_ngs: *const u32,
    nmanifest: u32,
    seen_gens: *const u64,
    seen_ngs: *const u32,
    nseen: u32,
) -> bool {
    let (nm, ns) = (nmanifest as usize, nseen as usize);
    let (mg, mn, sg, sn) = unsafe {
        (
            opt_slice(manifest_gens, nm),
            opt_slice(manifest_ngs, nm),
            opt_slice(seen_gens, ns),
            opt_slice(seen_ngs, ns),
        )
    };
    let seen: Vec<(u64, u32)> = sg.iter().copied().zip(sn.iter().copied()).collect();
    verify_fuse_parts_covered(mg, mn, &seen)
}
/// C-ABI mirror of [`FuseSpecHoldCheck`] for `holds()` in `build_fused.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2bFuseSpecHoldC {
    pub excl: i16,
    pub fs_excl: i16,
    pub spec_flags: u32,
    pub fs_flags: u32,
    pub spec_ntopk_rings: u8,
    pub fs_ntopk_rings: u8,
    pub spec_ndsets: u8,
    pub fs_ndsets: u8,
    pub spec_dset_filter_meas: i16,
    pub fs_dset_filter_meas: i16,
    pub spec_extra_leaf: [i16; 3],
    pub fs_extra_leaf: [i16; 3],
    pub dims_hold: bool,
    pub pad: [u8; 7],
    pub parts_rows: u64,
    pub fs_nrows: u64,
}
pub(crate) fn sift_rs_f2b_fuse_spec_holds(c: &F2bFuseSpecHoldC) -> bool {
    fuse_spec_holds(&FuseSpecHoldCheck {
        excl: c.excl,
        fs_excl: c.fs_excl,
        spec_flags: c.spec_flags,
        fs_flags: c.fs_flags,
        spec_ntopk_rings: c.spec_ntopk_rings,
        fs_ntopk_rings: c.fs_ntopk_rings,
        spec_ndsets: c.spec_ndsets,
        fs_ndsets: c.fs_ndsets,
        spec_dset_filter_meas: c.spec_dset_filter_meas,
        fs_dset_filter_meas: c.fs_dset_filter_meas,
        spec_extra_leaf: c.spec_extra_leaf,
        fs_extra_leaf: c.fs_extra_leaf,
        parts_rows: c.parts_rows,
        fs_nrows: c.fs_nrows,
        dims_hold: c.dims_hold,
    })
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_fuse_can_use_phase3(
    has_sfs: bool,
    has_dsa: bool,
    phase3_ready: bool,
    merge_active: bool,
    merge_parts_valid: bool,
    merge_nparts: u32,
    nparts: u32,
    nsrc: i32,
    plan_nsrc: u32,
    parts_bytes: *const u8,
    merge_parts_bytes: *const u8,
    byte_len: usize,
) -> bool {
    if !(has_sfs
        && has_dsa
        && phase3_ready
        && merge_active
        && merge_parts_valid
        && merge_nparts == nparts)
    {
        return false;
    }
    let (a, b) = unsafe {
        (
            opt_slice(parts_bytes, byte_len),
            opt_slice(merge_parts_bytes, byte_len),
        )
    };
    fuse_can_use_phase3_shards(
        has_sfs,
        has_dsa,
        phase3_ready,
        merge_active,
        merge_parts_valid,
        merge_nparts,
        nparts,
        nsrc,
        plan_nsrc,
        a,
        b,
    )
}
pub(crate) fn sift_rs_f2b_refresh_obj_plan(
    has_parts: bool,
    nd: u32,
    is_partial: bool,
    has_chunk_reader: bool,
    use_rebuild_cost_out: &mut bool,
) -> u8 {
    let (mode, use_rc) = plan_refresh_object(has_parts, nd, is_partial, has_chunk_reader);
    *use_rebuild_cost_out = use_rc;
    mode as u8
}
pub(crate) fn sift_rs_f2b_refresh_preserve_flags(old_flags: u32) -> u32 {
    refresh_preserve_flags(old_flags)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_f2b_refresh_delta_journal_ok(
    has_build: bool,
    opt_stream_v2: bool,
    ranged: bool,
    partial: bool,
    nchanged: u32,
    nretired: u32,
    excl_len: u64,
    nkeys: u32,
) -> bool {
    refresh_delta_journal_ok(
        has_build,
        opt_stream_v2,
        ranged,
        partial,
        nchanged,
        nretired,
        excl_len,
        nkeys,
    )
}
pub(crate) fn sift_rs_f2b_refresh_can_defer_rebuild(
    has_sibling: bool,
    partial: bool,
    separate_summaries: bool,
    par_defer_ok: bool,
) -> bool {
    refresh_can_defer_rebuild(has_sibling, partial, separate_summaries, par_defer_ok)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_f2b_refresh_schema_compatible(
    schema_hash_eq: bool,
    base_bins_ok: bool,
    maps_ok: bool,
    lists_ok: bool,
    stored_measures: u16,
    cfg_nmeas: u16,
    map_cuts_ok: bool,
    lists_buckets_ok: bool,
    old_has_dsets: bool,
    cfg_ndsets: u8,
    old_dset_filter: i32,
    cfg_dset_filter: i32,
) -> bool {
    refresh_schema_compatible(
        schema_hash_eq,
        base_bins_ok,
        maps_ok,
        lists_ok,
        stored_measures,
        cfg_nmeas,
        map_cuts_ok,
        lists_buckets_ok,
        old_has_dsets,
        cfg_ndsets,
        old_dset_filter,
        cfg_dset_filter,
    )
}
pub(crate) unsafe fn sift_rs_f2b_refresh_rebuild_steps(
    entry_bytes: *const u64,
    n: u32,
    cap: u64,
) -> u64 {
    let sl = unsafe { opt_slice(entry_bytes, n as usize) };
    compute_rebuild_steps(sl, cap)
}
pub(crate) unsafe fn sift_rs_f2b_refresh_stamps_differ(
    fresh_raw: *const [u8; 16],
    old_raw: *const [u8; 16],
    nj: u32,
) -> bool {
    let n = nj as usize;
    let (a, b) = unsafe { (opt_slice(fresh_raw, n), opt_slice(old_raw, n)) };
    stamps_differ(a, b, n)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_f2b_refresh_overlay_skippable(
    composed: bool,
    can_restamp: bool,
    ranged: bool,
    mode: i32,
    nretired: u32,
    has_folded: bool,
    due_tier: i32,
) -> bool {
    refresh_overlay_skippable(
        composed,
        can_restamp,
        ranged,
        mode,
        nretired,
        has_folded,
        due_tier,
    )
}
pub(crate) fn sift_rs_f2b_storage_refresh_classify(
    lock_waiter: bool,
    patched: bool,
    ref_active: bool,
    partial: bool,
    held: bool,
) -> i32 {
    classify_storage_refresh_result(lock_waiter, patched, ref_active, partial, held)
}
