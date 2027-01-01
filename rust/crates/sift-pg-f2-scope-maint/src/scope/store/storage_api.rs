use super::pack_open::CSiftManifestScopeRef;
use super::pairs_probe::{sift_rs_f2b_fuse_par_cleanup, sift_rs_f2b_fuse_par_leader, sift_rs_f2b_fuse_par_worker};
use super::scan_storage::{
    CSiftScopeStorage, derived_readiness, sift_rs_f2b_relocate_tail, sift_rs_f2b_snapshot, sift_rs_f2b_write_sections,
    storage_open,
};
use crate::scope::store::cow::root::{CScopeChunkExtent, sift_rs_f2b_scope_extent_open, sift_rs_f2b_scope_part_blocks};
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::{SiftF2BuildRange, SiftF2BuildRangeOut, SiftF2ScopeFuse, SiftScopeMeta};
pub unsafe extern "C" fn sift_f2_scope_fuse_par_leader(
    fz: *mut SiftF2ScopeFuse,
    sfs: *mut sift_abi::PgSharedFileSet,
    dsa: *mut sift_abi::PgDsaArea,
    ranges: *const SiftF2BuildRange,
    range_out: *const SiftF2BuildRangeOut,
    nranges: i32,
    concurrent: bool,
) {
    unsafe {
        let rel = fz.cast::<super::abi::CF2ScopeFuse>().as_ref().map_or(ptr::null_mut(), |f| f.index);
        crate::pg_try_fn(rel.cast(), || {
            sift_rs_f2b_fuse_par_leader(
                fz.cast(),
                &mut *sfs,
                dsa.cast(),
                ranges.cast(),
                range_out.cast(),
                nranges,
                concurrent,
            )
        });
    }
}
pub unsafe extern "C" fn sift_f2_scope_fuse_par_worker(
    fuse_shm: *mut c_void,
    sfs: *mut sift_abi::PgSharedFileSet,
    dsa: *mut sift_abi::PgDsaArea,
) {
    unsafe {
        crate::pg_try_fn(ptr::null_mut(), || sift_rs_f2b_fuse_par_worker(fuse_shm.cast(), &mut *sfs, dsa.cast()));
    }
}
pub unsafe extern "C" fn sift_f2_scope_fuse_par_cleanup(fuse_shm: *mut c_void, dsa: *mut sift_abi::PgDsaArea) {
    unsafe {
        crate::pg_try_fn(ptr::null_mut(), || {
            sift_rs_f2b_fuse_par_cleanup(fuse_shm.cast::<crate::f2::scope::store::abi::CFuseHdr>().as_mut(), dsa.cast())
        });
    }
}
pub(crate) unsafe fn sift_f2s_snapshot(rel: Option<&sift_abi::HostRel>, version: &mut u64) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_try_fn(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), || {
            sift_rs_f2b_snapshot(rel, version, &mut ret_val)
        });
    }
    ret_val
}
pub unsafe extern "C" fn sift_scope_storage_open(
    storage: *const CSiftScopeStorage,
    ord: i32,
    meta: *mut SiftScopeMeta,
    flags: u32,
) -> bool {
    unsafe {
        crate::pg_result_val(((*storage).summaries).cast::<sift_abi::HostRel>().as_ref(), || {
            storage_open(&*storage, ord, &mut *meta.cast(), flags)
        })
    }
}
pub unsafe fn sift_f2s_write_sections(
    rel: *mut sift_abi::HostRel,
    ord: i32,
    sec: *const c_void,
    nsec: i32,
    gen_id: u64,
    nkeys: u32,
    part: *mut sift_abi::handles::SiftPart,
) -> CSiftManifestScopeRef {
    let mut out = CSiftManifestScopeRef::default();
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_write_sections(&*rel, ord, sec.cast(), nsec, gen_id, nkeys, part.cast(), &mut out)
        });
    }
    out
}
pub(crate) unsafe fn sift_f2s_write_summary(
    rel: &sift_abi::HostRel,
    ord: i32,
    sec: *const c_void,
    gen_id: u64,
    nkeys: u32,
    part_out: *mut sift_abi::handles::SiftPart,
) -> CSiftManifestScopeRef {
    unsafe { sift_f2s_write_sections(rel.as_ptr(), ord, sec, 1, gen_id, nkeys, part_out.cast()) }
}
pub unsafe extern "C" fn sift_f2s_derived_readiness(
    base: *mut sift_abi::HostRel,
    summary: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
) -> i32 {
    unsafe {
        crate::pg_result_val(base.cast::<sift_abi::HostRel>().as_ref(), || {
            derived_readiness(&*base, &*summary, snap.cast::<sift_abi::HostSnap>().as_ref())
        })
    }
}
pub unsafe extern "C" fn sift_scope_relocate_tail(
    index: *mut sift_abi::HostRel,
    previous: *const crate::f2::preagg::derived::abi::SiftDerivedLedger,
    guard: *mut sift_abi::HostBuildGuard,
    skip_gen_from: u64,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_try_fn(index, || {
            sift_rs_f2b_relocate_tail(
                &*index.cast::<sift_abi::HostRel>(),
                &*previous,
                guard,
                skip_gen_from,
                &mut ret_val,
            )
        });
    }
    ret_val
}
pub unsafe extern "C" fn sift_scope_root_read(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const sift_abi::ffi::CSiftSecDirEntry,
    out: *mut *mut CScopeChunkExtent,
    count: *mut u32,
) -> u32 {
    unsafe {
        let root =
            crate::pg_result_val(rel.as_ref(), || super::cow::packed_rt::read_root_hdr(rel.as_ref(), &*part, &*sec));
        let prefix = root.prefix();
        *count = root.hdr.nextents;
        *out = root.extents.into_raw().cast();
        prefix
    }
}
pub unsafe extern "C" fn sift_scope_extent_open(
    rel: *mut sift_abi::HostRel,
    ext: *const CScopeChunkExtent,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe { crate::pg_result_val(rel.as_ref(), || sift_rs_f2b_scope_extent_open(&*rel, &*ext)).as_ptr() }
}
pub unsafe extern "C" fn sift_f2_scope_move_chunk(
    rel: *mut sift_abi::HostRel,
    ord: i32,
    slot: u32,
    gen_id: u64,
    header: u32,
    cut: u32,
    to: *const sift_abi::ffi::CSiftExtent,
    nto: i32,
    root_to: *const sift_abi::ffi::CSiftExtent,
    nroot_to: i32,
) -> bool {
    unsafe {
        crate::pg_result_val(rel.as_ref(), || {
            super::cow::ext_rt::move_chunk(
                &*rel,
                ord,
                slot,
                gen_id,
                header,
                cut,
                sift_pg_base::guard::opt_slice(to, nto.max(0) as usize),
                sift_pg_base::guard::opt_slice(root_to, nroot_to.max(0) as usize),
            )
        })
    }
}
pub unsafe extern "C" fn sift_scope_part_blocks(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    keep: *const sift_pg_col::host::types::CSiftPart,
    owned_only: bool,
    n: *mut i32,
) -> *mut sift_abi::ffi::CSiftExtent {
    unsafe {
        crate::pg_result_val(rel.as_ref(), || {
            let blocks = sift_rs_f2b_scope_part_blocks(&*rel, &*part, keep.as_ref(), owned_only)?;
            let out = super::common::host_palloc(size_of_val(&blocks[..]).max(1), false)?.cast();
            sift_pg_base::guard::write_slice(out, &blocks);
            *n = blocks.len() as i32;
            Ok(out)
        })
    }
}
