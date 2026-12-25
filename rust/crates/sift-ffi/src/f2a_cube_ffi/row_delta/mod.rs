//! Live Rust replacement for `src/col/f2/cube/row_delta.c`.
//!
//! In-place key repair for rows-only deletions/moves and pure membership
//! removals (`sift_scope_take_rows`, `sift_scope_patch_membership`,
//! `sift_scope_keep_l2`, `sift_scope_free_taken`, `sift_scope_slice_swaps`).

use core::ffi::c_void;
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_L1_HAS_BLOOM, SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_MIN_SLICE_ROWS,
    SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_PURE_GRANULE, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_ENTITY_MONTH,
    SIFT_SMETA_MULTISET, SIFT_SMETA_NULL_FILTERED, SiftDsetGoneC, SiftKeyNodeRecC, SiftKeyPlanC,
    SiftKeySubStateC, SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeDictMapC, SiftScopeDirtyC,
    SiftScopeGranRefC, SiftScopeL0SliceEntryC, SiftScopeL1NodeC, SiftScopeMetaC,
    SiftScopeMonthTableC, SiftScopePairMapC, SiftScopeRowsFullC, SiftScopeShapeC,
    SiftScopeSubLossC, SiftSliceSwapC, sift_f2a_allocset_exact_create, sift_f2a_gran_source_caps,
    sift_f2a_gran_source_rows, sift_f2a_mcxt_delete, sift_f2a_phase_visit_row_delta,
    sift_f2a_refresh_job_row_delta_info, sift_f2a_refresh_job_row_delta_update,
    sift_f2a_scope_node_at, sift_f2a_scope_node_part_id, sift_f2a_spec_row_delta_info,
};
use crate::f2a_cube_ffi::cube::{
    scube_add_row_inner, scube_init_inner, sift_scube_dset_ids, sift_scube_free, sift_smonth_find,
    sift_smonth_free,
};
use crate::f2a_cube_ffi::cubewire::sift_rs_f2a_scube_write;
use crate::f2a_cube_ffi::dayblock::sift_sday_free;
use crate::f2a_cube_ffi::dirty::{
    sift_rs_f2a_scope_load_l2_state, sift_rs_f2a_scope_repair_l2_from_l1,
    sift_rs_f2a_scope_sub_state_init, sift_scope_sub_state_free, sub_loss_any_group,
};
use crate::f2a_cube_ffi::dirty_sub::{
    sift_rs_f2a_scope_fold_row, sift_rs_f2a_scope_patch_node, sift_rs_f2a_scope_sub_gran_into,
};
use crate::f2a_cube_ffi::object::sift_rs_f2a_scope_node_refs;
use crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_owns_key;
use crate::f2a_cube_ffi::repair_plan::{
    sift_dset_gone_dirty, sift_psub_free, sift_rs_f2a_psub_add_many, sift_rs_f2a_psub_begin,
    sift_rs_f2a_psub_finish, sift_rs_f2a_psub_sub_many, sift_rs_f2a_scope_add_gran_into,
    sift_rs_f2a_scope_sub_dsets_exact,
};
use crate::f2a_cube_ffi::{palloc, pfree};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(super) unsafe fn load_node_refs_and_pid(
    old: *const SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    psub: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<([SiftScopeGranRefC; SIFT_SCOPE_L1_CAP], u32, u64), SiftStatus> {
    let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
    let mut nr = 0u32;
    // SAFETY: reads node refs.
    let st = unsafe { sift_rs_f2a_scope_node_refs(old, nd, refs.as_mut_ptr(), &mut nr, err) };
    if !st.is_ok() {
        return Err(st);
    }
    let mut pid = 0u64;
    if !psub.is_null() {
        // SAFETY: reads node partition id.
        let st = unsafe { sift_f2a_scope_node_part_id(old.cast::<c_void>(), nd, &mut pid, err) };
        if !st.is_ok() {
            return Err(st);
        }
    }
    Ok((refs, nr, pid))
}

pub(super) unsafe fn init_sub_state_plain(
    shape: SiftScopeShapeC,
    has_time: bool,
    err: *mut SiftErrBuf,
) -> Result<SiftKeySubStateC, SiftStatus> {
    let mut st_out = MaybeUninit::<SiftKeySubStateC>::zeroed();
    // SAFETY: initializes `st_out`.
    let st = unsafe {
        sift_rs_f2a_scope_sub_state_init(st_out.as_mut_ptr(), shape, has_time, false, false, err)
    };
    if st.is_ok() {
        // SAFETY: initialized on success.
        Ok(unsafe { st_out.assume_init() })
    } else {
        Err(st)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn apply_node_patch_and_sub(
    old: *const SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    l2: *mut SiftKeySubStateC,
    psub: *mut c_void,
    pid: u64,
    l2_l1_sh: SiftScopeShapeC,
    l2_has_time: bool,
    grans: &mut [SiftKeySubStateC],
    gives: Option<&mut [SiftKeySubStateC]>,
    refs_override: *const SiftScopeGranRefC,
    loss: &mut [SiftScopeSubLossC; 4],
    time_lost: &mut [bool; 4],
    patched: *mut SiftKeyNodeRecC,
    status: &mut SiftStatus,
    ok: &mut bool,
    err: *mut SiftErrBuf,
) {
    let ng = grans.len();
    let gives_ptr = gives.as_ref().map_or(ptr::null(), |g| g.as_ptr());
    if status.is_ok() && *ok && ng > 0 {
        let mut widened = false;
        let mut pok = false;
        // SAFETY: patches L1 node with `grans` and optional `gives`/`refs_override`.
        *status = unsafe {
            sift_rs_f2a_scope_patch_node(
                old,
                nd,
                0,
                grans.as_ptr(),
                ng as u32,
                gives_ptr,
                refs_override,
                l2_l1_sh,
                l2_has_time,
                false,
                patched,
                &mut widened,
                &mut pok,
                err,
            )
        };
        if status.is_ok() {
            *ok = pok && !widened;
        }
    }
    if status.is_ok() && *ok && !psub.is_null() && ng > 0 {
        if !gives_ptr.is_null() {
            let mut aok = false;
            // SAFETY: adds moved rows to partition state.
            *status = unsafe {
                sift_rs_f2a_psub_add_many(psub, pid, gives_ptr, ng as u32, &mut aok, err)
            };
            if status.is_ok() && !aok {
                *ok = false;
            }
        }
        if status.is_ok() && *ok {
            let mut sok = false;
            // SAFETY: subtracts `grans` from partition state.
            *status = unsafe {
                sift_rs_f2a_psub_sub_many(psub, pid, grans.as_ptr(), ng as u32, &mut sok, err)
            };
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
            // SAFETY: adds moved rows into `l2`.
            *status = unsafe { sift_rs_f2a_scope_add_gran_into(l2, &gv[i], err) };
        }
        if status.is_ok() && *ok {
            let mut sok = false;
            // SAFETY: subtracts `g` from `l2`.
            *status = unsafe {
                sift_rs_f2a_scope_sub_gran_into(
                    l2, g, l0, t0, l1, t1, l2_l, t2, l3, t3, true, &mut sok, err,
                )
            };
            if status.is_ok() {
                *ok = sok;
            }
        }
        // SAFETY: frees `g`.
        unsafe { sift_scope_sub_state_free(g) };
        if let Some(gv) = gives_opt.as_deref_mut() {
            // SAFETY: frees `gv[i]`.
            unsafe { sift_scope_sub_state_free(&mut gv[i]) };
        }
    }
}

pub(crate) mod patch;

pub use patch::{
    sift_rs_f2a_scope_patch_membership, sift_rs_f2a_scope_take_rows, sift_scope_free_taken,
    sift_scope_slice_swaps,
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

struct Delta {
    spec_shape: SiftScopeShapeC,
    bin_cut: *const [f64; 2],
    taken_src: *const c_void,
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
        err: *mut SiftErrBuf,
    ) -> Result<usize, SiftStatus> {
        // SAFETY: records phase visit.
        unsafe { sift_f2a_phase_visit_row_delta(0) };
        if let Some(pos) = self.parts.iter().position(|p| p.part_id == part_id) {
            return Ok(pos);
        }
        let mut taken = MaybeUninit::<SiftKeySubStateC>::zeroed();
        let mut live = MaybeUninit::<SiftKeySubStateC>::zeroed();
        // SAFETY: initializes `taken`.
        let st = unsafe {
            sift_rs_f2a_scope_sub_state_init(
                taken.as_mut_ptr(),
                self.shape,
                self.has_time,
                false,
                false,
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        // SAFETY: initializes `live`.
        let st = unsafe {
            sift_rs_f2a_scope_sub_state_init(
                live.as_mut_ptr(),
                self.shape,
                self.has_time,
                false,
                false,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees `taken`.
            unsafe { sift_scope_sub_state_free(taken.as_mut_ptr()) };
            return Err(st);
        }
        self.parts.push(DeltaPart {
            part_id,
            // SAFETY: `taken` is initialized.
            taken: unsafe { taken.assume_init() },
            // SAFETY: `live` is initialized.
            live: unsafe { live.assume_init() },
        });
        Ok(self.parts.len() - 1)
    }

    unsafe fn free_all(&mut self, keep_outputs: bool) {
        // SAFETY: records phase visit.
        unsafe { sift_f2a_phase_visit_row_delta(4) };
        for p in &mut self.parts {
            // SAFETY: frees part sub-states.
            unsafe {
                sift_scope_sub_state_free(&mut p.taken);
                sift_scope_sub_state_free(&mut p.live);
            }
        }
        self.parts.clear();
        self.moved.clear();
        if !keep_outputs {
            for sl in &self.slices {
                // SAFETY: frees slice byte buffers.
                unsafe { pfree(sl.bytes.cast::<c_void>()) };
            }
            self.slices.clear();
            self.rows.clear();
        }
    }
}

unsafe fn cube_of(st: &SiftKeySubStateC, month: i32) -> *const SiftScopeCubeAccC {
    if month == SIFT_SCOPE_NO_MONTH {
        &st.all
    } else {
        // SAFETY: searches sorted/unsorted month table.
        unsafe { sift_smonth_find(&st.months, month) }
    }
}

unsafe fn dset_has(c: *const SiftScopeCubeAccC, d: u32, id: i64) -> bool {
    if c.is_null() {
        return false;
    }
    // SAFETY: `c` is non-null.
    let cr = unsafe { &*c };
    if cr.dset[d as usize].is_null() {
        return false;
    }
    let mut n = 0u32;
    // SAFETY: gets sorted distinct ids.
    let ids = unsafe { sift_scube_dset_ids(c, d, &mut n) };
    if ids.is_null() || n == 0 {
        return false;
    }
    // SAFETY: `ids` has `n` sorted elements.
    let slice = unsafe { core::slice::from_raw_parts(ids, n as usize) };
    slice.binary_search(&id).is_ok()
}

unsafe extern "C" fn delta_gone_cb(
    arg: *const c_void,
    d: u32,
    id: i64,
    month: i32,
    part_id: u64,
) -> bool {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_row_delta(1) };
    // SAFETY: `arg` points to `Delta`.
    let dl = unsafe { &*arg.cast::<Delta>() };
    for p in &dl.parts {
        if p.part_id == part_id {
            // SAFETY: checks `taken` and `live` distinct sets.
            let in_taken = unsafe { dset_has(cube_of(&p.taken, month), d, id) };
            if !in_taken {
                return false;
            }
            // SAFETY: checks `live` distinct set.
            return !unsafe { dset_has(cube_of(&p.live, month), d, id) };
        }
    }
    false
}

struct Fold {
    into: [*mut SiftKeySubStateC; 3],
    ninto: usize,
    slice: *mut SiftScopeCubeAccC,
    note_rows: bool,
    give: *mut SiftKeySubStateC,
    taken_from: usize,
}

unsafe fn fold_granule(
    dl: &mut Delta,
    src: *const c_void,
    gref: SiftScopeGranRefC,
    f: &Fold,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_row_delta(2) };
    // SAFETY: gets current memory context.
    let caller_cx = unsafe { sift_host_current_mcxt() };
    let mut gran_cx = ptr::null_mut();
    // SAFETY: creates temporary granule context.
    crate::try_status!(unsafe {
        sift_f2a_allocset_exact_create(
            caller_cx,
            c"scope take rows granule".as_ptr(),
            &mut gran_cx,
            err,
        )
    });
    let mut rows = MaybeUninit::<SiftScopeRowsFullC>::zeroed();
    // SAFETY: `rows` is zeroed.
    let rows = unsafe { rows.assume_init_mut() };
    let mut map: *const SiftScopeDictMapC = ptr::null();
    // SAFETY: calls `src->rows` inside `gran_cx`.
    let st = unsafe {
        sift_f2a_gran_source_rows(src, gref.global_granule_idx, gran_cx, rows, &mut map, err)
    };
    if !st.is_ok() {
        // SAFETY: deletes temporary context.
        unsafe { sift_f2a_mcxt_delete(gran_cx) };
        return st;
    }
    if !dl.sub_granules.is_null() {
        // SAFETY: `sub_granules` is valid.
        unsafe { *dl.sub_granules += 1 };
    }
    let pure = gref.slice_id == SIFT_SCOPE_PURE_GRANULE;
    let rb = rows.as_rows();
    let mut status = SiftStatus::Ok;
    for r in 0..rb.n {
        let ri = r as usize;
        if !rb.excluded.is_null() {
            // SAFETY: `ri < rb.n`.
            if unsafe { *rb.excluded.add(ri) != 0 } {
                continue;
            }
        }
        if !rb.member_null.is_null() {
            // SAFETY: `ri < rb.n`.
            if unsafe { *rb.member_null.add(ri) != 0 } {
                continue;
            }
        }
        if !pure {
            // SAFETY: `ri < rb.n`.
            let mem = unsafe { *rb.member.add(ri) };
            let mut owns = false;
            // SAFETY: checks pairmap ownership.
            status = unsafe { sift_rs_f2a_spm_owns_key(dl.pm, mem, dl.key, &mut owns, err) };
            if !status.is_ok() {
                break;
            }
            if !owns {
                continue;
            }
        }
        for i in 0..f.ninto {
            // SAFETY: folds row into target state.
            status = unsafe {
                sift_rs_f2a_scope_fold_row(f.into[i], rb, r, map, dl.bin_cut, false, err)
            };
            if !status.is_ok() {
                break;
            }
        }
        if !status.is_ok() {
            break;
        }
        if !f.slice.is_null() {
            // SAFETY: adds row to slice cube.
            status = unsafe { scube_add_row_inner(f.slice, rb, r, map, dl.bin_cut, err) };
            if !status.is_ok() {
                break;
            }
        }
        let row_tag = (u64::from(gref.global_granule_idx) << 16) | u64::from(r);
        if !f.give.is_null() && dl.rows[f.taken_from..].binary_search(&row_tag).is_ok() {
            // SAFETY: folds moved row into `give`.
            status =
                unsafe { sift_rs_f2a_scope_fold_row(f.give, rb, r, map, dl.bin_cut, false, err) };
            if !status.is_ok() {
                break;
            }
            dl.moved.push(row_tag);
        }
        if f.note_rows {
            dl.rows.push(row_tag);
        }
    }
    // SAFETY: deletes temporary granule context.
    unsafe { sift_f2a_mcxt_delete(gran_cx) };
    status
}

unsafe fn put_slice_swap(
    dl: &mut Delta,
    slice_id: u32,
    gidx: u32,
    cube: *const SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates StringInfo buffer.
    let mut sb = unsafe { crate::f2a_cube_ffi::stringinfo_new(1024) };
    // SAFETY: serializes slice cube.
    let st = unsafe { sift_rs_f2a_scube_write(ptr::from_mut(&mut sb).cast::<c_void>(), cube, err) };
    if !st.is_ok() {
        // SAFETY: frees `sb.data`.
        unsafe { pfree(sb.data.cast::<c_void>()) };
        return st;
    }
    // SAFETY: `cube` is valid.
    let cr = unsafe { &*cube };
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

unsafe fn swap_slice(
    dl: &mut Delta,
    gref: SiftScopeGranRefC,
    cube: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_row_delta(3) };
    // SAFETY: `cube` is valid.
    let keeps = unsafe { (*cube).row_count > 0 };
    let mut st = SiftStatus::Ok;
    if keeps {
        // SAFETY: serializes slice swap.
        st = unsafe { put_slice_swap(dl, gref.slice_id, gref.global_granule_idx, cube, err) };
    }
    // SAFETY: frees `cube`.
    unsafe { sift_scube_free(cube) };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(keeps)
}

fn keep_moved(dl: &mut Delta, from: usize) {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_row_delta(5) };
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

#[allow(clippy::too_many_arguments)]
unsafe fn take_node(
    dl: &mut Delta,
    old: *const SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    src: *const c_void,
    taken: &[u32],
    live: &[u32],
    l2: *mut SiftKeySubStateC,
    psub: *mut c_void,
    patched: *mut SiftKeyNodeRecC,
    found: &mut u32,
    loss: &mut [SiftScopeSubLossC; 4],
    time_lost: &mut [bool; 4],
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_row_delta(6) };
    // SAFETY: decodes node refs and optional partition id.
    let (refs, _nr, pid) = unsafe { load_node_refs_and_pid(old, nd, psub, err)? };
    // SAFETY: `l2` is valid.
    let (l2_shape, l2_l1_sh, l2_has_time) = unsafe { ((*l2).shape, (*l2).l1_sh, (*l2).has_time) };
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
            // SAFETY: ensures partition entry in `dl.parts`.
            match unsafe { dl.delta_part(pid, err) } {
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
            // SAFETY: initializes `g_st` and `gv_st`.
            let g_st = match unsafe { init_sub_state_plain(l2_shape, l2_has_time, err) } {
                Ok(v) => v,
                Err(st) => {
                    status = st;
                    break;
                }
            };
            // SAFETY: initializes `gv_st`.
            let gv_st = match unsafe { init_sub_state_plain(l2_shape, l2_has_time, err) } {
                Ok(v) => v,
                Err(st) => {
                    let mut g_st = g_st;
                    // SAFETY: frees `g_st`.
                    unsafe { sift_scope_sub_state_free(&mut g_st) };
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
            let f = Fold {
                into: [g_ptr, p0_taken, p_taken],
                ninto: if part_idx.is_some() { 3 } else { 2 },
                slice: ptr::null_mut(),
                note_rows: true,
                give: ptr::null_mut(),
                taken_from: 0,
            };
            let taken_src = dl.taken_src;
            // SAFETY: folds taken rows of granule.
            status = unsafe { fold_granule(dl, taken_src, gref, &f, err) };
            if !status.is_ok() {
                break;
            }
            *found += 1;
        }
        let mut slice = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        if sliced {
            // SAFETY: initializes `slice`.
            status = unsafe { scube_init_inner(slice.as_mut_ptr(), dl.spec_shape, err) };
            if !status.is_ok() {
                break;
            }
        }
        if reads_live || sliced || moves {
            let p0_live = ptr::from_mut(&mut dl.parts[0].live);
            let p_live = part_idx.map_or(ptr::null_mut(), |idx| {
                ptr::from_mut(&mut dl.parts[idx].live)
            });
            let f = Fold {
                into: [p0_live, p_live, ptr::null_mut()],
                ninto: if !reads_live {
                    0
                } else if part_idx.is_some() {
                    2
                } else {
                    1
                },
                slice: if sliced {
                    slice.as_mut_ptr()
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
            // SAFETY: folds live rows of granule.
            status = unsafe { fold_granule(dl, src, gref, &f, err) };
            if !status.is_ok() {
                if sliced {
                    // SAFETY: frees `slice`.
                    unsafe { sift_scube_free(slice.as_mut_ptr()) };
                }
                break;
            }
            if moves {
                keep_moved(dl, from);
            }
        }
        if sliced {
            // SAFETY: records swapped slice.
            match unsafe { swap_slice(dl, gref, slice.as_mut_ptr(), err) } {
                Ok(v) => ok = v,
                Err(st) => {
                    status = st;
                    break;
                }
            }
        }
    }

    // SAFETY: applies node patch, partition state update, L2 updates, and frees buffers.
    unsafe {
        apply_node_patch_and_sub(
            old,
            nd,
            l2,
            psub,
            pid,
            l2_l1_sh,
            l2_has_time,
            &mut grans,
            Some(&mut gives),
            ptr::null(),
            loss,
            time_lost,
            patched,
            &mut status,
            &mut ok,
            err,
        );
    }
    if !status.is_ok() {
        return Err(status);
    }
    Ok(ok)
}

/// C-ABI export for `sift_scope_keep_l2`.
///
/// # Safety
/// `p` and `l2` must be valid.
pub unsafe extern "C" fn sift_scope_keep_l2(p: *mut SiftKeyPlanC, l2: *mut SiftKeySubStateC) {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_row_delta(7) };
    // SAFETY: `p` and `l2` are valid.
    let (pr, l2r) = unsafe { (&mut *p, &mut *l2) };
    // SAFETY: allocates and populates `kept_cube`.
    let kc = unsafe { palloc(size_of::<SiftScopeCubeAccC>(), false) }.cast::<SiftScopeCubeAccC>();
    // SAFETY: moves `l2r.all` into `kc`.
    unsafe { *kc = l2r.all };
    pr.kept_cube = kc;
    pr.kept_excl = l2r.excl;
    if l2r.has_time {
        // SAFETY: allocates `kept_months` and `kept_days`.
        let km = unsafe { palloc(size_of::<SiftScopeMonthTableC>(), false) }
            .cast::<SiftScopeMonthTableC>();
        // SAFETY: allocates `kept_days`.
        let kd =
            unsafe { palloc(size_of::<SiftScopeDayTableC>(), false) }.cast::<SiftScopeDayTableC>();
        // SAFETY: moves tables into `pr`.
        unsafe {
            *km = l2r.months;
            *kd = l2r.days;
        }
        pr.kept_months = km;
        pr.kept_days = kd;
        return;
    }
    // SAFETY: frees unused empty tables.
    unsafe {
        sift_smonth_free(&mut l2r.months);
        sift_sday_free(&mut l2r.days);
    }
}
