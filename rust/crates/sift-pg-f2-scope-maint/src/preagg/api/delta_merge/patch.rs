use super::*;
use crate::f2::preagg::common::host_alloc_array;
use sift_pg_base::guard::opt_slice;
pub(super) unsafe fn read_rows(
    cd: *const SiftPreaggCubeDesc,
    v: *const sift_pg_col::host::types::CGranuleView,
    rows: *const u16,
    nrows: u16,
    erows: *const u32,
    nerows: u32,
    edim: &[bool; SIFT_PREAGG_MAX_DIMS],
    emeas: &[bool; SIFT_PREAGG_MAX_MEAS],
    edist: &[bool; SIFT_PREAGG_MAX_DIST],
    eenum: bool,
    reads: *const SiftPreaggReadsC,
    rv: &mut SiftDeltaRowValsC,
) -> bool {
    unsafe {
        let (cdr, rr) = (&*cd, &*reads);
        let ctx = PointReadCtx { v, reads, rows, nrows, erows, nerows };
        for d in 0..(cdr.ndims as usize) {
            let n = if edim[d] { nerows } else { u32::from(nrows) };
            let cap = n.max(1) as usize;
            let leaf = c_int::from(cdr.dim_leaf[d]);
            if cdr.dim_kind[d] != SIFT_PDIM_DICT32 {
                if !read_int_points(&ctx, leaf, edim[d], cap, &mut (*rv).dim[d], &mut (*rv).dnull[d]) {
                    return false;
                }
                let vals = opt_slice_mut((*rv).dim[d].cast_mut(), n as usize);
                let nulls = opt_slice_mut((*rv).dnull[d].cast_mut(), n as usize);
                if DimKind::from_u8(cdr.dim_kind[d]).is_some_and(|kind| !normalize_dim_values(kind, vals, nulls)) {
                    return false;
                }
            } else {
                let dptr: *const u8 = if !rr.cell_dict.is_null() && !(*rr.cell_dict.add(d)).is_null() {
                    (*rr.cell_dict.add(d)).cast()
                } else {
                    sift_granule_part_dict(v, leaf, SIFT_DICT_KIND_STR as i32).cast()
                };
                (*rv).dict[d] = dptr.cast();
                if dptr.is_null() {
                    return false;
                }
                let dstr_buf = host_alloc_array::<SiftStrCellC>(cap, false);
                (*rv).dstr[d] = dstr_buf;
                if !read_col_points(
                    &*v,
                    &*reads,
                    leaf,
                    edim[d],
                    rows,
                    nrows,
                    erows,
                    nerows,
                    SIFT_CELL_STR,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    dstr_buf,
                ) {
                    return false;
                }
            }
        }
        for m in 0..(cdr.nmeasures as usize) {
            let want_m = ((rr.meas >> m) & 1) != 0
                || usize::from(cdr.bin_meas) == m + 1
                || ((cdr.flags & SIFT_PCUBE_PER_FACT) != 0 && rr.per_fact);
            if !want_m {
                continue;
            }
            let cap = (if emeas[m] { nerows } else { u32::from(nrows) }).max(1) as usize;
            let is_f = cdr.meas_kind[m] >= SIFT_PMEAS_F4;
            (*rv).mnull[m] = host_alloc_array::<bool>(cap, false);
            if is_f {
                (*rv).fval[m] = host_alloc_array::<f64>(cap, false);
            } else {
                (*rv).ival[m] = host_alloc_array::<i64>(cap, false);
            }
            if !read_col_points(
                &*v,
                &*reads,
                c_int::from(cdr.meas_leaf[m]),
                emeas[m],
                rows,
                nrows,
                erows,
                nerows,
                if is_f { SIFT_CELL_F8 } else { SIFT_CELL_INT },
                (*rv).ival[m].cast_mut(),
                (*rv).fval[m].cast_mut(),
                (*rv).mnull[m].cast_mut(),
                ptr::null_mut(),
            ) {
                return false;
            }
        }
        for d in 0..(cdr.ndistinct as usize) {
            if ((rr.dist >> d) & 1) == 0 {
                continue;
            }
            let leaf = c_int::from(cdr.dist_leaf[d]);
            if !sift_granule_part_dict(v, leaf, SIFT_DICT_KIND_STR as i32).is_null() {
                return false;
            }
            let cap = (if edist[d] { nerows } else { u32::from(nrows) }).max(1) as usize;
            if !read_int_points(&ctx, leaf, edist[d], cap, &mut (*rv).dist[d], &mut (*rv).distnull[d]) {
                return false;
            }
        }
        if (cdr.flags & SIFT_PCUBE_ELEM_ENUM) != 0 && (cdr.flags & SIFT_PCUBE_PER_FACT) != 0 && rr.per_fact {
            let cap = (if eenum { nerows } else { u32::from(nrows) }).max(1) as usize;
            let enum_buf = host_alloc_array::<SiftStrCellC>(cap, false);
            (*rv).enum_str = enum_buf;
            if !read_col_points(
                &*v,
                &*reads,
                c_int::from(cdr.enum_leaf),
                eenum,
                rows,
                nrows,
                erows,
                nerows,
                SIFT_CELL_STR,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                enum_buf,
            ) {
                return false;
            }
        }
        true
    }
}
/* ---- 4. Contrib patching replacing col/f2/preagg/contrib_patch.c ---- */
fn load_patch_inputs(
    index: &sift_abi::HostRel,
    parts: &[&sift_pg_col::host::types::CSiftPart],
    ncols: c_int,
) -> Option<*mut SiftContribPatchInputC> {
    if parts.is_empty() {
        return Some(ptr::null_mut());
    }
    unsafe {
        let inputs = host_alloc_array::<SiftContribPatchInputC>(parts.len(), true);
        let slots = sift_pg_base::guard::opt_slice_mut(inputs, parts.len());
        for (slot, &part) in slots.iter_mut().zip(parts) {
            *slot = load_patch_input(index, part, ncols)?;
        }
        Some(inputs)
    }
}
fn load_patch_input(
    index: &sift_abi::HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    ncols: c_int,
) -> Option<SiftContribPatchInputC> {
    unsafe {
        let mut len = 0u64;
        let sec = sift_part_read_section(
            index.as_ptr(),
            part,
            sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
            &mut len,
        );
        if sec.is_null() || len == 0 {
            return None;
        }
        let dicts =
            if ncols > 0 { host_alloc_array::<*const SiftPartDictC>(ncols as usize, true) } else { ptr::null_mut() };
        let dicts_s = sift_pg_base::guard::opt_slice_mut(dicts, (ncols) as usize);
        for c in 0..ncols {
            dicts_s[c as usize] = load_part_dict(Some(index), part, c);
        }
        Some(SiftContribPatchInputC { sec_data: sec.cast(), sec_len: len, dicts, ndicts: ncols })
    }
}
/// The section of a merged part once `retired` parts have left it and `added` ones have come.
///
/// # Safety
/// The parts are open parts of `index`, and the current context outlives `'a`.
pub(crate) unsafe fn sift_preagg_contrib_patch_parts<'a>(
    index: &sift_abi::HostRel,
    prior_part: *const sift_pg_col::host::types::CSiftPart,
    retired: &[*const sift_pg_col::host::types::CSiftPart],
    added: &[*const sift_pg_col::host::types::CSiftPart],
) -> Option<&'a [u8]> {
    unsafe {
        if prior_part.is_null() || (retired.is_empty() && added.is_empty()) {
            return None;
        }
        let outer = sift_f2c_current_mem_ctx().cast::<u8>();
        let prior = &*prior_part.cast::<super::super::abi::CPart>();
        let ncols = c_int::from(prior.hdr().ncols);
        let cx = sift_mem_allocset_create(outer.cast(), c"sift preagg contrib patch".as_ptr());
        let mut result = None;
        let mut _mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()));
        'done: {
            let Some(prior_in) = load_patch_input(index, &*prior_part, ncols) else {
                break 'done;
            };
            let added_refs: Vec<&sift_pg_col::host::types::CSiftPart> = added.iter().map(|&p| &*p).collect();
            let Some(added_in) = load_patch_inputs(index, &added_refs, ncols) else {
                break 'done;
            };
            let retired_refs: Vec<&sift_pg_col::host::types::CSiftPart> = retired.iter().map(|&p| &*p).collect();
            let Some(retired_in) = load_patch_inputs(index, &retired_refs, ncols) else {
                break 'done;
            };
            _mcxt.take();
            result = crate::pg_result_val(None, || {
                patched_contrib_section(
                    &prior_in,
                    opt_slice(added_in, added.len()),
                    opt_slice(retired_in, retired.len()),
                )
            });
        }
        _mcxt.take();
        MemoryContextDelete(cx.cast());
        result
    }
}
