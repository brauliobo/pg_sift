pub(crate) use self::tail::merge_dv_image;
pub mod tail;
pub use self::tail::{
    dv_settle_part_impl, sift_r3_dv_extents, sift_r3_dv_extents_push, sift_r3_dv_gran_bits, sift_r3_dv_read_masks,
    sift_r3_dv_read_stream, sift_r3_dv_release, with_dv_image,
};
use super::*;
use crate::f2::storage::abi::base::{CExtent, CGranuleDesc, CPartDesc};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::common::{corrupt_err, scope_alloc, scope_free};
use crate::f2::storage::l0::delvec::dv_delta::dvd_read_granule_impl;
use crate::f2::storage::l0::delvec::write::{CDvBuilder, dvb_finish_impl, dvb_gran_impl, dvb_raw_impl, serialize_dv};
use crate::manifest::pg_io::pg_call_res;
use crate::storage::l0::delvec::dv::*;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::pg::xact;
pub fn sift_dv_granule(dv: &CDv, granule: u32) -> Option<&CDvGran> {
    let grans = dv_grans(dv);
    grans.binary_search_by_key(&granule, |g| g.granule_id).ok().map(|i| &grans[i])
}
pub fn sift_dv_ndead(dv: &CDv) -> u64 {
    dv_grans(dv).iter().map(|g| g.ndead as u64).sum()
}
pub fn sift_dv_find(g: &CDvGran, row: u16) -> Option<CDvXmaxEntry> {
    let i = gran_rows(g).binary_search(&row).ok()?;
    Some(gran_xmaxs(g).get(i).copied().unwrap_or(CDvXmaxEntry { xmax: 0, cmax: 0 }))
}
pub fn sift_dv_settle_due(d: &CPartDesc, horizon: u64) -> bool {
    let (dv_blk, flags, dv_max_xid) = (d.dv_blk, d.flags, d.dv_max_xid);
    dv_blk != INVALID_BLOCK_NUMBER
        && (fxid_is_valid(dv_max_xid) || (flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) == 0)
        && (!fxid_is_valid(dv_max_xid) || fxid_precedes(dv_max_xid, horizon))
}
pub fn sift_dv_gran_free(g: &mut CDvGran) {
    unsafe {
        let g = &*g;
        scope_free(g.rows.cast());
        scope_free(g.xmax.cast());
    }
}
pub fn sift_dv_row_deleted(g: &CDvGran, row: u16, xc: Option<&mut CXidCacheBuf>) -> bool {
    let Some(x) = sift_dv_find(g, row) else {
        return false;
    };
    let Some(xc) = xc else {
        return true;
    };
    g.xmax.is_null() || vis_deleted_cached(xc, x)
}
pub fn visit_deleted(g: &CDvGran, snap: Option<&HostSnap>, mut visit: impl FnMut(usize, u16)) -> u16 {
    let mut xc = CXidCacheBuf([0; 536]);
    if snap.is_some() && !g.xmax.is_null() {
        sift_r3_dv_xid_cache_init(&mut xc, snap);
    }
    let mut count = 0;
    for (i, &row) in gran_rows(g).iter().enumerate() {
        if dv_row_seen(g, i, snap, &mut xc) {
            visit(count, row);
            count += 1;
        }
    }
    count as u16
}
pub fn sift_r3_dv_mask64(g: &CDvGran, snap: Option<&HostSnap>, words: &mut [u64; SIFT_DV_MASK_WORDS]) -> u16 {
    words.fill(0);
    if snap.is_some_and(|s| unsafe { *s.as_ptr().cast::<c_int>() == SNAPSHOT_ANY }) {
        return 0;
    }
    visit_deleted(g, snap, |_, r| words[(r >> 6) as usize] |= 1u64 << (r & 63))
}
pub fn sift_dv_visible_rows(g: &CDvGran, snap: Option<&HostSnap>, rows: &mut [core::mem::MaybeUninit<u16>]) -> u16 {
    {
        visit_deleted(g, snap, |i, r| {
            if let Some(slot) = rows.get_mut(i) {
                slot.write(r);
            }
        })
    }
}
pub fn sift_dv_conflict_out(g: &CDvGran, rel: &HostRel, snap: Option<&HostSnap>) {
    pg_call_res(Some(rel), || sift_r3_dv_conflict_out(g, rel, snap))
}
fn sift_r3_dv_conflict_out(g: &CDvGran, rel: &HostRel, snap: Option<&HostSnap>) -> Result<(), SiftError> {
    if g.xmax.is_null() {
        return Ok(());
    }
    let mut xc = CXidCacheBuf([0; 536]);
    sift_r3_dv_xid_cache_init(&mut xc, snap);
    let mut last = 0u32;
    for (i, x) in gran_xmaxs(g).iter().enumerate() {
        let xmax = x.xmax;
        if xmax == last || !xid_is_normal(xmax) || dv_row_seen(g, i, snap, &mut xc) || xact::xid_is_current(xmax) {
            continue;
        }
        sift_r3_dv_conflict_out_try(rel, xmax, snap)?;
        last = xmax;
    }
    Ok(())
}
pub fn sift_r3_dv_settle<'a>(
    dv: &'a CDv,
    horizon: u64,
    stripped: &mut u64,
) -> Result<sift_pg_base::pg::PgBox<'a, CDv>, SiftError> {
    unsafe {
        let dv = &*dv;
        let out = scope_alloc(core::mem::size_of::<CDv>(), true)?.leak().as_mut_ptr().cast::<CDv>();
        let mut hc = CXidHorizonCacheBuf([0; 528]);
        sift_r3_dv_horizon_init_try(&mut hc, horizon)?;
        let mut strip = 0u64;
        *out = *dv;
        (*out).ndirty = 0;
        (*out).gran = scope_alloc((dv.ndirty.max(1) as usize) * core::mem::size_of::<CDvGran>(), true)?
            .leak()
            .as_mut_ptr()
            .cast();
        let out_grans = crate::f2::storage::common::raw_slice_mut((*out).gran, dv.ndirty.max(1) as usize);
        for g in sift_pg_base::guard::opt_slice(dv.gran, dv.ndirty.max(0) as usize) {
            let o = &mut out_grans[(*out).ndirty as usize];
            *o = *g;
            o.ndead = 0;
            let gn = g.ndead as usize;
            o.rows = scope_alloc(gn * 2, false)?.leak().as_mut_ptr().cast();
            o.xmax = scope_alloc(gn * core::mem::size_of::<CDvXmaxEntry>(), false)?.leak().as_mut_ptr().cast();
            let (o_rows, o_xmax) = (
                crate::f2::storage::common::raw_slice_mut(o.rows, gn),
                crate::f2::storage::common::raw_slice_mut(o.xmax, gn),
            );
            for (&row, &(mut x)) in gran_rows(g).iter().zip(gran_xmaxs(g)) {
                if xid_is_valid(x.xmax) && sift_r3_dv_horizon_older(&hc, x.xmax) {
                    let hst = sift_r3_dv_horizon_status_try(&mut hc, x.xmax);
                    if hst == SIFT_H_COMMITTED_OLD {
                        let f = sift_r3_dv_xid_fxid_at(hc.next_fxid(), x.xmax);
                        if !fxid_is_valid(strip) || fxid_follows(f, strip) {
                            strip = f;
                        }
                        x = CDvXmaxEntry { xmax: 0, cmax: 0 };
                    } else if hst == SIFT_H_ABORTED {
                        continue;
                    }
                }
                let at = o.ndead as usize;
                o_rows[at] = row;
                o_xmax[at] = x;
                o.ndead += 1;
            }
            if o.ndead > 0 {
                let (_, hi) = xmax_bounds(o, hc.next_fxid());
                o.xid_max = hi;
                (*out).ndirty += 1;
            }
        }
        *stripped = strip;
        Ok(sift_pg_base::pg::PgBox::from_raw(out).ok_or_else(crate::storage::common::oom_err)?)
    }
}
pub fn sift_r3_dv_write(
    rel: &HostRel,
    dv: &CDv,
    part_id: u32,
    desc: &mut CPartDesc,
    out_ext: &mut CExtent,
) -> Result<(), sift_host::SiftError> {
    let hz = dv_horizon_open()?;
    let mut data = serialize_dv(dv, &[], &hz.ops)?;
    let stream = CDvStream { bytes: data.as_mut_ptr().cast(), len: data.len() as u32, _pad: 0, dv_gen: dv.dv_gen };
    let desc = part_desc_mut(desc);
    sift_r3_dv_write_streams_try(rel, part_id, &[stream], &mut [desc], None)?;
    *out_ext = CExtent { start: desc.dv_blk, nblocks: desc.dv_nblocks };
    Ok(())
}
