use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::abi::consts::{SIFT_IOS_MAINT_SEQ, SIFT_SCOPE_LINEAGE_ORD, SIFT_SCOPEREF_LINEAGE};
use crate::f2::storage::abi::structs::{CSiftColIn, CSiftPart, CSiftPartDesc, CSiftPartitionEntry, CSiftRows};
use crate::f2::storage::compact::xform::root_cache::{CSiftManifestScopeRef, CSiftTransformRootView};
use crate::storage::compact::CompactFold;
use crate::storage::compact::runner::pg_try::{CCompactFoldCallbacks, pg_try};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
#[repr(C)]
struct HybCdictCb {
    cdict: *mut sift_abi::handles::ZstdCDict,
}
#[repr(C)]
pub(crate) struct TransformRootPin {
    pin_id: u64,
}
unsafe extern "C" {
    static sift_compact_fold: *const CCompactFoldCallbacks;
}
use crate::f2::storage::compact::runner::f2cv_vac_op::{sift_col_meta_read, sift_f2st_phase_visit};
unsafe extern "C" fn hyb_cdict_free(arg: *mut c_void) {
    unsafe {
        let h = &mut *arg.cast::<HybCdictCb>();
        if !h.cdict.is_null() {
            crate::host::sift_colz_zstd_free_cdict(h.cdict);
            h.cdict = ptr::null_mut();
        }
    }
}
unsafe extern "C" fn root_pin_cb(arg: *mut c_void) {
    unsafe {
        sift_f2st_phase_visit(5);
        crate::f2::storage::compact::runner::xform_rcache_api::sift_transform_root_pin_release(arg);
    }
}
pub(crate) unsafe fn sift_r3_compact_group_joinable_try<T>(
    rel: &HostRel,
    part_id: u64,
    at: &[*const T],
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        pg_try(move || {
            let cur = sift_pg_base::pg::externs::CurrentMemoryContext;
            let scratch =
                (crate::host::bindings().crt.sift_mem_allocset_create)(cur, c"sift compact plan joinable".as_ptr());
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch.cast());
            let cnt = at.len();
            let joinable = if let Ok(buf) =
                crate::f2::storage::common::pg_alloc_in(scratch.cast(), cnt.max(1) * size_of::<usize>(), false)
            {
                let src = buf.cast::<*mut sift_pg_col::host::types::CSiftPart>();
                for (i, &desc) in at.iter().enumerate() {
                    let d = &*desc.cast::<CSiftPartDesc>();
                    *src.add(i) = crate::f2::storage::part::base::format_exports::sift_part_open(
                        rel.as_ptr(),
                        d.header_blk,
                        d.part_gen,
                        part_id as u32,
                    );
                }
                crate::storage::compact::runner::part_io::sift_compact_parts_joinable(
                    rel,
                    src.cast_const(),
                    at.as_ptr().cast(),
                    cnt as c_int,
                    false,
                )
            } else {
                false
            };
            drop(_mcxt);
            (crate::host::bindings().crt.sift_mem_delete_release)(scratch.cast());
            joinable
        })
    }
}
#[inline]
pub(crate) fn sift_f2c_fold_vtable() -> *const CCompactFoldCallbacks {
    unsafe { sift_compact_fold }
}
pub(crate) unsafe fn sift_f2c_fold_open(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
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
            Some(f) => f(rel.as_ptr().cast(), e, parts, nparts, gens, ngens, horizon),
            None => ptr::null_mut(),
        }
    }
}
pub(crate) unsafe fn sift_f2c_fold_folds_part(fold: CompactFold, part_gen: u64) -> bool {
    unsafe {
        let vt = sift_compact_fold;
        if vt.is_null() {
            return false;
        }
        match (*vt).folds_part {
            Some(f) => f(fold.as_ptr(), part_gen),
            None => false,
        }
    }
}
pub(crate) unsafe fn sift_f2c_fold_leaves(fold: CompactFold) -> *const bool {
    unsafe {
        let vt = sift_compact_fold;
        if vt.is_null() {
            return ptr::null();
        }
        match (*vt).folded_leaves {
            Some(f) => f(fold.as_ptr()),
            None => ptr::null(),
        }
    }
}
pub(crate) unsafe fn sift_f2c_fold_prepare(
    fold: CompactFold,
    part_id: u64,
    key_lo: *const u8,
    out: *const CSiftPartDesc,
    nout: c_int,
) {
    unsafe {
        if let Some(f) = (*sift_compact_fold).prepare {
            f(fold.as_ptr(), part_id, key_lo, out, nout);
        }
    }
}

