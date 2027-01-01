use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::state::opt_slice;
use core::ffi::{c_char, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::fuse_plan::fuse_clustering_decide;
use sift_f2_scope_store::list_meas::{LIST_ENUM_MAX, MEAS_ASIDE, fold_list_row_range};
#[inline]
pub(crate) fn opt_some_slice<'a, T>(p: Option<&'a [T]>) -> Option<&'a [T]> {
    if p.is_none() { None } else { Some(p.unwrap_or_default()) }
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
pub(crate) unsafe fn sift_rs_f2b_list_fold_granule(
    nrows: u32,
    at: *const u16,
    eoff: *const u32,
    nelem: u32,
    ptags: *const u8,
    vtags: *const u8,
    vnull: *const bool,
    is_float: bool,
    fvals: *const f64,
    ivals: *const i64,
    el: &[ListEnumLeafFfi],
    el_of_enum: *const i32,
    enum_vals: *const *const c_char,
    enum_lens: *const u32,
    nenums: u32,
    want_avg: bool,
    want_cnt: bool,
    want_enum: *const bool,
    avg_meas: *mut i64,
    avg_nl: *mut u8,
    cnt_meas: *mut i64,
    cnt_nl: *mut u8,
    enum_meas: *const *mut i64,
    enum_nl: *const *mut u8,
) -> Result<(), sift_host::SiftError> {
    let (nr, ne) = (nrows as usize, nelem as usize);
    let nen = (nenums as usize).min(LIST_ENUM_MAX);
    unsafe {
        let at_sl = if at.is_null() { None } else { Some(sift_pg_base::guard::opt_slice(at, nr)) };
        let vnull_sl = opt_slice(vnull, ne);
        let vtags_sl = if vtags.is_null() { None } else { Some(sift_pg_base::guard::opt_slice(vtags, ne)) };
        let fvals_sl = if is_float { opt_slice(fvals, ne) } else { &[] };
        let ivals_sl = if !is_float { opt_slice(ivals, ne) } else { &[] };
        let el_sl = el;
        let el_map = opt_slice(el_of_enum, nen);
        let ev_ptrs = opt_slice(enum_vals, nen);
        let ev_lens = opt_slice(enum_lens, nen);
        let want_en = opt_slice(want_enum, nen);
        let em_ptrs = opt_slice(enum_meas, nen);
        let enl_ptrs = opt_slice(enum_nl, nen);
        let avg_nl_s = sift_pg_base::guard::opt_slice_mut(avg_nl, nr);
        let cnt_nl_s = sift_pg_base::guard::opt_slice_mut(cnt_nl, nr);
        let avg_meas_s = sift_pg_base::guard::opt_slice_mut(avg_meas, nr);
        let cnt_meas_s = sift_pg_base::guard::opt_slice_mut(cnt_meas, nr);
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
                            || (!d.tags.is_null() && !sift_f2_scope_store::list_meas::path_tag_exact(*d.tags.add(e)))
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
                        !*d.cnull.add(e) && d.target_code[j] >= 0 && *d.code.add(e) == d.target_code[j] as u32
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
                    avg_nl_s[i] = MEAS_ASIDE;
                }
                if want_cnt {
                    cnt_nl_s[i] = MEAS_ASIDE;
                }
                for j in 0..nen {
                    if want_en[j] {
                        *enl_ptrs[j].add(i) = MEAS_ASIDE;
                    }
                }
            } else if folded.cnt > 0 {
                if want_avg {
                    avg_meas_s[i] = folded.avg_bits;
                    avg_nl_s[i] = 0;
                }
                if want_cnt {
                    cnt_meas_s[i] = folded.cnt as i64;
                    cnt_nl_s[i] = 0;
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
pub(crate) unsafe fn sift_rs_f2b_list_slab_row(
    e0: u32,
    e1: u32,
    vnull: *const bool,
    vtags: *const u8,
    is_float: bool,
    fvals: *const f64,
    ivals: *const i64,
    kind: u8,
    enum_tags: *const u8,
    enum_null: *const bool,
    enum_s: *const *const c_char,
    enum_slen: *const u32,
    target_val: &[c_char],
    target_len: u32,
    val_out: &mut i64,
    isnull_out: &mut u8,
) {
    unsafe {
        let end = e1 as usize;
        let vn = opt_slice(vnull, end);
        let vt = opt_some_slice(sift_pg_base::guard::some_slice(vtags, end));
        let fv = if is_float { opt_slice(fvals, end) } else { &[] };
        let iv = if !is_float { opt_slice(ivals, end) } else { &[] };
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
            |e| kind == 2 && !enum_tags.is_null() && !sift_f2_scope_store::list_meas::path_tag_exact(*enum_tags.add(e)),
            usize::from(kind == 2),
            |_j, e| {
                !*enum_null.add(e)
                    && *enum_slen.add(e) == target_len
                    && (target_len == 0 || opt_slice((*enum_s.add(e)).cast::<u8>(), target_len as usize) == tgt)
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
/* ---- 4. build_fused.c clustering ---- */
pub(crate) unsafe fn sift_rs_f2b_fuse_clustering(
    want_flags: u32,
    member_leads_key: bool,
    nmembers: u32,
    nkeys: u32,
    total_rows: u64,
    gran_rows: u64,
    first_key_cb: unsafe fn(*const c_void, u32, *mut i64, *mut SiftErrBuf) -> SiftStatus,
    cb_arg: *const c_void,
    flags_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let flags = fuse_clustering_decide(want_flags, member_leads_key, nmembers, nkeys, total_rows, gran_rows, |i| {
        let mut v = -1i64;
        let mut eb = SiftErrBuf::default();
        let st = unsafe { first_key_cb(cb_arg, i, &mut v, &mut eb) };
        crate::scope::store::status_to_err(st, &eb)?;
        Ok::<_, sift_host::SiftError>(if v < 0 { None } else { Some(v as u32) })
    })?;
    *flags_out = flags;
    Ok(())
}
