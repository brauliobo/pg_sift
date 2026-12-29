use super::distinct::SiftDictEnc;
use super::host_err_from_buf;
use super::ops::SiftCompactLineageGranC;
use super::soa_pack::SiftPreaggSketchSpec;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::part_buf_append;
use crate::shared::{SiftPartBuf, SiftPreaggCubeDesc, SiftPreaggDistRef};
use core::ffi::{c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::merge_exec::{MergeGroupsState, pack_subtracted_cells};
use sift_f2_preagg::merge_runs_exec::{
    LineageGranMeta, LineageSrcMeta, MergeRunHost, MergeRunPlanOpts, build_gran_runs,
};
use sift_f2_preagg::wire::{PreaggDistRef, PreaggSketchSpec, SIFT_DERIVED_LEAF_BASE};
use sift_host::SiftError;
/// C-ABI mirror of `SiftPreaggMergeDicts` in `src/col/f2/preagg/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggMergeDictsC {
    pub base: *const *const SiftDictEnc,
    pub derived: *const *const SiftDictEnc,
    pub ncols: c_int,
    pub nderived: c_int,
}
pub type SiftRemapCodeFn = Option<unsafe extern "C" fn(*const c_void, u16, u32) -> u32>;
pub type SiftSketchReadTryFn =
    unsafe extern "C" fn(*mut c_void, u32, u32, *mut *const u8, *mut SiftErrBuf) -> SiftStatus;
