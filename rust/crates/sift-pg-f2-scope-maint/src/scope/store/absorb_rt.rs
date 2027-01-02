use crate::scope::store::Phase;
use crate::scope::store::common::host_palloc;
pub(crate) use crate::scope::store::pg::{
    settled_deltas, sift_pg_decode_rows_abs, sift_pg_deltas_unread_part, sift_pg_dv_read_for_part,
    sift_pg_f2_store_open, sift_pg_f24_ext_write_allowed, sift_pg_horizon_u64, sift_pg_manifest_find_part_descs,
    sift_pg_manifest_read_parts, sift_pg_slot_dv_gran, sift_pg_storage_cfg_build, sift_pg_xid_horizon_settled_batch,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_f2_scope_store::hooks_exec2::absorb_fresh_dead_rows;
use sift_pg_base::guard::opt_slice;

use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_FLAG_DV_SETTLED};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::c::{sift_host_alloc, sift_host_free, sift_host_realloc};
use crate::f2::cube::abi::{
    SiftScopeAbsorbedC, SiftScopeAbsorbedCellC, SiftScopeAbsorbedDeltaC, SiftScopeAbsorbedEntC, SiftScopeMetaC,
    SiftScopeRowsFullC,
};
use crate::f2::cube::absorbed::{
    sift_rs_f2a_scope_absorbed_keep, sift_rs_f2a_scope_absorbed_read, sift_scope_absorbed_add,
    sift_scope_absorbed_delta, sift_scope_absorbed_rows, sift_scope_absorbed_span_rows,
};
use sift_pg_base::abi::sift_types::CSiftPartDesc;

use super::INVALID_BLOCK_NUMBER;
use super::absorb::{CSiftScopeRowHit, CSiftScopeRowHits, sift_rs_f2b_absorb_deltas};
use super::structs::{CScopeDv, CScopeDvGran, CScopeParts, CScopeSlot};

use crate::scope::store::refresh::budget::CSiftF2PartDiff;

use crate::f2::consts::SIFT_SMETA_L2_ONLY;
use crate::f2::scope::common::SIFT_F2S_VIEW_NEW;

pub(crate) use crate::host::fxid_precedes as sift_pg_fxid_precedes;

#[inline]
pub(crate) fn sift_pg_dv_granule(dv: &CScopeDv, g: u32) -> *const CScopeDvGran {
    unsafe {
        crate::host::sift_dv_granule(&*ptr::from_ref(dv).cast(), g)
            .map_or(core::ptr::null(), |dg| core::ptr::from_ref(dg).cast())
    }
}

/* ---- Absorb / view / counted hooks ---- */

#[inline]
pub(crate) fn absorbs_flags(flags: u32) -> bool {
    (flags & SIFT_SMETA_L2_ONLY) == 0
}

#[inline]
pub(crate) fn part_at_wm(d: &CSiftPartDesc, flags: u32) -> bool {
    (flags & SIFT_SMETA_L2_ONLY) == 0 || d.level >= 2
}

pub(crate) fn sift_f2b_hook_absorbable_rows(
    d_ptr: &CSiftPartDesc,
    previous: Option<&SiftScopeAbsorbedC>,
    horizon: u64,
) -> u64 {
    let d = d_ptr;
    if !sift_pg_f24_ext_write_allowed()
        || d.dv_blk == INVALID_BLOCK_NUMBER
        || (u32::from(d.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0
        || !sift_pg_fxid_precedes(d.dv_max_xid, horizon)
    {
        return 0;
    }
    let already =
        unsafe { sift_scope_absorbed_span_rows(previous.map_or(ptr::null(), ptr::from_ref), d.part_gen, 0, u32::MAX) };
    d.ndead - d.ndead.min(already)
}

pub(crate) fn sift_f2b_hook_view_absorbed(p_ptr: &CScopeParts) -> *const c_void {
    let p = p_ptr;
    if p.view.get() == SIFT_F2S_VIEW_NEW {
        p.absorbed
    } else {
        p.absorbed_old.map_or(ptr::null_mut(), |p| p.as_ptr().cast())
    }
}

pub(crate) fn sift_f2b_hook_view_counts_cells(
    p_ptr: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
) -> bool {
    let ab = sift_f2b_hook_view_absorbed(p_ptr);
    let pg = s.part_gen;
    !unsafe { sift_scope_absorbed_delta(ab.cast(), pg) }.is_null()
}

pub(crate) fn absorbed_rows<'a>(p: &'a CScopeParts, s: &CScopeSlot, g: u32) -> &'a [u16] {
    let mut n = 0;
    unsafe {
        let rows = sift_scope_absorbed_rows(sift_f2b_hook_view_absorbed(p).cast(), s.part_gen, g, &mut n);
        sift_pg_base::guard::opt_slice(rows, n as usize)
    }
}

