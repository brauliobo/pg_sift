//! Direct C-ABI entrypoints for F2 scope chunk tree, COW, pack/open,
//! spool, lz4/handoff, MVCC hot caches, tid_granules, and probe_cache.

use core::ffi::{c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{HostBufFile, HostRel, HostSnap};

use sift_pg_base::pg::frame::pg_rs_call;

use crate::scope::store::chunk::cow::CScopeCowDir;
use crate::scope::store::chunk::cow::sift_rs_f2b_cow_open;
use crate::scope::store::chunk::cow_plan::sift_rs_f2b_cow_dead_bytes;
use crate::scope::store::chunk::cow_plan::sift_rs_f2b_cow_link;
use crate::scope::store::chunk::cow_plan::sift_rs_f2b_cow_needs_repack;
use crate::scope::store::chunk::cow_plan::sift_rs_f2b_cow_repack;
use crate::scope::store::chunk::tree_opt::sift_rs_f2b_ctree_read;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::hot_cache::CSiftDvDeltaKey;
use crate::scope::store::hot_cache::CSiftLiveCubeKey;
use crate::scope::store::hot_cache::CSiftSlabCacheKey;
use crate::scope::store::hot_cache_mvcc::sift_rs_f2b_dv_delta_put;
use crate::scope::store::hot_cache_mvcc::sift_rs_f2b_live_cube_get;
use crate::scope::store::hot_cache_mvcc::sift_rs_f2b_live_cube_put;
use crate::scope::store::hot_cache_mvcc::sift_rs_f2b_slab_cache_put;
use crate::scope::store::over::probe_cache::sift_rs_f2b_probe_cache_get;
use crate::scope::store::pack_open::CSiftManifestScopeRef;
use crate::scope::store::pack_open::sift_rs_f2b_scope_open_part;
use crate::scope::store::pack_open::sift_rs_f2b_scope_open_ref;
use crate::scope::store::spill_handoff::CSiftHandoffLen;
use crate::scope::store::spill_handoff::CSiftHandoffReader;
use crate::scope::store::spill_handoff::CSiftHandoffWriter;
use crate::scope::store::spill_handoff::sift_rs_f2b_handoff_finish;
use crate::scope::store::spill_handoff::sift_rs_f2b_handoff_read;
use crate::scope::store::spill_handoff::sift_rs_f2b_handoff_reader_close;
use crate::scope::store::spill_handoff::sift_rs_f2b_handoff_reader_open;
use crate::scope::store::spill_handoff::sift_rs_f2b_handoff_write;
use crate::scope::store::spill_handoff::sift_rs_f2b_lz4r_close;
use crate::scope::store::spill_handoff::sift_rs_f2b_lz4r_open;
use crate::scope::store::spill_handoff::sift_rs_f2b_lz4r_read;
use crate::scope::store::spill_handoff::sift_rs_f2b_lz4w_finish;
use crate::scope::store::spill_handoff::sift_rs_f2b_lz4w_init;
use crate::scope::store::spill_handoff::sift_rs_f2b_lz4w_write;
use crate::scope::store::spool::ScopeSpool;
use crate::scope::store::spool::sift_rs_f2b_spool_new;
use crate::scope::store::spool::sift_rs_f2b_spool_put;
use crate::scope::store::spool::sift_rs_f2b_spool_seek;
use crate::scope::store::spool::sift_rs_f2b_spool_sort;

/* ---- chunk_part_pack / chunk_cow / pack_open / chunk_tree ---- */

/// Opens a COW directory (`sift_scope_cow_open`).
///
/// # Safety
/// `rel`, `root`, and `data` must be valid.
pub(crate) unsafe extern "C" fn sift_scope_cow_open(
    rel: *mut HostRel,
    root: *const sift_pg_col::host::types::CSiftPart,
    data: *const c_void,
) -> *const CScopeCowDir {
    let mut d = ptr::null();
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| sift_rs_f2b_cow_open(rel, root, data, &mut d, eb)) };
    d
}

/// Checks whether a COW root needs repacking (`sift_scope_cow_needs_repack`).
///
/// # Safety
/// `rel` and `root` must be valid.
pub(crate) unsafe extern "C" fn sift_scope_cow_needs_repack(
    rel: *mut HostRel,
    root: *const c_void,
) -> bool {
    let mut need = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_f2b_cow_needs_repack(rel, root, &mut need)
        })
    };
    need
}

/// Computes dead and total COW bytes (`sift_scope_cow_dead_bytes`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cow_dead_bytes(
    rel: *mut HostRel,
    root: *const c_void,
    dead_bytes: *mut u64,
    total_bytes: *mut u64,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_cow_dead_bytes(rel, root, dead_bytes, total_bytes)
        });
    }
}

/// Repacks a fragmented COW root (`sift_scope_cow_repack`).
///
/// # Safety
/// `rel`, `build`, and `root` must be valid.
pub(crate) unsafe fn sift_scope_cow_repack(
    rel: *mut HostRel,
    build: *mut sift_abi::HostBuildGuard,
    root: *mut c_void,
    publication_cost: u64,
    started: u64,
) -> bool {
    let mut done = true;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_cow_repack(rel, build, root, publication_cost, started, &mut done)
        });
    }
    done
}

