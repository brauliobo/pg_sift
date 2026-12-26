//! Rust implementations of Compact and Xform PG leaves replacing ~420 LOC of
//! `src/host_pg/f2_compact_pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit;
use crate::f2d_storage_ffi::abi::CExtent;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColIn, CSiftPart, CSiftPartDesc, CSiftPartitionEntry, CSiftRows,
};
use crate::f2d_storage_ffi::xform_root_cache_ffi::{CSiftManifestScopeRef, CSiftTransformRootView};

use super::pg_try::{CSiftCompactFold, pg_try_into_err};

use crate::f2::storage::abi::consts::SIFT_IOS_MAINT_SEQ;
use crate::f2::storage::abi::consts::SIFT_SCOPE_LINEAGE_ORD;
use crate::f2::storage::abi::consts::SIFT_SCOPEREF_LINEAGE;

#[repr(C)]
struct HybCdictCb {
    cdict: *mut c_void,
}

#[repr(C)]
struct TransformRootPin {
    pin_id: u64,
}

unsafe extern "C" {
    static sift_compact_fold: *const CSiftCompactFold;

}

#[inline]
unsafe fn sift_f2st_phase_visit(which: c_int) {
    unsafe { crate::f2::storage::abi::sift_f2st_phase_visit(which) };
}

#[inline]
unsafe fn sift_col_meta_read(rel: *mut c_void) -> SiftColMetaPageData {
    unsafe { crate::f2::storage::root::rel::meta_ops::sift_col_meta_read(rel) }
}

#[inline]
unsafe fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void {
    unsafe { crate::sys::crt::host::runtime_ext::sift_mem_allocset_create(parent, name) }
}

unsafe extern "C" fn hyb_cdict_free(arg: *mut c_void) {
    // SAFETY: `arg` points to a PG-allocated `HybCdictCb`.
    unsafe {
        let h = &mut *arg.cast::<HybCdictCb>();
        if !h.cdict.is_null() {
            crate::r3_col_ffi::compress::sift_colz_zstd_free_cdict(h.cdict);
            h.cdict = ptr::null_mut();
        }
    }
}

unsafe extern "C" fn root_pin_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to a PG-allocated `TransformRootPin`.
    unsafe {
        sift_f2st_phase_visit(5);
        crate::f2d_storage_ffi::compact_core_ffi::xform_rcache_api::sift_transform_root_pin_release(
            arg,
        );
    }
}

