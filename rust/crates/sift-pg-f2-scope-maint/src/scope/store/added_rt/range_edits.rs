use crate::f2::cube::abi::{
    SIFT_SCOPE_PATCH_MEMBERS, SiftScopeCubeAccC, SiftScopeEditC, SiftScopeL2RootC, SiftScopeQueryNeedsC, SiftScopeSpanC,
};
use crate::f2::cube::cube::{sift_scube_dset_ids, sift_scube_free};
use crate::f2::cube::dayblock::{sift_rs_f2a_scube_merge_leaves, sift_scube_flatten_leaves};
use crate::f2::cube::delta::patch::{fetch_member_cubes, free_member_cubes};
use crate::f2::cube::delta::sift_rs_f2a_scope_cube_take_out;
use crate::f2::cube::overlay::{sift_rs_f2a_scope_overlay_classify, sift_scope_edit_free};
use crate::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::store::structs::ScopeHandle;
use core::ptr;
use sift_pg_base::guard::opt_slice;

#[derive(Default)]
pub(crate) struct ExtraDsets {
    pub ids: [Vec<i64>; 2],
    pub overflow: [bool; 2],
}

impl ExtraDsets {
    pub(crate) unsafe fn collect_from(&mut self, cube: &SiftScopeCubeAccC) {
        unsafe {
            let c = &*cube;
            let nd = usize::from(c.shape.ndsets).min(2);
            for d in 0..nd {
                let ds = c.dset[d];
                if ds.is_null() {
                    continue;
                }
                if (*ds).overflow {
                    self.overflow[d] = true;
                } else {
                    self.ids[d].extend_from_slice(sift_scube_dset_ids(c, d as u32));
                }
            }
        }
    }

    pub(crate) unsafe fn apply_to(
        &self,
        sc: &ScopeHandle,
        out_ptr: &mut SiftScopeCubeAccC,
    ) -> Result<(), sift_host::SiftError> {
        unsafe {
            let p = sc.parts();
            let out = &mut *out_ptr;
            let nd = p.cfg().shape.ndsets;
            out.shape.ndsets = nd;
            for d in 0..usize::from(nd).min(2) {
                if self.overflow[d] {
                    out.append_dset(d, None)?;
                } else if !self.ids[d].is_empty() {
                    out.append_dset(d, Some(&self.ids[d]))?;
                }
            }
        }
        Ok(())
    }
}

pub(crate) unsafe fn sift_f2b_hook_delta_range_classify_edits(
    sc: &ScopeHandle,
    key: i64,
    found_root: bool,
    rb: &SiftScopeL2RootC,
    any_dirty: bool,
    ed_out: &mut SiftScopeEditC,
    can_range: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ed_out = SiftScopeEditC::default();
        *can_range = true;
        let p = sc.parts();
        let (mut ch, mut nch): (*const i64, u32) = (sc.changed.cast_const(), sc.nchanged);
        if !p.key_edits.is_null() && p.nkey_edits > 0 {
            let edits = opt_slice(p.key_edits, p.nkey_edits as usize);
            if let Ok(idx) = edits.binary_search_by_key(&key, |e| e.key) {
                ch = edits[idx].members;
                nch = edits[idx].nmembers;
            } else {
                return Ok(());
            }
        }
        if nch == 0 {
            return Ok(());
        }
        let r_ptr = if found_root { rb } else { ptr::null() };
        sift_rs_f2a_scope_overlay_classify(&sc.meta, r_ptr.as_ref(), key, sc.entity(), ch, ptr::null(), nch, ed_out)?;
        let ed = &*ed_out;
        let nedit = ed.nadded + ed.nremoved;
        if nedit == 0 {
            sift_scope_edit_free(ed_out);
            *ed_out = SiftScopeEditC::default();
            return Ok(());
        }
        if any_dirty || !ed.exact || nedit > SIFT_SCOPE_PATCH_MEMBERS {
            sift_scope_edit_free(ed_out);
            *ed_out = SiftScopeEditC::default();
            *can_range = false;
        }
        Ok(())
    }
}

pub(crate) unsafe fn sift_f2b_hook_delta_range_patch_edits(
    sc: &ScopeHandle,
    ed: &SiftScopeEditC,
    q_ptr: &CSiftScopeQueryNeeds,
    lo: i64,
    hi: i64,
    want_dist_days: bool,
    out_ptr: &mut SiftScopeCubeAccC,
    have: &mut bool,
    extra_dsets: &mut ExtraDsets,
    ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok = true;
        let add_s = opt_slice(ed.added, ed.nadded as usize);
        let rem_s = opt_slice(ed.removed, ed.nremoved as usize);
        let mut all = Vec::with_capacity(add_s.len() + rem_s.len());
        all.extend_from_slice(add_s);
        all.extend_from_slice(rem_s);
        all.sort_unstable();
        all.dedup();
        if all.is_empty() {
            return Ok(());
        }
        let span = SiftScopeSpanC { lo, hi, all: false, hi_open: false };
        let mut cubes = fetch_member_cubes(sc.entity(), &all, span)?;
        let mut sub_q = *core::ptr::from_ref(q_ptr).cast::<SiftScopeQueryNeedsC>();
        if want_dist_days {
            sub_q.distinct = false;
            sub_q.need.distinct = false;
            sub_q.need.dset_mask = 0;
        }
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        if *have {
            for &rm in rem_s {
                let at = all.partition_point(|&v| v < rm);
                if let Some(cube) = &mut cubes[at] {
                    sift_scube_flatten_leaves(cube);
                    let mut sub_ok = false;
                    let st = sift_rs_f2a_scope_cube_take_out(out_ptr, cube, &sub_q, &mut sub_ok);
                    if st.is_err() {
                        status = st;
                        break;
                    }
                    if !sub_ok {
                        *ok = false;
                        break;
                    }
                }
            }
        }
        if status.is_ok() && *ok {
            for &ad in add_s {
                let at = all.partition_point(|&v| v < ad);
                let Some(mut cube) = cubes[at].take() else { continue };
                if want_dist_days {
                    extra_dsets.collect_from(&cube);
                }
                sift_scube_flatten_leaves(&mut cube);
                if !*have {
                    *out_ptr = cube;
                    *have = true;
                    continue;
                }
                status = sift_rs_f2a_scube_merge_leaves(&mut *out_ptr, &cube);
                sift_scube_free(&mut cube);
                if status.is_err() {
                    break;
                }
            }
        }
        free_member_cubes(&mut cubes);
        status
    }
}
