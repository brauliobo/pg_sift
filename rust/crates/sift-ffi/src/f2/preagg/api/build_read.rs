//! Direct Rust orchestration replacing `src/col/f2/preagg/build_read.c`.

use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule;
use crate::r3_f2as_ffi::store_schema_ops::sift_f2_store_attr_leaves;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

#[allow(unused_imports)]
use crate::f2::consts::SIFT_PREAGG_DEAD_MAX;
use sift_abi::ffi::CSiftGranuleDesc;
const SIFT_PREAGG_DEAD_PCT: u32 = 15;

use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::finish::sift_derived_list_add;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::sift_derived_list_skip_granule;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2_pc_ffi::preagg_v2_stage::CPreaggBuild;

use super::super::delta::{sift_rs_preagg_dv_granule_newly_dead, sift_rs_preagg_physical_columns};
use super::super::distinct::SiftDictEnc;
use super::super::ops::SiftPartDictC;
use super::super::plan::SiftColIn;
use super::super::spec::sift_rs_preagg_compute_rem_want;
use super::engine_v2::{
    CPreaggImage, CPreaggStream, sift_preagg_stream_add, sift_preagg_v2_add_selected,
    sift_preagg_v2_skip_granule,
};

use crate::f2::preagg::common::FIRST_LOW_INVALID_HEAP_ATTNUM;
use crate::f2::preagg::common::SIFT_DICT_KIND_STR;

unsafe extern "C" {

    pub(crate) fn bms_copy(a: *const c_void) -> *mut c_void;

}

use crate::f2::preagg::common::MemoryContextReset;
use crate::f2::preagg::common::bms_add_member;
use crate::f2::preagg::common::bms_is_member;
use crate::f2::preagg::common::bms_next_member;
#[allow(dead_code)]
#[inline]
unsafe fn sift_part_dict_load(
    rel: *mut c_void,
    part: *const c_void,
    leaf: c_int,
    kind: c_int,
) -> *const SiftPartDictC {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_part_dict_load(rel, part, leaf, kind) }.cast()
}

/// Marks leaves referenced by `input->predicate` (`sift_preagg_want_predicate`).
///
/// # Safety
/// `input` and `want` must be valid.
pub(crate) unsafe fn sift_preagg_want_predicate(input: *const c_void, want: *mut bool) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let inp = &*input.cast::<super::abi::CPreaggPartInput>();
        let store = (*(*inp).base).store;
        let mut bit = -1;
        loop {
            bit = bms_next_member((*(*inp).predicate).attrs, bit);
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

/// Computes physical column mask from logical `want` (`sift_preagg_physical_columns`).
///
/// # Safety
/// `input` and `want` must be valid.
pub(crate) unsafe extern "C" fn sift_preagg_physical_columns(
    input: *const c_void,
    want: *const bool,
) -> *mut bool {
    // SAFETY: zero live `Drop` locals across PG calls.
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_physical_columns(
                want,
                store_ncols,
                remap_phys,
                part_ncols,
                phys_want,
                eb,
            )
        });
        phys_want
    }
}

/// Computes two-stage predicate want/phys masks when a predicate needs fewer
/// columns than `want`.
pub(super) unsafe fn compute_pred_masks(
    input: *const c_void,
    ncols: usize,
    want: *const bool,
    pred_want_out: &mut *mut bool,
    pred_phys_out: &mut *mut bool,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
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

/// Computes newly dead row ordinals between `prior_dv` and `cur_dv` (`sift_preagg_dv_granule_newly_dead`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe extern "C" fn sift_preagg_dv_granule_newly_dead(
    prior_dv: *const c_void,
    prior_slot: u32,
    cur_dv: *const c_void,
    g: u32,
    nrows: u16,
    diff_buf: *mut u16,
    ndiff_out: *mut u16,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_dv_granule_newly_dead(
                p_rows,
                p_ndead,
                c_rows,
                c_ndead,
                nrows,
                SIFT_PREAGG_DEAD_MAX as c_int,
                SIFT_PREAGG_DEAD_PCT,
                diff_buf,
                ndiff_out,
                &mut ok,
                eb,
            )
        });
        ok
    }
}

/// Checks if every newly dead row in granule `g` fails the index predicate (`sift_preagg_dv_diff_excluded`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_preagg_dv_diff_excluded(
    input: *const c_void,
    gd: *const CSiftGranuleDesc,
    g: u32,
    prior_dv: *const c_void,
    prior_slot: u32,
    cur_dv: *const c_void,
    pred_want: *const bool,
    pred_phys: *const bool,
    gran_cx: *mut c_void,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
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
        let mut selected: *const bool = ptr::null();
        let read_ok = read_granule_pred_sel(
            gran_cx,
            (&pred_in as *const super::abi::CPreaggPartInput).cast(),
            store_ncols,
            g,
            gd,
            pred_want,
            pred_phys,
            &mut selected,
        );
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

