use crate::f2::scope::common::Datum;
use crate::scope::exec::run::cube::{scube_copy, scube_free, scube_merge, scube_none};
use crate::scope::exec::run::exec::{bin_band_emit_leaf, bin_band_emit_total_row, emit_row};
use crate::scope::exec::run::member_read::read_member;
use crate::scope::exec::run::pg::state_tail;
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{CScopeSpec, SiftScopeCubeAccC, SiftScopeLeafAggC};
use core::cell::RefCell;
use core::ptr;
use sift_abi::{HostMemCtx, PgCustomScanState};
use sift_f2_agg::scope::exec::bin_band_rows;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SLA_BINS, SIFT_SLA_SKIP};
use sift_host::SiftError;
use sift_pg_agg_plan::plan::abi::scope::{SCOPE_GSET_GRAND_TOTAL, SCOPE_MAX_BIN_BANDS_C};
use std::collections::HashSet;

struct GrandGsetAcc {
    alloc_cx: *mut HostMemCtx,
    cube: SiftScopeCubeAccC,
    has_cube: bool,
    band_leaf: SiftScopeLeafAggC,
    has_band_leaf: bool,
    emitted_any: bool,
    members: HashSet<i64>,
}

impl Drop for GrandGsetAcc {
    fn drop(&mut self) {
        if self.has_cube {
            unsafe { scube_free(&mut self.cube) };
            self.has_cube = false;
        }
    }
}

sift_pg_base::pg_backend_local! {
    static GRAND_GSET: RefCell<Option<GrandGsetAcc>> = const { RefCell::new(None) };
}

pub(crate) struct GrandGsetGuard {
    active: bool,
}

impl GrandGsetGuard {
    pub(crate) fn enter(gset_flags: u8, alloc_cx: Option<&HostMemCtx>) -> Self {
        if gset_flags == 0 {
            return Self { active: false };
        }
        let alloc_cx = alloc_cx.map_or(ptr::null_mut(), |cx| ptr::from_ref(cx).cast_mut());
        GRAND_GSET.with(|cell| {
            *cell.borrow_mut() = Some(GrandGsetAcc {
                alloc_cx,
                cube: SiftScopeCubeAccC::default(),
                has_cube: false,
                band_leaf: SiftScopeLeafAggC::default(),
                has_band_leaf: false,
                emitted_any: false,
                members: HashSet::new(),
            });
        });
        Self { active: true }
    }
}

impl Drop for GrandGsetGuard {
    fn drop(&mut self) {
        if self.active {
            GRAND_GSET.with(|cell| {
                *cell.borrow_mut() = None;
            });
        }
    }
}

pub(crate) fn grand_mark_emitted() {
    GRAND_GSET.with(|cell| {
        if let Some(acc) = cell.borrow_mut().as_mut() {
            acc.emitted_any = true;
        }
    });
}

pub(crate) fn grand_record_band_leaf(leaf: &SiftScopeLeafAggC) {
    GRAND_GSET.with(|cell| {
        if let Some(acc) = cell.borrow_mut().as_mut() {
            for b in 0..5 {
                acc.band_leaf.bin_n[b] = acc.band_leaf.bin_n[b].wrapping_add(leaf.bin_n[b]);
            }
            acc.band_leaf.nnull = acc.band_leaf.nnull.wrapping_add(leaf.nnull);
            acc.has_band_leaf = true;
        }
    });
}

pub(crate) fn grand_record_member(eid: i64) {
    GRAND_GSET.with(|cell| {
        if let Some(acc) = cell.borrow_mut().as_mut() {
            acc.members.insert(eid);
        }
    });
}

pub(crate) unsafe fn grand_record_cube(c: &SiftScopeCubeAccC) -> Result<(), SiftError> {
    GRAND_GSET.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(acc) = guard.as_mut() else {
            return Ok(());
        };
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(acc.alloc_cx) };
        if acc.has_cube {
            unsafe { scube_merge(&mut acc.cube, c) }
        } else {
            unsafe { scube_copy(&mut acc.cube, c) };
            acc.has_cube = true;
            Ok(())
        }
    })
}

pub(crate) fn bin_band_total_mask(sp: &CScopeSpec, map_slot_rep: i32) -> u8 {
    let nbb = (sp.nbin_bands.max(0) as usize).min(SCOPE_MAX_BIN_BANDS_C);
    let mut total = 0u8;
    for &m in &sp.bin_band_masks[..nbb] {
        total |= if map_slot_rep >= 0 { m & 31 } else { m };
    }
    total
}