pub(crate) unsafe fn sift_r3_compact_group_joinable_try<T>(
    rel: *mut c_void,
    part_id: u64,
    at: *const *const T,
    n: c_int,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let at_d = at.cast::<*const CSiftPartDesc>();
    unsafe { *out_ok = false };
    unsafe {
        pg_try_into_err(err, move || {
            let cur = crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut());
            let scratch = sift_mem_allocset_create(cur, c"sift compact plan joinable".as_ptr());
            let old = crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(2, scratch);
            let cnt = n.max(0) as usize;
            if let Ok(buf) = crate::r3_f2_pc_ffi::pg_alloc_in(
                scratch,
                cnt.max(1) * size_of::<*mut c_void>(),
                false,
            ) {
                let src = buf.cast::<*mut c_void>();
                for i in 0..cnt {
                    let d = &**at_d.add(i);
                    *src.add(i) = crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_part_open(
                        rel,
                        d.header_blk,
                        d.part_gen,
                        part_id as u32,
                    );
                }
                *out_ok = super::ext::sift_compact_parts_joinable(
                    rel,
                    src.cast_const(),
                    at_d.cast(),
                    n,
                    false,
                );
            }
            let _ = crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(2, old);
            crate::r3_core_ffi::memtrack::sift_mem_delete_release(scratch);
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_f2c_fold_vtable() -> *const CSiftCompactFold {
    // SAFETY: reads global `sift_compact_fold` pointer.
    unsafe { sift_compact_fold }
}

pub(crate) unsafe fn sift_f2c_fold_open(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    parts: *const CSiftPartDesc,
    nparts: c_int,
    gens: *const u64,
    ngens: c_int,
    horizon: u64,
) -> *mut c_void {
    unsafe {
        let vt = sift_compact_fold;
        if vt.is_null() {
            return ptr::null_mut();
        }
        match (*vt).open {
            Some(f) => f(rel, e, parts, nparts, gens, ngens, horizon),
            None => ptr::null_mut(),
        }
    }
}

pub(crate) unsafe fn sift_f2c_fold_folds_part(fold: *mut c_void, part_gen: u64) -> bool {
    unsafe {
        let vt = sift_compact_fold;
        if vt.is_null() {
            return false;
        }
        match (*vt).folds_part {
            Some(f) => f(fold, part_gen),
            None => false,
        }
    }
}

pub(crate) unsafe fn sift_f2c_fold_leaves(fold: *mut c_void) -> *const bool {
    unsafe {
        let vt = sift_compact_fold;
        if vt.is_null() {
            return ptr::null();
        }
        match (*vt).folded_leaves {
            Some(f) => f(fold),
            None => ptr::null(),
        }
    }
}

pub(crate) unsafe fn sift_f2c_fold_apply(
    fold: *mut c_void,
    part_gen: u64,
    g: u32,
    r0: u32,
    rb: *mut crate::f2d_storage_ffi::abi_structs::CSiftRowBuf,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
) {
    unsafe {
        if let Some(f) = (*sift_compact_fold).apply {
            f(fold, part_gen, g, r0, rb.cast(), rel_ext, nrel);
        }
    }
}

pub(crate) unsafe fn sift_f2c_fold_prepare(
    fold: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    out: *const CSiftPartDesc,
    nout: c_int,
) {
    unsafe {
        if let Some(f) = (*sift_compact_fold).prepare {
            f(fold, part_id, key_lo, out, nout);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2c_fold_commit(
    fold: *mut c_void,
    e: *const CSiftPartitionEntry,
    parts: *const CSiftPartDesc,
    nparts: c_int,
    out: *const CSiftPartDesc,
    nout: c_int,
    edit: *mut c_void,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    stripped: *mut u64,
) -> bool {
    unsafe {
        match (*sift_compact_fold).commit {
            Some(f) => f(
                fold, e, parts, nparts, out, nout, edit, rel_ext, nrel, stripped,
            ),
            None => false,
        }
    }
}

pub(crate) unsafe fn sift_f2c_fold_finish(fold: *mut c_void, committed: bool, holdoff: u32) {
    unsafe {
        if let Some(f) = (*sift_compact_fold).finish {
            f(fold, committed, holdoff);
        }
    }
}

pub(crate) unsafe fn sift_f2c_fold_row_tids_fn()
-> Option<unsafe extern "C" fn(*mut c_void, u64, u32, *mut u64, u32)> {
    unsafe {
        let vt = sift_compact_fold;
        if vt.is_null() { None } else { (*vt).row_tids }
    }
}

pub(crate) unsafe fn sift_f2c_hyb_fold_granule(fold: *mut c_void, part_gen: u64, g: u32) -> bool {
    unsafe {
        match (*sift_compact_fold).folds_granule {
            Some(f) => f(fold, part_gen, g),
            None => false,
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_f2c_hyb_set_io_seq(part: *mut CSiftPart) {
    // SAFETY: `part` is valid.
    unsafe { (*part).io_mode = SIFT_IOS_MAINT_SEQ };
}

pub(crate) unsafe fn sift_f2c_col_delta_anchor_flags(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
) -> u16 {
    unsafe {
        crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_manifest_read_col_delta(rel, e.cast()).flags
    }
}

pub(crate) unsafe fn sift_f2c_edit_init_online(
    edit: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    gens: *const u64,
    ngens: c_int,
    key_sig: u32,
) {
    unsafe {
        *edit.cast::<CSiftManifestEdit>() = CSiftManifestEdit {
            part_id,
            key_lo,
            drop_gens: gens,
            ndrop: ngens,
            key_sig,
            ..Default::default()
        };
    }
}

pub(crate) unsafe fn sift_f2c_edit_set_publish(
    edit: *mut c_void,
    add_parts: *const CSiftPartDesc,
    nadd: c_int,
    release: *const CExtent,
    nrelease: c_int,
    committed: *mut bool,
) {
    unsafe {
        let ed = &mut *edit.cast::<CSiftManifestEdit>();
        ed.add_parts = add_parts.cast();
        ed.nadd = nadd;
        ed.release = release.cast();
        ed.nrelease = nrelease;
        ed.committed = committed;
    }
}

pub(crate) unsafe fn sift_f2c_manifest_commit_scope(
    rel: *mut c_void,
    new_ref: *const CSiftManifestScopeRef,
    old_ref: *const CSiftManifestScopeRef,
    rel_ext: *const CExtent,
    nrel: c_int,
) -> bool {
    let mut applied = false;
    let mut ed = CSiftManifestEdit {
        update_scopes: new_ref.cast(),
        nupdate_scopes: 1,
        expect_scopes: old_ref.cast(),
        scope_applied: &mut applied,
        release: rel_ext.cast(),
        nrelease: nrel,
        ..Default::default()
    };
    unsafe {
        let _ =
            crate::f2_fsm_manifest_ffi::mf_rt_write::sift_manifest_commit_directory(rel, &mut ed);
    }
    applied
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2c_derived_encode_gran<T>(
    rel: *mut c_void,
    ncols: c_int,
    preagg_decl: *const c_void,
    derived: *const c_void,
    derived_cubes: *const c_void,
    cols: *const T,
    nrows: u16,
    dicts: *const *const c_void,
    data_len: u32,
    len_out: *mut u64,
) -> *mut c_void {
    unsafe {
        let mut rows: CSiftRows = zeroed();
        rows.ncols = ncols;
        rows.nrows = c_int::from(nrows);
        rows.cols = cols.cast::<CSiftColIn>();
        rows.preagg_decl = preagg_decl;
        let build = crate::r3_f2_pc_ffi::lookup_build_read_ffi::sift_derived_list_begin(
            rel,
            ncols,
            preagg_decl,
            derived.cast_mut().cast(),
            ptr::null(),
            (&raw const rows).cast(),
        );
        crate::r3_f2_pc_ffi::lookup_build_read_ffi::sift_derived_list_use_cubes(
            build,
            derived_cubes.cast(),
        );
        let _ = crate::r3_f2_pc_ffi::lookup_build_read_ffi::finish::sift_derived_list_add(
            build,
            0,
            cols.cast(),
            c_int::from(nrows),
            dicts.cast(),
            u64::from(data_len),
            ptr::null(),
        );
        crate::r3_f2_pc_ffi::lookup_build_read_ffi::finish::sift_derived_list_finish(
            build,
            1,
            ptr::null(),
            len_out,
        )
    }
}

pub(crate) unsafe fn sift_f2c_hyb_cdict_register(cx: *mut HostMemCtx, cdict: *mut c_void) {
    unsafe {
        if let Ok(p) = crate::r3_f2_pc_ffi::pg_alloc_in(cx.cast(), size_of::<HybCdictCb>(), false) {
            (*p.cast::<HybCdictCb>()).cdict = cdict;
            let mut eb = SiftErrBuf::zeroed();
            let _ = crate::f2_storage::col_delta::sift_host_mcxt_register_cb(
                cx,
                hyb_cdict_free,
                p.cast(),
                &mut eb,
            );
        }
    }
}

/// Exported to `src/host_pg/f2_scope_pg_lin_leaf.c` (replaces C implementation in `f2_compact_pg.c`).
///
/// # Safety
/// `rel`, `meta`, and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_find_lineage_ref(
    rel: *mut c_void,
    meta: *const SiftColMetaPageData,
    out: *mut CSiftManifestScopeRef,
) -> bool {
    unsafe {
        let mut n: c_int = 0;
        let refs =
            crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_manifest_read_scopes(rel, meta, &mut n);
        let found = if n > 0 && !refs.is_null() {
            let last = &*refs.add((n - 1) as usize);
            last.scope_ord == SIFT_SCOPE_LINEAGE_ORD
                && (last.flags & SIFT_SCOPEREF_LINEAGE) != 0
                && last.header_blk != INVALID_BLOCK_NUMBER
        } else {
            false
        };
        if found {
            ptr::copy_nonoverlapping(
                refs.add((n - 1) as usize).cast::<CSiftManifestScopeRef>(),
                out,
                1,
            );
        }
        if !refs.is_null() {
            crate::c_host::sift_host_free(refs.cast());
        }
        found
    }
}

pub(crate) unsafe fn sift_xform_pg_meta_compat_has_lineage(
    rel: *mut c_void,
    compat_out: *mut u64,
) -> bool {
    unsafe {
        let meta = sift_col_meta_read(rel);
        *compat_out = meta.common.compat_flags;
        let mut r: CSiftManifestScopeRef = zeroed();
        sift_transform_find_lineage_ref(rel, &meta, &mut r)
    }
}

pub(crate) unsafe fn sift_xform_pg_meta_dir_fields(
    meta: *const c_void,
    nscopes: *mut u32,
    dir_blk: *mut u32,
    dir_gen: *mut u64,
) {
    unsafe {
        let m = &*meta.cast::<SiftColMetaPageData>();
        *nscopes = m.nscopes;
        *dir_blk = m.scope_dir_blk;
        *dir_gen = m.scope_dir_gen;
    }
}

pub(crate) unsafe fn sift_xform_pg_attach_pin(out: *mut CSiftTransformRootView, pin_id: u64) {
    unsafe {
        let cur = crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut());
        if let Ok(p) = crate::r3_f2_pc_ffi::pg_alloc_in(cur, size_of::<TransformRootPin>(), false) {
            (*p.cast::<TransformRootPin>()).pin_id = pin_id;
            let mut eb = SiftErrBuf::zeroed();
            let _ = crate::f2_storage::col_delta::sift_host_mcxt_register_cb(
                cur.cast(),
                root_pin_cb,
                p.cast(),
                &mut eb,
            );
            (*out).cache_pin = p.cast();
        }
    }
}

pub(crate) unsafe fn sift_xform_pg_take_pin_id(cache_pin: *mut c_void) -> u64 {
    unsafe {
        if cache_pin.is_null() {
            return 0;
        }
        let p = &mut *cache_pin.cast::<TransformRootPin>();
        let id = p.pin_id;
        p.pin_id = 0;
        id
    }
}
