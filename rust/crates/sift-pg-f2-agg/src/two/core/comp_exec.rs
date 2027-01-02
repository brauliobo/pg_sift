use super::abi::{
    CInterval, CSiftTwoBinPred, CTwoCompIndex, CTwoLookupKey, CTwoPartBind, CTwoPreaggCtx, TWO_MAX_AGGS, TWO_MUNIT_DAY,
    TWO_MUNIT_MONTH, TWO_PDIM_DATE_DAY, TWO_PG_DATEOID, TWO_STAR_MAX_DIMS, TWO_ZONE_KEY_ALL_PRESENT,
    TWO_ZONE_KEY_EXACT, cell_day, stored_slot, zone_has_int_range,
};
use super::comp::*;
use super::pg::sift_f2pg_two_set_covers_i64;
use crate::map::cohort_kmap::two_preagg_pair_verify_null_sub;

use crate::preagg::cells::view::PreaggCells;
use crate::preagg::dist::{sift_agg_preagg_cal_value, sift_agg_preagg_read_zones};
use crate::preagg::elem::range::cell_rows;
use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS, cal_start_date_inner};
use crate::preagg::scope::CSiftPreaggGroupHdr;
use crate::two::shared::cache::two_preagg_shared_comp_get;
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggReadSpec;
use sift_pg_f2_storage::storage::preagg::v2_read::section::PreaggSection;