fn add_hit(h: &mut CSiftScopeRowHits, member: i64, g: u32, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        Phase::AddHit.visit();
        if h.n == h.cap {
            let new_cap = (h.cap * 2).max(16);
            let bytes = (new_cap as usize) * size_of::<CSiftScopeRowHit>();
            let np = if h.v.is_null() {
                crate::f2::scope::store::common::host_alloc_cur(bytes, false, err)
            } else {
                sift_host_realloc(h.v.cast(), ptr::null_mut(), bytes, err)
            };
            if np.is_null() {
                return SiftStatus::ErrOom;
            }
            h.v = np.cast();
            h.cap = new_cap;
        }
        *h.v.add(h.n as usize) = CSiftScopeRowHit { member, granule: g, pad: 0 };
        h.n += 1;
        SiftStatus::Ok
    }
}

unsafe fn kept_gen_cb(arg: *mut c_void, gen_id: u64) -> bool {
    unsafe {
        let d = { &*arg.cast::<CSiftF2PartDiff>() };
        if d.nretired == 0 || d.retired.is_null() {
            return true;
        }
        let sl = { sift_pg_base::guard::opt_slice(d.retired, d.nretired as usize) };
        sl.binary_search(&gen_id).is_err()
    }
}

pub(crate) unsafe fn sift_f2b_hook_absorb_run(
    p_ptr: &crate::scope::store::structs::CScopeParts,
    rel: &HostRel,
    diff: *const CSiftF2PartDiff,
    hits_ptr: *mut CSiftScopeRowHits,
    out_ptr: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        Phase::Absorb.visit();
        let a_raw = host_palloc(size_of::<SiftScopeAbsorbedC>(), true)?;
        let a = { &mut *a_raw.cast::<SiftScopeAbsorbedC>() };
        let mut hz = 0u64;
        { sift_pg_horizon_u64(Some(rel), &mut hz) }?;
        let p = p_ptr;
        let previous = p.absorbed_old.map(|a| a.as_ref());
        if let Some(ao) = previous {
            a.nentries = ao.nentries;
            a.nrows = ao.nrows;
            let ent_sz = (a.nentries as usize).max(1) * size_of::<SiftScopeAbsorbedEntC>();
            let row_sz = (a.nrows as usize).max(1) * size_of::<u16>();
            let dlt_sz = (ao.ndeltas as usize).max(1) * size_of::<SiftScopeAbsorbedDeltaC>();
            let cel_sz = (ao.ncells as usize).max(1) * size_of::<SiftScopeAbsorbedCellC>();
            a.ent = host_palloc(ent_sz, false)?.cast();
            a.rows = host_palloc(row_sz, false)?.cast();
            a.deltas = host_palloc(dlt_sz, false)?.cast();
            a.cells = host_palloc(cel_sz, false)?.cast();
            if a.nentries > 0 {
                sift_pg_base::guard::copy_opt(ao.ent, a.ent, a.nentries as usize);
            }
            if a.nrows > 0 {
                sift_pg_base::guard::copy_opt(ao.rows, a.rows, a.nrows as usize);
            }
            a.ndeltas = ao.ndeltas;
            a.ncells = ao.ncells;
            a.seen = ao.seen;
            if a.ndeltas > 0 {
                sift_pg_base::guard::copy_opt(ao.deltas, a.deltas, a.ndeltas as usize);
            }
            if a.ncells > 0 {
                sift_pg_base::guard::copy_opt(ao.cells, a.cells, a.ncells as usize);
            }
            let rs = { sift_rs_f2a_scope_absorbed_keep(a, kept_gen_cb, diff as *mut _) };
            rs?;
        }
        let hits = { &mut *hits_ptr };
        for s in p.base_slots() {
            if s.part_gen == 0 || s.pruned.get() || { sift_f2b_hook_absorbable_rows(&s.d, previous, hz) } == 0 {
                continue;
            }
            for g in s.phys_first..(s.phys_first + s.ng) {
                Phase::FreshRows.visit();
                let mut dg_ptr = ptr::null();
                { sift_pg_slot_dv_gran(p_ptr, s, g, &mut dg_ptr) }?;
                if dg_ptr.is_null() {
                    continue;
                }
                let dg = { &*dg_ptr };
                let mut na = 0u32;
                let ao =
                    { sift_scope_absorbed_rows(previous.map_or(ptr::null(), ptr::from_ref), s.part_gen, g, &mut na) };
                let mut settled = vec![false; dg.ndead.max(1) as usize];
                let rs = sift_pg_xid_horizon_settled_batch(hz, &*dg_ptr, &mut settled);
                rs?;
                #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
                let mut inj = false;
                #[cfg(feature = "testing")]
                if super::absorb::sift_test_absorb_live_row.load(core::sync::atomic::Ordering::Relaxed) {
                    inj = true;
                    Phase::WithLiveRow.visit();
                }
                let ndead = dg.ndead as usize;
                let (dead, absorbed) = { (opt_slice(dg.rows, ndead), opt_slice(ao, na as usize)) };
                let rows = absorb_fresh_dead_rows(dead, &settled[..ndead], absorbed, inj);
                if rows.is_empty() {
                    continue;
                }
                let n = rows.len() as u32;
                // SAFETY: decodes rows and records non-null member hits for granule `g`.
                { decode_and_add_hits(p_ptr, s, g, &rows[..n as usize], hits) }?;
                {
                    sift_scope_absorbed_add(a, s.part_gen, g, &rows[..n as usize], n)
                };
            }
        }
        if sift_pg_f24_ext_write_allowed() {
            { sift_rs_f2b_absorb_deltas(p_ptr, &mut *a_raw.cast(), hz, &mut *hits_ptr) }?;
        }
        if hits.n > 1 {
            let sl = { sift_pg_base::guard::opt_slice_mut(hits.v, hits.n as usize) };
            sift_host::sort::sort_unstable_by(&mut sl[..], &mut |x, y| {
                x.member.cmp(&y.member).then(x.granule.cmp(&y.granule))
            });
        }
        if a.nentries > 0 || a.seen != 0 {
            {
                *out_ptr = a_raw.cast()
            };
        } else {
            sift_host_free(a_raw);
            *out_ptr = ptr::null_mut();
        }
        Ok(())
    }
}

