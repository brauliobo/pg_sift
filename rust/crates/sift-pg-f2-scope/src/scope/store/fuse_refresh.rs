use crate::guard::{opt_slice, opt_slice_mut};
use sift_f2_scope_store::fuse_plan::{
    FuseCanUsePhase3ShardsArgs, FuseSpecHoldCheck, compute_flush_order, fuse_can_use_phase3_shards,
    fuse_header_layout, fuse_spec_holds, plan_dim_pack_layout, verify_fuse_parts_covered,
};
use sift_f2_scope_store::refresh_exec::{
    compute_rebuild_steps, plan_refresh_object, stamps_differ,
};
pub(crate) struct SiftRsF2bFusePlanHeaderLayoutArgs<'a0, 'a1, 'a2> {
    pub(crate) hdr_base_off: usize,
    pub(crate) scope_elem_size: usize,
    pub(crate) n: usize,
    pub(crate) max_p: usize,
    pub(crate) pair_bytes: &'a0 [usize],
    pub(crate) max_alloc: usize,
    pub(crate) pairs_offs_out: *mut usize,
    pub(crate) lens_off_out: &'a1 mut usize,
    pub(crate) total_out: &'a2 mut usize,
}
pub(crate) unsafe fn sift_rs_f2b_fuse_plan_header_layout(
    SiftRsF2bFusePlanHeaderLayoutArgs {
        hdr_base_off,
        scope_elem_size,
        n,
        max_p,
        pair_bytes,
        max_alloc,
        pairs_offs_out,
        lens_off_out,
        total_out,
    }: SiftRsF2bFusePlanHeaderLayoutArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        let pbs = pair_bytes;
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
pub(crate) struct SiftRsF2bFusePlanDimPackArgs<'a0, 'a1, 'a2> {
    pub(crate) cur_size: usize,
    pub(crate) n: u32,
    pub(crate) ndicts: &'a0 [u32],
    pub(crate) plan_bytes: &'a1 [usize],
    pub(crate) max_alloc: usize,
    pub(crate) lens_offs_out: *mut usize,
    pub(crate) data_offs_out: *mut usize,
    pub(crate) total_out: &'a2 mut usize,
}
pub(crate) unsafe fn sift_rs_f2b_fuse_plan_dim_pack(
    SiftRsF2bFusePlanDimPackArgs {
        cur_size,
        n,
        ndicts,
        plan_bytes,
        max_alloc,
        lens_offs_out,
        data_offs_out,
        total_out,
    }: SiftRsF2bFusePlanDimPackArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        let nu = n as usize;
        let (nds, pbs) = (ndicts, plan_bytes);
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
pub(crate) unsafe fn sift_rs_f2b_fuse_flush_order(nkeys: &[u32], n: u32, order_out: *mut i32) {
    unsafe {
        let _nu = n as usize;
        let ks = nkeys;
        let ord = compute_flush_order(ks);
        if !ord.is_empty() {
            opt_slice_mut(order_out, ord.len()).copy_from_slice(&ord);
        }
    }
}
pub(crate) fn sift_rs_f2b_fuse_parts_covered(
    manifest_gens: &[u64],
    manifest_ngs: &[u32],
    nmanifest: u32,
    seen_gens: &[u64],
    seen_ngs: &[u32],
    nseen: u32,
) -> bool {
    let (_nm, _ns) = (nmanifest as usize, nseen as usize);
    let (mg, mn, sg, sn) = (manifest_gens, manifest_ngs, seen_gens, seen_ngs);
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
pub(crate) struct SiftRsF2bFuseCanUsePhase3Args {
    pub(crate) has_sfs: bool,
    pub(crate) has_dsa: bool,
    pub(crate) phase3_ready: bool,
    pub(crate) merge_active: bool,
    pub(crate) merge_parts_valid: bool,
    pub(crate) merge_nparts: u32,
    pub(crate) nparts: u32,
    pub(crate) nsrc: i32,
    pub(crate) plan_nsrc: u32,
    pub(crate) parts_bytes: *const u8,
    pub(crate) merge_parts_bytes: *const u8,
    pub(crate) byte_len: usize,
}
pub(crate) unsafe fn sift_rs_f2b_fuse_can_use_phase3(
    SiftRsF2bFuseCanUsePhase3Args {
        has_sfs,
        has_dsa,
        phase3_ready,
        merge_active,
        merge_parts_valid,
        merge_nparts,
        nparts,
        nsrc,
        plan_nsrc,
        parts_bytes,
        merge_parts_bytes,
        byte_len,
    }: SiftRsF2bFuseCanUsePhase3Args,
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
    fuse_can_use_phase3_shards(FuseCanUsePhase3ShardsArgs {
        has_sfs,
        has_dsa,
        phase3_ready,
        merge_active,
        merge_parts_valid,
        merge_nparts,
        nparts,
        nsrc,
        plan_nsrc,
        parts_bytes: a,
        merge_parts_bytes: b,
    })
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
pub(crate) fn sift_rs_f2b_refresh_rebuild_steps(entry_bytes: &[u64], cap: u64) -> u64 {
    let sl = entry_bytes;
    compute_rebuild_steps(sl, cap)
}
pub(crate) fn sift_rs_f2b_refresh_stamps_differ(
    fresh_raw: &[[u8; 16]],
    old_raw: &[[u8; 16]],
    nj: u32,
) -> bool {
    let n = nj as usize;
    let (a, b) = (fresh_raw, old_raw);
    stamps_differ(a, b, n)
}
