use crate::f2::cube::abi::{
    SIFT_L1_HAS_BLOOM, SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_MIN_SLICE_ROWS,
    SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_PURE_GRANULE, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_ENTITY_MONTH,
    SIFT_SMETA_MULTISET, SIFT_SMETA_NULL_FILTERED, SiftCubeKeyPlanC, SiftDsetGoneC,
    SiftKeyNodeRecC, SiftKeySubStateC, SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeDirtyC,
    SiftScopeGranRefC, SiftScopeL0SliceEntryC, SiftScopeL1NodeC, SiftScopeMetaC,
    SiftScopeMonthTableC, SiftScopePairMapC, SiftScopeRowsFullC, SiftScopeShapeC,
    SiftScopeSubLossC, SiftSliceSwapC, sift_f2a_allocset_exact_create, sift_f2a_gran_source_caps,
    sift_f2a_gran_source_rows, sift_f2a_mcxt_delete, sift_f2a_phase_visit_row_delta,
    sift_f2a_refresh_job_row_delta_info, sift_f2a_refresh_job_row_delta_update,
    sift_f2a_scope_node_at, sift_f2a_scope_node_part_id, sift_f2a_spec_row_delta_info,
};
use crate::f2::cube::cube::{
    scube_add_row_inner, scube_init_inner, sift_scube_dset_ids, sift_scube_free, sift_smonth_find,
    sift_smonth_free,
};
use crate::f2::cube::cubewire::sift_rs_f2a_scube_write;
use crate::f2::cube::dayblock::sift_sday_free;
use crate::f2::cube::dirty::{
    SiftRsF2aScopeRepairL2FromL1Args, sift_rs_f2a_scope_load_l2_state,
    sift_rs_f2a_scope_repair_l2_from_l1, sift_rs_f2a_scope_sub_state_init,
    sift_scope_sub_state_free, sub_loss_any_group,
};
use crate::f2::cube::dirty_sub::{
    SiftRsF2aScopePatchNodeArgs, SiftRsF2aScopeSubGranIntoArgs, sift_rs_f2a_scope_fold_row,
    sift_rs_f2a_scope_patch_node, sift_rs_f2a_scope_sub_gran_into,
};
use crate::f2::cube::object::sift_rs_f2a_scope_node_refs;
use crate::f2::cube::pairmap::sift_rs_f2a_spm_owns_key;
use crate::f2::cube::repair_plan::{
    sift_dset_gone_dirty, sift_psub_free, sift_rs_f2a_psub_add_many, sift_rs_f2a_psub_begin,
    sift_rs_f2a_psub_finish, sift_rs_f2a_psub_sub_many, sift_rs_f2a_scope_add_gran_into,
    sift_rs_f2a_scope_sub_dsets_exact,
};
use crate::f2::cube::{palloc, pfree};
use crate::host::sift_host_current_mcxt;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
pub(super) unsafe fn load_node_refs_and_pid(
    old: *const SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    psub: *mut c_void,
    err: &mut SiftErrBuf,
) -> Result<([SiftScopeGranRefC; SIFT_SCOPE_L1_CAP], u32, u64), SiftStatus> {
    unsafe {
        let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
        let mut nr = 0u32;
        crate::check_status(sift_rs_f2a_scope_node_refs(
            old,
            nd,
            refs.as_mut_ptr(),
            &mut nr,
            err,
        ))?;
        let mut pid = 0u64;
        if !psub.is_null() {
            crate::check_status(sift_f2a_scope_node_part_id(old, nd, &mut pid, err))?;
        }
        Ok((refs, nr, pid))
    }
}
pub(super) unsafe fn init_sub_state_plain(
    shape: SiftScopeShapeC,
    has_time: bool,
    err: &mut SiftErrBuf,
) -> Result<SiftKeySubStateC, SiftStatus> {
    unsafe {
        let mut st_out = SiftKeySubStateC::default();
        let st =
            sift_rs_f2a_scope_sub_state_init(&raw mut st_out, shape, has_time, false, false, err);
        if st.is_ok() { Ok(st_out) } else { Err(st) }
    }
}
pub(super) struct ApplyNodePatchAndSubArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub(super) old: *const SiftScopeMetaC,
    pub(super) nd: &'a0 SiftScopeL1NodeC,
    pub(super) l2: *mut SiftKeySubStateC,
    pub(super) psub: *mut c_void,
    pub(super) pid: u64,
    pub(super) l2_l1_sh: SiftScopeShapeC,
    pub(super) l2_has_time: bool,
    pub(super) grans: &'a1 mut [SiftKeySubStateC],
    pub(super) gives: Option<&'a2 mut [SiftKeySubStateC]>,
    pub(super) refs_override: *const SiftScopeGranRefC,
    pub(super) loss: &'a3 mut [SiftScopeSubLossC; 4],
    pub(super) time_lost: &'a4 mut [bool; 4],
    pub(super) patched: *mut SiftKeyNodeRecC,
    pub(super) status: &'a5 mut SiftStatus,
    pub(super) ok: &'a6 mut bool,
    pub(super) err: &'a7 mut SiftErrBuf,
}
pub(super) unsafe fn apply_node_patch_and_sub(
    ApplyNodePatchAndSubArgs {
        old,
        nd,
        l2,
        psub,
        pid,
        l2_l1_sh,
        l2_has_time,
        grans,
        gives,
        refs_override,
        loss,
        time_lost,
        patched,
        status,
        ok,
        err,
    }: ApplyNodePatchAndSubArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        let ng = grans.len();
        let gives_ptr = gives.as_ref().map_or(ptr::null(), |g| g.as_ptr());
        if status.is_ok() && *ok && ng > 0 {
            let (mut widened, mut pok) = (false, false);
            *status = sift_rs_f2a_scope_patch_node(SiftRsF2aScopePatchNodeArgs {
                old,
                nd,
                dirty_mask: 0,
                grans: grans.as_ptr(),
                ngrans: ng as u32,
                adds: gives_ptr,
                ref_overrides: refs_override,
                l1_sh: l2_l1_sh,
                has_time: l2_has_time,
                dual_excl: false,
                out: patched,
                time_widened: &mut widened,
                ok_out: &mut pok,
                err,
            });
            if status.is_ok() {
                *ok = pok && !widened;
            }
        }
        if status.is_ok() && *ok && !psub.is_null() && ng > 0 {
            if !gives_ptr.is_null() {
                let mut aok = false;
                *status = sift_rs_f2a_psub_add_many(psub, pid, gives_ptr, ng as u32, &mut aok, err);
                if status.is_ok() && !aok {
                    *ok = false;
                }
            }
            if status.is_ok() && *ok {
                let mut sok = false;
                *status =
                    sift_rs_f2a_psub_sub_many(psub, pid, grans.as_ptr(), ng as u32, &mut sok, err);
                if status.is_ok() {
                    *ok = sok;
                }
            }
        }
        let [l0, l1, l2_l, l3] = loss;
        let [t0, t1, t2, t3] = time_lost;
        let mut gives_opt = gives;
        for (i, g) in grans.iter_mut().enumerate() {
            if let Some(gv) = gives_opt.as_deref_mut()
                && status.is_ok()
                && *ok
            {
                *status = sift_rs_f2a_scope_add_gran_into(&mut *l2, &gv[i], err);
            }
            if status.is_ok() && *ok {
                let mut sok = false;
                *status = sift_rs_f2a_scope_sub_gran_into(SiftRsF2aScopeSubGranIntoArgs {
                    l2,
                    g: &*g,
                    loss_all: l0,
                    time_all: t0,
                    loss_mo: l1,
                    time_mo: t1,
                    loss_day: l2_l,
                    time_day: t2,
                    loss_ex: l3,
                    time_ex: t3,
                    sub_days: true,
                    ok_out: &mut sok,
                    err,
                });
                if status.is_ok() {
                    *ok = sok;
                }
            }
            sift_scope_sub_state_free(g);
            if let Some(gv) = gives_opt.as_deref_mut() {
                sift_scope_sub_state_free(&mut gv[i]);
            }
        }
    }
}
pub(crate) mod patch;
pub(crate) use patch::{
    SiftRsF2aScopePatchMembershipArgs, SiftRsF2aScopeTakeRowsArgs,
    sift_rs_f2a_scope_patch_membership, sift_rs_f2a_scope_take_rows, sift_scope_slice_swaps,
};
#[inline]
fn min_slice_rows(nrows: u32) -> u32 {
    if nrows <= 512 {
        SIFT_SCOPE_MIN_SLICE_ROWS
    } else {
        SIFT_SCOPE_MIN_SLICE_ROWS.max(nrows / 4)
    }
}
struct DeltaPart {
    part_id: u64,
    taken: SiftKeySubStateC,
    live: SiftKeySubStateC,
}
pub(crate) struct Delta {
    spec_shape: SiftScopeShapeC,
    bin_cut: *const [f64; 2],
    taken_src: *const crate::cube::abi::SiftScopeGranSourceC,
    moves: bool,
    pm: *const SiftScopePairMapC,
    key: i64,
    dsets: bool,
    shape: SiftScopeShapeC,
    has_time: bool,
    parts: Vec<DeltaPart>,
    rows: Vec<u64>,
    moved: Vec<u64>,
    slices: Vec<SiftSliceSwapC>,
    sub_granules: *mut u64,
}
impl Delta {
    unsafe fn delta_part(
        &mut self,
        part_id: u64,
        err: &mut SiftErrBuf,
    ) -> Result<usize, SiftStatus> {
        unsafe {
            sift_f2a_phase_visit_row_delta(0);
            if let Some(pos) = self.parts.iter().position(|p| p.part_id == part_id) {
                return Ok(pos);
            }
            let mut taken: SiftKeySubStateC = FromZeros::new_zeroed();
            let mut live: SiftKeySubStateC = FromZeros::new_zeroed();
            crate::check_status(sift_rs_f2a_scope_sub_state_init(
                &raw mut taken,
                self.shape,
                self.has_time,
                false,
                false,
                err,
            ))?;
            let st = sift_rs_f2a_scope_sub_state_init(
                &raw mut live,
                self.shape,
                self.has_time,
                false,
                false,
                err,
            );
            if !st.is_ok() {
                sift_scope_sub_state_free(&raw mut taken);
                return Err(st);
            }
            self.parts.push(DeltaPart {
                part_id,
                taken: taken,
                live: live,
            });
            Ok(self.parts.len() - 1)
        }
    }
    unsafe fn free_all(&mut self, keep_outputs: bool) {
        unsafe {
            sift_f2a_phase_visit_row_delta(4);
            for p in &mut self.parts {
                sift_scope_sub_state_free(&mut p.taken);
                sift_scope_sub_state_free(&mut p.live);
            }
            self.parts.clear();
            self.moved.clear();
            if !keep_outputs {
                for sl in &self.slices {
                    pfree(sl.bytes);
                }
                self.slices.clear();
                self.rows.clear();
            }
        }
    }
}
fn cube_of(st: &SiftKeySubStateC, month: i32) -> *const SiftScopeCubeAccC {
    if month == SIFT_SCOPE_NO_MONTH {
        &st.all
    } else {
        unsafe { sift_smonth_find(&st.months, month) }
    }
}
unsafe fn dset_has(c: *const SiftScopeCubeAccC, d: u32, id: i64) -> bool {
    unsafe {
        if c.is_null() {
            return false;
        }
        let cr = &*c;
        if cr.dset[d as usize].is_null() {
            return false;
        }
        let mut n = 0u32;
        let ids = sift_scube_dset_ids(c, d, &mut n);
        if ids.is_null() || n == 0 {
            return false;
        }
        let slice = core::slice::from_raw_parts(ids, n as usize);
        slice.binary_search(&id).is_ok()
    }
}
unsafe extern "C" fn delta_gone_cb(
    arg: *const c_void,
    d: u32,
    id: i64,
    month: i32,
    part_id: u64,
) -> bool {
    unsafe {
        sift_f2a_phase_visit_row_delta(1);
        let dl = &*arg.cast::<Delta>();
        for p in &dl.parts {
            if p.part_id == part_id {
                let in_taken = dset_has(cube_of(&p.taken, month), d, id);
                if !in_taken {
                    return false;
                }
                return !dset_has(cube_of(&p.live, month), d, id);
            }
        }
        false
    }
}
struct GranuleFold {
    into: [*mut SiftKeySubStateC; 3],
    ninto: usize,
    slice: *mut SiftScopeCubeAccC,
    note_rows: bool,
    give: *mut SiftKeySubStateC,
    taken_from: usize,
}
unsafe fn fold_granule(
    dl: &mut Delta,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gref: SiftScopeGranRefC,
    f: &GranuleFold,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2a_phase_visit_row_delta(2);
        let caller_cx = sift_host_current_mcxt();
        let mut gran_cx = ptr::null_mut();
        crate::try_status!(sift_f2a_allocset_exact_create(
            caller_cx,
            c"scope take rows granule".as_ptr(),
            &mut gran_cx,
            err,
        ));
        let mut rows: SiftScopeRowsFullC = FromZeros::new_zeroed();
        let rows = &mut rows;
        let mut map = ptr::null();
        let st =
            sift_f2a_gran_source_rows(src, gref.global_granule_idx, gran_cx, rows, &mut map, err);
        if !st.is_ok() {
            sift_f2a_mcxt_delete(gran_cx);
            return st;
        }
        if !dl.sub_granules.is_null() {
            *dl.sub_granules += 1;
        }
        let pure = gref.slice_id == SIFT_SCOPE_PURE_GRANULE;
        let rb = rows.as_rows();
        let mut status = SiftStatus::Ok;
        for r in 0..rb.n {
            let ri = r as usize;
            if !rb.excluded.is_null() {
                if *rb.excluded.add(ri) != 0 {
                    continue;
                }
            }
            if !rb.member_null.is_null() {
                if *rb.member_null.add(ri) != 0 {
                    continue;
                }
            }
            if !pure {
                let mem = *rb.member.add(ri);
                let mut owns = false;
                status = sift_rs_f2a_spm_owns_key(dl.pm, mem, dl.key, &mut owns, err);
                if !status.is_ok() {
                    break;
                }
                if !owns {
                    continue;
                }
            }
            for i in 0..f.ninto {
                status = sift_rs_f2a_scope_fold_row(f.into[i], rb, r, map, dl.bin_cut, false, err);
                if !status.is_ok() {
                    break;
                }
            }
            if !status.is_ok() {
                break;
            }
            if !f.slice.is_null() {
                status = scube_add_row_inner(f.slice, rb, r, map, dl.bin_cut, err);
                if !status.is_ok() {
                    break;
                }
            }
            let row_tag = (u64::from(gref.global_granule_idx) << 16) | u64::from(r);
            if !f.give.is_null() && dl.rows[f.taken_from..].binary_search(&row_tag).is_ok() {
                status = sift_rs_f2a_scope_fold_row(f.give, rb, r, map, dl.bin_cut, false, err);
                if !status.is_ok() {
                    break;
                }
                dl.moved.push(row_tag);
            }
            if f.note_rows {
                dl.rows.push(row_tag);
            }
        }
        sift_f2a_mcxt_delete(gran_cx);
        status
    }
}
unsafe fn put_slice_swap(
    dl: &mut Delta,
    slice_id: u32,
    gidx: u32,
    cube: *const SiftScopeCubeAccC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut sb = crate::f2::cube::stringinfo_new(1024);
        let st = sift_rs_f2a_scube_write(ptr::from_mut(&mut sb).cast::<c_void>(), cube, err);
        if !st.is_ok() {
            pfree(sb.data);
            return st;
        }
        let cr = &*cube;
        dl.slices.push(SiftSliceSwapC {
            slice_id,
            pad: 0,
            entry: SiftScopeL0SliceEntryC {
                global_granule_idx: gidx,
                row_count: cr.row_count as u32,
                cube_off: 0,
                cube_len: sb.len as u32,
                time_min: if cr.has_time { cr.time_min } else { 0 },
                time_max: if cr.has_time { cr.time_max } else { 0 },
            },
            bytes: sb.data,
        });
        SiftStatus::Ok
    }
}
unsafe fn swap_slice(
    dl: &mut Delta,
    gref: SiftScopeGranRefC,
    cube: *mut SiftScopeCubeAccC,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        sift_f2a_phase_visit_row_delta(3);
        let keeps = (*cube).row_count > 0;
        let mut st = SiftStatus::Ok;
        if keeps {
            st = put_slice_swap(dl, gref.slice_id, gref.global_granule_idx, cube, err);
        }
        sift_scube_free(cube);
        st.into_result()?;
        Ok(keeps)
    }
}
fn keep_moved(dl: &mut Delta, from: usize) {
    sift_f2a_phase_visit_row_delta(5);
    let mut w = from;
    for i in from..dl.rows.len() {
        let row = dl.rows[i];
        if dl.moved.binary_search(&row).is_err() {
            dl.rows[w] = row;
            w += 1;
        }
    }
    dl.rows.truncate(w);
    dl.moved.clear();
}
pub(crate) struct TakeNodeArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub(crate) dl: &'a0 mut Delta,
    pub(crate) old: *const SiftScopeMetaC,
    pub(crate) nd: &'a1 SiftScopeL1NodeC,
    pub(crate) src: *const crate::cube::abi::SiftScopeGranSourceC,
    pub(crate) taken: &'a2 [u32],
    pub(crate) live: &'a3 [u32],
    pub(crate) l2: *mut SiftKeySubStateC,
    pub(crate) psub: *mut c_void,
    pub(crate) patched: *mut SiftKeyNodeRecC,
    pub(crate) found: &'a4 mut u32,
    pub(crate) loss: &'a5 mut [SiftScopeSubLossC; 4],
    pub(crate) time_lost: &'a6 mut [bool; 4],
    pub(crate) err: &'a7 mut SiftErrBuf,
}
unsafe fn take_node(
    TakeNodeArgs {
        dl,
        old,
        nd,
        src,
        taken,
        live,
        l2,
        psub,
        patched,
        found,
        loss,
        time_lost,
        err,
    }: TakeNodeArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        sift_f2a_phase_visit_row_delta(6);
        let (refs, _nr, pid) = load_node_refs_and_pid(old, nd, psub, err)?;
        let (l2_shape, l2_l1_sh, l2_has_time) = ((*l2).shape, (*l2).l1_sh, (*l2).has_time);
        let mut grans: Vec<SiftKeySubStateC> = Vec::with_capacity(SIFT_SCOPE_L1_CAP);
        let mut gives: Vec<SiftKeySubStateC> = Vec::with_capacity(SIFT_SCOPE_L1_CAP);
        let mut ok = true;
        let mut status = SiftStatus::Ok;
        for &gref in refs.iter().take(nd.nrefs as usize) {
            if !ok || !status.is_ok() {
                break;
            }
            let is_taken = taken.binary_search(&gref.global_granule_idx).is_ok();
            let sliced = is_taken && gref.slice_id < SIFT_SCOPE_INLINE_SCAN;
            let reads_live =
                dl.dsets && (is_taken || live.binary_search(&gref.global_granule_idx).is_ok());
            let moves = is_taken && dl.moves;
            if !is_taken && !reads_live {
                continue;
            }
            let from = dl.rows.len();
            let part_idx = if !psub.is_null() {
                match dl.delta_part(pid, err) {
                    Ok(idx) => Some(idx),
                    Err(st) => {
                        status = st;
                        break;
                    }
                }
            } else {
                None
            };
            if is_taken {
                let g_st = match init_sub_state_plain(l2_shape, l2_has_time, err) {
                    Ok(v) => v,
                    Err(st) => {
                        status = st;
                        break;
                    }
                };
                let gv_st = match init_sub_state_plain(l2_shape, l2_has_time, err) {
                    Ok(v) => v,
                    Err(st) => {
                        let mut g_st = g_st;
                        sift_scope_sub_state_free(&mut g_st);
                        status = st;
                        break;
                    }
                };
                grans.push(g_st);
                gives.push(gv_st);
                let g_idx = grans.len() - 1;
                let g_ptr = ptr::from_mut(&mut grans[g_idx]);
                let p0_taken = ptr::from_mut(&mut dl.parts[0].taken);
                let p_taken = part_idx.map_or(ptr::null_mut(), |idx| {
                    ptr::from_mut(&mut dl.parts[idx].taken)
                });
                let f = GranuleFold {
                    into: [g_ptr, p0_taken, p_taken],
                    ninto: if part_idx.is_some() { 3 } else { 2 },
                    slice: ptr::null_mut(),
                    note_rows: true,
                    give: ptr::null_mut(),
                    taken_from: 0,
                };
                let taken_src = dl.taken_src;
                status = fold_granule(dl, taken_src, gref, &f, err);
                if !status.is_ok() {
                    break;
                }
                *found += 1;
            }
            let mut slice: SiftScopeCubeAccC = FromZeros::new_zeroed();
            if sliced {
                status = scube_init_inner(&raw mut slice, dl.spec_shape, err);
                if !status.is_ok() {
                    break;
                }
            }
            if reads_live || sliced || moves {
                let p0_live = ptr::from_mut(&mut dl.parts[0].live);
                let p_live = part_idx.map_or(ptr::null_mut(), |idx| {
                    ptr::from_mut(&mut dl.parts[idx].live)
                });
                let f = GranuleFold {
                    into: [p0_live, p_live, ptr::null_mut()],
                    ninto: if !reads_live {
                        0
                    } else if part_idx.is_some() {
                        2
                    } else {
                        1
                    },
                    slice: if sliced {
                        &raw mut slice
                    } else {
                        ptr::null_mut()
                    },
                    note_rows: false,
                    give: if moves {
                        let gv_idx = gives.len() - 1;
                        ptr::from_mut(&mut gives[gv_idx])
                    } else {
                        ptr::null_mut()
                    },
                    taken_from: from,
                };
                status = fold_granule(dl, src, gref, &f, err);
                if !status.is_ok() {
                    if sliced {
                        sift_scube_free(&raw mut slice);
                    }
                    break;
                }
                if moves {
                    keep_moved(dl, from);
                }
            }
            if sliced {
                match swap_slice(dl, gref, &raw mut slice, err) {
                    Ok(v) => ok = v,
                    Err(st) => {
                        status = st;
                        break;
                    }
                }
            }
        }
        apply_node_patch_and_sub(ApplyNodePatchAndSubArgs {
            old,
            nd,
            l2,
            psub,
            pid,
            l2_l1_sh,
            l2_has_time,
            grans: &mut grans,
            gives: Some(&mut gives),
            refs_override: ptr::null(),
            loss,
            time_lost,
            patched,
            status: &mut status,
            ok: &mut ok,
            err,
        });
        status.into_result()?;
        Ok(ok)
    }
}
pub unsafe fn sift_scope_keep_l2(pr: &mut SiftCubeKeyPlanC, l2r: &mut SiftKeySubStateC) {
    unsafe {
        sift_f2a_phase_visit_row_delta(7);
        let kc = palloc(size_of::<SiftScopeCubeAccC>(), false).cast::<SiftScopeCubeAccC>();
        *kc = l2r.all;
        pr.kept_cube = kc;
        pr.kept_excl = l2r.excl;
        if l2r.has_time {
            let km =
                palloc(size_of::<SiftScopeMonthTableC>(), false).cast::<SiftScopeMonthTableC>();
            let kd = palloc(size_of::<SiftScopeDayTableC>(), false).cast::<SiftScopeDayTableC>();
            *km = l2r.months;
            *kd = l2r.days;
            pr.kept_months = km;
            pr.kept_days = kd;
            return;
        }
        sift_smonth_free(&mut l2r.months);
        sift_sday_free(&mut l2r.days);
    }
}
