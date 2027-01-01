use super::INVALID_BLOCK_NUMBER;
use super::caches::CSiftScopeSpan;
use super::map_cells::{CMapDispatch, CSiftScopeMapMeasure};
use super::pg_leaf::sift_pg_invariant_fail;
use super::structs::{CScopeParts, CScopeSlot, CScopeSpanMask};
use crate::c::sift_host_free;
use crate::f2::cube::abi::SiftScopeReadMaskC;
pub(crate) use crate::f2::scope::common::{SIFT_PART_READ_PAGE_SIZE, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_MEAS_CAP};
pub(crate) use crate::host::sift_vis_snap_xmin as sift_pg_vis_snap_xmin;
use crate::scope::store::delta::rt::sift_pg_over_slot_part;

pub(crate) use crate::scope::store::pg::{
    sift_pg_over_decode_rows, sift_pg_over_dv_delta_sink, sift_pg_over_dv_meta_excludes, sift_pg_over_owns_any_fkeys,
    sift_pg_over_pairs_array, sift_pg_over_prime_slots, sift_pg_over_rowset_append_rows, sift_pg_over_rowset_finish,
    sift_pg_over_rowset_new_room, sift_pg_over_slot_dv, sift_pg_over_slot_excl, sift_pg_over_slot_gdir,
    sift_pg_part_dict_code, sift_pg_part_swap_read_page, sift_pg_pdel_may_hit_granule, sift_pg_preagg_gran_step,
    sift_pg_preagg_ngranules, sift_pg_w5a_read_mask, sift_pg_xs_add_gone,
};
use core::cell::Cell;
use core::ptr;
use core::ptr::NonNull;
use sift_pg_base::pg::McxtOps;

use sift_pg_base::hash::hash_bytes;