pub(crate) fn sift_f2b_hook_moved_run(
    p_ptr: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    mut sorted: Vec<u64>,
    hits_ptr: &mut CSiftScopeRowHits,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        Phase::Moved.visit();
        let (p, hits) = (p_ptr, hits_ptr);
        sorted.sort_unstable();
        sorted.dedup();
        let mut at = vec![0u16; SIFT_GRANULE_ROWS];
        for run in sorted.chunk_by(|a, b| (a >> 16) == (b >> 16)) {
            let g = (run[0] >> 16) as u32;
            if g < s.phys_first || g >= s.phys_first + s.ng {
                continue;
            }
            let k = run.len();
            for (dst, &val) in at[..k].iter_mut().zip(run) {
                *dst = val as u16;
            }
            // SAFETY: decodes moved rows and records non-null member hits for granule `g`.
            {
                decode_and_add_hits(&*p_ptr, s, g, &at[..k as usize], hits)?
            };
            if p.moved.get().is_null() {
                let pcx = p_ptr.cx;
                let mut mv = ptr::null_mut();
                sift_pg_base::guard::call_host(|err| {
                    mv = sift_host_alloc(pcx, ptr::null_mut(), size_of::<SiftScopeAbsorbedC>(), 0, true, err);
                    if mv.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
                })?;
                p.moved.set(mv.cast());
            }
            {
                sift_scope_absorbed_add(p.moved.get().cast(), s.part_gen, g, &at[..(k as u32) as usize], k as u32)
            };
        }
        Ok(())
    }
}

impl super::structs::CScopeParts {
    pub(crate) fn bind_meta(&mut self, meta: &SiftScopeMetaC) -> Result<(), sift_host::SiftError> {
        unsafe {
            Phase::PartsMeta.visit();
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(self.cx);
            let absorbed = if meta.absorbed.len() > 0 {
                let out = host_palloc(size_of::<SiftScopeAbsorbedC>(), true)?.cast();
                sift_rs_f2a_scope_absorbed_read(meta.absorbed.get(), out)?;
                out
            } else {
                ptr::null_mut()
            };
            self.meta = meta;
            self.absorbed = absorbed.cast();
            self.absorbed_old = ptr::NonNull::new(absorbed);
            Ok(())
        }
    }
}

fn decode_and_add_hits(
    p_ptr: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    g: u32,
    rows: &[u16],
    hits: &mut CSiftScopeRowHits,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        // SAFETY: decodes rows for granule `g` via `SIFT_HOST_TRY` and records non-null member hits.
        let mut r = SiftScopeRowsFullC::default();
        sift_pg_decode_rows_abs(p_ptr, s, g, rows, &mut r)?;
        for k in 0..(r.n as usize) {
            if r.member_null.is_null() || { *r.member_null.add(k) } == 0 {
                crate::call_host_ptr(|err| add_hit(hits, *r.member.add(k), s.base + (g - s.phys_first), &mut *err))?;
            }
        }
        Ok(())
    }
}