pub(crate) unsafe fn sift_f2c_fold_commit(
    fold: CompactFold,
    e: &CSiftPartitionEntry,
    parts: *const CSiftPartDesc,
    nparts: c_int,
    out: *const CSiftPartDesc,
    nout: c_int,
    edit: *mut c_void,
    rel_ext: &mut *mut CExtent,
    nrel: &mut c_int,
    stripped: &mut u64,
) -> bool {
    unsafe {
        match (*sift_compact_fold).commit {
            Some(f) => f(fold.as_ptr(), e, parts, nparts, out, nout, edit, rel_ext, nrel, stripped),
            None => false,
        }
    }
}
pub(crate) unsafe fn sift_f2c_fold_finish(fold: CompactFold, committed: bool, holdoff: u32) {
    unsafe {
        if let Some(f) = (*sift_compact_fold).finish {
            f(fold.as_ptr(), committed, holdoff);
        }
    }
}
pub(crate) fn sift_f2c_fold_row_tids_fn() -> Option<unsafe extern "C" fn(*mut c_void, u64, u32, *mut u64, u32)> {
    unsafe {
        let vt = sift_compact_fold;
        if vt.is_null() { None } else { (*vt).row_tids }
    }
}
pub(crate) unsafe fn sift_f2c_hyb_fold_granule(fold: CompactFold, part_gen: u64, g: u32) -> bool {
    unsafe {
        match (*sift_compact_fold).folds_granule {
            Some(f) => f(fold.as_ptr(), part_gen, g),
            None => false,
        }
    }
}
#[inline]
pub(crate) fn sift_f2c_hyb_set_io_seq(part: &mut CSiftPart) {
    part.io_mode = SIFT_IOS_MAINT_SEQ;
}
pub(crate) unsafe fn sift_f2c_col_delta_anchor_flags(rel: &HostRel, e: *const CSiftPartitionEntry) -> u16 {
    unsafe { crate::f2::manifest::mf::rt_parts::sift_manifest_read_col_delta(rel, &*e.cast()).flags }
}
pub(crate) unsafe fn sift_f2c_edit_init_online(
    edit: *mut CSiftManifestEdit,
    part_id: u64,
    key_lo: *const u8,
    gens: *const u64,
    ngens: c_int,
    key_sig: u32,
) {
    unsafe {
        *edit = CSiftManifestEdit { part_id, key_lo, drop_gens: gens, ndrop: ngens, key_sig, ..Default::default() };
    }
}
pub(crate) unsafe fn sift_f2c_edit_set_publish(
    edit: *mut CSiftManifestEdit,
    add_parts: *const CSiftPartDesc,
    nadd: c_int,
    release: *const CExtent,
    nrelease: c_int,
    committed: &mut bool,
) {
    unsafe {
        let ed = &mut *edit;
        ed.add_parts = add_parts.cast();
        ed.nadd = nadd;
        ed.release = release;
        ed.nrelease = nrelease;
        ed.committed = committed;
    }
}
pub(crate) unsafe fn sift_f2c_manifest_commit_scope(
    rel: &HostRel,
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
        release: rel_ext,
        nrelease: nrel,
        ..Default::default()
    };
    unsafe {
        let _ = crate::f2::manifest::mf::rt_write::sift_manifest_commit_directory(rel, &mut ed);
    }
    applied
}
pub(crate) unsafe fn sift_f2c_derived_encode_gran<T>(
    rel: &HostRel,
    ncols: c_int,
    preagg_decl: *const c_void,
    derived: *const c_void,
    derived_cubes: *const c_void,
    cols: *const T,
    nrows: u16,
    dicts: *const *const c_void,
    data_len: u32,
    len_out: &mut u64,
) -> *mut c_void {
    unsafe {
        let mut rows: CSiftRows = FromZeros::new_zeroed();
        rows.ncols = ncols;
        rows.nrows = c_int::from(nrows);
        rows.cols = cols.cast::<CSiftColIn>();
        rows.preagg_decl = preagg_decl.cast();
        let build = crate::f2::storage::lookup::build_read::sift_derived_list_begin(
            rel.as_ptr(),
            ncols,
            preagg_decl.cast(),
            crate::host::input_ptr(derived),
            ptr::null(),
            (&raw const rows).cast(),
        );
        crate::f2::storage::lookup::build_read::sift_derived_list_use_cubes(build.as_mut(), &*derived_cubes.cast());
        let _ = crate::f2::storage::lookup::build_read::finish::sift_derived_list_add(
            build,
            0,
            cols.cast(),
            c_int::from(nrows),
            dicts.cast(),
            u64::from(data_len),
            ptr::null(),
        );
        crate::f2::storage::lookup::build_read::finish::sift_derived_list_finish(build, 1, ptr::null(), len_out)
    }
}
unsafe fn register_cleanup<T>(
    cx: *mut HostMemCtx,
    data: T,
    callback: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut T, SiftError> {
    unsafe {
        let p = crate::f2::storage::common::pg_alloc_in(cx, size_of::<T>(), false)?.cast::<T>();
        p.write(data);
        McxtRef::from_raw(cx).on_reset(callback, p.cast()).inspect_err(|_| callback(p.cast()))?;
        Ok(p)
    }
}
pub(crate) unsafe fn sift_f2c_hyb_cdict_register(
    cx: *mut HostMemCtx,
    cdict: *mut sift_abi::handles::ZstdCDict,
) -> Result<(), SiftError> {
    unsafe { register_cleanup(cx, HybCdictCb { cdict }, hyb_cdict_free) }.map(drop)
}
pub unsafe extern "C" fn sift_transform_find_lineage_ref(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    out: *mut CSiftManifestScopeRef,
) -> bool {
    unsafe {
        let mut n: c_int = 0;
        let refs = crate::f2::manifest::mf::rt_parts::sift_manifest_read_scopes(rel, meta, &mut n);
        let found = if n > 0 && !refs.is_null() {
            let last = &*refs.add((n - 1) as usize);
            last.scope_ord == SIFT_SCOPE_LINEAGE_ORD
                && (last.flags & SIFT_SCOPEREF_LINEAGE) != 0
                && last.header_blk != INVALID_BLOCK_NUMBER
        } else {
            false
        };
        if found {
            sift_pg_base::guard::copy_opt(refs.add((n - 1) as usize).cast::<CSiftManifestScopeRef>(), out, 1);
        }
        if !refs.is_null() {
            crate::c::sift_host_free(refs);
        }
        found
    }
}
pub(crate) unsafe fn sift_xform_pg_meta_compat_has_lineage(rel: &HostRel, compat_out: &mut u64) -> bool {
    unsafe {
        let meta = sift_col_meta_read(rel.as_ptr());
        *compat_out = meta.common.compat_flags;
        let mut r: CSiftManifestScopeRef = FromZeros::new_zeroed();
        sift_transform_find_lineage_ref(rel.as_ptr(), &meta, &mut r)
    }
}
pub(crate) unsafe fn sift_xform_pg_meta_dir_fields(
    meta: *const SiftColMetaPageData,
    nscopes: &mut u32,
    dir_blk: &mut u32,
    dir_gen: &mut u64,
) {
    unsafe {
        let m = &*meta;
        *nscopes = m.nscopes;
        *dir_blk = m.scope_dir_blk;
        *dir_gen = m.scope_dir_gen;
    }
}
pub(crate) unsafe fn sift_xform_pg_attach_pin(out: *mut CSiftTransformRootView, pin_id: u64) -> Result<(), SiftError> {
    unsafe {
        let cur = sift_pg_base::pg::externs::CurrentMemoryContext;
        (*out).cache_pin = register_cleanup(cur, TransformRootPin { pin_id }, root_pin_cb)?.cast();
        Ok(())
    }
}
pub(crate) unsafe fn sift_xform_pg_take_pin_id(cache_pin: *mut TransformRootPin) -> u64 {
    unsafe {
        if cache_pin.is_null() {
            return 0;
        }
        let p = &mut *cache_pin;
        let id = p.pin_id;
        p.pin_id = 0;
        id
    }
}