use std::ffi::CString;
#[inline]
pub(crate) unsafe fn sift_pg_vis_part_inserts_settled(
    d: &sift_pg_base::abi::sift_types::CSiftPartDesc,
    xmin: u64,
) -> bool {
    unsafe { crate::host::sift_vis_part_inserts_settled(&*ptr::from_ref(d).cast(), xmin) }
}
pub(crate) use crate::scope::store::over::delta_rt::sift_f2s_snap_cacheable as sift_pg_over_snap_cacheable;
pub(crate) use crate::scope::store::over::rt::sift_f2s_overlay_cap as sift_pg_over_overlay_cap;
#[inline]
pub(crate) fn rmask_want(m: &SiftScopeReadMaskC, g: u32) -> bool {
    if m.want.is_null() {
        return true;
    }
    if g >= m.n {
        return false;
    }
    (unsafe { *m.want.add((g >> 6) as usize) } & (1u64 << (g & 63))) != 0
}
#[inline]
pub(crate) fn rmask_want_span(m: &SiftScopeReadMaskC, first: u32, ng: u32) -> bool {
    if m.want.is_null() {
        return true;
    }
    let end = (first + ng).min(m.n);
    for g in first..end {
        if rmask_want(m, g) {
            return true;
        }
    }
    false
}
/* ---- Direct f2a_cube_ffi & pure-Rust struct accessors ---- */
pub(crate) unsafe fn sift_f2b_hook_sink_day_invariant(at: i64, nd: u32) -> Result<(), sift_host::SiftError> {
    let msg = format!("scope overlay: a row of day {at} of {nd}");
    let cmsg = CString::new(msg).unwrap_or_default();
    unsafe { sift_pg_invariant_fail(cmsg.as_ptr()) }
}
pub(crate) fn string_bucket(key: &[u8]) -> usize {
    (hash_bytes(key) % (2 * (SIFT_SCOPE_MEAS_CAP as u32))) as usize
}
pub(crate) unsafe fn sift_f2b_hook_gone_cacheable(p: &crate::scope::store::structs::CScopeParts) -> bool {
    unsafe { p.pair_gen != 0 && p.changed.is_empty() && sift_pg_over_snap_cacheable(p) }
}
pub(crate) unsafe fn sift_f2b_hook_pend_need_mask(p: &CScopeParts, mr: &super::types::CManifestRead) -> bool {
    unsafe {
        let xmin = sift_pg_vis_snap_xmin(p.snap);
        let mr_n = mr.n;
        let tails_s = sift_pg_base::guard::opt_slice(p.tails, mr_n.max(0) as usize);
        for k in 0..(mr_n.max(0) as usize) {
            if tails_s[k].pd_head != INVALID_BLOCK_NUMBER {
                return true;
            }
        }
        for s in p.base_slots() {
            if !(sift_pg_vis_part_inserts_settled(&s.d, xmin)) {
                return true;
            }
        }
        false
    }
}
fn same_span(a: &CSiftScopeSpan, b: &CSiftScopeSpan) -> bool {
    a.all == b.all && (a.all || (a.lo == b.lo && a.hi_open == b.hi_open && (a.hi_open || a.hi == b.hi)))
}
impl CScopeParts {
    /// The granules that hold the keys asked for in `span`, kept for the last two spans.
    pub(crate) fn keys_mask(&self, span: &CSiftScopeSpan) -> Result<SiftScopeReadMaskC, sift_host::SiftError> {
        let held = self.keys_mask.iter().map(Cell::get).find(|k| !k.mask.want.is_null() && same_span(&k.span, span));
        if let Some(held) = held {
            return Ok(held.mask);
        }
        let turn = self.keys_mask_next.get();
        self.keys_mask_next.set(turn.wrapping_add(1));
        let slot = &self.keys_mask[(turn % 2) as usize];
        let mut mask = SiftScopeReadMaskC::default();
        // SAFETY: the parts are those of an open scope, whose context the mask is allocated in and freed from.
        unsafe {
            let old = slot.replace(CScopeSpanMask { span: *span, mask });
            if !old.mask.want.is_null() {
                sift_host_free(old.mask.want);
            }
            let _cx = sift_pg_base::pg::PgMcxtGuard::switch(self.cx);
            sift_pg_w5a_read_mask(self, &self.keys, span, &mut mask)?;
        }
        slot.set(CScopeSpanMask { span: *span, mask });
        Ok(mask)
    }
}
impl CScopeParts {
    unsafe fn dispatch<'a>(
        &'a self,
        slot: &'a Cell<Option<NonNull<CMapDispatch>>>,
        init: impl FnOnce(&CMapDispatch),
    ) -> Result<&'a CMapDispatch, sift_host::SiftError> {
        if let Some(cached) = slot.get() {
            return Ok(unsafe { cached.as_ref() });
        }
        let dispatch = unsafe { sift_pg_base::pg::context(self.cx) }.alloc(CMapDispatch::empty())?;
        init(dispatch);
        slot.set(Some(NonNull::from(&*dispatch)));
        Ok(dispatch)
    }
    pub(super) unsafe fn map_strings(&self) -> Result<&CMapDispatch, sift_host::SiftError> {
        unsafe {
            self.dispatch(&self.map_strings, |dispatch| {
                for m in super::maps_rt::map_measures(self.cfg()) {
                    let len = m.key.iter().position(|&b| b == 0).unwrap_or(m.key.len());
                    dispatch.add(string_bucket(&m.key[..len]), u32::from(m.slot));
                }
            })
        }
    }
}
pub(crate) unsafe fn sift_rs_f2b_map_part_code(
    p_ptr: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    m_ptr: &CSiftScopeMapMeasure,
    key_leaf: i32,
) -> Result<i32, sift_host::SiftError> {
    if s.map_code_known.get().test(u32::from(m_ptr.slot)) {
        return Ok(s.map_code[usize::from(m_ptr.slot)].get());
    }
    let mut part = ptr::null_mut();
    unsafe { sift_pg_over_slot_part(p_ptr, s, &mut part)? };
    let (rel, m) = (p_ptr.relation().as_ptr(), &*m_ptr);
    let mut code = -1i32;
    unsafe { sift_pg_part_dict_code(sift_pg_base::pg::held(rel), part, key_leaf, m.key.as_ptr().cast(), &mut code)? };
    let slot_u = usize::from(m.slot);
    s.map_code[slot_u].set(code);
    if code >= 0 {
        let dispatch = unsafe { p_ptr.dispatch(&s.map_codes, |_| {})? };
        dispatch.add(code as usize % (2 * SIFT_SCOPE_MEAS_CAP), u32::from(m.slot));
    }
    let mut known = s.map_code_known.get();
    known.set(u32::from(m.slot));
    s.map_code_known.set(known);
    Ok(code)
}
pub(crate) use super::dv_rt::*;