/// Links COW child parts into a derived build (`sift_scope_cow_link`).
///
/// # Safety
/// `rel`, `root`, and `build` must be valid; `staging` may be null.
pub(crate) unsafe fn sift_scope_cow_link(
    rel: *mut HostRel,
    root: *const c_void,
    staging: *const c_void,
    build: *mut c_void,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_cow_link(rel, root, staging, build, eb)
        })
    };
}

/// Opens a scope summary part (`sift_f2_scope_open_part`).
///
/// # Safety
/// `rel`, `part`, and `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_open_part(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    m: *mut c_void,
    flags: u32,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_f2b_scope_open_part(rel, part, m, flags, &mut ok)
        });
    }
    ok
}

/// Opens a scope summary by manifest ref (`sift_f2_scope_open_ref`).
///
/// # Safety
/// `rel`, `sref`, and `m` must be valid.
pub(crate) unsafe fn sift_f2_scope_open_ref(
    rel: *mut HostRel,
    sref: *const CSiftManifestScopeRef,
    m: *mut c_void,
    flags: u32,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_scope_open_ref(rel, sref, m, flags, eb)
        })
    };
}

/// Reads raw bytes from a chunk tree (`sift_ctree_read`).
///
/// # Safety
/// `arg` (`ScopeChunkReader *`) and `out` (`len` bytes) must be valid.
pub(crate) unsafe extern "C" fn sift_ctree_read(
    arg: *mut c_void,
    off: u64,
    len: u64,
    out: *mut c_void,
) {
    let r = arg.cast::<CScopeChunkReader>();
    // SAFETY: reads `r->rel` and invokes Rust implementation under `pg_rs_call`.
    unsafe {
        let rel = (*r).rel;
        sift_pg_base::pg::frame::pg_result(rel, || sift_rs_f2b_ctree_read(r, off, len, out));
    }
}

/* ---- spool / lz4file / handoff ---- */

/// Creates a pair spool (`sift_scope_spool_new`).
///
/// # Safety
/// `mem` must be valid.
pub(crate) unsafe fn sift_scope_spool_new(mem: *mut c_void, kind: i32) -> *mut ScopeSpool {
    let mut s = ptr::null_mut();
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { crate::pg_result(ptr::null_mut(), || sift_rs_f2b_spool_new(mem, kind, &mut s)) };
    s
}

/// Appends one pair to a spool (`sift_scope_spool_put`).
///
/// # Safety
/// `s` must be valid.
pub(crate) unsafe extern "C" fn sift_scope_spool_put(s: *mut ScopeSpool, a: i64, b: i64) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { crate::pg_result(ptr::null_mut(), || sift_rs_f2b_spool_put(s, a, b)) };
}

/// Sorts a pair spool (`sift_scope_spool_sort`).
///
/// # Safety
/// `s` must be valid.
pub(crate) unsafe fn sift_scope_spool_sort(s: *mut ScopeSpool) -> *mut ScopeSpool {
    let mut k = ptr::null_mut();
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { crate::pg_result(ptr::null_mut(), || sift_rs_f2b_spool_sort(s, &mut k)) };
    k
}

/// Seeks a sorted pair spool (`sift_scope_spool_seek`).
///
/// # Safety
/// `s` must be valid.
pub(crate) unsafe fn sift_scope_spool_seek(s: *mut ScopeSpool, row: u64) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { crate::pg_result(ptr::null_mut(), || sift_rs_f2b_spool_seek(s, row)) };
}

/// Reads the next pair from a spool (`sift_scope_spool_next`).
///
/// # Safety
/// `s`, `a`, and `b` must be valid.
pub(crate) unsafe extern "C" fn sift_scope_spool_next(
    s: *mut ScopeSpool,
    a: *mut i64,
    b: *mut i64,
) -> bool {
    let mut has = false;
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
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

/// Initializes an LZ4 stream writer (`sift_lz4w_init`).
///
/// # Safety
/// `w`, `f`, and `mcxt` must be valid.
pub(crate) unsafe fn sift_lz4w_init(
    w: *mut c_void,
    f: *mut HostBufFile,
    mcxt: *mut sift_abi::HostMemCtx,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { crate::pg_result(ptr::null_mut(), || sift_rs_f2b_lz4w_init(w, f, mcxt)) };
}

/// Writes bytes to an LZ4 stream writer (`sift_lz4w_write`).
///
/// # Safety
/// `arg` and `bytes` (`len` bytes) must be valid.
pub(crate) unsafe extern "C" fn sift_lz4w_write(arg: *mut c_void, bytes: *const c_void, len: u64) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4w_write(arg, bytes, len, eb)
        })
    };
}

/// Finishes an LZ4 stream writer (`sift_lz4w_finish`).
///
/// # Safety
/// `w` must be valid.
pub(crate) unsafe fn sift_lz4w_finish(w: *mut c_void) -> u64 {
    let mut total = 0u64;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4w_finish(w, &mut total, eb)
        })
    };
    total
}

