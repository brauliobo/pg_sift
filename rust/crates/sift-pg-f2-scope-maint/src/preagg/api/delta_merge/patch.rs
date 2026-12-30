use super::*;
use crate::f2::preagg::common::host_alloc_array;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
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
                pg_global::result(|| {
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
                let dptr: *const u8 =
                    if !rr.cell_dict.is_null() && !(*rr.cell_dict.add(d)).is_null() {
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
            (*rv).mnull[m] = host_alloc_array::<bool>(cap, false);
            if is_f {
                (*rv).fval[m] = host_alloc_array::<f64>(cap, false);
            } else {
                (*rv).ival[m] = host_alloc_array::<i64>(cap, false);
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
            let enum_buf = host_alloc_array::<SiftStrCellC>(cap, false);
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
unsafe fn load_patch_inputs(
    index: *mut sift_abi::HostRel,
    parts: &[*const sift_pg_col::host::types::CSiftPart],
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
unsafe fn load_patch_input(
    index: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    ncols: c_int,
) -> Option<SiftContribPatchInputC> {
    unsafe {
        let mut len = 0u64;
        let sec = sift_part_read_section(
            index,
            part,
            sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
            &mut len,
        );
        if sec.is_null() || len == 0 {
            return None;
        }
        let dicts = if ncols > 0 {
            host_alloc_array::<*const SiftPartDictC>(ncols as usize, true)
        } else {
            ptr::null_mut()
        };
        let dicts_s = sift_pg_base::guard::opt_slice_mut(dicts, (ncols) as usize);
        for c in 0..ncols {
            dicts_s[c as usize] = sift_part_dict_load(index, part, c, SIFT_DICT_KIND_STR as i32);
        }
        Some(SiftContribPatchInputC {
            sec_data: sec.cast(),
            sec_len: len,
            dicts,
            ndicts: ncols,
        })
    }
}
pub(crate) unsafe fn sift_preagg_contrib_patch_parts(
    index: *mut sift_abi::HostRel,
    prior_part: *const sift_pg_col::host::types::CSiftPart,
    retired_parts: *const *const sift_pg_col::host::types::CSiftPart,
    nretired: c_int,
    added_parts: *const *const sift_pg_col::host::types::CSiftPart,
    nadded: c_int,
    out_len: *mut u64,
) -> *mut c_void {
    unsafe {
        *out_len = 0;
        if prior_part.is_null() || (nretired <= 0 && nadded <= 0) {
            return ptr::null_mut();
        }
        let outer = sift_f2c_current_mem_ctx().cast::<u8>();
        let prior = &*prior_part.cast::<super::super::abi::CPart>();
        let ncols = c_int::from(prior.hdr.ncols);
        let cx = sift_mem_allocset_create(outer.cast(), c"sift preagg contrib patch".as_ptr());
        let mut result = ptr::null_mut();
        let mut _mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()));
        'done: {
            let Some(prior_in) = load_patch_input(index, prior_part, ncols) else {
                break 'done;
            };
            let added = opt_slice(added_parts, nadded.max(0) as usize);
            let retired = opt_slice(retired_parts, nretired.max(0) as usize);
            let Some(added_in) = load_patch_inputs(index, added, ncols) else {
                break 'done;
            };
            let Some(retired_in) = load_patch_inputs(index, retired, ncols) else {
                break 'done;
            };
            _mcxt.take();
            pg_global::result(|| {
                sift_rs_preagg_contrib_patch_sections(
                    &prior_in,
                    opt_slice(added_in, nadded.max(0) as usize),
                    opt_slice(retired_in, nretired.max(0) as usize),
                    &mut result,
                    out_len,
                )
            });
        }
        _mcxt.take();
        MemoryContextDelete(cx.cast());
        result
    }
}
