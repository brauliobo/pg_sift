use super::distinct::SiftDictEnc;
use super::host_err_from_buf;
use super::ops::SiftCompactLineageGranC;
use super::soa_pack::SiftPreaggSketchSpec;
use crate::guard::opt_slice;
use crate::guard::opt_slice_mut;
use crate::host::part_buf_append;
use crate::shared::{SiftPartBuf, SiftPreaggCubeDesc, SiftPreaggDistRef};
use core::ffi::{c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::merge_exec::{MergeGroupsState, pack_subtracted_cells};
use sift_f2_preagg::merge_runs_exec::{
    DerivedRecMeta, LineageGranMeta, LineageSrcMeta, MergeRunHost, MergeRunPlanOpts,
    build_gran_runs,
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
            free_fn(ptr_out.cast_mut().cast::<c_void>());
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_merge_groups_new(
    cd: *const SiftPreaggCubeDesc,
    sketches: *const SiftPreaggSketchSpec,
    packed: bool,
    out_handle: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let state = {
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
                MergeGroupsState::new(cd_r, sk_r, packed)
            };
            let boxed = Box::into_raw(Box::new(state)).cast::<c_void>();
            *out_handle = boxed;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_merge_groups_free(handle: *mut c_void) {
    if !handle.is_null() {
        unsafe { drop(Box::from_raw(handle.cast::<MergeGroupsState>())) };
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_merge_granule(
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
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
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
                free_fn(ptr_out.cast_mut().cast::<c_void>());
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
            *ok_out = ok;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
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
#[derive(Debug)]
pub struct SiftRsPreaggPackSubtractedCellsArgs<'a0, 'a1, 'a2> {
    pub cd: *mut SiftPreaggCubeDesc,
    pub cells_raw: *const u8,
    pub ncells: u32,
    pub dist_read: SiftDistReadTryFn,
    pub free_fn: SiftFreeFn,
    pub io_ctx: *mut c_void,
    pub cells_out: *mut SiftPartBuf,
    pub dist_out: &'a0 mut SiftPartBuf,
    pub nlive_out: &'a1 mut u32,
    pub ok_out: &'a2 mut bool,
}
pub unsafe fn sift_rs_preagg_pack_subtracted_cells(
    SiftRsPreaggPackSubtractedCellsArgs {
        cd,
        cells_raw,
        ncells,
        dist_read,
        free_fn,
        io_ctx,
        cells_out,
        dist_out,
        nlive_out,
        ok_out,
    }: SiftRsPreaggPackSubtractedCellsArgs<'_, '_, '_>,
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
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedRecMetaC {
    pub rec_ptr: *const c_void,
    pub payload_id: u64,
    pub src_dv_gen: u64,
    pub flags: u32,
    pub src_ndead: u32,
    pub part_ngranules: u32,
    pub logical_start: u32,
    pub physical_start: u32,
    pub range_len: u32,
    pub is_slice: bool,
    pub _pad: [u8; 7],
}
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
pub type SiftRunFindRecFn = unsafe fn(
    *mut c_void,
    u64,
    u32,
    *mut SiftDerivedRecMetaC,
    *mut bool,
    *mut SiftErrBuf,
) -> SiftStatus;
pub type SiftRunDvAlignFn = unsafe fn(*mut c_void, u32, *mut bool, *mut SiftErrBuf) -> SiftStatus;
pub type SiftRunLookupSlotFn =
    unsafe fn(*mut c_void, *const c_void, u32, *mut c_int, *mut SiftErrBuf) -> SiftStatus;
pub type SiftRunCdFoldedFn =
    unsafe fn(crate::preagg::api::merge_relink::RunCdFoldedTryArgs) -> SiftStatus;
pub type SiftRunDictRemapFn =
    unsafe fn(*mut c_void, u32, *mut bool, *mut bool, *mut SiftErrBuf) -> SiftStatus;
struct CMergeRunHost {
    ctx: *mut c_void,
    find_rec: SiftRunFindRecFn,
    dv_align: SiftRunDvAlignFn,
    lookup_slot: SiftRunLookupSlotFn,
    cd_folded: SiftRunCdFoldedFn,
    dict_remap: SiftRunDictRemapFn,
    recs: Vec<*const c_void>,
}
impl MergeRunHost for CMergeRunHost {
    fn find_record(
        &mut self,
        src_gen: u64,
        sg: u32,
    ) -> Result<Option<(usize, DerivedRecMeta)>, SiftError> {
        let mut meta = SiftDerivedRecMetaC::default();
        let mut found = false;
        let mut eb = SiftErrBuf::default();
        let rc = unsafe { (self.find_rec)(self.ctx, src_gen, sg, &mut meta, &mut found, &mut eb) };
        rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
        if !found {
            return Ok(None);
        }
        let slot = self.recs.len();
        self.recs.push(meta.rec_ptr);
        Ok(Some((
            slot,
            DerivedRecMeta {
                flags: meta.flags,
                src_dv_gen: meta.src_dv_gen,
                src_ndead: meta.src_ndead,
                part_ngranules: meta.part_ngranules,
                is_slice: meta.is_slice,
                payload_id: meta.payload_id,
                logical_start: meta.logical_start,
                physical_start: meta.physical_start,
                range_len: meta.range_len,
            },
        )))
    }
    fn check_dv_aligned(&mut self, si: u32) -> Result<bool, SiftError> {
        let mut ok = false;
        let mut eb = SiftErrBuf::default();
        let rc = unsafe { (self.dv_align)(self.ctx, si, &mut ok, &mut eb) };
        rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
        Ok(ok)
    }
    fn check_lookup_slot(&mut self, rec_slot: usize, phys_off: u32) -> Result<i32, SiftError> {
        let mut st: c_int = 3;
        let mut eb = SiftErrBuf::default();
        let rc = unsafe {
            (self.lookup_slot)(self.ctx, self.recs[rec_slot], phys_off, &mut st, &mut eb)
        };
        rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
        Ok(st)
    }
    fn check_cd_folded(
        &mut self,
        rec_slot: usize,
        si: u32,
        src_base: u32,
        sg: u32,
        span: u32,
        dv_aligned: bool,
    ) -> Result<bool, SiftError> {
        let mut ok = false;
        let mut eb = SiftErrBuf::default();
        let rc = unsafe {
            (self.cd_folded)(crate::preagg::api::merge_relink::RunCdFoldedTryArgs {
                arg: self.ctx,
                rec: self.recs[rec_slot],
                si,
                src_base,
                sg,
                span,
                dv_aligned,
                ok: &mut ok,
                err: &mut eb,
            })
        };
        rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
        Ok(ok)
    }
    fn check_dict_remap(&mut self, si: u32) -> Result<Option<bool>, SiftError> {
        let mut ok = false;
        let mut needs_remap = false;
        let mut eb = SiftErrBuf::default();
        let rc = unsafe { (self.dict_remap)(self.ctx, si, &mut ok, &mut needs_remap, &mut eb) };
        rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
        Ok(ok.then_some(needs_remap))
    }
}
fn lineage_source(s: &SiftCompactLineageSrcC) -> LineageSrcMeta {
    LineageSrcMeta {
        src_gen: s.src_gen,
        dv_gen: s.dv_gen,
        ndead: s.ndead,
        ngranules: s.ngranules,
    }
}
#[derive(Debug)]
pub struct SiftRsPreaggBuildGranRunsArgs<'a0, 'a1, 'a2, 'a3> {
    pub sources: &'a0 [SiftCompactLineageSrcC],
    pub gmap: &'a1 [SiftCompactLineageGranC],
    pub ng: u32,
    pub gran_att_bloom: *const u64,
    pub folded_flags: *const u16,
    pub nfolded: u32,
    pub has_lookup: bool,
    pub has_corrs_complete: bool,
    pub relevant_fold: bool,
    pub spec_att_bloom: u64,
    pub write_ceiling: c_int,
    pub find_rec: SiftRunFindRecFn,
    pub dv_align: SiftRunDvAlignFn,
    pub lookup_slot: SiftRunLookupSlotFn,
    pub cd_folded: SiftRunCdFoldedFn,
    pub dict_remap: SiftRunDictRemapFn,
    pub cb_ctx: *mut c_void,
    pub runs_out: *mut SiftPlannedGranRunC,
    pub runs_cap: u32,
    pub nruns_out: &'a2 mut c_int,
    pub any_rewrite_out: &'a3 mut bool,
}
pub unsafe fn sift_rs_preagg_build_gran_runs(
    SiftRsPreaggBuildGranRunsArgs {
        sources,
        gmap,
        ng,
        gran_att_bloom,
        folded_flags,
        nfolded,
        has_lookup,
        has_corrs_complete,
        relevant_fold,
        spec_att_bloom,
        write_ceiling,
        find_rec,
        dv_align,
        lookup_slot,
        cd_folded,
        dict_remap,
        cb_ctx,
        runs_out,
        runs_cap,
        nruns_out,
        any_rewrite_out,
    }: SiftRsPreaggBuildGranRunsArgs<'_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (src_vec, gmap_vec, bloom_opt, folded_opt) = {
            let src_vec: Vec<LineageSrcMeta> = sources.iter().map(lineage_source).collect();
            let gmap_vec: Vec<LineageGranMeta> = gmap
                .iter()
                .map(|g| LineageGranMeta {
                    src_idx: g.src_idx,
                    src_granule: g.src_granule,
                    flags: g.flags,
                })
                .collect();
            let bloom_opt =
                (!gran_att_bloom.is_null()).then(|| opt_slice(gran_att_bloom, ng as usize));
            let folded_opt =
                (!folded_flags.is_null()).then(|| opt_slice(folded_flags, nfolded as usize));
            (src_vec, gmap_vec, bloom_opt, folded_opt)
        };
        let mut host = CMergeRunHost {
            ctx: cb_ctx,
            find_rec,
            dv_align,
            lookup_slot,
            cd_folded,
            dict_remap,
            recs: Vec::new(),
        };
        let opts = MergeRunPlanOpts {
            has_lookup,
            has_corrs_complete,
            relevant_fold,
            spec_att_bloom,
            write_ceiling,
        };
        let res = build_gran_runs(&mut host, &src_vec, &gmap_vec, bloom_opt, folded_opt, opts)?;
        match res {
            Some((planned, any_rw)) if planned.len() <= runs_cap as usize => {
                let out = opt_slice_mut(runs_out, planned.len());
                for (dst, r) in out.iter_mut().zip(planned.iter()) {
                    *dst = SiftPlannedGranRunC {
                        rec_ptr: r.rec_slot.map_or(core::ptr::null(), |idx| host.recs[idx]),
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
