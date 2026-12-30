use super::super::delta::{sift_rs_preagg_dv_granule_newly_dead, sift_rs_preagg_physical_columns};
use super::super::distinct::SiftDictEnc;
use super::super::ops::SiftPartDictC;
use super::super::plan::SiftColIn;
use super::super::spec::sift_rs_preagg_compute_rem_want;
use super::engine_v2::{
    CPreaggImage, CPreaggStream, sift_preagg_stream_add, sift_preagg_v2_add_selected,
    sift_preagg_v2_skip_granule,
};
use crate::f2::consts::{SIFT_PREAGG_DEAD_MAX, SIFT_PREAGG_DEAD_PCT};
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::common::{
    FIRST_LOW_INVALID_HEAP_ATTNUM, MemoryContextReset, SIFT_DICT_KIND_STR, bms_add_member,
    bms_is_member,
};
use crate::host::{
    host_alloc_bytes, sift_derived_list_add, sift_derived_list_skip_granule, sift_dv_granule,
    sift_f2_store_attr_leaves,
};
use crate::shared::CPreaggBuild;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::externs::bms_copy;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
#[inline]
pub(crate) unsafe fn sift_part_dict_load(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    leaf: c_int,
    kind: c_int,
) -> *const SiftPartDictC {
    unsafe { crate::f2::preagg::common::sift_part_dict_load(rel, part, leaf, kind) }.cast()
}
pub(crate) unsafe fn sift_preagg_want_predicate(
    input: *const super::abi::CPreaggPartInput,
    want: *mut bool,
) {
    unsafe {
        let inp = &*input;
        let inp = &*inp;
        let store = (*inp.base).store;
        for bit in sift_pg_base::pg::ast::bms_iter((*inp.predicate).attrs.cast()) {
            let first = c_int::from(
                *(*inp.base)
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
        let inp = &*inp;
        let store_ncols = (*(*inp.base).store).spec.ncols;
        let part_ncols = if !inp.part.is_null() {
            c_int::from((*inp.part).hdr.ncols)
        } else {
            0
        };
        let remap_phys = if !inp.remap.is_null() {
            (*inp.remap).phys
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
        let pw = host_alloc_array::<bool>(ncols, true);
        sift_preagg_want_predicate(input.cast(), pw);
        let mut any_non_pred = false;
        let want_s = sift_pg_base::guard::opt_slice(want, ncols);
        let pw_s = sift_pg_base::guard::opt_slice(pw, ncols);
        for c in 0..ncols {
            if want_s[c] && !pw_s[c] {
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
                let dg = &*dg;
                (dg.rows as *const u16, dg.ndead)
            } else {
                (ptr::null(), 0)
            }
        };
        let (p_rows, p_ndead) = get(prior_dv, prior_slot);
        let (c_rows, c_ndead) = get(cur_dv, g);
        let mut ok = false;
        pg_global::result(|| {
            sift_rs_preagg_dv_granule_newly_dead(
                opt_slice(p_rows, p_ndead.max(0) as usize),
                opt_slice(c_rows, c_ndead.max(0) as usize),
                nrows,
                SIFT_PREAGG_DEAD_MAX as c_int,
                SIFT_PREAGG_DEAD_PCT as u32,
                opt_slice_mut(diff_buf, (SIFT_PREAGG_DEAD_MAX as c_int).max(0) as usize),
                ndiff_out,
                &mut ok,
            )
        });
        ok
    }
}
pub(crate) unsafe fn sift_preagg_dv_diff_excluded(
    input: *const super::abi::CPreaggPartInput,
    gd: *const CSiftGranuleDesc,
    g: u32,
    prior_dv: *const c_void,
    prior_slot: u32,
    cur_dv: *const c_void,
    pred_want: *const bool,
    pred_phys: *const bool,
    gran_cx: *mut sift_abi::HostMemCtx,
) -> bool {
    unsafe {
        let inp = &*input;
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
        let read_ok = read_granule_pred_sel(
            gran_cx,
            (&raw const pred_in).cast(),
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
pub(crate) unsafe fn sift_preagg_read_granule(
    input: *const c_void,
    spec: *const sift_abi::handles::SiftAggSpec,
    g: u32,
    gd: *const CSiftGranuleDesc,
    want: *const bool,
    phys_want: *const bool,
    pred_want: *const bool,
    pred_phys: *const bool,
    dicts: *const *const SiftDictEnc,
    images: *mut CPreaggImage,
    cols: *mut SiftColIn,
    selection: &mut *const bool,
    nrows_out: *mut c_int,
) -> bool {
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
/// Points `enc` at `n` strings stored back to back in `bytes` and delimited by `off[0..=n]`.
pub(crate) unsafe fn dict_enc_set_items(
    enc: &mut SiftDictEnc,
    n: usize,
    bytes: *const c_char,
    off: *const u32,
) {
    unsafe {
        let (p, len) = (
            host_alloc_array::<*const c_char>(n, false),
            host_alloc_array::<u32>(n, false),
        );
        for (k, w) in sift_pg_base::guard::opt_slice(off, n + 1)
            .windows(2)
            .enumerate()
        {
            p.add(k).write(bytes.add(w[0] as usize));
            len.add(k).write(w[1] - w[0]);
        }
        enc.p = p;
        enc.len = len;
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
        let base = &*base;
        let d = host_alloc_array::<SiftDictEnc>(1, true);
        (*d).n = base.n;
        dict_enc_set_items(&mut *d, base.n as usize, base.bytes, base.off);
        d
    }
}
pub(crate) unsafe fn sift_preagg_part_dicts(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    remap: *const super::abi::CColRemap,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    dicts: *mut *const SiftDictEnc,
) -> *mut sift_abi::PgBitmapset {
    unsafe {
        let cspec = &*spec;
        let cremap = remap;
        let mut local = bms_copy(cspec.image_leaves.cast());
        for leaf in sift_pg_base::pg::ast::bms_iter(cspec.dict_leaves.cast()) {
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
pub(crate) unsafe fn sift_preagg_add_granule(
    pa: *mut CPreaggBuild,
    stream: *mut CPreaggStream,
    lookup: *mut c_void,
    g: u32,
    slot: u32,
    gd: *const CSiftGranuleDesc,
    input: *const super::abi::CPreaggPartInput,
    spec: *const sift_abi::handles::SiftAggSpec,
    want: *const bool,
    phys_want: *const bool,
    pred_want: *const bool,
    pred_phys: *const bool,
    dicts: *const *const SiftDictEnc,
    images: *mut CPreaggImage,
) -> bool {
    unsafe {
        let gd_ref = &*gd;
        let store_ncols = (*(*(*input).base).store).spec.ncols;
        let cols = host_alloc_bytes(
            (store_ncols.max(1) as usize) * size_of::<SiftColIn>(),
            false,
        )
        .cast::<SiftColIn>();
        let mut selected = ptr::null();
        let mut nrows = c_int::from(gd_ref.nrows);
        if sift_preagg_read_granule(
            input.cast(),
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
                    u64::from(gd_ref.data_len),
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
                    u64::from(gd_ref.data_len),
                );
            }
            return sift_preagg_v2_add_selected(
                pa,
                slot,
                cols,
                nrows,
                dicts,
                selected,
                u64::from(gd_ref.data_len),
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
pub(super) unsafe fn read_granule_pred_sel(
    gran_cx: *mut sift_abi::HostMemCtx,
    input: *const c_void,
    store_ncols: c_int,
    g: u32,
    gd: *const CSiftGranuleDesc,
    pred_want: *const bool,
    pred_phys: *const bool,
    selected_out: &mut *const bool,
) -> bool {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gran_cx);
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
        drop(_mcxt);
        ok
    }
}