/// Opens an LZ4 stream reader (`sift_lz4r_open`).
///
/// # Safety
/// `r` and `f` must be valid.
pub(crate) unsafe fn sift_lz4r_open(r: *mut c_void, f: *mut HostBufFile, disk_len: u64) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4r_open(r, f, disk_len, eb)
        })
    };
}

/// Reads from an LZ4 stream reader (`sift_lz4r_read`).
///
/// # Safety
/// `arg` and `dst` (`len` bytes) must be valid.
pub(crate) unsafe extern "C" fn sift_lz4r_read(
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4r_read(arg, off, len, dst, eb)
        })
    };
}

/// Closes an LZ4 stream reader (`sift_lz4r_close`).
///
/// # Safety
/// `r` must be valid.
pub(crate) unsafe fn sift_lz4r_close(r: *mut c_void) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { crate::pg_status(ptr::null_mut(), |eb| sift_rs_f2b_lz4r_close(r, eb)) };
}

/// Writes to a handoff writer (`sift_handoff_write`).
///
/// # Safety
/// `arg` and `bytes` (`len` bytes) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_handoff_write(arg: *mut c_void, bytes: *const c_void, len: u64) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_handoff_write(arg.cast::<CSiftHandoffWriter>(), bytes.cast(), len)
        });
    }
}

/// Finishes a handoff writer (`sift_handoff_finish`).
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_handoff_finish(w: *mut CSiftHandoffWriter) -> CSiftHandoffLen {
    let mut out = MaybeUninit::<CSiftHandoffLen>::zeroed();
    // SAFETY: initializes `out` via `sift_rs_f2b_handoff_finish`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_handoff_finish(w, out.as_mut_ptr())
        });
        out.assume_init()
    }
}

/// Opens a handoff reader (`sift_handoff_reader_open`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_handoff_reader_open(
    r: *mut CSiftHandoffReader,
    shm: *mut c_char,
    len: CSiftHandoffLen,
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_handoff_reader_open(r, shm.cast(), len, fs, name)
        });
    }
}

/// Reads from a handoff reader (`sift_handoff_read`).
///
/// # Safety
/// `arg` and `dst` (`len` bytes) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_handoff_read(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_handoff_read(arg.cast::<CSiftHandoffReader>(), off, len, dst)
        });
    }
}

/// Closes a handoff reader (`sift_handoff_reader_close`).
///
/// # Safety
/// `r` must be valid.
pub(crate) unsafe fn sift_handoff_reader_close(r: *mut CSiftHandoffReader) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { crate::pg_result(ptr::null_mut(), || sift_rs_f2b_handoff_reader_close(r)) };
}

/* ---- MVCC hot caches / tid_granules / probe_cache ---- */

/// Inserts a DV delta entry into the MVCC cache (`sift_scope_dv_delta_put`).
///
/// # Safety
/// `key`, `snap`, and `val` must be valid.
pub(crate) unsafe fn sift_scope_dv_delta_put(
    key: &CSiftDvDeltaKey,
    snap: *const HostSnap,
    settled: bool,
    settled_after: u64,
    val: *const c_void,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_dv_delta_put(key, snap, settled, settled_after, val, eb)
        });
    }
}

/// Inserts a slab cache entry (`sift_scope_slab_cache_put`).
///
/// # Safety
/// `key`, `snap`, and `val` must be valid.
pub(crate) unsafe fn sift_scope_slab_cache_put(
    key: *const CSiftSlabCacheKey,
    snap: *const HostSnap,
    settled: bool,
    settled_after: u64,
    val: *const c_void,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_slab_cache_put(key, snap, settled, settled_after, val, eb)
        });
    }
}

/// Looks up a live cube in the MVCC cache (`sift_scope_live_cube_get`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_scope_live_cube_get(
    key: *const CSiftLiveCubeKey,
    snap: *const HostSnap,
    snap_xmin: u64,
    out: *mut c_void,
    is_empty: &mut bool,
) -> bool {
    let mut found = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_live_cube_get(key, snap, snap_xmin, out, is_empty, &mut found)
        });
    }
    found
}

/// Stores a live cube in the MVCC cache (`sift_scope_live_cube_put`).
///
/// # Safety
/// `key` and `snap` must be valid; `cube` may be null.
pub(crate) unsafe fn sift_scope_live_cube_put(
    key: *const CSiftLiveCubeKey,
    snap: *const HostSnap,
    settled: bool,
    settled_after: u64,
    cube: *const c_void,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_live_cube_put(key, snap, settled, settled_after, cube, eb)
        });
    }
}

/// Looks up cached pair-probe results (`sift_f2s_probe_cache_get`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_f2s_probe_cache_get(
    rel: *mut HostRel,
    ix: *mut c_void,
    a_att: i16,
    b_att: i16,
    key: i64,
    snap: *const HostSnap,
    vals: *mut *const i64,
    n: *mut u32,
    pin: *mut *mut c_void,
) -> bool {
    let mut hit = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_probe_cache_get(rel, ix, a_att, b_att, key, snap, vals, n, pin, &mut hit)
        });
    }
    hit
}
