use super::abi::{
    CInterval, CSiftTwoBinPred, CTwoCompIndex, CTwoLookupKey, CTwoPartBind, CTwoPreaggCtx,
    TWO_MAX_AGGS, TWO_MUNIT_DAY, TWO_MUNIT_MONTH, TWO_PDIM_DATE_DAY, TWO_PG_DATEOID,
    TWO_STAR_MAX_DIMS, TWO_ZONE_KEY_ALL_PRESENT, TWO_ZONE_KEY_EXACT, cell_day, pag_group,
    pag_measure, stored_slot, zone_has_int_range,
};
use super::comp::*;
use super::pg::{sift_f2pg_two_gran_read, sift_f2pg_two_mcxt_alloc, sift_f2pg_two_set_covers_i64};
use crate::common::err_failed;
use crate::map::cohort_kmap::two_preagg_pair_verify_null_sub;
use crate::preagg::cells::CSiftPreaggMeasure;
use crate::preagg::dist::{sift_agg_preagg_cal_value, sift_agg_preagg_read_zones};
use crate::preagg::elem::sift_agg_preagg_cell_range_matches;
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS, sift_agg_preagg_cal_start_date,
};
use crate::preagg::scope::CSiftPreaggGroupHdr;
use crate::two::shared::cache::two_preagg_shared_comp_get;
use crate::two::star_read::CSiftPreaggReadSpec;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_agg::two_preagg::comp_exec::{
    comp_index_build, comp_index_probe, comp_index_table_size, enum_hash_slot_count,
    lookup_advance_cartesian, lookup_row_mult, two_need_nn_elems,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_tail_ffi::sift_agg_rdim_shift_interval;
use sift_pg_agg_exec::compat::execution_kernels::unnest_leaf_ffi::{
    sift_agg_month_unit_stride, sift_agg_shift_date,
};
use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
use sift_pg_agg_plan::plan::star::probe::sift_star_probe_i64;
use sift_pg_agg_plan::plan::star::push::sift_star_push;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_scope::scope::unnest::core::sift_f2_unnest_bin_mask;
use sift_pg_f2_storage::storage::compact::hybrid::ops::CSiftZone;
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
pub(crate) unsafe fn zone_key_ok(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    phys: c_int,
    zones: &mut *const CSiftZone,
    done: &mut bool,
    membership: *const CSiftStarDim,
) -> bool {
    unsafe {
        let offer = &*o;
        if offer.gd.is_null() {
            return false;
        }
        if !*done {
            *zones = sift_agg_preagg_read_zones(o, pcx, phys).cast::<CSiftZone>();
            *done = true;
        }
        let Some(z) = opt_slice(*zones, (offer.g as usize) + 1).get(offer.g as usize) else {
            return false;
        };
        let nrows = crate::abi_readers::gd_nrows(offer.gd.cast());
        if z.nnull == nrows {
            return true;
        }
        if z.nnull != 0 || !zone_has_int_range(z) {
            return false;
        }
        let (zmin, zmax) = (z.lo_bits as i64, z.hi_bits as i64);
        if zmin == zmax {
            return true;
        }
        if membership.as_ref().is_some_and(|m| m.shape.nkeys == 1) {
            let push = sift_star_push(membership, 0);
            return push.kind == SSP_EXACT
                && sift_f2pg_two_set_covers_i64(push.keys, push.nkeys, zmin, zmax);
        }
        false
    }
}
unsafe fn lookup_key_gran_ok(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    k: &mut CTwoLookupKey,
    membership: *const CSiftStarDim,
) -> bool {
    unsafe {
        if k.zleaf < 0 {
            return true;
        }
        let offer = &*o;
        !sift_f2_exc_has(ctx.pb.pbind.exc.cast(), ctx.pb.pbind.nexc, offer.g, k.zleaf)
            && zone_key_ok(
                o,
                ctx.pcx,
                k.zleaf,
                &mut k.zones,
                &mut k.zones_done,
                membership,
            )
    }
}
pub(crate) unsafe fn two_preagg_build_comp_index(
    pb: &CTwoPartBind,
    cd: &CSiftPreaggCubeDesc,
    comp_gran: *const CPreaggGran,
    out: &mut CTwoCompIndex,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let ccd_ptr =
            &(&*pb.pp).cube[pb.comp_cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        let (ccd, cg) = (&*ccd_ptr, &*comp_gran);
        let size = comp_index_table_size(cg.ncells);
        let slots = sift_f2pg_two_mcxt_alloc(
            ptr::null_mut(),
            (size as usize) * size_of::<i32>(),
            0,
            false,
            err,
        )
        .cast::<i32>();
        if slots.is_null() || err_failed(err) {
            return;
        }
        let cell_sz = ccd.cell_size();
        let nd = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let sl = opt_slice_mut(slots, size as usize);
        let cells = cg.cells.cast::<u8>();
        comp_index_build(
            cg.ncells,
            nd,
            pb.comp_filter_dim as usize,
            &pb.comp_dim_map[..nd],
            sl,
            |c| {
                let hdr = &*cells
                    .add(c as usize * cell_sz)
                    .cast::<CSiftPreaggGroupHdr>();
                (hdr.row_count, hdr.dim_null_mask, hdr.keys)
            },
        );
        *out = CTwoCompIndex {
            cd: ccd_ptr,
            gran: comp_gran,
            mask: size - 1,
            _pad: 0,
            slots,
        };
    }
}
unsafe fn cell_shift_safe(
    ctx: &mut CTwoPreaggCtx,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    nmatch: u32,
    d0: i32,
) -> bool {
    unsafe {
        let ext = &*ctx.ext;
        if ext.month_iv_pay < 0 {
            return sift_agg_shift_date(
                d0,
                &ext.month_const_iv as *const CInterval,
                ptr::null_mut(),
            );
        }
        let rdim = if ctx.range_dim >= 0 {
            (&*(&*ctx.u).pipe).dim[ctx.range_dim as usize]
        } else {
            ptr::null()
        };
        if rdim.is_null() {
            return true;
        }
        let mut nm = nmatch;
        if ctx.use_month_cells {
            let rm_dim = ctx.pb.eb.range_month_dim;
            if rm_dim >= 0 && (((&*grp).dim_null_mask >> (rm_dim as u32)) & 1) != 0 {
                return true;
            }
            if !sift_agg_preagg_cell_range_matches(
                rdim,
                cd,
                grp,
                rm_dim,
                true,
                ctx.rpay.as_ptr(),
                (&*ctx.outer_spec).nkeys,
                ctx.match_rows,
                &mut nm,
            ) {
                return false;
            }
        }
        for &row in opt_slice(ctx.match_rows, nm as usize) {
            let mut iv = CInterval::default();
            if sift_agg_rdim_shift_interval(rdim, ext.month_iv_pay, row, &mut iv as *mut CInterval)
                && !sift_agg_shift_date(d0, &iv as *const CInterval, ptr::null_mut())
            {
                return false;
            }
        }
        true
    }
}
pub(crate) unsafe fn two_preagg_verify_ext_gran(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: &CPreaggGran,
    nmatch: u32,
    sel: *const u32,
    nsel: u32,
    subtract: bool,
    star: *const CSiftPreaggReadSpec,
    err: *mut SiftErrBuf,
) -> bool {
    ctx.shared_comp = ptr::null_mut();
    ctx.null_sub_zero_mask = ptr::null_mut();
    ctx.null_sub_overrides = ptr::null();
    ctx.null_sub_noverrides = 0;
    if ctx.ext.is_null() {
        return true;
    }
    unsafe {
        let (ext, offer, cdr) = (&*ctx.ext, &*o, &*cd);
        let check_shift = ext.has_month && ext.month_shifted;
        let check_zleaf =
            |ctx: &mut CTwoPreaggCtx, zl: c_int, z: &mut *const CSiftZone, zd: &mut bool| -> bool {
                if zl < 0 {
                    return true;
                }
                !sift_f2_exc_has(ctx.pb.pbind.exc.cast(), ctx.pb.pbind.nexc, offer.g, zl)
                    && zone_key_ok(o, ctx.pcx, zl, z, zd, ptr::null())
            };
        let nkeys = (&*ctx.outer_spec).nkeys as usize;
        for i in 0..nkeys {
            let mut z = ctx.pb.attr_zones[i];
            let mut zd = ctx.pb.attr_zones_done[i];
            let ok = check_zleaf(ctx, ctx.pb.attr_zleaf[i], &mut z, &mut zd);
            ctx.pb.attr_zones[i] = z;
            ctx.pb.attr_zones_done[i] = zd;
            if !ok {
                return false;
            }
        }
        for s in 0..(ext.n_spine_keys.max(0) as usize) {
            let mut z = ctx.pb.spine_attr_zones[s];
            let mut zd = ctx.pb.spine_attr_zones_done[s];
            let ok = check_zleaf(ctx, ctx.pb.spine_attr_zleaf[s], &mut z, &mut zd);
            ctx.pb.spine_attr_zones[s] = z;
            ctx.pb.spine_attr_zones_done[s] = zd;
            if !ok {
                return false;
            }
        }
        let mut m = ext.lookup_dims;
        while m != 0 {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            if ctx.sp.lookup_leaf[d] >= 0 {
                let kp = &raw mut ctx.pb.lookup[d];
                if !lookup_key_gran_ok(ctx, o, &mut *kp, ptr::null()) {
                    return false;
                }
            }
        }
        let ekp = &raw mut ctx.pb.entity_key;
        let estar = ctx.sp.entity_star;
        if !lookup_key_gran_ok(ctx, o, &mut *ekp, estar) {
            return false;
        }
        if ctx.pb.mapped_zleaf >= 0 {
            if offer.gd.is_null() {
                return false;
            }
            if !ctx.pb.mapped_zones_done {
                ctx.pb.mapped_zones =
                    sift_agg_preagg_read_zones(o, ctx.pcx, ctx.pb.mapped_zleaf).cast::<CSiftZone>();
                ctx.pb.mapped_zones_done = true;
            }
            let Some(mz) = opt_slice(ctx.pb.mapped_zones, (offer.g as usize) + 1)
                .get(offer.g as usize)
            else {
                return false;
            };
            let want = TWO_ZONE_KEY_EXACT | TWO_ZONE_KEY_ALL_PRESENT;
            if (mz.flags & want) != want {
                return false;
            }
        }
        let mut sub_dim = -1;
        if ext.pair_disjoint_ecol >= 0 {
            sub_dim = ctx.pb.cdim[ext.pair_disjoint_ecol as usize];
            if sub_dim < 0 {
                ctx.gran_data_rejected = true;
                return false;
            }
        }
        let mut need_nn_elems = false;
        if ctx.pb.nn_meas >= 0 {
            let plan = &*ctx.plan;
            let na = plan.naggs.max(0) as usize;
            let mut asrc = [0u8; TWO_MAX_AGGS];
            let mut abin = [false; TWO_MAX_AGGS];
            for j in 0..na {
                asrc[j] = plan.agg[j].src as u8;
                abin[j] = plan.agg[j].has_bin;
            }
            need_nn_elems = two_need_nn_elems(
                &asrc[..na],
                &abin[..na],
                &ext.agg_fclause[..na],
                &ctx.pb.meas[..na],
                &ctx.pb.dist_mode[..na],
                ctx.pb.nn_meas,
                cdr.bin_meas,
                ctx.pb.enum_used,
                has_nn_enum(&ctx.pb, cdr),
            );
        }
        let mut has_null_sub = false;
        if sub_dim >= 0 || need_nn_elems || check_shift {
            let sel_s = opt_slice(sel, nsel as usize);
            let cells = gran.cells;
            for &c in sel_s {
                let grp = pag_group(cdr, cells, c);
                let grpr = &*grp;
                if sub_dim >= 0 && ((grpr.dim_null_mask >> (sub_dim as u32)) & 1) != 0 {
                    if !ext.pair_rollup_ok {
                        ctx.gran_data_rejected = true;
                        return false;
                    }
                    has_null_sub = true;
                }
                if need_nn_elems
                    && (&*pag_measure(grp, ctx.pb.nn_meas)).count_nonnull != grpr.row_count
                {
                    return false;
                }
                if check_shift {
                    let mut val = 0i64;
                    let d0 = if ctx.has_const_month {
                        ctx.const_month as i32
                    } else if ((grpr.dim_null_mask >> (ctx.pb.eb.month_key_dim as u32)) & 1) != 0 {
                        continue;
                    } else if !sift_agg_preagg_cal_value(
                        cd,
                        grp,
                        ctx.pb.eb.month_key_dim,
                        sift_agg_month_unit_stride(ext.month_unit),
                        TWO_PG_DATEOID,
                        true,
                        true,
                        &mut val,
                    ) {
                        return false;
                    } else {
                        val as i32
                    };
                    if !cell_shift_safe(ctx, cd, grp, nmatch, d0) {
                        return false;
                    }
                }
            }
        }
        if has_null_sub
            && !two_preagg_pair_verify_null_sub(
                ctx, o, cd, gran, sel, nsel, sub_dim, subtract, star, &mut *err,
            )
        {
            return false;
        }
        if ctx.pb.comp_cube >= 0 {
            let offer_view = crate::views::OfferView::from_ref(offer);
            let read_rel = crate::two::fill::derived::two_preagg_read_rel(&ctx.pb, offer);
            let read_gen =
                crate::two::core::abi_ops::offer_read_gen(ctx.pb.record.as_ref(), &offer_view);
            let read_slot = stored_slot(ctx.pb.record, offer_view.g());
            if !ctx.shared.is_null() {
                let sc = two_preagg_shared_comp_get(
                    ctx,
                    &*o,
                    cd,
                    read_rel.cast(),
                    read_gen,
                    read_slot,
                    &mut *err,
                );
                let Some(scr) = sc.as_ref() else {
                    return false;
                };
                if err_failed(err) {
                    return false;
                }
                ctx.shared_comp = sc.cast();
                ctx.comp_ix = scr.ix;
            } else {
                let comp_gran = sift_f2pg_two_mcxt_alloc(
                    ptr::null_mut(),
                    size_of::<CPreaggGran>(),
                    0,
                    true,
                    err,
                )
                .cast::<CPreaggGran>();
                if comp_gran.is_null() || err_failed(err) {
                    return false;
                }
                let _ = crate::guard::run_ffi(err, || {
                    sift_f2pg_two_gran_read(
                        read_rel,
                        ctx.pb.pp,
                        ctx.pb.comp_cube,
                        read_slot,
                        true,
                        ptr::null(),
                        comp_gran,
                    )
                });
                if err_failed(err) || (&*comp_gran).ncells == 0 {
                    return false;
                }
                let pb_copy = ctx.pb;
                two_preagg_build_comp_index(&pb_copy, cdr, comp_gran, &mut ctx.comp_ix, &mut *err);
                if err_failed(err) {
                    return false;
                }
            }
        } else {
            ctx.comp_ix = CTwoCompIndex {
                cd: ptr::null(),
                gran: ptr::null(),
                mask: 0,
                _pad: 0,
                slots: ptr::null_mut(),
            };
        }
        true
    }
}
unsafe fn lookup_head(
    dim: *const CSiftStarDim,
    bind: &CTwoLookupKey,
    o: &CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    grp: &CSiftPreaggGroupHdr,
) -> u32 {
    let k = bind.dim;
    unsafe {
        let (valid, key) = if k >= 0 {
            let ku = k as usize;
            let v = ((grp.dim_null_mask >> (ku as u32)) & 1) == 0;
            let key = if v {
                let cdr = &*cd;
                if cdr.dim_kind[ku] == TWO_PDIM_DATE_DAY {
                    i64::from(cell_day(cdr, grp, ku))
                } else {
                    grp.keys[ku]
                }
            } else {
                0
            };
            (v, key)
        } else {
            let Some(z) = opt_slice(bind.zones, (o.g as usize) + 1).get(o.g as usize) else {
                return 0;
            };
            let nrows = crate::abi_readers::gd_nrows(o.gd.cast());
            let v = z.nnull != nrows;
            (v, if v { z.lo_bits as i64 } else { 0 })
        };
        sift_star_probe_i64(dim, key, valid)
    }
}
pub(crate) unsafe fn two_preagg_entity_gran_ok(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
) -> bool {
    if ctx.sp.entity_star.is_null() || ctx.sp.entity_raw_leaf < 0 {
        return true;
    }
    let ekp = &raw mut ctx.pb.entity_key;
    let estar = ctx.sp.entity_star;
    unsafe { lookup_key_gran_ok(ctx, o, &mut *ekp, estar) }
}
pub(crate) fn two_preagg_entity_present(
    ctx: &CTwoPreaggCtx,
    o: &CSiftF2GranOffer,
    grp: &CSiftPreaggGroupHdr,
) -> bool {
    if ctx.sp.entity_star.is_null() || ctx.sp.entity_raw_leaf < 0 {
        return true;
    }
    unsafe {
        let cd = if ctx.pb.entity_key.dim >= 0 {
            &(&*ctx.pb.pp).cube[ctx.pb.cube as usize] as *const _ as *const CSiftPreaggCubeDesc
        } else {
            ptr::null()
        };
        lookup_head(ctx.sp.entity_star, &ctx.pb.entity_key, o, cd, grp) != 0
    }
}
pub(crate) fn two_preagg_lookup_rows(
    ctx: &CTwoPreaggCtx,
    pb: &CTwoPartBind,
    o: &CSiftF2GranOffer,
    grp: &CSiftPreaggGroupHdr,
    first: &mut [u32; TWO_STAR_MAX_DIMS],
) -> bool {
    unsafe {
        let ldims = ctx.ext.as_ref().map_or(0, |e| e.lookup_dims);
        if ldims == 0 {
            return true;
        }
        let cd = pb.pp.as_ref().filter(|_| pb.cube >= 0).map_or(ptr::null(), |p| {
            &p.cube[pb.cube as usize] as *const _ as *const CSiftPreaggCubeDesc
        });
        let pipe = &*(&*ctx.u).pipe;
        let mut m = ldims;
        while m != 0 {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            first[d] = if ctx.sp.lookup_leaf[d] < 0 {
                1
            } else {
                lookup_head(pipe.dim[d], &pb.lookup[d], o, cd, grp)
            };
            if first[d] == 0 {
                return false;
            }
        }
        true
    }
}
fn lookup_row_mult_dim(dim: &CSiftStarDim, r: u32, pay_mask: u32) -> u32 {
    unsafe {
        let nx = opt_slice(dim.next, dim.nrows as usize);
        lookup_row_mult(dim.unique_keys, nx, r, pay_mask, |a, b, pm| {
            sift_two_payload_equal(dim, a, b, pm)
        })
    }
}
pub(crate) fn two_preagg_lookup_init_mult(
    ctx: &mut CTwoPreaggCtx,
    first: &[u32; TWO_STAR_MAX_DIMS],
) {
    ctx.lookup_mult = 1;
    unsafe {
        let Some(ext) = ctx.ext.as_ref() else {
            return;
        };
        let pipe = &*(&*ctx.u).pipe;
        let mut m = ext.lookup_dims;
        while m != 0 {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            ctx.lookup_row[d] = first[d];
            if ((ctx.sp.lookup_expand >> (d as u32)) & 1) != 0 {
                let mult = lookup_row_mult_dim(&*pipe.dim[d], first[d], ext.lookup_group_pay[d]);
                ctx.lookup_dim_mult[d] = mult;
                ctx.lookup_mult *= u64::from(mult);
            } else {
                ctx.lookup_dim_mult[d] = 1;
            }
        }
    }
}
pub(crate) fn two_preagg_lookup_next(
    ctx: &mut CTwoPreaggCtx,
    first: &[u32; TWO_STAR_MAX_DIMS],
) -> bool {
    if ctx.sp.lookup_expand == 0 {
        return false;
    }
    unsafe {
        let pipe = &*(&*ctx.u).pipe;
        let ext = &*ctx.ext;
        let res = lookup_advance_cartesian(
            ctx.sp.lookup_expand,
            first,
            &mut ctx.lookup_row,
            &mut ctx.lookup_dim_mult,
            |d, row1| {
                if row1 == 0 {
                    0
                } else {
                    let dim = &*pipe.dim[d];
                    opt_slice(dim.next, dim.nrows as usize)
                        .get((row1 - 1) as usize)
                        .copied()
                        .unwrap_or(0)
                }
            },
            |d, a, b| {
                let pm = ext.lookup_group_pay[d];
                pm == 0 || sift_two_payload_equal(pipe.dim[d], a, b, pm)
            },
            |d, row1| lookup_row_mult_dim(&*pipe.dim[d], row1, ext.lookup_group_pay[d]),
        );
        if let Some(m) = res {
            ctx.lookup_mult = m;
            true
        } else {
            false
        }
    }
}
pub(crate) unsafe fn two_preagg_comp_count(
    pb: &CTwoPartBind,
    ix: &CTwoCompIndex,
    grp: *const CSiftPreaggGroupHdr,
    agg: usize,
) -> u64 {
    unsafe {
        let cd = &*(&(&*pb.pp).cube[pb.cube as usize] as *const _ as *const CSiftPreaggCubeDesc);
        let fval = pb.filter_code[agg];
        if pb.enum_used {
            let ee = &*super::abi::pag_fact_enum(cd, grp);
            let nn = if has_nn_enum(pb, cd) {
                Some(&*super::abi::pag_fact_enum_nn(cd, grp))
            } else {
                None
            };
            return enum_hash_slot_count(&ee.hash, &ee.cnt, nn, pb.enum_hash[agg]);
        }
        if (pb.comp_is_str && fval == -2) || ix.slots.is_null() {
            return 0;
        }
        let ccd = &*ix.cd;
        let cell_sz = ccd.cell_size();
        let nd = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let sl = opt_slice(ix.slots, (ix.mask as usize) + 1);
        let cells = (&*ix.gran).cells.cast::<u8>();
        let grpr = &*grp;
        comp_index_probe(
            nd,
            pb.comp_filter_dim as usize,
            &pb.comp_dim_map[..nd],
            sl,
            grpr.dim_null_mask,
            &grpr.keys[..nd],
            fval,
            |c| {
                let base = cells.add(c as usize * cell_sz);
                let hdr = &*base.cast::<CSiftPreaggGroupHdr>();
                let cnt = if pb.comp_nn_meas >= 0 {
                    let mp = base
                        .add(144 + (pb.comp_nn_meas as usize) * 48)
                        .cast::<CSiftPreaggMeasure>();
                    (&*mp).count_nonnull
                } else {
                    hdr.row_count
                };
                (hdr.dim_null_mask, hdr.keys, cnt)
            },
        )
    }
}
pub(crate) fn two_preagg_compile_bin_mask(
    cd: &CSiftPreaggCubeDesc,
    bp: &CSiftTwoBinPred,
    mask_out: &mut u8,
) -> bool {
    let want = if bp.want_nonnull { 31 } else { 63 };
    unsafe {
        sift_f2_unnest_bin_mask(
            cd.bin_cut.as_ptr(),
            bp as *const CSiftTwoBinPred,
            want,
            mask_out,
        )
    }
}
pub(crate) unsafe fn two_preagg_verify_month_unit(
    ctx: &mut CTwoPreaggCtx,
    cd: *const CSiftPreaggCubeDesc,
    gran: &CPreaggGran,
    nmatch: u32,
    sel: *const u32,
    nsel: u32,
) -> bool {
    if ctx.ext.is_null() {
        return true;
    }
    unsafe {
        let ext = &*ctx.ext;
        if !ext.has_month || ext.month_unit == TWO_MUNIT_MONTH || ext.month_unit == TWO_MUNIT_DAY {
            return true;
        }
        let stride = sift_agg_month_unit_stride(ext.month_unit);
        let cdr = &*cd;
        let sel_s = opt_slice(sel, nsel as usize);
        let cells = gran.cells;
        for &c in sel_s {
            let grp = pag_group(cdr, cells, c);
            let d0 = if ctx.has_const_month {
                let mut ok = false;
                let d = sift_agg_preagg_cal_start_date(ctx.const_month as i32, stride, &mut ok);
                if !ok {
                    return false;
                }
                d
            } else if (((&*grp).dim_null_mask >> (ctx.pb.eb.month_key_dim as u32)) & 1) != 0 {
                continue;
            } else {
                let mut val = 0i64;
                if !sift_agg_preagg_cal_value(
                    cd,
                    grp,
                    ctx.pb.eb.month_key_dim,
                    stride,
                    TWO_PG_DATEOID,
                    true,
                    true,
                    &mut val,
                ) {
                    return false;
                }
                val as i32
            };
            if ext.month_shifted && !cell_shift_safe(ctx, cd, grp, nmatch, d0) {
                return false;
            }
        }
        true
    }
}
