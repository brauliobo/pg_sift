use crate::common::{err_failed, err_status, finish_out, host_alloc_in};
use crate::consts::SIFT_VET_NONE;
use crate::leaf::pg::{
    CF2AggGran, SiftF2asPgL0SlabReadArgs, cd_att_bit, key_row_present, sift_f2as_pg_cdi_changes,
    sift_f2as_pg_l0_slab_read, sift_f2as_pg_pin_aux, sift_f2as_pg_rowbuf_view,
    sift_f2as_pg_vet_fetch, sift_f2as_pg_vet_mask,
};
use crate::scan::batch::bridge::{CF2AggCtx, CF2AggPart};
use crate::source::pred::CColView;
use crate::stats::colstat::sift_agg_vis_part_settled;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::scan::vet::{SIFT_VET_L0_SLAB, SIFT_VET_UNSETTLED};
use sift_pg_f2_storage::storage::abi::granule::CZone;
use sift_pg_f2_storage::storage::abi::structs::{CSiftColSchema, CSiftPartitionEntry};
const SIFT_VET_COL_DELTA: c_int = 5;
use crate::source::read::read_live_rows_impl;
use sift_abi::format::SIFT_ZONE_NONE;
pub(crate) struct SiftR3RsF2aggSlabArgs<'a0> {
    pub(crate) c: *mut c_void,
    pub(crate) e: *const CSiftPartitionEntry,
    pub(crate) l0_head: u32,
    pub(crate) px: *const sift_abi::HostPendingIndex,
    pub(crate) sorted: bool,
    pub(crate) leaves: *const c_int,
    pub(crate) nleaves: c_int,
    pub(crate) out: *mut CF2AggGran,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_rs_f2agg_slab(
    SiftR3RsF2aggSlabArgs {
        c,
        e,
        l0_head,
        px,
        sorted,
        leaves,
        nleaves,
        out,
        err,
    }: SiftR3RsF2aggSlabArgs<'_>,
) -> SiftStatus {
    let ctx = c.cast::<CF2AggCtx>();

    unsafe {
        let index = (*ctx).index.cast::<c_void>();
        let snap = (*ctx).snap.cast::<c_void>();
        let f = { &*(*ctx).f };
        let schema = { &*(*ctx).schema.cast::<CSiftColSchema>() };
        let ncols = f.ncols.max(1) as usize;
        let mut want = vec![false; ncols];
        for i in 0..nleaves.max(0) as usize {
            let lf = (*leaves.add(i)) as usize;
            if lf < ncols {
                want[lf] = true;
            }
        }
        if sorted && !f.spec.sort_cols.is_null() {
            for k in 0..f.spec.nsort.max(0) as usize {
                let sc = usize::from(*f.spec.sort_cols.add(k));
                if sc < ncols {
                    want[sc] = true;
                }
            }
        }
        let mut rb = ptr::null_mut();
        let _ = sift_f2as_pg_l0_slab_read(SiftF2asPgL0SlabReadArgs {
            rel: index.cast(),
            pid: (*e).part_id,
            e,
            l0_head,
            rb_io: &mut rb,
            spec: &f.spec,
            snap: snap.cast(),
            want: want.as_ptr(),
            sort_rb: sorted,
            err,
        });
        if err_failed(err) || rb.is_null() {
            return err_status(err);
        }
        let r = &*rb;
        let rn = r.n.max(0) as usize;
        let views = host_alloc_in(
            ptr::null_mut(),
            (schema.ncols.max(1) as usize) * size_of::<CColView>(),
            8,
            true,
        )
        .cast::<CColView>();
        for &lf in sift_pg_base::guard::opt_slice(leaves, nleaves.max(0) as usize) {
            let lfu = lf as usize;
            let v = sift_f2as_pg_rowbuf_view(rb, lf, err);
            sift_pg_base::try_status!(err_status(err));
            *views.add(lfu) = v;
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
                (*views.add(lfu)).keyp = kp;
            }
        }
        let words = rn.div_ceil(64) + 1;
        let live = host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, false).cast::<u64>();
        read_live_rows_impl(live, r.n, ptr::null(), px, r.tid, !px.is_null());
        *out = CF2AggGran {
            n: r.n,
            views,
            tid: r.tid,
            live,
        };
        err_status(err)
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_zones(
    c: *mut c_void,
    p: *const c_void,
    leaf: c_int,
    out: &mut *mut CZone,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let part_state = p.cast::<CF2AggPart>();

    unsafe {
        let index = (*c.cast::<CF2AggCtx>()).index.cast::<c_void>();
        let pin = (*part_state).pin;
        let pz = (sift_f2as_pg_pin_aux(index.cast(), pin, 3, leaf as u32, err)).cast::<CZone>();
        if err_failed(err) || pz.is_null() {
            return finish_out(out, err, ptr::null_mut());
        }
        let cd = (*part_state).cd;
        if cd.is_null() {
            return finish_out(out, err, pz.cast_mut());
        }
        let pcx = (*part_state).cx;
        let ngran = (*part_state).ngranules;
        let z =
            (host_alloc_in(pcx, (ngran as usize) * size_of::<CZone>(), 8, false)).cast::<CZone>();
        ptr::copy_nonoverlapping(pz, z, ngran as usize);
        let bit = cd_att_bit((leaf + 1) as i16);
        for g in 0..ngran {
            let gm = sift_f2as_pg_cdi_changes(cd, g);
            if !gm.is_null() && ((*gm).attnum_bloom & bit) != 0 {
                (*z.add(g as usize)).flags = SIFT_ZONE_NONE;
            }
        }
        finish_out(out, err, z)
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_vet(
    c: *mut c_void,
    tid: *const u64,
    n: c_int,
    why: c_int,
    mask: *mut u64,
    out: &mut u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let vet = (&raw mut (*c.cast::<CF2AggCtx>()).vet).cast::<c_void>();
        let r = sift_f2as_pg_vet_mask(vet, tid, n, why, mask, err);
        finish_out(out, err, r)
    }
}
pub(crate) unsafe fn f2agg_part_why(c: *mut c_void, p: *const c_void) -> c_int {
    let part_state = p.cast::<CF2AggPart>();
    unsafe {
        if p.is_null() {
            return SIFT_VET_L0_SLAB as i32;
        }
        let d = { (*part_state).d.cast::<c_void>() };
        let vet = (&raw mut (*c.cast::<CF2AggCtx>()).vet).cast::<c_void>();
        if sift_agg_vis_part_settled(vet, d) {
            return SIFT_VET_NONE;
        }
        let cd = { (*part_state).cd.cast::<c_void>() };
        if !cd.is_null() {
            SIFT_VET_COL_DELTA
        } else {
            SIFT_VET_UNSETTLED as i32
        }
    }
}
pub(crate) struct SiftR3RsF2aggFetchArgs<'a0, 'a1> {
    pub(crate) c: *mut c_void,
    pub(crate) addr: u64,
    pub(crate) attnos: *const i16,
    pub(crate) n: c_int,
    pub(crate) values: *mut u64,
    pub(crate) isnull: *mut bool,
    pub(crate) out: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_rs_f2agg_fetch(
    SiftR3RsF2aggFetchArgs {
        c,
        addr,
        attnos,
        n,
        values,
        isnull,
        out,
        err,
    }: SiftR3RsF2aggFetchArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let vet = (&raw mut (*c.cast::<CF2AggCtx>()).vet).cast::<c_void>();
        let ok = sift_f2as_pg_vet_fetch(vet, addr, attnos, n, values, isnull, err);
        finish_out(out, err, ok)
    }
}
