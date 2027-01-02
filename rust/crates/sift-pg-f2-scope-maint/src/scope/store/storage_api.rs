use super::pairs_probe::{sift_rs_f2b_fuse_par_cleanup, sift_rs_f2b_fuse_par_leader, sift_rs_f2b_fuse_par_worker};
use super::scan_storage::{
    CSiftScopeStorage, derived_readiness, sift_rs_f2b_relocate_tail, sift_rs_f2b_snapshot, storage_open,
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
pub(crate) fn sift_f2s_snapshot(rel: Option<&sift_abi::HostRel>, version: &mut u64) -> *mut c_void {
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
pub extern "C" fn sift_f2s_derived_readiness(
    base: Option<&sift_abi::HostRel>,
    summary: Option<&sift_abi::HostRel>,
    snap: Option<&sift_abi::HostSnap>,
) -> i32 {
    let (Some(base), Some(summary)) = (base, summary) else {
        return 0;
    };
    unsafe { crate::pg_result_val(Some(base), || derived_readiness(base, summary, snap)) }
}
pub extern "C" fn sift_scope_relocate_tail(
    index: Option<&sift_abi::HostRel>,
    previous: Option<&crate::f2::preagg::derived::abi::SiftDerivedLedger>,
    guard: Option<&mut sift_abi::HostBuildGuard>,
    skip_gen_from: u64,
) -> bool {
    let (Some(index), Some(previous), Some(guard)) = (index, previous, guard) else {
        return false;
    };
    let mut ret_val = false;
    unsafe {
        crate::pg_try_fn(index.as_ptr(), || {
            sift_rs_f2b_relocate_tail(index, previous, ptr::from_mut(guard), skip_gen_from, &mut ret_val)
        });
    }
    ret_val
}
pub extern "C" fn sift_scope_root_read(
    rel: Option<&sift_abi::HostRel>,
    part: Option<&sift_pg_col::host::types::CSiftPart>,
    sec: Option<&sift_abi::ffi::CSiftSecDirEntry>,
    out: Option<&mut *mut CScopeChunkExtent>,
    count: Option<&mut u32>,
) -> u32 {
    let (Some(part), Some(sec), Some(out), Some(count)) = (part, sec, out, count) else {
        return 0;
    };
    unsafe {
        let root = crate::pg_result_val(rel, || super::cow::packed_rt::read_root_hdr(rel, part, sec));
        let prefix = root.prefix();
        *count = root.hdr.nextents;
        *out = root.extents.into_raw().cast();
        prefix
    }
}
pub extern "C" fn sift_scope_extent_open(
    rel: Option<&sift_abi::HostRel>,
    ext: Option<&CScopeChunkExtent>,
) -> *mut sift_pg_col::host::types::CSiftPart {
    rel.zip(ext).map_or(ptr::null_mut(), |(rel, ext)| unsafe {
        crate::pg_result_val(Some(rel), || sift_rs_f2b_scope_extent_open(rel, ext)).as_ptr()
    })
}
pub extern "C" fn sift_f2_scope_move_chunk(
    rel: Option<&sift_abi::HostRel>,
    ord: i32,
    slot: u32,
    gen_id: u64,
    header: u32,
    cut: u32,
    to: Option<&sift_abi::ffi::CSiftExtent>,
    nto: i32,
    root_to: Option<&sift_abi::ffi::CSiftExtent>,
    nroot_to: i32,
) -> bool {
    let Some(rel) = rel else {
        return false;
    };
    let to_p = to.map_or(ptr::null(), ptr::from_ref);
    let root_to_p = root_to.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        crate::pg_result_val(Some(rel), || {
            super::cow::ext_rt::move_chunk(
                rel,
                ord,
                slot,
                gen_id,
                header,
                cut,
                sift_pg_base::guard::opt_slice(to_p, nto.max(0) as usize),
                sift_pg_base::guard::opt_slice(root_to_p, nroot_to.max(0) as usize),
            )
        })
    }
}
pub extern "C" fn sift_scope_part_blocks(
    rel: Option<&sift_abi::HostRel>,
    part: Option<&sift_pg_col::host::types::CSiftPart>,
    keep: Option<&sift_pg_col::host::types::CSiftPart>,
    owned_only: bool,
    n: Option<&mut i32>,
) -> *mut sift_abi::ffi::CSiftExtent {
    let (Some(rel), Some(part), Some(n)) = (rel, part, n) else {
        return ptr::null_mut();
    };
    unsafe {
        crate::pg_result_val(Some(rel), || {
            let blocks = sift_rs_f2b_scope_part_blocks(rel, part, keep, owned_only)?;
            let out = super::common::host_palloc(size_of_val(&blocks[..]).max(1), false)?.cast();
            sift_pg_base::guard::write_slice(out, &blocks);
            *n = blocks.len() as i32;
            Ok(out)
        })
    }
}
