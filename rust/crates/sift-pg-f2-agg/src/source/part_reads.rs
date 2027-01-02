use crate::common::call_eb;
use crate::consts::SIFT_VET_NONE;
use crate::leaf::pg::{
    CF2AggGran, cd_att_bit, key_row_present, sift_f2as_pg_cdi_changes, sift_f2as_pg_l0_slab_read, sift_f2as_pg_pin_aux,
    sift_f2as_pg_rowbuf_view, sift_f2as_pg_vet_fetch, sift_f2as_pg_vet_mask,
};
use crate::scan::batch::bridge::{CF2AggCtx, CF2AggPart};
use crate::source::pred::CColView;
use crate::stats::vis::part_settled;
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_exec::scan::vet::{SIFT_VET_L0_SLAB, SIFT_VET_UNSETTLED};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::mem::{alloc_typed, alloc_typed_in, palloc_aligned_in_checked};
use sift_pg_f2_storage::storage::abi::granule::CZone;
use sift_pg_f2_storage::storage::abi::structs::{CSiftColSchema, CSiftPartitionEntry};
const SIFT_VET_COL_DELTA: c_int = 5;
use crate::source::read::read_live_rows_impl;
use sift_abi::format::SIFT_ZONE_NONE;
pub(crate) unsafe fn sift_r3_rs_f2agg_slab(
    c: &mut CF2AggCtx,
    e: &CSiftPartitionEntry,
    l0_head: u32,
    px: *const sift_abi::HostPendingIndex,
    sorted: bool,
    leaves: &[c_int],
) -> Result<Option<CF2AggGran>, SiftError> {
    unsafe {
        let ctx = c;
        let f = &*ctx.f;
        let schema = &*ctx.schema.cast::<CSiftColSchema>();
        let ncols = f.ncols().max(1);
        let mut want = vec![false; ncols];
        for &lf in leaves {
            if let Some(slot) = want.get_mut(lf as usize) {
                *slot = true;
            }
        }
        if sorted && !f.spec.sort_cols.is_null() {
            for &sc in opt_slice(f.spec.sort_cols, f.spec.nsort.max(0) as usize) {
                if let Some(slot) = want.get_mut(usize::from(sc)) {
                    *slot = true;
                }
            }
        }
        let mut rb = ptr::null_mut();
        call_eb(|eb| {
            sift_f2as_pg_l0_slab_read(
                &*ctx.index,
                e.part_id,
                Some(e),
                l0_head,
                &mut rb,
                &f.spec,
                ctx.snap.as_ref(),
                Some(&want),
                sorted,
                eb,
            );
        })?;
        if rb.is_null() {
            return Ok(None);
        }
        let rn = (&*rb).n.max(0) as usize;
        let ncols_raw = schema.ncols_raw().max(1) as usize;
        let views = alloc_typed::<CColView>(ncols_raw, true)?;
        let views_sl = opt_slice_mut(views, ncols_raw);
        for &lf in leaves {
            let lfu = lf as usize;
            let v = call_eb(|eb| sift_f2as_pg_rowbuf_view(&*rb, lf, eb))?;
            let r = &*rb;
            let view = &mut views_sl[lfu];
            *view = v;
            if f.key_leaf().get(lfu).copied().unwrap_or(false) {
                let kp = palloc_aligned_in_checked(ptr::null_mut(), rn.max(1), 1, false)?.cast::<bool>();
                let null_col = opt_slice(r.isnull, lfu + 1)[lfu];
                let tag_col = if r.tag.is_null() { ptr::null_mut() } else { opt_slice(r.tag, lfu + 1)[lfu] };
                let tags = opt_slice(tag_col, rn);
                for (row, (dst, &isnull)) in opt_slice_mut(kp, rn).iter_mut().zip(opt_slice(null_col, rn)).enumerate() {
                    *dst = key_row_present(isnull, tags.get(row).copied().unwrap_or(0));
                }
                view.keyp = kp;
            }
        }
        let r = &*rb;
        let words = rn.div_ceil(64) + 1;
        let live = alloc_typed::<u64>(words, false)?;
        read_live_rows_impl(
            opt_slice_mut(live, ((r.n).max(0) as usize).div_ceil(64)),
            r.n,
            None,
            px.as_ref(),
            sift_pg_base::guard::some_slice(r.tid, r.n.max(0) as usize),
            !px.is_null(),
        );
        Ok(Some(CF2AggGran { n: r.n, views, tid: r.tid, live }))
    }
}
pub(crate) fn sift_r3_rs_f2agg_zones(
    ctx: &CF2AggCtx,
    part_state: &CF2AggPart,
    leaf: c_int,
) -> Result<*mut CZone, SiftError> {
    unsafe {
        let pz = call_eb(|eb| sift_f2as_pg_pin_aux(ctx.index, part_state.pin, 3, leaf as u32, eb))?.cast::<CZone>();
        if pz.is_null() {
            return Ok(ptr::null_mut());
        }
        if part_state.cd.is_null() {
            return Ok(pz.cast_mut());
        }
        let ngran = part_state.ngranules;
        let z = alloc_typed_in::<CZone>(part_state.cx, ngran as usize, false)?;
        sift_pg_base::guard::copy_opt(pz, z, ngran as usize);
        let bit = cd_att_bit((leaf + 1) as i16);
        let z_sl = opt_slice_mut(z, ngran as usize);
        for (g, zg) in z_sl.iter_mut().enumerate() {
            let gm = sift_f2as_pg_cdi_changes(part_state.cd, g as u32);
            if !gm.is_null() && ((*gm).attnum_bloom & bit) != 0 {
                zg.flags = SIFT_ZONE_NONE;
            }
        }
        Ok(z)
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_vet(
    c: &mut CF2AggCtx,
    tid: *const u64,
    n: c_int,
    why: c_int,
    mask: *mut u64,
) -> Result<u16, SiftError> {
    unsafe {
        let n_u = n.max(0) as usize;
        call_eb(|eb| {
            sift_f2as_pg_vet_mask(&mut c.vet, opt_slice(tid, n_u), why, opt_slice_mut(mask, n_u.div_ceil(64)), eb)
        })
    }
}
pub(crate) fn f2agg_part_why(c: &mut CF2AggCtx, p: Option<&CF2AggPart>) -> c_int {
    unsafe {
        let Some(part) = p else {
            return SIFT_VET_L0_SLAB as i32;
        };
        let (d, cd) = (part.d, part.cd);
        if part_settled(&c.vet, d.cast::<sift_pg_base::abi::CSiftPartDesc>().as_ref()) {
            return SIFT_VET_NONE;
        }
        if !cd.is_null() { SIFT_VET_COL_DELTA } else { SIFT_VET_UNSETTLED as i32 }
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_fetch(
    c: &mut CF2AggCtx,
    addr: u64,
    attnos: *const i16,
    n: c_int,
    values: *mut u64,
    isnull: *mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let n_u = n.max(0) as usize;
        crate::common::call_eb(|eb| {
            sift_f2as_pg_vet_fetch(
                &mut *(&raw mut c.vet).cast(),
                addr,
                opt_slice(attnos, n_u),
                opt_slice_mut(values, n_u),
                opt_slice_mut(isnull, n_u),
                eb,
            )
        })
    }
}