pub type SiftDistReadTryFn = unsafe extern "C" fn(
    *mut c_void,
    *const SiftPreaggDistRef,
    *mut *const u8,
    *mut bool,
    *mut SiftErrBuf,
) -> SiftStatus;
pub type SiftFreeFn = unsafe extern "C" fn(*mut c_void);
#[inline]
unsafe fn read_dist_via_cb(
    dist_read: SiftDistReadTryFn,
    free_fn: SiftFreeFn,
    io_ctx: *mut c_void,
    dref: PreaggDistRef,
) -> Result<Vec<u8>, SiftError> {
    unsafe {
        let cref = SiftPreaggDistRef {
            off: dref.off,
            len: dref.len,
            mode: dref.mode,
            count: dref.count,
        };
        let (mut ptr_out, mut need_free, mut eb) =
            (core::ptr::null(), false, SiftErrBuf::default());
        let rc = dist_read(io_ctx, &cref, &mut ptr_out, &mut need_free, &mut eb);
        if rc != SiftStatus::Ok {
            return Err(host_err_from_buf(rc, &eb));
        }
        if ptr_out.is_null() || dref.len == 0 {
            return Ok(Vec::new());
        }
        let v = opt_slice(ptr_out, usize::from(dref.len)).to_vec();
        if need_free {
            free_fn(ptr_out.cast_mut().cast());
        }
        Ok(v)
    }
}
#[inline]
unsafe fn merge_dict_len(dicts: *const SiftPreaggMergeDictsC, leaf: u16) -> Option<u32> {
    if dicts.is_null() {
        return None;
    }
    unsafe {
        let d = &*dicts;
        if leaf >= SIFT_DERIVED_LEAF_BASE {
            let idx = usize::from(leaf - SIFT_DERIVED_LEAF_BASE);
            if d.derived.is_null() || idx >= d.nderived.max(0) as usize {
                return None;
            }
            let dp = *d.derived.add(idx);
            (!dp.is_null()).then(|| (*dp).n)
        } else {
            let idx = usize::from(leaf);
            if d.base.is_null() || idx >= d.ncols.max(0) as usize {
                return None;
            }
            let dp = *d.base.add(idx);
            (!dp.is_null()).then(|| (*dp).n)
        }
    }
}
#[inline]
fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    host_err_from_buf(st, eb)
}
pub(crate) unsafe fn sift_rs_preagg_merge_groups_new(
    cd: *const SiftPreaggCubeDesc,
    sketches: *const SiftPreaggSketchSpec,
    packed: bool,
) -> *mut c_void {
    unsafe {
        let cd_r = *cd;
        let nsk = usize::from(cd_r.nsketches);
        let sk_r: Vec<PreaggSketchSpec> = if nsk > 0 && !sketches.is_null() {
            opt_slice(sketches, nsk)
                .iter()
                .map(|s| PreaggSketchSpec {
                    leaf: s.leaf,
                    kind: s.kind,
                    k: s.k,
                    pad: s.pad,
                })
                .collect()
        } else {
            Vec::new()
        };
        Box::into_raw(Box::new(MergeGroupsState::new(cd_r, sk_r, packed))).cast()
    }
}
pub(crate) unsafe fn sift_rs_preagg_merge_groups_free(handle: *mut c_void) {
    if !handle.is_null() {
        unsafe { drop(Box::from_raw(handle.cast::<MergeGroupsState>())) };
    }
}
pub(crate) unsafe fn sift_rs_preagg_merge_granule(
    handle: *mut c_void,
    cells_raw: *const u8,
    ncells: u32,
    dicts: *const SiftPreaggMergeDictsC,
    remap: SiftRemapCodeFn,
    remap_arg: *const c_void,
    sketch_read: SiftSketchReadTryFn,
    dist_read: SiftDistReadTryFn,
    free_fn: SiftFreeFn,
    io_ctx: *mut c_void,
    ngroups_out: *mut u32,
) -> Result<bool, SiftError> {
    unsafe {
        let st = &mut *handle.cast::<MergeGroupsState>();
        let total = (ncells as usize) * st.cd.cell_size();
        let raw_slice = if total == 0 || cells_raw.is_null() {
            &[][..]
        } else {
            opt_slice(cells_raw, total)
        };
        let remap_cb = |leaf: u16, code: u32| -> u32 {
            match remap {
                Some(f) => f(remap_arg, leaf, code),
                None => code,
            }
        };
        let dict_cb = |leaf: u16| -> Option<u32> { merge_dict_len(dicts, leaf) };
        let mut read_sketch_cb = |off: u32, len: u32| -> Result<Vec<u8>, SiftError> {
            let mut ptr_out = core::ptr::null();
            let mut eb = SiftErrBuf::default();
            let rc = sketch_read(io_ctx, off, len, &mut ptr_out, &mut eb);
            rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
            if ptr_out.is_null() || len == 0 {
                return Ok(Vec::new());
            }
            let v = opt_slice(ptr_out, len as usize).to_vec();
            free_fn(ptr_out.cast_mut().cast());
            Ok(v)
        };
        let mut read_dist_cb = |dref: PreaggDistRef| -> Result<Vec<u8>, SiftError> {
            read_dist_via_cb(dist_read, free_fn, io_ctx, dref)
        };
        let ok = st.merge_granule(
            raw_slice,
            ncells as usize,
            &remap_cb,
            &dict_cb,
            &mut read_sketch_cb,
            &mut read_dist_cb,
        )?;
        if !ngroups_out.is_null() {
            *ngroups_out = st.ngroups();
        }
        Ok(ok)
    }
}
pub unsafe fn sift_rs_preagg_merge_emit_groups(
    handle: *mut MergeGroupsState,
    dicts: *const SiftPreaggMergeDictsC,
    cells: &mut SiftPartBuf,
    dist: &mut SiftPartBuf,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = &mut *handle;
        let cells_buf = &mut *cells;
        let dist_buf = &mut *dist;
        let dict_cb = |leaf: u16| -> Option<u32> { merge_dict_len(dicts, leaf) };
        let (mut cells_bytes, mut dist_bytes) = (Vec::new(), Vec::new());
        let emitted = st.emit_groups(
            &dict_cb,
            cells_buf.len,
            dist_buf.len,
            &mut cells_bytes,
            &mut dist_bytes,
        );
        if emitted.is_some() {
            let ok1 = cells_bytes.is_empty() || part_buf_append(cells_buf, &cells_bytes);
            let ok2 = dist_bytes.is_empty() || part_buf_append(dist_buf, &dist_bytes);
            *ok_out = ok1 && ok2;
        } else {
            *ok_out = false;
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_preagg_pack_subtracted_cells(
    cd: *mut SiftPreaggCubeDesc,
    cells_raw: *const u8,
    ncells: u32,
    dist_read: SiftDistReadTryFn,
    free_fn: SiftFreeFn,
    io_ctx: *mut c_void,
    cells_out: *mut SiftPartBuf,
    dist_out: &mut SiftPartBuf,
    nlive_out: &mut u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (cd_r, dist_base) = (*cd, dist_out.len as u32);
        let total = (ncells as usize) * cd_r.cell_size();
        let raw_slice = if total == 0 || cells_raw.is_null() {
            &[][..]
        } else {
            opt_slice(cells_raw, total)
        };
        let mut read_dist_cb = |dref: PreaggDistRef| -> Result<Vec<u8>, SiftError> {
            read_dist_via_cb(dist_read, free_fn, io_ctx, dref)
        };
        let (mut c_bytes, mut d_bytes) = (Vec::new(), Vec::new());
        let res = pack_subtracted_cells(
            &cd_r,
            raw_slice,
            ncells as usize,
            dist_base,
            &mut read_dist_cb,
            &mut c_bytes,
            &mut d_bytes,
        )?;
        if let Some((nlive, new_flags)) = res {
            let ok1 = c_bytes.is_empty() || part_buf_append(&mut *cells_out, &c_bytes);
            let ok2 = d_bytes.is_empty() || part_buf_append(&mut *dist_out, &d_bytes);
            (*cd).flags = new_flags;
            (*cd).max_groups_per_gran = nlive;
            *nlive_out = nlive;
            *ok_out = ok1 && ok2;
        } else {
            *nlive_out = 0;
            *ok_out = false;
        }
        Ok(())
    }
}
/// C-ABI mirror of `SiftCompactLineageSrc` in `src/col/f2/f2.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCompactLineageSrcC {
    pub src_gen: u64,
    pub dv_gen: u64,
    pub live_rows: u64,
    pub ndead: u32,
    pub ngranules: u32,
    pub flags: u32,
    pub reserved: u32,
}
const _: () = assert!(core::mem::size_of::<SiftCompactLineageSrcC>() == 40);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPlannedGranRunC {
    pub rec_ptr: *const c_void,
    pub src_gen: u64,
    pub src_idx: u32,
    pub src_gran: u32,
    pub out_gran: u32,
    pub slot_off: u32,
    pub span: u32,
    pub needs_rewrite: bool,
    pub needs_corr: bool,
    pub apply_dv: bool,
    pub apply_cd: bool,
    pub route_changed: bool,
    pub dirty: bool,
    pub _pad: [u8; 2],
}
fn lineage_source(s: &SiftCompactLineageSrcC) -> LineageSrcMeta {
    LineageSrcMeta {
        src_gen: s.src_gen,
        dv_gen: s.dv_gen,
        ndead: s.ndead,
        ngranules: s.ngranules,
    }
}
pub(crate) unsafe fn sift_rs_preagg_build_gran_runs<H: MergeRunHost>(
    sources: &[SiftCompactLineageSrcC],
    gmap: &[SiftCompactLineageGranC],
    ng: u32,
    gran_att_bloom: *const u64,
    folded_flags: *const u16,
    nfolded: u32,
    has_lookup: bool,
    has_corrs_complete: bool,
    relevant_fold: bool,
    spec_att_bloom: u64,
    write_ceiling: c_int,
    host: &mut H,
    rec_ptr_of: impl Fn(&H, usize) -> *const c_void,
    runs_out: *mut SiftPlannedGranRunC,
    runs_cap: u32,
    nruns_out: &mut c_int,
    any_rewrite_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let src_vec: Vec<LineageSrcMeta> = sources.iter().map(lineage_source).collect();
        let gmap_vec: Vec<LineageGranMeta> = gmap
            .iter()
            .map(|g| LineageGranMeta {
                src_idx: g.src_idx,
                src_granule: g.src_granule,
                flags: g.flags,
            })
            .collect();
        let bloom_opt = (!gran_att_bloom.is_null()).then(|| opt_slice(gran_att_bloom, ng as usize));
        let folded_opt =
            (!folded_flags.is_null()).then(|| opt_slice(folded_flags, nfolded as usize));
        let opts = MergeRunPlanOpts {
            has_lookup,
            has_corrs_complete,
            relevant_fold,
            spec_att_bloom,
            write_ceiling,
        };
        let res = build_gran_runs(host, &src_vec, &gmap_vec, bloom_opt, folded_opt, opts)?;
        match res {
            Some((planned, any_rw)) if planned.len() <= runs_cap as usize => {
                let out = opt_slice_mut(runs_out, planned.len());
                for (dst, r) in out.iter_mut().zip(planned.iter()) {
                    *dst = SiftPlannedGranRunC {
                        rec_ptr: r
                            .rec_slot
                            .map_or(core::ptr::null(), |idx| rec_ptr_of(host, idx)),
                        src_gen: r.src_gen,
                        src_idx: r.src_idx,
                        src_gran: r.src_gran,
                        out_gran: r.out_gran,
                        slot_off: r.slot_off,
                        span: r.span,
                        needs_rewrite: r.needs_rewrite,
                        needs_corr: r.needs_corr,
                        apply_dv: r.apply_dv,
                        apply_cd: r.apply_cd,
                        route_changed: r.route_changed,
                        dirty: r.dirty,
                        _pad: [0; 2],
                    };
                }
                *nruns_out = planned.len() as i32;
                *any_rewrite_out = any_rw;
            }
            _ => {
                *nruns_out = -1;
                *any_rewrite_out = false;
            }
        }
        Ok(())
    }
}
