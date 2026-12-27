//! Split submodule of `delta_merge`.

use super::*;

#[allow(clippy::too_many_arguments)]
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
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let cdr = &*cd;
        let rr = &*reads;
        let ctx = PointReadCtx {
            v,
            reads,
            rows,
            nrows,
            erows,
            nerows,
        };
        for d in 0..(cdr.ndims as usize) {
            let n = if edim[d] { nerows } else { u32::from(nrows) };
            let cap = n.max(1) as usize;
            let leaf = c_int::from(cdr.dim_leaf[d]);
            if cdr.dim_kind[d] != SIFT_PDIM_DICT32 {
                if !read_int_points(
                    &ctx,
                    leaf,
                    edim[d],
                    cap,
                    &raw mut (*rv).dim[d],
                    &raw mut (*rv).dnull[d],
                ) {
                    return false;
                }
                let mut ok = false;
                crate::pg_result(ptr::null_mut(), || {
                    sift_rs_preagg_normalize_dim(
                        cdr.dim_kind[d],
                        (*rv).dim[d].cast_mut(),
                        (*rv).dnull[d].cast_mut(),
                        n,
                        &mut ok,
                    )
                });
                if !ok {
                    return false;
                }
            } else {
                let dptr: *const c_void =
                    if !rr.cell_dict.is_null() && !(*rr.cell_dict.add(d)).is_null() {
                        (*rr.cell_dict.add(d)).cast()
                    } else {
                        sift_granule_part_dict(v, leaf, SIFT_DICT_KIND_STR as i32).cast()
                    };
                (*rv).dict[d] = dptr.cast();
                if dptr.is_null() {
                    return false;
                }
                let dstr_buf =
                    host_alloc_bytes(cap * size_of::<SiftStrCellC>(), false).cast::<SiftStrCellC>();
                (*rv).dstr[d] = dstr_buf;
                if !read_col_points(
                    v,
                    reads,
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
            (*rv).mnull[m] = host_alloc_bytes(cap, false).cast::<bool>();
            if is_f {
                (*rv).fval[m] = host_alloc_bytes(cap * size_of::<f64>(), false).cast::<f64>();
            } else {
                (*rv).ival[m] = host_alloc_bytes(cap * size_of::<i64>(), false).cast::<i64>();
            }
            if !read_col_points(
                v,
                reads,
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
            if !read_int_points(
                &ctx,
                leaf,
                edist[d],
                cap,
                &raw mut (*rv).dist[d],
                &raw mut (*rv).distnull[d],
            ) {
                return false;
            }
        }
        if (cdr.flags & SIFT_PCUBE_ELEM_ENUM) != 0
            && (cdr.flags & SIFT_PCUBE_PER_FACT) != 0
            && rr.per_fact
        {
            let cap = (if eenum { nerows } else { u32::from(nrows) }).max(1) as usize;
            let enum_buf =
                host_alloc_bytes(cap * size_of::<SiftStrCellC>(), false).cast::<SiftStrCellC>();
            (*rv).enum_str = enum_buf;
            if !read_col_points(
                v,
                reads,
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

unsafe fn load_patch_inputs_arr(
    index: *mut sift_abi::HostRel,
    parts: *const *const sift_pg_col::host::types::CSiftPart,
    n: c_int,
    ncols: c_int,
    out_arr: &mut *mut SiftContribPatchInputC,
) -> bool {
    if n <= 0 {
        *out_arr = ptr::null_mut();
        return true;
    }
    // SAFETY: allocates in current PG MemoryContext and loads each patch input.
    unsafe {
        let arr = host_alloc_bytes((n as usize) * size_of::<SiftContribPatchInputC>(), true)
            .cast::<SiftContribPatchInputC>();
        for i in 0..(n as usize) {
            if !load_patch_input(index, *parts.add(i), ncols, arr.add(i)) {
                return false;
            }
        }
        *out_arr = arr;
    }
    true
}

unsafe fn load_patch_input(
    index: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    ncols: c_int,
    out: *mut SiftContribPatchInputC,
) -> bool {
    // SAFETY: `part` and `out` are valid.
    unsafe {
        let mut len = 0u64;
        let sec = sift_part_read_section(
            index,
            part,
            sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
            &mut len,
        );
        if sec.is_null() || len == 0 {
            return false;
        }
        let dicts = if ncols > 0 {
            host_alloc_bytes((ncols as usize) * size_of::<*const SiftPartDictC>(), true)
                .cast::<*const SiftPartDictC>()
        } else {
            ptr::null_mut()
        };
        for c in 0..ncols {
            *dicts.add(c as usize) = sift_part_dict_load(index, part, c, SIFT_DICT_KIND_STR as i32);
        }
        *out = SiftContribPatchInputC {
            sec_data: sec.cast(),
            sec_len: len,
            dicts,
            ndicts: ncols,
        };
        true
    }
}

/// Applies exact signed contrib-tree patching (`sift_preagg_contrib_patch_parts`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe extern "C" fn sift_preagg_contrib_patch_parts(
    index: *mut sift_abi::HostRel,
    prior_part: *const sift_pg_col::host::types::CSiftPart,
    retired_parts: *const *const sift_pg_col::host::types::CSiftPart,
    nretired: c_int,
    added_parts: *const *const sift_pg_col::host::types::CSiftPart,
    nadded: c_int,
    out_len: *mut u64,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        *out_len = 0;
        if prior_part.is_null() || (nretired <= 0 && nadded <= 0) {
            return ptr::null_mut();
        }
        let outer = sift_f2c_current_mem_ctx().cast::<c_void>();
        let ncols = if !prior_part.is_null() {
            c_int::from((*prior_part.cast::<super::super::abi::CPart>()).hdr.ncols)
        } else {
            0
        };
        let cx = sift_mem_allocset_create(outer.cast(), c"sift preagg contrib patch".as_ptr());
        let mut result = ptr::null_mut();
        MemoryContextSwitchTo(cx.cast());
        'done: {
            let mut prior_in = MaybeUninit::<SiftContribPatchInputC>::zeroed().assume_init();
            if !load_patch_input(index, prior_part, ncols, &mut prior_in) {
                break 'done;
            }
            let mut added_in = ptr::null_mut();
            let mut retired_in = ptr::null_mut();
            if !load_patch_inputs_arr(index, added_parts, nadded, ncols, &mut added_in)
                || !load_patch_inputs_arr(index, retired_parts, nretired, ncols, &mut retired_in)
            {
                break 'done;
            }
            MemoryContextSwitchTo(outer.cast());
            crate::pg_result(ptr::null_mut(), || {
                sift_rs_preagg_contrib_patch_sections(
                    &prior_in,
                    added_in,
                    nadded,
                    retired_in,
                    nretired,
                    &mut result,
                    out_len,
                )
            });
        }
        MemoryContextSwitchTo(outer.cast());
        MemoryContextDelete(cx.cast());
        result
    }
}
