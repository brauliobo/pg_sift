use super::distinct::SiftDictEnc;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::host_alloc_bytes;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use sift_f2_preagg::merge_plan::{
    RangeMeta, compose_dict_remap, filter_selected_rows, kway_merge_dict_order, plan_write_ranges,
    validate_col_lineage_granules,
};
pub use sift_pg_f2_storage::host::SiftPartDictC;
const _: () = assert!(size_of::<SiftPartDictC>() == 40);
/// C-ABI mirror of `SiftCompactLineageGran` in `src/col/f2/f2.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCompactLineageGranC {
    pub src_idx: u32,
    pub src_granule: u32,
    pub flags: u32,
    pub reserved: u32,
}
const _: () = assert!(size_of::<SiftCompactLineageGranC>() == 16);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggRangeC {
    pub first: u32,
    pub ngranules: u32,
    pub granule_rows: u32,
    pub flags: u32,
    pub format_flags: u32,
    pub _pad0: u32,
    pub rows: u64,
    pub len: u64,
    pub buffer_offset: u64,
}
const _: () = assert!(size_of::<SiftPreaggRangeC>() == 48);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftWriteRangesPlanC {
    pub whole_ngranules: u32,
    pub whole_flags: u32,
    pub complete: bool,
    pub part_partials: bool,
    pub should_merge: bool,
}
#[inline]
fn part_dict_entries(d: &SiftPartDictC) -> Vec<&[u8]> {
    let n = d.n as usize;
    if n == 0 || d.off.is_null() {
        return Vec::new();
    }
    unsafe {
        let offs = opt_slice(d.off.cast_const(), n + 1);
        let total = offs[n] as usize;
        let bytes = opt_slice(d.bytes.cast::<u8>().cast_const(), total);
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let s = (offs[i] as usize).min(bytes.len());
            let e = (offs[i + 1] as usize).min(bytes.len());
            out.push(&bytes[s..e]);
        }
        out
    }
}
pub(crate) unsafe fn sift_rs_preagg_validate_col_lineage_grans(
    grans: *const SiftCompactLineageGranC,
    gran_att_bloom: *const u64,
    ng: u32,
    nsources: u32,
    spec_att_bloom: u64,
    out_ok: &mut bool,
    out_src_idx: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let n = ng as usize;
    let (g_sl, b_sl, ok_p, si_p) = unsafe {
        (
            opt_slice(grans, n),
            opt_slice(gran_att_bloom, n),
            &mut *out_ok,
            &mut *out_src_idx,
        )
    };
    let src_idxs: Vec<u32> = g_sl.iter().map(|g| g.src_idx).collect();
    let src_grans: Vec<u32> = g_sl.iter().map(|g| g.src_granule).collect();
    let flags: Vec<u32> = g_sl.iter().map(|g| g.flags).collect();
    match validate_col_lineage_granules(
        &src_idxs,
        &src_grans,
        &flags,
        b_sl,
        nsources,
        spec_att_bloom,
    ) {
        Some(si) => {
            *ok_p = true;
            *si_p = si;
        }
        None => {
            *ok_p = false;
            *si_p = 0;
        }
    }
    Ok(())
}
pub(crate) unsafe fn sift_rs_preagg_compose_dict_remap(
    inner: *const u32,
    n_inner: u32,
    outer: *const u32,
    n_outer: u32,
    out: *mut u32,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let (in_sl, out_sl, dst, ok_p) = unsafe {
        (
            opt_slice(inner, n_inner as usize),
            opt_slice(outer, n_outer as usize),
            opt_slice_mut(out, n_inner as usize),
            &mut *out_ok,
        )
    };
    match compose_dict_remap(in_sl, out_sl) {
        Some(composed) => {
            dst.copy_from_slice(&composed);
            *ok_p = true;
        }
        None => {
            *ok_p = false;
        }
    }
    Ok(())
}
pub(crate) unsafe fn sift_rs_preagg_plan_write_ranges(
    granularity: u8,
    link_mode: u8,
    part_ngranules: u32,
    ranges: *const SiftPreaggRangeC,
    n: c_int,
    out_plan: &mut SiftWriteRangesPlanC,
) -> Result<(), sift_host::SiftError> {
    let (r_sl, op) = unsafe { (opt_slice(ranges, n.max(0) as usize), &mut *out_plan) };
    let metas: Vec<RangeMeta> = r_sl
        .iter()
        .map(|r| RangeMeta {
            flags: r.flags,
            len: r.len,
        })
        .collect();
    let p = plan_write_ranges(granularity, link_mode, part_ngranules, &metas);
    *op = SiftWriteRangesPlanC {
        whole_ngranules: p.whole_ngranules,
        whole_flags: p.whole_flags,
        complete: p.complete,
        part_partials: p.part_partials,
        should_merge: p.should_merge,
    };
    Ok(())
}
pub(crate) unsafe fn sift_rs_preagg_filter_selected_rows(
    selected: *const bool,
    sel_len: u32,
    diff_buf: *const u16,
    ndiff: u16,
    out_rows: *mut u16,
    out_n: &mut u16,
) -> Result<(), sift_host::SiftError> {
    let nd = usize::from(ndiff);
    let (sel, diff, dst, on) = unsafe {
        let s = (!selected.is_null()).then(|| opt_slice(selected, sel_len as usize));
        (
            s,
            opt_slice(diff_buf, nd),
            opt_slice_mut(out_rows, nd),
            &mut *out_n,
        )
    };
    let kept = filter_selected_rows(sel, diff);
    let n = kept.len().min(dst.len());
    dst[..n].copy_from_slice(&kept[..n]);
    *on = n as u16;
    Ok(())
}
fn alloc_dict_enc(unique: &[&[u8]], remap: &[u32]) -> *mut SiftDictEnc {
    let (n_uniq, n_tot) = (unique.len(), remap.len());
    unsafe {
        let enc = host_alloc_bytes(size_of::<SiftDictEnc>(), true).cast::<SiftDictEnc>();
        let p_arr = host_alloc_bytes(n_uniq.max(1) * size_of::<*const c_char>(), false)
            .cast::<*const c_char>();
        let len_arr = host_alloc_bytes(n_uniq.max(1) * size_of::<u32>(), false).cast::<u32>();
        let rc_arr = host_alloc_bytes(n_tot.max(1) * size_of::<u32>(), false).cast::<u32>();
        let p_sl = opt_slice_mut(p_arr, n_uniq);
        let l_sl = opt_slice_mut(len_arr, n_uniq);
        let rc_sl = opt_slice_mut(rc_arr, n_tot);
        for (i, s) in unique.iter().enumerate() {
            p_sl[i] = s.as_ptr().cast::<c_char>();
            l_sl[i] = s.len() as u32;
        }
        rc_sl.copy_from_slice(remap);
        *enc = SiftDictEnc {
            n: n_uniq as u32,
            p: p_arr,
            len: len_arr,
            row_codes: rc_arr,
            nrows: n_tot as c_int,
        };
        enc
    }
}
pub(crate) unsafe fn sift_rs_preagg_merge_dictionary(
    sources: *const *const SiftPartDictC,
    n: c_int,
    max_dict: u32,
    out: *mut *mut SiftDictEnc,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (src_ptrs, out_slot, ok_p) = (
            opt_slice(sources, n.max(0) as usize),
            &mut *out,
            &mut *out_ok,
        );
        *out_slot = core::ptr::null_mut();
        let mut all_entries: Vec<Vec<&[u8]>> = Vec::with_capacity(src_ptrs.len());
        for &sp in src_ptrs {
            if let Some(d) = sp.as_ref() {
                all_entries.push(part_dict_entries(d));
            } else {
                all_entries.push(Vec::new());
            }
        }
        let Some((unique_idx, remap)) = kway_merge_dict_order(&all_entries, max_dict as usize)
        else {
            *ok_p = false;
            return Ok(());
        };
        if unique_idx.is_empty() {
            *ok_p = true;
            return Ok(());
        }
        let unique: Vec<&[u8]> = unique_idx
            .iter()
            .map(|&(p_idx, code)| all_entries[p_idx][code])
            .collect();
        *out_slot = alloc_dict_enc(&unique, &remap);
        *ok_p = true;
        Ok(())
    }
}
