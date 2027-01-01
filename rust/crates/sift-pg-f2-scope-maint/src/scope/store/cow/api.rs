use crate::cube::abi::SectionRead;
use crate::preagg::derived::abi::SiftDerivedBuild;
use crate::scope::store::chunk::cow::{CScopeCowDir, sift_rs_f2b_cow_open};
use crate::scope::store::chunk::cow_plan::{
    sift_rs_f2b_cow_dead_bytes, sift_rs_f2b_cow_link, sift_rs_f2b_cow_needs_repack, sift_rs_f2b_cow_repack,
};
use crate::scope::store::chunk::tree_opt::sift_rs_f2b_ctree_read;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::hot_cache::{CSiftDvDeltaKey, CSiftLiveCubeKey, CSiftSlabCacheKey};
use crate::scope::store::hot_cache_mvcc::{
    sift_rs_f2b_dv_delta_put, sift_rs_f2b_live_cube_get, sift_rs_f2b_live_cube_put, sift_rs_f2b_slab_cache_put,
};
use crate::scope::store::pack_open::{CSiftManifestScopeRef, sift_rs_f2b_scope_open_part, sift_rs_f2b_scope_open_ref};
use crate::scope::store::spill_handoff::{
    CSiftHandoffLen, CSiftHandoffReader, CSiftHandoffWriter, sift_rs_f2b_handoff_finish,
    sift_rs_f2b_handoff_reader_close, sift_rs_f2b_handoff_reader_open,
};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::handles::SiftScopeMeta;
use sift_abi::{HostRel, HostSnap};
use sift_pg_base::pg::frame::global as pg_global;
/* ---- chunk_part_pack / chunk_cow / pack_open / chunk_tree ---- */
pub(crate) unsafe fn sift_scope_cow_open(
    rel: *mut HostRel,
    root: *const sift_pg_col::host::types::CSiftPart,
    data: *const u8,
) -> *const CScopeCowDir {
    let mut d = ptr::null();
    unsafe { crate::pg_result(rel, || sift_rs_f2b_cow_open(rel, root, data.cast(), &mut d)) };
    d
}
pub(crate) unsafe fn sift_scope_cow_needs_repack(rel: *mut HostRel, root: *const sift_abi::HostPlannerInfo) -> bool {
    let mut need = false;
    unsafe { sift_pg_base::pg::frame::pg_result(rel, || sift_rs_f2b_cow_needs_repack(rel, root.cast(), &mut need)) };
    need
}
pub unsafe extern "C" fn sift_scope_cow_dead_bytes(
    rel: *mut HostRel,
    root: *const sift_pg_base::abi::CSiftPartDesc,
    dead_bytes: *mut u64,
    total_bytes: *mut u64,
) {
    unsafe {
        crate::pg_result(rel, || sift_rs_f2b_cow_dead_bytes(rel, root.cast(), dead_bytes, total_bytes));
    }
}
pub(crate) unsafe fn sift_scope_cow_repack(
    rel: *mut HostRel,
    build: *mut sift_abi::HostBuildGuard,
    root: *mut sift_abi::HostPlannerInfo,
    publication_cost: u64,
    started: u64,
) -> bool {
    let mut done = true;
    unsafe {
        crate::pg_result(rel, || sift_rs_f2b_cow_repack(rel, build, root, publication_cost, started, &mut done));
    }
    done
}
pub(crate) unsafe fn sift_scope_cow_link(
    rel: *mut HostRel,
    root: *const sift_abi::HostPlannerInfo,
    staging: *const c_void,
    build: *mut SiftDerivedBuild<'_>,
) {
    unsafe { crate::pg_try_fn(rel, || sift_rs_f2b_cow_link(rel, root, staging, build)) };
}
pub unsafe extern "C" fn sift_f2_scope_open_part(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    m: *mut SiftScopeMeta,
    flags: u32,
) -> bool {
    let mut ok = false;
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || sift_rs_f2b_scope_open_part(rel, part, m.cast(), flags, &mut ok));
    }
    ok
}
pub(crate) unsafe fn sift_f2_scope_open_ref(
    rel: *mut HostRel,
    sref: *const CSiftManifestScopeRef,
    m: *mut c_void,
    flags: u32,
) {
    unsafe { crate::pg_try_fn(rel, || sift_rs_f2b_scope_open_ref(rel, sref, m, flags)) };
}
impl SectionRead for CScopeChunkReader {
    fn read_at(&mut self, off: u64, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
        let (rel, r) = (self.rel, ptr::from_mut(self));
        unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                crate::pg_result(rel, || sift_rs_f2b_ctree_read(r, off, dst.len() as u64, dst.as_mut_ptr().cast()))
            })
        }
    }
}
pub unsafe fn sift_handoff_finish(w: *mut CSiftHandoffWriter) -> CSiftHandoffLen {
    let mut out = CSiftHandoffLen::default();
    unsafe {
        pg_global::result(|| sift_rs_f2b_handoff_finish(&mut *w, &raw mut out));
        out
    }
}
pub unsafe fn sift_handoff_reader_open(
    r: *mut CSiftHandoffReader,
    shm: *mut c_char,
    len: CSiftHandoffLen,
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
) {
    unsafe {
        pg_global::result(|| sift_rs_f2b_handoff_reader_open(r, shm.cast(), len, fs, name));
    }
}
pub(crate) unsafe fn sift_handoff_reader_close(r: *mut CSiftHandoffReader) {
    unsafe { pg_global::result(|| sift_rs_f2b_handoff_reader_close(r)) };
}
/* ---- MVCC hot caches / tid_granules / probe_cache ---- */
pub(crate) unsafe fn sift_scope_dv_delta_put(
    key: &CSiftDvDeltaKey,
    snap: *const HostSnap,
    settled: bool,
    settled_after: u64,
    val: *const u8,
) {
    unsafe {
        crate::pg_try_fn(core::ptr::null_mut(), || sift_rs_f2b_dv_delta_put(key, snap, settled, settled_after, val));
    }
}
pub(crate) unsafe fn sift_scope_slab_cache_put(
    key: &CSiftSlabCacheKey,
    snap: *const HostSnap,
    settled: bool,
    settled_after: u64,
    val: *const u8,
) {
    unsafe {
        crate::pg_try_fn(core::ptr::null_mut(), || sift_rs_f2b_slab_cache_put(key, snap, settled, settled_after, val));
    }
}
pub(crate) unsafe fn sift_scope_live_cube_get(
    key: *const CSiftLiveCubeKey,
    snap: *const HostSnap,
    snap_xmin: u64,
    out: *mut c_void,
    is_empty: &mut bool,
) -> bool {
    let mut found = false;
    unsafe {
        pg_global::result(|| sift_rs_f2b_live_cube_get(key, snap, snap_xmin, out, is_empty, &mut found));
    }
    found
}
pub(crate) unsafe fn sift_scope_live_cube_put(
    key: &CSiftLiveCubeKey,
    snap: *const HostSnap,
    settled: bool,
    settled_after: u64,
    cube: *const c_void,
) {
    unsafe {
        crate::pg_try_fn(core::ptr::null_mut(), || sift_rs_f2b_live_cube_put(key, snap, settled, settled_after, cube));
    }
}
