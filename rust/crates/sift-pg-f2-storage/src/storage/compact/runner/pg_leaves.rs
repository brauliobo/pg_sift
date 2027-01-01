use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::abi::consts::{SIFT_IOS_MAINT_SEQ, SIFT_SCOPE_LINEAGE_ORD, SIFT_SCOPEREF_LINEAGE};
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::compact::xform::root_cache::{CSiftManifestScopeRef, CSiftTransformRootView};
use crate::storage::compact::CompactFold;
use crate::storage::compact::runner::pg_try::CCompactFoldCallbacks;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
#[repr(C)]
pub(crate) struct TransformRootPin {
    pin_id: u64,
}
unsafe extern "C" {
    static sift_compact_fold: *const CCompactFoldCallbacks;
}
use crate::f2::storage::compact::runner::f2cv_vac_op::{sift_col_meta_read, sift_f2st_phase_visit};
unsafe extern "C" fn root_pin_cb(arg: *mut c_void) {
    unsafe {
        sift_f2st_phase_visit(5);
        crate::f2::storage::compact::runner::xform_rcache_api::sift_transform_root_pin_release(
            arg.cast::<TransformRootPin>().as_mut(),
        );
    }
}
pub(crate) unsafe fn sift_r3_compact_group_joinable_try(
    rel: &HostRel,
    part_id: u64,
    at: &[&CSiftPartDesc],
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let _scratch = crate::storage::build::compact_hooks::ScratchCx::enter(c"sift compact plan joinable".as_ptr())?;
        let mut sources = Vec::with_capacity(at.len());
        for d in at {
            let part = crate::storage::part::base::sift_r3_part_open(rel, d.header_blk, d.part_gen, part_id as u32)?;
            sources.push(sift_pg_col::host::types::OpenPart::borrow(part.into_raw())?);
        }
        crate::storage::compact::runner::sift_compact_parts_joinable(rel, &sources, at, false, false)
    }
}
#[inline]
pub(crate) fn sift_f2c_fold_vtable() -> Option<&'static CCompactFoldCallbacks> {
    unsafe { sift_compact_fold.as_ref() }
}
pub(crate) unsafe fn sift_f2c_fold_open(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    parts: &[CSiftPartDesc],
    gens: &[u64],
    horizon: u64,
) -> CompactFold {
    let Some(open) = sift_f2c_fold_vtable().and_then(|v| v.open) else { return CompactFold::NONE };
    unsafe {
        CompactFold(ptr::NonNull::new(
            open(
                rel.as_ptr().cast(),
                e,
                parts.as_ptr(),
                parts.len() as c_int,
                gens.as_ptr(),
                gens.len() as c_int,
                horizon,
            )
            .cast(),
        ))
    }
}
pub(crate) unsafe fn sift_f2c_fold_folds_part(fold: CompactFold, part_gen: u64) -> bool {
    unsafe {
        let Some(state) = fold.0 else { return false };
        sift_f2c_fold_vtable().and_then(|v| v.folds_part).is_some_and(|f| f(state.as_ptr().cast(), part_gen))
    }
}
pub(crate) unsafe fn sift_f2c_fold_leaves(fold: &CompactFold, ncols: usize) -> &[bool] {
    let Some(state) = fold.0 else { return &[] };
    let Some(leaves) = sift_f2c_fold_vtable().and_then(|v| v.folded_leaves) else { return &[] };
    unsafe { sift_pg_base::guard::opt_slice(leaves(state.as_ptr().cast()), ncols) }
}
pub(crate) unsafe fn sift_f2c_fold_prepare(
    fold: CompactFold,
    part_id: u64,
    key_lo: &[u8; crate::storage::abi::SIFT_BOUND_BYTES],
    out: &[CSiftPartDesc],
) {
    unsafe {
        if let Some(state) = fold.0
            && let Some(f) = (*sift_compact_fold).prepare
        {
            f(state.as_ptr().cast(), part_id, key_lo.as_ptr(), out.as_ptr(), out.len() as c_int);
        }
    }
}