pub(crate) unsafe fn emit_grand_total(
    st_ref: &mut PgCustomScanState,
    sp: &CScopeSpec,
    sc: Option<&ScopeHandle>,
) -> Result<(), SiftError> {
    if (sp.gset_flags & SCOPE_GSET_GRAND_TOTAL) == 0 {
        return Ok(());
    }
    let st_ptr = ptr::from_mut(st_ref);
    let st = unsafe { state_tail(st_ptr) };
    let saved_period = st.period;
    let saved_sc = st.sc;
    st.period = -1;
    if let Some(sc) = sc {
        st.sc = sc;
    }
    let res = GRAND_GSET.with(|cell| {
        let guard = cell.borrow();
        let Some(acc) = guard.as_ref() else {
            return Ok(());
        };
        if sp.nbin_bands > 0 {
            if sp.nperiods == 0 {
                if !acc.emitted_any {
                    unsafe { bin_band_emit_total_row(st_ref, sp, None, 0) }?;
                }
            } else {
                let leaf_opt = acc.has_band_leaf.then_some(&acc.band_leaf);
                unsafe { bin_band_emit_total_row(st_ref, sp, leaf_opt, acc.members.len() as u64) }?;
            }
        } else if sp.nperiods > 0 {
            let cube = if acc.has_cube { &acc.cube } else { unsafe { &*scube_none() } };
            unsafe { emit_row(st_ref, 0, 0, cube) }?;
        }
        Ok(())
    });
    let st = unsafe { state_tail(st_ref) };
    st.period = saved_period;
    st.sc = saved_sc;
    res
}

pub(crate) unsafe fn read_bin_band_distinct(
    st_ref: &mut PgCustomScanState,
    sp: &CScopeSpec,
    sc: &ScopeHandle,
    w: &ScopeMonthWindowC,
    keys: &[i64],
) -> Result<bool, SiftError> {
    if keys.is_empty() {
        return Ok(true);
    }
    let st_ptr = ptr::from_mut(st_ref);
    let st = unsafe { state_tail(st_ptr) };
    let nbb = (sp.nbin_bands.max(0) as usize).min(SCOPE_MAX_BIN_BANDS_C);
    let total_bm = bin_band_total_mask(sp, -1);
    let meas_idx = sp.bin_band_meas as usize;
    let track_grand = (sp.gset_flags & SCOPE_GSET_GRAND_TOTAL) != 0 && sp.nperiods > 0;
    let mut period_leaf = SiftScopeLeafAggC::default();
    let mut band_dist = [0u64; SCOPE_MAX_BIN_BANDS_C];
    let mut period_dist = 0u64;
    let mut inexact_local = false;
    let ok = {
        let mut cb = |c: &SiftScopeCubeAccC, eid: i64, _mo: i32| -> Result<(), SiftError> {
            if c.row_count == 0 {
                return Ok(());
            }
            if (sp.bin_band_meas as u32) >= u32::from(c.shape.nmeas) {
                inexact_local = true;
                return Ok(());
            }
            let ml = unsafe { &*c.leaf.add(meas_idx) };
            if (ml.zflags & SIFT_SLA_SKIP) != 0 || ((ml.zflags & SIFT_SLA_BINS) == 0 && ml.nnull < c.row_count) {
                inexact_local = true;
                return Ok(());
            }
            for b in 0..5 {
                period_leaf.bin_n[b] = period_leaf.bin_n[b].wrapping_add(ml.bin_n[b]);
            }
            period_leaf.nnull = period_leaf.nnull.wrapping_add(ml.nnull);
            for (b, bd) in band_dist[..nbb].iter_mut().enumerate() {
                if bin_band_rows(&ml.bin_n, ml.nnull, sp.bin_band_masks[b]) > 0 {
                    *bd = bd.wrapping_add(1);
                }
            }
            if bin_band_rows(&ml.bin_n, ml.nnull, total_bm) > 0 {
                period_dist = period_dist.wrapping_add(1);
                if track_grand {
                    grand_record_member(eid);
                }
            }
            Ok(())
        };
        let mut fb = None;
        let ok = unsafe {
            read_member(
                sc,
                sp,
                st.time_grain,
                w,
                keys[0],
                None,
                None,
                None,
                &mut st.keys_read,
                &mut st.inexact,
                &mut fb,
                &mut cb,
            )?
        };
        if let Some(msg) = fb {
            st.fallback = msg.as_ptr();
        }
        ok
    };
    if inexact_local {
        st.inexact = true;
    }
    if !ok || st.inexact {
        return Ok(false);
    }
    if bin_band_rows(&period_leaf.bin_n, period_leaf.nnull, total_bm) > 0 {
        let _ = unsafe {
            bin_band_emit_leaf(
                st_ref,
                sp,
                st.time_grain,
                0 as Datum,
                0,
                &period_leaf,
                -1,
                &[],
                &[],
                0,
                Some((&band_dist[..nbb], period_dist)),
            )?
        };
    }
    Ok(true)
}
