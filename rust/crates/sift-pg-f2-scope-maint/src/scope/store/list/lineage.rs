use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::state::opt_slice;
use core::ffi::{c_char, c_void};
use core::slice;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::fuse_plan::fuse_clustering_decide;
use sift_f2_scope_store::list_meas::{
    LIST_ENUM_MAX, MEAS_ASIDE, check_list_slab_exact, fold_list_row_range,
};
use sift_f2_scope_store::sibling_preagg_exec::step_preagg_gran_record;
#[inline]
pub(crate) unsafe fn opt_some_slice<'a, T>(p: *const T, n: usize) -> Option<&'a [T]> {
    if p.is_null() {
        None
    } else {
        Some(unsafe { slice::from_raw_parts(p, n) })
    }
}
/* ---- 1. list_meas.c row folding & slab exactness ---- */
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ListEnumLeafFfi {
    pub phys: i32,
    pub is_code: bool,
    pub pad: [u8; 3],
    pub code: *const u32,
    pub cnull: *const bool,
    pub cells: *const CSiftStrCell,
    pub tags: *const u8,
    pub target_code: [i32; LIST_ENUM_MAX],
}
sift_pg_base::from_zeros!(ListEnumLeafFfi);
pub(crate) struct SiftRsF2bListFoldGranuleArgs<'a0> {
    pub(crate) nrows: u32,
    pub(crate) at: *const u16,
    pub(crate) eoff: *const u32,
    pub(crate) nelem: u32,
    pub(crate) ptags: *const u8,
    pub(crate) vtags: *const u8,
    pub(crate) vnull: *const bool,
    pub(crate) is_float: bool,
    pub(crate) fvals: *const f64,
    pub(crate) ivals: *const i64,
    pub(crate) el: &'a0 [ListEnumLeafFfi],
    pub(crate) el_of_enum: *const i32,
    pub(crate) enum_vals: *const *const c_char,
    pub(crate) enum_lens: *const u32,
    pub(crate) nenums: u32,
    pub(crate) want_avg: bool,
    pub(crate) want_cnt: bool,
    pub(crate) want_enum: *const bool,
    pub(crate) avg_meas: *mut i64,
    pub(crate) avg_nl: *mut u8,
    pub(crate) cnt_meas: *mut i64,
    pub(crate) cnt_nl: *mut u8,
    pub(crate) enum_meas: *const *mut i64,
    pub(crate) enum_nl: *const *mut u8,
}
pub(crate) unsafe fn sift_rs_f2b_list_fold_granule(
    SiftRsF2bListFoldGranuleArgs {
        nrows,
        at,
        eoff,
        nelem,
        ptags,
        vtags,
        vnull,
        is_float,
        fvals,
        ivals,
        el,
        el_of_enum,
        enum_vals,
        enum_lens,
        nenums,
        want_avg,
        want_cnt,
        want_enum,
        avg_meas,
        avg_nl,
        cnt_meas,
        cnt_nl,
        enum_meas,
        enum_nl,
    }: SiftRsF2bListFoldGranuleArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    let (nr, ne) = (nrows as usize, nelem as usize);
    let nen = (nenums as usize).min(LIST_ENUM_MAX);
    unsafe {
        let at_sl = if at.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(at, nr))
        };
        let vnull_sl = opt_slice(vnull, ne);
        let vtags_sl = if vtags.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(vtags, ne))
        };
        let fvals_sl = if is_float { opt_slice(fvals, ne) } else { &[] };
        let ivals_sl = if !is_float { opt_slice(ivals, ne) } else { &[] };
        let el_sl = el;
        let el_map = opt_slice(el_of_enum, nen);
        let ev_ptrs = opt_slice(enum_vals, nen);
        let ev_lens = opt_slice(enum_lens, nen);
        let want_en = opt_slice(want_enum, nen);
        let em_ptrs = opt_slice(enum_meas, nen);
        let enl_ptrs = opt_slice(enum_nl, nen);
        for i in 0..nr {
            let row = at_sl.map_or(i, |a| usize::from(a[i]));
            let parent_aside = !ptags.is_null() && *ptags.add(row) != 0;
            let e0 = *eoff.add(row) as usize;
            let e1 = *eoff.add(row + 1) as usize;
            let folded = fold_list_row_range(
                e0,
                e1,
                parent_aside,
                vnull_sl,
                vtags_sl,
                is_float,
                fvals_sl,
                ivals_sl,
                |e| {
                    el_sl.iter().any(|d| {
                        d.phys < 0
                            || (!d.tags.is_null()
                                && !sift_f2_scope_store::list_meas::path_tag_exact(*d.tags.add(e)))
                    })
                },
                nen,
                |j, e| {
                    let k = el_map[j];
                    if k < 0 {
                        return false;
                    }
                    let d = &el_sl[k as usize];
                    if d.is_code {
                        !*d.cnull.add(e)
                            && d.target_code[j] >= 0
                            && *d.code.add(e) == d.target_code[j] as u32
                    } else {
                        let cell = &*d.cells.add(e);
                        let len_j = ev_lens[j];
                        !cell.isnull
                            && cell.len == len_j
                            && (len_j == 0
                                || opt_slice(cell.p.cast::<u8>(), len_j as usize)
                                    == opt_slice(ev_ptrs[j].cast::<u8>(), len_j as usize))
                    }
                },
            );
            if folded.aside {
                if want_avg {
                    *avg_nl.add(i) = MEAS_ASIDE;
                }
                if want_cnt {
                    *cnt_nl.add(i) = MEAS_ASIDE;
                }
                for j in 0..nen {
                    if want_en[j] {
                        *enl_ptrs[j].add(i) = MEAS_ASIDE;
                    }
                }
            } else if folded.cnt > 0 {
                if want_avg {
                    *avg_meas.add(i) = folded.avg_bits;
                    *avg_nl.add(i) = 0;
                }
                if want_cnt {
                    *cnt_meas.add(i) = folded.cnt as i64;
                    *cnt_nl.add(i) = 0;
                }
                for j in 0..nen {
                    if want_en[j] {
                        *em_ptrs[j].add(i) = folded.ecnt[j] as i64;
                        *enl_ptrs[j].add(i) = 0;
                    }
                }
            }
        }
    }
    Ok(())
}
pub(crate) struct SiftRsF2bListSlabExactArgs<'a0, 'a1> {
    pub(crate) nrows: u32,
    pub(crate) estart: &'a0 [u32],
    pub(crate) ptags: *const u8,
    pub(crate) vtags: *const u8,
    pub(crate) vnull: *const bool,
    pub(crate) is_float: bool,
    pub(crate) fvals: *const f64,
    pub(crate) row_ok: *const bool,
    pub(crate) enum_tags: &'a1 [*const u8],
}
pub(crate) unsafe fn sift_rs_f2b_list_slab_exact(
    SiftRsF2bListSlabExactArgs {
        nrows,
        estart,
        ptags,
        vtags,
        vnull,
        is_float,
        fvals,
        row_ok,
        enum_tags,
    }: SiftRsF2bListSlabExactArgs<'_, '_>,
) -> bool {
    let nr = nrows as usize;
    if nr == 0 || estart.is_empty() {
        return true;
    }
    unsafe {
        let es = estart;
        let ne = es[nr] as usize;
        let pt = if ptags.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(ptags, nr))
        };
        let vt = if vtags.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(vtags, ne))
        };
        let vn = opt_slice(vnull, ne);
        let fv = if is_float { opt_slice(fvals, ne) } else { &[] };
        let rok = if row_ok.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(row_ok, nr))
        };
        let et_ptrs = enum_tags;
        check_list_slab_exact(
            nr,
            es,
            pt,
            vt,
            vn,
            is_float,
            fv,
            |r| rok.is_none_or(|s| s[r]),
            |e| {
                et_ptrs.iter().any(|&p| {
                    !p.is_null() && !sift_f2_scope_store::list_meas::path_tag_exact(*p.add(e))
                })
            },
        )
    }
}
pub(crate) struct SiftRsF2bListSlabRowArgs<'a0> {
    pub(crate) e0: u32,
    pub(crate) e1: u32,
    pub(crate) vnull: *const bool,
    pub(crate) vtags: *const u8,
    pub(crate) is_float: bool,
    pub(crate) fvals: *const f64,
    pub(crate) ivals: *const i64,
    pub(crate) kind: u8,
    pub(crate) enum_tags: *const u8,
    pub(crate) enum_null: *const bool,
    pub(crate) enum_s: *const *const c_char,
    pub(crate) enum_slen: *const u32,
    pub(crate) target_val: &'a0 [c_char],
    pub(crate) target_len: u32,
    pub(crate) val_out: *mut i64,
    pub(crate) isnull_out: *mut u8,
}
pub(crate) unsafe fn sift_rs_f2b_list_slab_row(
    SiftRsF2bListSlabRowArgs {
        e0,
        e1,
        vnull,
        vtags,
        is_float,
        fvals,
        ivals,
        kind,
        enum_tags,
        enum_null,
        enum_s,
        enum_slen,
        target_val,
        target_len,
        val_out,
        isnull_out,
    }: SiftRsF2bListSlabRowArgs<'_>,
) {
    unsafe {
        let end = e1 as usize;
        let vn = opt_slice(vnull, end);
        let vt = opt_some_slice(vtags, end);
        let fv = if is_float { opt_slice(fvals, end) } else { &[] };
        let iv = if !is_float {
            opt_slice(ivals, end)
        } else {
            &[]
        };
        let tgt = opt_slice(target_val.as_ptr().cast::<u8>(), target_val.len());
        let folded = fold_list_row_range(
            e0 as usize,
            end,
            false,
            vn,
            vt,
            is_float,
            fv,
            iv,
            |e| {
                kind == 2
                    && !enum_tags.is_null()
                    && !sift_f2_scope_store::list_meas::path_tag_exact(*enum_tags.add(e))
            },
            usize::from(kind == 2),
            |_j, e| {
                !*enum_null.add(e)
                    && *enum_slen.add(e) == target_len
                    && (target_len == 0
                        || opt_slice((*enum_s.add(e)).cast::<u8>(), target_len as usize) == tgt)
            },
        );
        if folded.aside {
            *val_out = 0;
            *isnull_out = MEAS_ASIDE;
        } else if folded.cnt == 0 {
            *val_out = 0;
            *isnull_out = 1;
        } else {
            *val_out = match kind {
                0 => folded.avg_bits,
                1 => folded.cnt as i64,
                _ => folded.ecnt[0] as i64,
            };
            *isnull_out = 0;
        }
    }
}
/* ---- 2. lineage_handoff.c V3 pure run replay ---- */
/* ---- 3. sibling_preagg.c validation & map-granule assembly ---- */
pub(crate) struct SiftRsF2bPreaggStepGranArgs<'a0, 'a1> {
    pub(crate) g: u32,
    pub(crate) phys_hi: u32,
    pub(crate) desc_ngranules: u32,
    pub(crate) rec_granule: u32,
    pub(crate) rec_span: u32,
    pub(crate) rec_nbytes: u64,
    pub(crate) rec_part_ngranules: u32,
    pub(crate) take_out: &'a0 mut u32,
    pub(crate) bytes_out: &'a1 mut u64,
}
pub(crate) fn sift_rs_f2b_preagg_step_gran(
    SiftRsF2bPreaggStepGranArgs {
        g,
        phys_hi,
        desc_ngranules,
        rec_granule,
        rec_span,
        rec_nbytes,
        rec_part_ngranules,
        take_out,
        bytes_out,
    }: SiftRsF2bPreaggStepGranArgs<'_, '_>,
) -> bool {
    match step_preagg_gran_record(
        g,
        phys_hi,
        desc_ngranules,
        rec_granule,
        rec_span,
        rec_nbytes,
        rec_part_ngranules,
    ) {
        Some((take, bytes)) => {
            *take_out = take;
            *bytes_out = bytes;
            true
        }
        None => false,
    }
}
/* ---- 4. build_fused.c clustering ---- */
pub(crate) struct SiftRsF2bFuseClusteringArgs<'a0> {
    pub(crate) want_flags: u32,
    pub(crate) member_leads_key: bool,
    pub(crate) nmembers: u32,
    pub(crate) nkeys: u32,
    pub(crate) total_rows: u64,
    pub(crate) gran_rows: u64,
    pub(crate) first_key_cb: unsafe fn(*const c_void, u32, *mut i64, *mut SiftErrBuf) -> SiftStatus,
    pub(crate) cb_arg: *const c_void,
    pub(crate) flags_out: &'a0 mut u32,
}
pub(crate) unsafe fn sift_rs_f2b_fuse_clustering(
    SiftRsF2bFuseClusteringArgs {
        want_flags,
        member_leads_key,
        nmembers,
        nkeys,
        total_rows,
        gran_rows,
        first_key_cb,
        cb_arg,
        flags_out,
    }: SiftRsF2bFuseClusteringArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    let flags = fuse_clustering_decide(
        want_flags,
        member_leads_key,
        nmembers,
        nkeys,
        total_rows,
        gran_rows,
        |i| {
            let mut v = -1i64;
            let mut eb = SiftErrBuf::default();
            let st = unsafe { first_key_cb(cb_arg, i, &mut v, &mut eb) };
            crate::scope::store::status_to_err(st, &eb)?;
            Ok::<_, sift_host::SiftError>(if v < 0 { None } else { Some(v as u32) })
        },
    )?;
    *flags_out = flags;
    Ok(())
}