pub(crate) unsafe fn sift_f2c_fold_commit(
    fold: CompactFold,
    e: &CSiftPartitionEntry,
    parts: &[CSiftPartDesc],
    out: &[CSiftPartDesc],
    edit: &mut CSiftManifestEdit,
    released: &mut crate::storage::compact::job::Released,
    stripped: &mut u64,
) -> bool {
    let (ext, nrel) = (&raw mut released.ext, &raw mut released.n);
    unsafe {
        let Some(state) = fold.0 else { return false };
        match (*sift_compact_fold).commit {
            Some(f) => f(
                state.as_ptr().cast(),
                e,
                parts.as_ptr(),
                parts.len() as c_int,
                out.as_ptr(),
                out.len() as c_int,
                ptr::from_mut(edit).cast(),
                ext,
                nrel,
                stripped,
            ),
            None => false,
        }
    }
}
pub(crate) unsafe fn sift_f2c_fold_finish(fold: CompactFold, committed: bool, holdoff: u32) {
    unsafe {
        if let Some(state) = fold.0
            && let Some(finish) = (*sift_compact_fold).finish
        {
            finish(state.as_ptr().cast(), committed, holdoff);
        }
    }
}
pub(crate) unsafe fn sift_f2c_hyb_fold_granule(fold: CompactFold, part_gen: u64, g: u32) -> bool {
    unsafe {
        let Some(state) = fold.0 else { return false };
        match (*sift_compact_fold).folds_granule {
            Some(f) => f(state.as_ptr().cast(), part_gen, g),
            None => false,
        }
    }
}
#[inline]
pub(crate) fn sift_f2c_hyb_set_io_seq(part: &mut CSiftPart) {
    part.io_mode = SIFT_IOS_MAINT_SEQ;
}
pub(crate) unsafe fn sift_f2c_col_delta_anchor_flags(rel: &HostRel, e: &CSiftPartitionEntry) -> u16 {
    unsafe { crate::f2::manifest::mf::rt_parts::sift_manifest_read_col_delta(rel, &*ptr::from_ref(e).cast()).flags }
}
pub(crate) unsafe fn sift_f2c_manifest_commit_scope(
    rel: &HostRel,
    new_ref: &CSiftManifestScopeRef,
    old_ref: &CSiftManifestScopeRef,
    release: &[CExtent],
) -> bool {
    let mut applied = false;
    let mut ed = CSiftManifestEdit {
        update_scopes: ptr::from_ref(new_ref).cast(),
        nupdate_scopes: 1,
        expect_scopes: ptr::from_ref(old_ref).cast(),
        scope_applied: &mut applied,
        release: release.as_ptr(),
        nrelease: release.len() as c_int,
        ..Default::default()
    };
    unsafe {
        let _ = crate::f2::manifest::mf::rt_write::sift_manifest_commit_directory(rel, &mut ed);
    }
    applied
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
pub(crate) fn sift_xform_pg_attach_pin(out: &mut CSiftTransformRootView, pin_id: u64) -> Result<(), SiftError> {
    unsafe {
        let cur = sift_pg_base::pg::externs::CurrentMemoryContext;
        let pin =
            crate::storage::common::pg_alloc_in(cur, size_of::<TransformRootPin>(), false)?.cast::<TransformRootPin>();
        pin.write(TransformRootPin { pin_id: 0 });
        McxtRef::from_raw(cur).on_reset(root_pin_cb, pin.cast())?;
        (*pin).pin_id = pin_id;
        out.cache_pin = pin.cast();
        Ok(())
    }
}
pub(crate) fn sift_xform_pg_take_pin_id(cache_pin: Option<&mut TransformRootPin>) -> u64 {
    let Some(cache_pin) = cache_pin else {
        return 0;
    };
    let p = &mut *cache_pin;
    let id = p.pin_id;
    p.pin_id = 0;
    id
}
