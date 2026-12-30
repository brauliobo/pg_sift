use crate::common::{call_eb, host_alloc_in};
use crate::consts::SIFT_VET_NONE;
use crate::leaf::pg::{
    CF2AggGran, cd_att_bit, key_row_present, sift_f2as_pg_cdi_changes, sift_f2as_pg_l0_slab_read,
    sift_f2as_pg_pin_aux, sift_f2as_pg_rowbuf_view, sift_f2as_pg_vet_fetch, sift_f2as_pg_vet_mask,
};
use crate::scan::batch::bridge::{CF2AggCtx, CF2AggPart};
use crate::source::pred::CColView;
use crate::stats::colstat::sift_agg_vis_part_settled;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_host::SiftError;
use sift_pg_agg_exec::scan::vet::{SIFT_VET_L0_SLAB, SIFT_VET_UNSETTLED};
use sift_pg_f2_storage::storage::abi::granule::CZone;
use sift_pg_f2_storage::storage::abi::structs::{CSiftColSchema, CSiftPartitionEntry};
const SIFT_VET_COL_DELTA: c_int = 5;
use crate::source::read::read_live_rows_impl;
use sift_abi::format::SIFT_ZONE_NONE;
pub(crate) unsafe fn sift_r3_rs_f2agg_slab(
    c: *mut CF2AggCtx,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
    px: *const sift_abi::HostPendingIndex,
    sorted: bool,
    leaves: &[c_int],
) -> Result<Option<CF2AggGran>, SiftError> {
    unsafe {
        let ctx = &*c;
        let f = &*ctx.f;
        let schema = &*ctx.schema.cast::<CSiftColSchema>();
        let ncols = f.ncols.max(1) as usize;
        let mut want = vec![false; ncols];
        for &lf in leaves {
            if let Some(slot) = want.get_mut(lf as usize) {
                *slot = true;
            }
        }
        if sorted && !f.spec.sort_cols.is_null() {
            for &sc in
                sift_pg_base::guard::opt_slice(f.spec.sort_cols, f.spec.nsort.max(0) as usize)
            {
                if let Some(slot) = want.get_mut(usize::from(sc)) {
                    *slot = true;
                }
            }
        }
        let mut rb = ptr::null_mut();
        call_eb(|eb| {
            sift_f2as_pg_l0_slab_read(
                ctx.index,
                (*e).part_id,
                e,
                l0_head,
                &mut rb,
                &f.spec,
                ctx.snap,
                want.as_ptr(),
                sorted,
                eb,
            );
        })?;
        if rb.is_null() {
            return Ok(None);
        }
        let rn = (&*rb).n.max(0) as usize;
        let views = host_alloc_in(
            ptr::null_mut(),
            (schema.ncols.max(1) as usize) * size_of::<CColView>(),
            8,
            true,
        )
        .cast::<CColView>();
        for &lf in leaves {
            let lfu = lf as usize;
            let v = call_eb(|eb| sift_f2as_pg_rowbuf_view(rb, lf, eb))?;
            let r = &*rb;
            let view = &mut *views.add(lfu);
            *view = v;
            if !f.key_leaf.is_null() && *f.key_leaf.add(lfu) {
                let kp = host_alloc_in(ptr::null_mut(), rn.max(1), 1, false).cast::<bool>();
                let null_col = *r.isnull.add(lfu);
                let tag_col = if !r.tag.is_null() {
                    *r.tag.add(lfu)
                } else {
                    ptr::null_mut()
                };
                for (row, &isnull) in sift_pg_base::guard::opt_slice(null_col, rn)
                    .iter()
                    .enumerate()
                {
                    let tg = if !tag_col.is_null() {
                        *tag_col.add(row)
                    } else {
                        0
                    };
                    *kp.add(row) = key_row_present(isnull, tg);
                }
                view.keyp = kp;
            }
        }
        let r = &*rb;
        let words = rn.div_ceil(64) + 1;
        let live = host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, false).cast::<u64>();
        read_live_rows_impl(live, r.n, ptr::null(), px, r.tid, !px.is_null());
        Ok(Some(CF2AggGran {
            n: r.n,
            views,
            tid: r.tid,
            live,
        }))
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_zones(
    ctx: &CF2AggCtx,
    part_state: &CF2AggPart,
    leaf: c_int,
) -> Result<*mut CZone, SiftError> {
    unsafe {
        let pz = call_eb(|eb| sift_f2as_pg_pin_aux(ctx.index, part_state.pin, 3, leaf as u32, eb))?
            .cast::<CZone>();
        if pz.is_null() {
            return Ok(ptr::null_mut());
        }
        if part_state.cd.is_null() {
            return Ok(pz.cast_mut());
        }
        let ngran = part_state.ngranules;
        let z = host_alloc_in(
            part_state.cx,
            (ngran as usize) * size_of::<CZone>(),
            8,
            false,
        )
        .cast::<CZone>();
        sift_pg_base::guard::copy_opt(pz, z, ngran as usize);
        let bit = cd_att_bit((leaf + 1) as i16);
        for g in 0..ngran {
            let gm = sift_f2as_pg_cdi_changes(part_state.cd, g);
            if !gm.is_null() && ((*gm).attnum_bloom & bit) != 0 {
                (*z.add(g as usize)).flags = SIFT_ZONE_NONE;
            }
        }
        Ok(z)
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_vet(
    c: *mut CF2AggCtx,
    tid: *const u64,
    n: c_int,
    why: c_int,
    mask: *mut u64,
) -> Result<u16, SiftError> {
    unsafe {
        let vet = (&raw mut (*c).vet).cast();
        call_eb(|eb| sift_f2as_pg_vet_mask(vet, tid, n, why, mask, eb))
    }
}
pub(crate) unsafe fn f2agg_part_why(c: *mut CF2AggCtx, p: *const CF2AggPart) -> c_int {
    unsafe {
        let Some(part) = p.as_ref() else {
            return SIFT_VET_L0_SLAB as i32;
        };
        let (d, cd) = (part.d, part.cd);
        let vet = (&raw mut (*c).vet).cast::<u8>();
        if sift_agg_vis_part_settled(vet.cast(), d.cast()) {
            return SIFT_VET_NONE;
        }
        if !cd.is_null() {
            SIFT_VET_COL_DELTA
        } else {
            SIFT_VET_UNSETTLED as i32
        }
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_fetch(
    c: *mut CF2AggCtx,
    addr: u64,
    attnos: *const i16,
    n: c_int,
    values: *mut u64,
    isnull: *mut bool,
    out: &mut bool,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let vet = (&raw mut (*c).vet).cast();
        let ok = sift_f2as_pg_vet_fetch(vet, addr, attnos, n, values, isnull, err);
        crate::common::write_out(out, err, ok)
    }
}
