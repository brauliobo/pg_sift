use super::super::delta::{
    SiftRsPreaggDvGranuleNewlyDeadArgs, sift_rs_preagg_dv_granule_newly_dead,
    sift_rs_preagg_physical_columns,
};
use super::super::distinct::SiftDictEnc;
use super::super::ops::SiftPartDictC;
use super::super::plan::SiftColIn;
use super::super::spec::sift_rs_preagg_compute_rem_want;
use super::engine_v2::{
    CPreaggImage, CPreaggStream, sift_preagg_stream_add, sift_preagg_v2_add_selected,
    sift_preagg_v2_skip_granule,
};
use crate::f2::consts::{SIFT_PREAGG_DEAD_MAX, SIFT_PREAGG_DEAD_PCT};
use crate::f2::preagg::common::{FIRST_LOW_INVALID_HEAP_ATTNUM, SIFT_DICT_KIND_STR};
use crate::f2::preagg::common::{
    MemoryContextReset, bms_add_member, bms_is_member, bms_next_member,
};
use crate::f2::preagg::part::pg_memctx_switch as MemoryContextSwitchTo;
use crate::host::{host_alloc_bytes, sift_derived_list_add, sift_derived_list_skip_granule};
use crate::host::{sift_dv_granule, sift_f2_store_attr_leaves};
use crate::shared::CPreaggBuild;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::externs::bms_copy;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
#[inline]
pub(crate) unsafe fn sift_part_dict_load(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    leaf: c_int,
    kind: c_int,
) -> *const SiftPartDictC {
    unsafe { crate::f2::preagg::common::sift_part_dict_load(rel.cast(), part, leaf, kind) }.cast()
}
pub(crate) unsafe fn sift_preagg_want_predicate(input: *const c_void, want: *mut bool) {
    unsafe {
        let inp = &*input.cast::<super::abi::CPreaggPartInput>();
        let store = (*(*inp).base).store;
        let mut bit = -1;
        loop {
            bit = bms_next_member((*(*inp).predicate).attrs.cast(), bit);
            if bit < 0 {
                break;
            }
            let first = c_int::from(
                *(*(*inp).base)
                    .leaf
                    .offset((bit + FIRST_LOW_INVALID_HEAP_ATTNUM) as isize),
            );
            let attno = c_int::from(*(*store).leaf_attno.add(first as usize));
            let end = first + sift_f2_store_attr_leaves(store.cast(), attno);
            for leaf in first..end {
                *want.add(leaf as usize) = true;
            }
        }
    }
}
pub(crate) unsafe fn sift_preagg_physical_columns(
    input: *const c_void,
    want: *const bool,
) -> *mut bool {
    unsafe {
        let inp = &*input.cast::<super::abi::CPreaggPartInput>();
        let store_ncols = (*(*(*inp).base).store).spec.ncols;
        let part_ncols = if !(*inp).part.is_null() {
            c_int::from((*(*inp).part).hdr.ncols)
        } else {
            0
        };
        let remap_phys = if !(*inp).remap.is_null() {
            (*(*inp).remap).phys
        } else {
            ptr::null()
        };
        let phys_want = host_alloc_bytes(part_ncols.max(1) as usize, true).cast::<bool>();
        pg_global::result(|| {
            sift_rs_preagg_physical_columns(
                opt_slice(want, store_ncols.max(0) as usize),
                store_ncols,
                remap_phys,
                part_ncols,
                opt_slice_mut(phys_want, part_ncols.max(0) as usize),
            )
        });
        phys_want
    }
}
pub(super) unsafe fn compute_pred_masks(
    input: *const c_void,
    ncols: usize,
    want: *const bool,
    pred_want_out: &mut *mut bool,
    pred_phys_out: &mut *mut bool,
) {
    unsafe {
        let pw = host_alloc_bytes(ncols.max(1), true).cast::<bool>();
        sift_preagg_want_predicate(input, pw);
        let mut any_non_pred = false;
        for c in 0..ncols {
            if *want.add(c) && !*pw.add(c) {
                any_non_pred = true;
                break;
            }
        }
        if any_non_pred {
            *pred_want_out = pw;
            *pred_phys_out = sift_preagg_physical_columns(input, pw);
        } else {
            *pred_want_out = ptr::null_mut();
        }
    }
}
pub(crate) unsafe fn sift_preagg_dv_granule_newly_dead(
    prior_dv: *const c_void,
    prior_slot: u32,
    cur_dv: *const c_void,
    g: u32,
    nrows: u16,
    diff_buf: *mut u16,
    ndiff_out: &mut u16,
) -> bool {
    unsafe {
        let get = |dv: *const c_void, slot: u32| -> (*const u16, c_int) {
            let dg = if !dv.is_null() {
                sift_dv_granule(dv.cast(), slot)
            } else {
                ptr::null()
            };
            if !dg.is_null() {
                ((*dg).rows as *const u16, (*dg).ndead)
            } else {
                (ptr::null(), 0)
            }
        };
        let (p_rows, p_ndead) = get(prior_dv, prior_slot);
        let (c_rows, c_ndead) = get(cur_dv, g);
        let mut ok = false;
        pg_global::result(|| {
            sift_rs_preagg_dv_granule_newly_dead(SiftRsPreaggDvGranuleNewlyDeadArgs {
                prior_rows: opt_slice(p_rows, p_ndead.max(0) as usize),
                cur_rows: opt_slice(c_rows, c_ndead.max(0) as usize),
                nrows,
                dead_max: SIFT_PREAGG_DEAD_MAX as i32,
                dead_pct: SIFT_PREAGG_DEAD_PCT as u32,
                diff_buf: opt_slice_mut(diff_buf, (SIFT_PREAGG_DEAD_MAX as i32).max(0) as usize),
                ndiff_out,
                out_ok: &mut ok,
            })
        });
        ok
    }
}
pub(crate) struct SiftPreaggDvDiffExcludedArgs {
    pub(crate) input: *const c_void,
    pub(crate) gd: *const CSiftGranuleDesc,
    pub(crate) g: u32,
    pub(crate) prior_dv: *const c_void,
    pub(crate) prior_slot: u32,
    pub(crate) cur_dv: *const c_void,
    pub(crate) pred_want: *const bool,
    pub(crate) pred_phys: *const bool,
    pub(crate) gran_cx: *mut sift_abi::HostMemCtx,
}
pub(crate) unsafe fn sift_preagg_dv_diff_excluded(
    SiftPreaggDvDiffExcludedArgs {
        input,
        gd,
        g,
        prior_dv,
        prior_slot,
        cur_dv,
        pred_want,
        pred_phys,
        gran_cx,
    }: SiftPreaggDvDiffExcludedArgs,
) -> bool {
    unsafe {
        let inp = &*input.cast::<super::abi::CPreaggPartInput>();
        if inp.predicate.is_null() || (*inp.predicate).qual.is_null() {
            return false;
        }
        let mut diff_buf = [0u16; SIFT_PREAGG_DEAD_MAX];
        let mut ndiff = 0u16;
        if !sift_preagg_dv_granule_newly_dead(
            prior_dv,
            prior_slot,
            cur_dv,
            g,
            (*gd).nrows,
            diff_buf.as_mut_ptr(),
            &mut ndiff,
        ) {
            return false;
        }
        if ndiff == 0 {
            return true;
        }
        let mut pred_in = *inp;
        pred_in.dv = ptr::null();
        let store_ncols = (*(*inp.base).store).spec.ncols;
        let mut selected = ptr::null();
        let read_ok = read_granule_pred_sel(ReadGranulePredSelArgs {
            gran_cx,
            input: (&raw const pred_in).cast(),
            store_ncols,
            g,
            gd,
            pred_want,
            pred_phys,
            selected_out: &mut selected,
        });
        let mut any_pass = false;
        if read_ok {
            for r in 0..(ndiff as usize) {
                if selected.is_null() || *selected.add(usize::from(diff_buf[r])) {
                    any_pass = true;
                    break;
                }
            }
        }
        MemoryContextReset(gran_cx);
        read_ok && !any_pass
    }
}
unsafe fn rem_want_cb(
    want: *const bool,
    pred_want: *const bool,
    pass: *const bool,
    parent: *const i16,
    ncols: c_int,
    rem_out: *mut bool,
    any_rem_out: *mut bool,
) {
    unsafe {
        pg_global::result(|| {
            sift_rs_preagg_compute_rem_want(
                opt_slice(want, ncols.max(0) as usize),
                opt_slice(pred_want, ncols.max(0) as usize),
                pass,
                parent,
                ncols,
                opt_slice_mut(rem_out, ncols.max(0) as usize),
                any_rem_out,
            )
        });
    }
}
pub(crate) struct SiftPreaggReadGranuleArgs<'a0> {
    pub(crate) input: *const c_void,
    pub(crate) spec: *const c_void,
    pub(crate) g: u32,
    pub(crate) gd: *const CSiftGranuleDesc,
    pub(crate) want: *const bool,
    pub(crate) phys_want: *const bool,
    pub(crate) pred_want: *const bool,
    pub(crate) pred_phys: *const bool,
    pub(crate) dicts: *const *const SiftDictEnc,
    pub(crate) images: *mut CPreaggImage,
    pub(crate) cols: *mut SiftColIn,
    pub(crate) selection: &'a0 mut *const bool,
    pub(crate) nrows_out: *mut c_int,
}
pub(crate) unsafe fn sift_preagg_read_granule(
    SiftPreaggReadGranuleArgs {
        input,
        spec,
        g,
        gd,
        want,
        phys_want,
        pred_want,
        pred_phys,
        dicts,
        images,
        cols,
        selection,
        nrows_out,
    }: SiftPreaggReadGranuleArgs<'_>,
) -> bool {
    unsafe {
        super::exec_read::read_granule_exec(super::exec_read::ReadGranuleExecArgs {
            input: input.cast(),
            spec: spec.cast(),
            g,
            gd,
            want,
            phys_want,
            pred_want,
            pred_phys,
            dicts,
            images: images.cast(),
            cols: cols.cast(),
            selection,
            nrows_out,
            rem_want_cb,
        })
    }
}
pub(crate) unsafe fn sift_preagg_index_dictionary(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    leaf: c_int,
) -> *mut SiftDictEnc {
    unsafe {
        let base = sift_part_dict_load(rel, part, leaf, SIFT_DICT_KIND_STR as i32);
        if base.is_null() {
            return ptr::null_mut();
        }
        let n = (*base).n as usize;
        let d = host_alloc_bytes(size_of::<SiftDictEnc>(), true).cast::<SiftDictEnc>();
        let p_arr =
            host_alloc_bytes(n.max(1) * size_of::<*const c_char>(), false).cast::<*const c_char>();
        let l_arr = host_alloc_bytes(n.max(1) * size_of::<u32>(), false).cast::<u32>();
        for k in 0..n {
            let o0 = *(*base).off.add(k);
            let o1 = *(*base).off.add(k + 1);
            *p_arr.add(k) = (*base).bytes.add(o0 as usize);
            *l_arr.add(k) = o1 - o0;
        }
        (*d).n = (*base).n;
        (*d).p = p_arr;
        (*d).len = l_arr;
        d
    }
}
pub(crate) unsafe fn sift_preagg_part_dicts(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    remap: *const c_void,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    dicts: *mut *const SiftDictEnc,
) -> *mut c_void {
    unsafe {
        let cspec = spec;
        let cremap = remap.cast::<super::abi::CColRemap>();
        let mut local = bms_copy((*cspec).image_leaves.cast());
        let mut leaf = -1;
        loop {
            leaf = bms_next_member((*cspec).dict_leaves.cast(), leaf);
            if leaf < 0 {
                break;
            }
            let phys = if !cremap.is_null() {
                c_int::from(*(*cremap).phys.add(leaf as usize))
            } else {
                leaf
            };
            if phys >= 0 && !bms_is_member(leaf, local) {
                let d = sift_preagg_index_dictionary(rel, part, phys);
                *dicts.add(leaf as usize) = d;
                if d.is_null() {
                    local = bms_add_member(local, leaf);
                }
            }
        }
        local.cast()
    }
}
pub(crate) struct SiftPreaggAddGranuleArgs {
    pub(crate) pa: *mut CPreaggBuild,
    pub(crate) stream: *mut CPreaggStream,
    pub(crate) lookup: *mut c_void,
    pub(crate) g: u32,
    pub(crate) slot: u32,
    pub(crate) gd: *const CSiftGranuleDesc,
    pub(crate) input: *const c_void,
    pub(crate) spec: *const c_void,
    pub(crate) want: *const bool,
    pub(crate) phys_want: *const bool,
    pub(crate) pred_want: *const bool,
    pub(crate) pred_phys: *const bool,
    pub(crate) dicts: *const *const SiftDictEnc,
    pub(crate) images: *mut CPreaggImage,
}
pub(crate) unsafe fn sift_preagg_add_granule(
    SiftPreaggAddGranuleArgs {
        pa,
        stream,
        lookup,
        g,
        slot,
        gd,
        input,
        spec,
        want,
        phys_want,
        pred_want,
        pred_phys,
        dicts,
        images,
    }: SiftPreaggAddGranuleArgs,
) -> bool {
    unsafe {
        let store_ncols = (*(*(*input.cast::<super::abi::CPreaggPartInput>()).base).store)
            .spec
            .ncols;
        let cols = host_alloc_bytes(
            (store_ncols.max(1) as usize) * size_of::<SiftColIn>(),
            false,
        )
        .cast::<SiftColIn>();
        let mut selected = ptr::null();
        let mut nrows = c_int::from((*gd).nrows);
        if sift_preagg_read_granule(SiftPreaggReadGranuleArgs {
            input,
            spec,
            g,
            gd,
            want,
            phys_want,
            pred_want,
            pred_phys,
            dicts,
            images,
            cols,
            selection: &mut selected,
            nrows_out: &mut nrows,
        }) {
            if !lookup.is_null() {
                return sift_derived_list_add(
                    lookup.cast(),
                    slot,
                    cols,
                    nrows,
                    dicts,
                    u64::from((*gd).data_len),
                    selected,
                );
            }
            if !stream.is_null() {
                return sift_preagg_stream_add(
                    stream,
                    cols,
                    nrows,
                    dicts,
                    selected,
                    u64::from((*gd).data_len),
                );
            }
            return sift_preagg_v2_add_selected(
                pa,
                slot,
                cols,
                nrows,
                dicts,
                selected,
                u64::from((*gd).data_len),
            );
        }
        if !lookup.is_null() {
            sift_derived_list_skip_granule(lookup.cast(), slot);
        } else if !pa.is_null() {
            sift_preagg_v2_skip_granule(&mut *pa, slot);
        }
        false
    }
}
pub(super) struct ReadGranulePredSelArgs<'a0> {
    pub(super) gran_cx: *mut sift_abi::HostMemCtx,
    pub(super) input: *const c_void,
    pub(super) store_ncols: c_int,
    pub(super) g: u32,
    pub(super) gd: *const CSiftGranuleDesc,
    pub(super) pred_want: *const bool,
    pub(super) pred_phys: *const bool,
    pub(super) selected_out: &'a0 mut *const bool,
}
pub(super) unsafe fn read_granule_pred_sel(
    ReadGranulePredSelArgs {
        gran_cx,
        input,
        store_ncols,
        g,
        gd,
        pred_want,
        pred_phys,
        selected_out,
    }: ReadGranulePredSelArgs<'_>,
) -> bool {
    unsafe {
        let outer = MemoryContextSwitchTo(gran_cx);
        let cols = host_alloc_bytes(
            (store_ncols.max(1) as usize) * size_of::<SiftColIn>(),
            false,
        )
        .cast::<SiftColIn>();
        let ok = sift_preagg_read_granule(SiftPreaggReadGranuleArgs {
            input,
            spec: ptr::null(),
            g,
            gd,
            want: pred_want,
            phys_want: pred_phys,
            pred_want: ptr::null(),
            pred_phys: ptr::null(),
            dicts: ptr::null(),
            images: ptr::null_mut(),
            cols,
            selection: selected_out,
            nrows_out: ptr::null_mut(),
        });
        MemoryContextSwitchTo(outer);
        ok
    }
}