use core::ffi::c_int;
use core::ptr;
use sift_f2_agg::two_preagg::comp_exec::{
    comp_index_build, comp_index_probe, comp_index_table_size, enum_hash_slot_count, lookup_advance_cartesian,
    lookup_row_mult, two_need_nn_elems,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_tail_ffi::sift_agg_rdim_shift_interval;
use sift_pg_agg_exec::compat::execution_kernels::unnest_leaf_ffi::{sift_agg_month_unit_stride, sift_agg_shift_date};
use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
use sift_pg_agg_plan::plan::star::probe::sift_star_probe_i64;
use sift_pg_agg_plan::plan::star::push::sift_star_push;
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_scope::scope::unnest::core::sift_f2_unnest_bin_mask;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::compact::hybrid::ops::CSiftZone;
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
fn zone_key_ok(
    bind: &crate::preagg::elem::CSiftPreaggPredBind,
    o: &GranuleOffer<'_>,
    phys: c_int,
    zones: &mut Option<ptr::NonNull<CSiftZone>>,
    done: &mut bool,
    membership: Option<&CSiftStarDim>,
) -> Result<bool, sift_host::SiftError> {
    if phys < 0 {
        return Ok(true);
    }
    unsafe {
        if o.gd().is_none() || sift_f2_exc_has(bind.exc.cast(), bind.nexc, o.g(), phys) {
            return Ok(false);
        }
        if !*done {
            *zones = sift_agg_preagg_read_zones(o, phys)?
                .filter(|zs| !zs.is_empty())
                .and_then(|zs| ptr::NonNull::new(zs.as_ptr().cast_mut().cast()));
            *done = true;
        }
        let Some(base) = *zones else { return Ok(false) };
        let z = base.add(o.g() as usize).as_ref();
        let nrows = o.granule_rows();
        if z.nnull == nrows {
            return Ok(true);
        }
        if z.nnull != 0 || !zone_has_int_range(z) {
            return Ok(false);
        }
        let (zmin, zmax) = (z.lo_bits as i64, z.hi_bits as i64);
        if zmin == zmax {
            return Ok(true);
        }
        if let Some(membership) = membership.filter(|m| m.shape.nkeys == 1) {
            let push = sift_star_push(membership, 0);
            return Ok(push.kind == SSP_EXACT
                && sift_f2pg_two_set_covers_i64(
                    sift_pg_base::guard::opt_slice(push.keys, push.nkeys as usize),
                    zmin,
                    zmax,
                ));
        }
        Ok(false)
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) two_preagg_build_comp_index(pb: &CTwoPartBind, cd: &CSiftPreaggCubeDesc, comp_gran: &CPreaggGran, out: &mut CTwoCompIndex,) -> Result<(), sift_host::SiftError> => {
    {
        let ccd_ptr = &(&*pb.pp).cube[pb.comp_cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        let (ccd, cg) = (&*ccd_ptr, comp_gran);
        let size = comp_index_table_size(cg.ncells);
        let slots = sift_pg_base::pg::mem::alloc_typed::<i32>(size as usize, false)?;
        let cells = PreaggCells::new(cg, ccd);
        let nd = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let sl = opt_slice_mut(slots, size as usize);

        comp_index_build(cg.ncells, nd, pb.comp_filter_dim as usize, &pb.comp_dim_map[..nd], sl, |c| {
            let hdr = cells.get(c).header();
            (hdr.row_count, hdr.dim_null_mask, hdr.keys)
        });
        *out = CTwoCompIndex { cd: ccd_ptr, gran: comp_gran, mask: size - 1, _pad: 0, slots };
    }
    Ok(())
    };
}
crate::scan::pg_safe_fns! {
    cell_shift_safe(ctx: &mut CTwoPreaggCtx, cd: &CSiftPreaggCubeDesc, grp: &CSiftPreaggGroupHdr, nmatch: u32, d0: i32,) -> bool => {
    {
        let ext = &*ctx.ext;
        if ext.month_iv_pay < 0 {
            return sift_agg_shift_date(d0, &ext.month_const_iv as *const CInterval, ptr::null_mut());
        }
        let Some(rdim) = ctx.range_table() else {
            return true;
        };
        let mut nm = nmatch;
        if ctx.use_month_cells {
            let date = ctx.pb.eb.range_month_dim;
            if date >= 0 && ((grp.dim_null_mask >> (date as u32)) & 1) != 0 {
                return true;
            }
            let pays = &ctx.rpay[..(&*ctx.outer_spec).keys.len()];
            let Some(n) = cell_rows(rdim, cd, grp, date, Some(pays), ctx.match_rows.slots()) else {
                return false;
            };
            nm = n;
        }
        for &row in ctx.match_rows.first(nm) {
            let mut iv = CInterval::default();
            if sift_agg_rdim_shift_interval(rdim.as_raw(), ext.month_iv_pay, row, &mut iv as *mut CInterval)
                && !sift_agg_shift_date(d0, &iv as *const CInterval, ptr::null_mut())
            {
                return false;
            }
        }
        true
    }
    };
}
pub(crate) fn two_preagg_verify_ext_gran(
    ctx: &mut CTwoPreaggCtx,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    gran: &CPreaggGran,
    nmatch: u32,
    sel: &[u32],
    subtract: bool,
    star: Option<&SiftPreaggReadSpec>,
    shared_comp: &mut Option<std::rc::Rc<crate::two::shared::cache::TwoSharedComp>>,
) -> Result<bool, sift_host::SiftError> {
    ctx.null_sub_zero_mask = ptr::null_mut();
    ctx.null_sub_overrides = ptr::null();
    ctx.null_sub_noverrides = 0;
    if ctx.ext.is_null() {
        return Ok(true);
    }
    unsafe {
        let (ext, offer, cdr) = (&*ctx.ext, o, cd);
        let check_shift = ext.has_month && ext.month_shifted;
        let pb = &mut ctx.pb;
        for i in 0..(&*ctx.outer_spec).keys.len() {
            if !zone_key_ok(&pb.pbind, o, pb.attr_zleaf[i], &mut pb.attr_zones[i], &mut pb.attr_zones_done[i], None)? {
                return Ok(false);
            }
        }
        for i in 0..ext.n_spine_keys.max(0) as usize {
            if !zone_key_ok(
                &pb.pbind,
                o,
                pb.spine_attr_zleaf[i],
                &mut pb.spine_attr_zones[i],
                &mut pb.spine_attr_zones_done[i],
                None,
            )? {
                return Ok(false);
            }
        }
        let mut m = ext.lookup_dims;
        while m != 0 {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            let key = &mut pb.lookup[d];
            if ctx.sp.lookup_leaf[d] >= 0
                && !zone_key_ok(&pb.pbind, o, key.zleaf, &mut key.zones, &mut key.zones_done, None)?
            {
                return Ok(false);
            }
        }
        let key = &mut pb.entity_key;
        if !zone_key_ok(&pb.pbind, o, key.zleaf, &mut key.zones, &mut key.zones_done, ctx.sp.entity_star.as_ref())? {
            return Ok(false);
        }
        if ctx.pb.mapped_zleaf >= 0 {
            if offer.gd().is_none() {
                return Ok(false);
            }
            if !ctx.pb.mapped_zones_done {
                ctx.pb.mapped_zones = sift_agg_preagg_read_zones(o, ctx.pb.mapped_zleaf)?
                    .map_or(core::ptr::null(), <[_]>::as_ptr)
                    .cast::<CSiftZone>();
                ctx.pb.mapped_zones_done = true;
            }
            let Some(mz) = opt_slice(ctx.pb.mapped_zones, (offer.g() as usize) + 1).get(offer.g() as usize) else {
                return Ok(false);
            };
            let want = TWO_ZONE_KEY_EXACT | TWO_ZONE_KEY_ALL_PRESENT;
            if (mz.flags & want) != want {
                return Ok(false);
            }
        }
        let mut sub_dim = -1;
        if ext.pair_disjoint_ecol >= 0 {
            sub_dim = ctx.pb.cdim[ext.pair_disjoint_ecol as usize];
            if sub_dim < 0 {
                ctx.gran_data_rejected = true;
                return Ok(false);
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
                &ctx.pb.aggs[..na],
                ctx.pb.nn_meas,
                cdr.bin_meas,
                ctx.pb.enum_used,
                has_nn_enum(&ctx.pb, cdr),
            );
        }
        let mut has_null_sub = false;
        if sub_dim >= 0 || need_nn_elems || check_shift {
            let cells = PreaggCells::new(gran, cdr);
            for &c in sel {
                let grp = cells.get(c).header();

                if sub_dim >= 0 && ((grp.dim_null_mask >> (sub_dim as u32)) & 1) != 0 {
                    if !ext.pair_rollup_ok {
                        ctx.gran_data_rejected = true;
                        return Ok(false);
                    }
                    has_null_sub = true;
                }
                if need_nn_elems && cells.get(c).measure(ctx.pb.nn_meas).count_nonnull != grp.row_count {
                    return Ok(false);
                }
                if check_shift {
                    let mut val = 0i64;
                    let d0 = if ctx.has_const_month {
                        ctx.const_month as i32
                    } else if ((grp.dim_null_mask >> (ctx.pb.eb.month_key_dim as u32)) & 1) != 0 {
                        continue;
                    } else if !sift_agg_preagg_cal_value(
                        cdr,
                        grp,
                        ctx.pb.eb.month_key_dim,
                        sift_agg_month_unit_stride(ext.month_unit),
                        TWO_PG_DATEOID,
                        true,
                        true,
                        &mut val,
                    ) {
                        return Ok(false);
                    } else {
                        val as i32
                    };
                    if !cell_shift_safe(ctx, cd, grp, nmatch, d0) {
                        return Ok(false);
                    }
                }
            }
        }
        if has_null_sub
            && !two_preagg_pair_verify_null_sub(
                ctx,
                o,
                cd,
                &*gran,
                sel,
                sub_dim,
                subtract,
                star.map_or(ptr::null(), ptr::from_ref),
            )?
        {
            return Ok(false);
        }
        if ctx.pb.comp_cube >= 0 {
            let offer_view = offer;
            let read_rel = crate::two::fill::derived::two_preagg_read_rel(&ctx.pb, offer);
            let read_gen = crate::two::core::abi_ops::offer_read_gen(ctx.pb.record.as_ref(), &offer_view);
            let read_slot = stored_slot(ctx.pb.record.as_ref(), offer_view.g());
            if !ctx.shared.is_null() {
                let sc = two_preagg_shared_comp_get(ctx, o, cd, read_rel, read_gen, read_slot)?;
                let Some(sc) = sc else {
                    return Ok(false);
                };
                ctx.comp_ix = sc.ix;
                *shared_comp = Some(sc);
            } else {
                let comp_gran = sift_pg_base::pg::mem::alloc_typed::<CPreaggGran>(1, false)?;
                comp_gran.write(PreaggSection::new(read_rel, &*ctx.pb.pp).granule(
                    ctx.pb.comp_cube,
                    read_slot,
                    true,
                    None,
                )?);
                if (*comp_gran).ncells == 0 {
                    return Ok(false);
                }
                let pb_copy = ctx.pb;
                two_preagg_build_comp_index(&pb_copy, cdr, &*comp_gran, &mut ctx.comp_ix)?;
            }
        } else {
            ctx.comp_ix =
                CTwoCompIndex { cd: ptr::null(), gran: ptr::null(), mask: 0, _pad: 0, slots: ptr::null_mut() };
        }
        Ok(true)
    }
}
crate::scan::pg_safe_fns! {
    lookup_head(dim: &CSiftStarDim, bind: &CTwoLookupKey, o: &GranuleOffer<'_>, pb: &CTwoPartBind, grp: &CSiftPreaggGroupHdr,) -> u32 => {
    let k = bind.dim;
    {
        let (valid, key) = if k >= 0 {
            let ku = k as usize;
            let v = ((grp.dim_null_mask >> (ku as u32)) & 1) == 0;
            let key = if v {
                let cdr = &*ptr::from_ref(&(*pb.pp).cube[pb.cube as usize]).cast::<CSiftPreaggCubeDesc>();
                if cdr.dim_kind[ku] == TWO_PDIM_DATE_DAY { i64::from(cell_day(cdr, grp, ku)) } else { grp.keys[ku] }
            } else {
                0
            };
            (v, key)
        } else {
            let Some(z) = bind.zones.map(|z| z.add(o.g() as usize).as_ref()) else {
                return 0;
            };
            let nrows = o.granule_rows();
            let v = z.nnull != nrows;
            (v, if v { z.lo_bits as i64 } else { 0 })
        };
        sift_star_probe_i64(dim, key, valid)
    }
    };
}
pub(crate) fn two_preagg_entity_gran_ok(
    ctx: &mut CTwoPreaggCtx,
    o: &GranuleOffer<'_>,
) -> Result<bool, sift_host::SiftError> {
    let Some(entity_star) = ctx.entity_star().filter(|_| ctx.sp.entity_raw_leaf >= 0) else {
        return Ok(true);
    };
    let mut key = ctx.pb.entity_key;
    let res = zone_key_ok(&ctx.pb.pbind, o, key.zleaf, &mut key.zones, &mut key.zones_done, Some(entity_star));
    ctx.pb.entity_key = key;
    res
}
pub(crate) fn two_preagg_entity_present(ctx: &CTwoPreaggCtx, o: &GranuleOffer<'_>, grp: &CSiftPreaggGroupHdr) -> bool {
    let Some(entity_star) = ctx.entity_star().filter(|_| ctx.sp.entity_raw_leaf >= 0) else {
        return true;
    };
    lookup_head(entity_star, &ctx.pb.entity_key, o, &ctx.pb, grp) != 0
}
pub(crate) fn two_preagg_lookup_rows(
    ctx: &CTwoPreaggCtx,
    pb: &CTwoPartBind,
    o: &GranuleOffer<'_>,
    grp: &CSiftPreaggGroupHdr,
    first: &mut [u32; TWO_STAR_MAX_DIMS],
) -> bool {
    let ldims = ctx.ext().map_or(0, |e| e.lookup_dims);
    if ldims == 0 {
        return true;
    }
    let pipe = ctx.pipe();
    let mut m = ldims;
    while m != 0 {
        let d = m.trailing_zeros() as usize;
        m &= m - 1;
        first[d] = if ctx.sp.lookup_leaf[d] < 0 { 1 } else { lookup_head(pipe.dim(d), &pb.lookup[d], o, pb, grp) };
        if first[d] == 0 {
            return false;
        }
    }
    true
}
crate::scan::pg_safe_fns! {
    lookup_row_mult_dim(dim: &CSiftStarDim, r: u32, pay_mask: u32) -> u32 => {
    let rows = { dim.rows() };
    lookup_row_mult(dim.unique_keys, rows.links(), r, pay_mask, |a, b, mask| {
        rows.same_payload(a as usize, b as usize, mask)
    })
    };
}
pub(crate) fn two_preagg_lookup_init_mult(ctx: &mut CTwoPreaggCtx, first: &[u32; TWO_STAR_MAX_DIMS]) {
    ctx.lookup_mult = 1;
    let Some(ext) = ctx.ext() else {
        return;
    };
    let pipe = ctx.pipe();
    let expand = ctx.sp.lookup_expand;
    let mut lookup_row = ctx.lookup_row;
    let mut lookup_dim_mult = ctx.lookup_dim_mult;
    let mut lookup_mult = 1u64;
    let mut m = ext.lookup_dims;
    while m != 0 {
        let d = m.trailing_zeros() as usize;
        m &= m - 1;
        lookup_row[d] = first[d];
        if ((expand >> (d as u32)) & 1) != 0 {
            let mult = lookup_row_mult_dim(pipe.dim(d), first[d], ext.lookup_group_pay[d]);
            lookup_dim_mult[d] = mult;
            lookup_mult *= u64::from(mult);
        } else {
            lookup_dim_mult[d] = 1;
        }
    }
    ctx.lookup_row = lookup_row;
    ctx.lookup_dim_mult = lookup_dim_mult;
    ctx.lookup_mult = lookup_mult;
}
pub(crate) fn two_preagg_lookup_next(ctx: &mut CTwoPreaggCtx, first: &[u32; TWO_STAR_MAX_DIMS]) -> bool {
    let expand = ctx.sp.lookup_expand;
    if expand == 0 {
        return false;
    }
    let Some(ext) = ctx.ext() else {
        return false;
    };
    let pipe = ctx.pipe();
    let mut lookup_row = ctx.lookup_row;
    let mut lookup_dim_mult = ctx.lookup_dim_mult;
    let res = lookup_advance_cartesian(
        expand,
        first,
        &mut lookup_row,
        &mut lookup_dim_mult,
        |d, row1| StarDimView::new(pipe.dim(d)).next_row(row1),
        |d, a, b| {
            let pm = ext.lookup_group_pay[d];
            pm == 0 || StarDimView::new(pipe.dim(d)).same_payload(pm, a, b)
        },
        |d, row1| lookup_row_mult_dim(pipe.dim(d), row1, ext.lookup_group_pay[d]),
    );
    ctx.lookup_row = lookup_row;
    ctx.lookup_dim_mult = lookup_dim_mult;
    if let Some(m) = res {
        ctx.lookup_mult = m;
        true
    } else {
        false
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) two_preagg_comp_count(pb: &CTwoPartBind, ix: &CTwoCompIndex, stored: crate::preagg::cells::view::StoredCell<'_>, agg: usize,) -> u64 => {
    {
        let cd = stored.cube();
        let fval = pb.filter_code[agg];
        if pb.enum_used {
            let ee = stored.values();
            let nn = has_nn_enum(pb, cd).then(|| stored.values_with_measure());
            return enum_hash_slot_count(&ee.hash, &ee.rows, nn.as_ref(), pb.aggs[agg].enum_hash);
        }
        if (pb.comp_is_str && fval == -2) || ix.slots.is_null() {
            return 0;
        }
        let cells = PreaggCells::new(&*ix.gran, &*ix.cd);
        let nd = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let sl = opt_slice(ix.slots, (ix.mask as usize) + 1);
        let grpr = stored.header();
        comp_index_probe(
            nd,
            pb.comp_filter_dim as usize,
            &pb.comp_dim_map[..nd],
            sl,
            grpr.dim_null_mask,
            &grpr.keys[..nd],
            fval,
            |c| {
                let hdr = cells.get(c);
                let cnt = if pb.comp_nn_meas >= 0 { hdr.measure(pb.comp_nn_meas).count_nonnull } else { hdr.row_count };
                (hdr.dim_null_mask, hdr.keys, cnt)
            },
        )
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) two_preagg_compile_bin_mask(cd: &CSiftPreaggCubeDesc, bp: &CSiftTwoBinPred, mask_out: &mut u8) -> bool => {
    let want = if bp.want_nonnull { 31 } else { 63 };
    { sift_f2_unnest_bin_mask(cd.bin_cut.as_ptr(), bp as *const CSiftTwoBinPred, want, mask_out) }
    };
}
pub(crate) fn two_preagg_verify_month_unit(
    ctx: &mut CTwoPreaggCtx,
    cd: &CSiftPreaggCubeDesc,
    gran: &CPreaggGran,
    nmatch: u32,
    sel: &[u32],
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
        let cdr = cd;

        let cells = PreaggCells::new(gran, cdr);
        for &c in sel {
            let grp = cells.get(c).header();
            let d0 = if ctx.has_const_month {
                let Some(d) = cal_start_date_inner(ctx.const_month as i32, stride) else { return false };
                d
            } else if ((grp.dim_null_mask >> (ctx.pb.eb.month_key_dim as u32)) & 1) != 0 {
                continue;
            } else {
                let mut val = 0i64;
                if !sift_agg_preagg_cal_value(
                    cdr,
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