unsafe extern "C" fn rem_want_cb(
    want: *const bool,
    pred_want: *const bool,
    pass: *const bool,
    parent: *const i16,
    ncols: c_int,
    rem_out: *mut bool,
    any_rem_out: *mut bool,
) {
    // SAFETY: delegates directly to `sift_rs_preagg_compute_rem_want`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_compute_rem_want(
                want,
                pred_want,
                pass,
                parent,
                ncols,
                rem_out,
                any_rem_out,
                eb,
            )
        });
    }
}

/// Reads and decodes one base granule for preagg indexing (`sift_preagg_read_granule`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_preagg_read_granule(
    input: *const c_void,
    spec: *const c_void,
    g: u32,
    gd: *const CSiftGranuleDesc,
    want: *const bool,
    phys_want: *const bool,
    pred_want: *const bool,
    pred_phys: *const bool,
    dicts: *const *const SiftDictEnc,
    images: *mut CPreaggImage,
    cols: *mut SiftColIn,
    selection: *mut *const bool,
    nrows_out: *mut c_int,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        super::exec_read::read_granule_exec(
            input.cast(),
            spec.cast(),
            g,
            gd,
            want,
            phys_want,
            pred_want,
            pred_phys,
            dicts,
            images.cast(),
            cols.cast(),
            selection,
            nrows_out,
            rem_want_cb,
        )
    }
}

/// Loads a base part's dictionary for `leaf` as a `SiftDictEnc` (`sift_preagg_index_dictionary`).
///
/// # Safety
/// `rel` and `part` must be valid.
pub(crate) unsafe extern "C" fn sift_preagg_index_dictionary(
    rel: *mut c_void,
    part: *const c_void,
    leaf: c_int,
) -> *mut SiftDictEnc {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let base = sift_part_dict_load(rel, part, leaf, SIFT_DICT_KIND_STR);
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
            *p_arr.add(k) = (*base).bytes.add(o0 as usize).cast();
            *l_arr.add(k) = o1 - o0;
        }
        (*d).n = (*base).n;
        (*d).p = p_arr;
        (*d).len = l_arr;
        d
    }
}

/// Loads base part dictionaries and returns local-dictionary bitmapset (`sift_preagg_part_dicts`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe extern "C" fn sift_preagg_part_dicts(
    rel: *mut c_void,
    part: *const c_void,
    remap: *const c_void,
    spec: *const c_void,
    dicts: *mut *const SiftDictEnc,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let cspec = spec.cast::<super::abi::CPreaggIndexSpec>();
        let cremap = remap.cast::<super::abi::CColRemap>();
        let mut local = bms_copy((*cspec).image_leaves);
        let mut leaf = -1;
        loop {
            leaf = bms_next_member((*cspec).dict_leaves, leaf);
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
        local
    }
}

/// Reads one base granule and adds it to `pa`, `stream`, or `lookup` (`sift_preagg_add_granule`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_preagg_add_granule(
    pa: *mut CPreaggBuild,
    stream: *mut CPreaggStream,
    lookup: *mut c_void,
    g: u32,
    slot: u32,
    gd: *const CSiftGranuleDesc,
    input: *const c_void,
    spec: *const c_void,
    want: *const bool,
    phys_want: *const bool,
    pred_want: *const bool,
    pred_phys: *const bool,
    dicts: *const *const SiftDictEnc,
    images: *mut CPreaggImage,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let store_ncols = (*(*(*input.cast::<super::abi::CPreaggPartInput>()).base).store)
            .spec
            .ncols;
        let cols = host_alloc_bytes(
            (store_ncols.max(1) as usize) * size_of::<SiftColIn>(),
            false,
        )
        .cast::<SiftColIn>();
        let mut selected: *const bool = ptr::null();
        let mut nrows = c_int::from((*gd).nrows);
        if sift_preagg_read_granule(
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
            &mut selected,
            &mut nrows,
        ) {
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
            sift_preagg_v2_skip_granule(pa, slot);
        }
        false
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn read_granule_pred_sel(
    gran_cx: *mut c_void,
    input: *const c_void,
    store_ncols: c_int,
    g: u32,
    gd: *const CSiftGranuleDesc,
    pred_want: *const bool,
    pred_phys: *const bool,
    selected_out: *mut *const bool,
) -> bool {
    // SAFETY: runs inside `gran_cx` with zero live `Drop` locals and restores caller context.
    unsafe {
        let outer = MemoryContextSwitchTo(gran_cx);
        let cols = host_alloc_bytes(
            (store_ncols.max(1) as usize) * size_of::<SiftColIn>(),
            false,
        )
        .cast::<SiftColIn>();
        let ok = sift_preagg_read_granule(
            input,
            ptr::null(),
            g,
            gd,
            pred_want,
            pred_phys,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            cols,
            selected_out,
            ptr::null_mut(),
        );
        MemoryContextSwitchTo(outer);
        ok
    }
}
