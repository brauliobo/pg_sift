use crate::scope::store::chunk::cow::{CScopeCowDir, sift_rs_f2b_cow_open};
use crate::scope::store::chunk::cow_plan::{
    sift_rs_f2b_cow_dead_bytes, sift_rs_f2b_cow_link, sift_rs_f2b_cow_needs_repack,
    sift_rs_f2b_cow_repack,
};
use crate::scope::store::chunk::tree_opt::sift_rs_f2b_ctree_read;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::hot_cache::{CSiftDvDeltaKey, CSiftLiveCubeKey, CSiftSlabCacheKey};
use crate::scope::store::hot_cache_mvcc::{
    sift_rs_f2b_dv_delta_put, sift_rs_f2b_live_cube_get, sift_rs_f2b_live_cube_put,
    sift_rs_f2b_slab_cache_put,
};
use crate::scope::store::over::probe_cache::{
    SiftRsF2bProbeCacheGetArgs, sift_rs_f2b_probe_cache_get,
};
use crate::scope::store::pack_open::{
    CSiftManifestScopeRef, sift_rs_f2b_scope_open_part, sift_rs_f2b_scope_open_ref,
};
use crate::scope::store::spill_handoff::{
    CSiftHandoffLen, CSiftHandoffReader, CSiftHandoffWriter, sift_rs_f2b_handoff_finish,
    sift_rs_f2b_handoff_read, sift_rs_f2b_handoff_reader_close, sift_rs_f2b_handoff_reader_open,
    sift_rs_f2b_handoff_write, sift_rs_f2b_lz4r_close, sift_rs_f2b_lz4r_open,
    sift_rs_f2b_lz4r_read, sift_rs_f2b_lz4w_finish, sift_rs_f2b_lz4w_init, sift_rs_f2b_lz4w_write,
};
use crate::scope::store::spool::{
    ScopeSpool, sift_rs_f2b_spool_new, sift_rs_f2b_spool_put, sift_rs_f2b_spool_seek,
    sift_rs_f2b_spool_sort,
};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::handles::SiftScopeMeta;
use sift_abi::{HostBufFile, HostRel, HostSnap};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
/* ---- chunk_part_pack / chunk_cow / pack_open / chunk_tree ---- */
pub(crate) unsafe fn sift_scope_cow_open(
    rel: *mut HostRel,
    root: *const sift_pg_col::host::types::CSiftPart,
    data: *const u8,
) -> *const CScopeCowDir {
    let mut d = ptr::null();
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_cow_open(rel, root, data.cast(), &mut d, eb)
        })
    };
    d
}
pub(crate) unsafe fn sift_scope_cow_needs_repack(
    rel: *mut HostRel,
    root: *const sift_abi::HostPlannerInfo,
) -> bool {
    let mut need = false;
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_f2b_cow_needs_repack(rel, root.cast(), &mut need)
        })
    };
    need
}
pub unsafe extern "C" fn sift_scope_cow_dead_bytes(
    rel: *mut HostRel,
    root: *const sift_pg_base::abi::CSiftPartDesc,
    dead_bytes: *mut u64,
    total_bytes: *mut u64,
) {
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_cow_dead_bytes(rel, root.cast(), dead_bytes, total_bytes)
        });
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
        crate::pg_result(rel, || {
            sift_rs_f2b_cow_repack(rel, build, root, publication_cost, started, &mut done)
        });
    }
    done
}
pub(crate) unsafe fn sift_scope_cow_link(
    rel: *mut HostRel,
    root: *const sift_abi::HostPlannerInfo,
    staging: *const c_void,
    build: *mut c_void,
) {
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_cow_link(rel, root, staging, build, eb)
        })
    };
}
pub unsafe extern "C" fn sift_f2_scope_open_part(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    m: *mut SiftScopeMeta,
    flags: u32,
) -> bool {
    let mut ok = false;
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_f2b_scope_open_part(rel, part, m.cast(), flags, &mut ok)
        });
    }
    ok
}
pub(crate) unsafe fn sift_f2_scope_open_ref(
    rel: *mut HostRel,
    sref: *const CSiftManifestScopeRef,
    m: *mut c_void,
    flags: u32,
) {
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_scope_open_ref(rel, sref, m, flags, eb)
        })
    };
}
pub(crate) unsafe extern "C" fn sift_ctree_read(
    arg: *mut c_void,
    off: u64,
    len: u64,
    out: *mut c_void,
) {
    let r = arg.cast::<CScopeChunkReader>();
    unsafe {
        let rel = (*r).rel;
        sift_pg_base::pg::frame::pg_result(rel, || sift_rs_f2b_ctree_read(r, off, len, out));
    }
}
/* ---- spool / lz4file / handoff ---- */
pub(crate) unsafe fn sift_scope_spool_new(mem: *mut u8, kind: i32) -> *mut ScopeSpool {
    let mut s = ptr::null_mut();
    unsafe { pg_global::result(|| sift_rs_f2b_spool_new(mem, kind, &mut s)) };
    s
}
pub(crate) unsafe fn sift_scope_spool_put(s: *mut ScopeSpool, a: i64, b: i64) {
    unsafe { pg_global::result(|| sift_rs_f2b_spool_put(s, a, b)) };
}
pub(crate) unsafe fn sift_scope_spool_sort(s: *mut ScopeSpool) -> *mut ScopeSpool {
    let mut k = ptr::null_mut();
    unsafe { pg_global::result(|| sift_rs_f2b_spool_sort(s, &mut k)) };
    k
}
pub(crate) unsafe fn sift_scope_spool_seek(s: &mut ScopeSpool, row: u64) {
    unsafe { pg_global::result(|| sift_rs_f2b_spool_seek(&mut *s, row)) };
}
pub(crate) unsafe fn sift_scope_spool_next(s: &mut ScopeSpool, a: &mut i64, b: &mut i64) -> bool {
    let mut has = false;
    unsafe {
        pg_global::result(|| {
            if let Some((member, key)) = (*s).next_pair()? {
                *a = member;
                *b = key;
                has = true;
            }
            Ok(())
        });
    }
    has
}
pub(crate) unsafe fn sift_lz4w_init(
    w: *mut c_void,
    f: *mut HostBufFile,
    mcxt: *mut sift_abi::HostMemCtx,
) {
    unsafe { pg_global::result(|| sift_rs_f2b_lz4w_init(w, f, mcxt)) };
}
pub(crate) unsafe extern "C" fn sift_lz4w_write(arg: *mut c_void, bytes: *const u8, len: u64) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4w_write(arg, bytes.cast(), len, eb)
        })
    };
}
pub(crate) unsafe fn sift_lz4w_finish(w: *mut c_void) -> u64 {
    let mut total = 0u64;
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4w_finish(w, &mut total, eb)
        })
    };
    total
}
pub(crate) unsafe fn sift_lz4r_open(r: *mut c_void, f: *mut HostBufFile, disk_len: u64) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4r_open(r, f, disk_len, eb)
        })
    };
}
pub(crate) unsafe extern "C" fn sift_lz4r_read(arg: *mut c_void, off: u64, len: u64, dst: *mut u8) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4r_read(arg, off, len, dst.cast(), eb)
        })
    };
}
pub(crate) unsafe fn sift_lz4r_close(r: *mut c_void) {
    unsafe { crate::pg_status(ptr::null_mut(), |eb| sift_rs_f2b_lz4r_close(r, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_handoff_write(arg: *mut c_void, bytes: *const u8, len: u64) {
    unsafe {
        pg_global::result(|| {
            sift_rs_f2b_handoff_write(arg.cast::<CSiftHandoffWriter>(), bytes.cast(), len)
        });
    }
}
pub unsafe extern "C" fn sift_handoff_finish(w: *mut CSiftHandoffWriter) -> CSiftHandoffLen {
    let mut out = CSiftHandoffLen::default();
    unsafe {
        pg_global::result(|| sift_rs_f2b_handoff_finish(&mut *w, &raw mut out));
        out
    }
}
pub unsafe extern "C" fn sift_handoff_reader_open(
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_handoff_read(arg: *mut c_void, off: u64, len: u64, dst: *mut u8) {
    unsafe {
        pg_global::result(|| {
            sift_rs_f2b_handoff_read(arg.cast::<CSiftHandoffReader>(), off, len, dst)
        });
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
        pg_global::call(|eb| sift_rs_f2b_dv_delta_put(key, snap, settled, settled_after, val, eb));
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
        pg_global::call(|eb| {
            sift_rs_f2b_slab_cache_put(key, snap, settled, settled_after, val, eb)
        });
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
        pg_global::result(|| {
            sift_rs_f2b_live_cube_get(key, snap, snap_xmin, out, is_empty, &mut found)
        });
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
        pg_global::call(|eb| {
            sift_rs_f2b_live_cube_put(key, snap, settled, settled_after, cube, eb)
        });
    }
}
pub(crate) struct SiftF2sProbeCacheGetArgs<'a0, 'a1> {
    pub(crate) rel: *mut HostRel,
    pub(crate) ix: *mut sift_abi::HostRel,
    pub(crate) a_att: i16,
    pub(crate) b_att: i16,
    pub(crate) key: i64,
    pub(crate) snap: *const HostSnap,
    pub(crate) vals: &'a0 mut *const i64,
    pub(crate) n: &'a1 mut u32,
    pub(crate) pin: *mut *mut c_void,
}
pub(crate) unsafe fn sift_f2s_probe_cache_get(
    SiftF2sProbeCacheGetArgs {
        rel,
        ix,
        a_att,
        b_att,
        key,
        snap,
        vals,
        n,
        pin,
    }: SiftF2sProbeCacheGetArgs<'_, '_>,
) -> bool {
    let mut hit = false;
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_probe_cache_get(SiftRsF2bProbeCacheGetArgs {
                rel,
                ix: ix.cast(),
                a_att,
                b_att,
                key,
                snap,
                vals_out: vals,
                n_out: n,
                pin_out: pin,
                hit_out: &mut hit,
            })
        });
    }
    hit
}
