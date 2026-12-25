//! Direct C-ABI entrypoints for F2 scope chunk tree, COW, pack/open,
//! spool, lz4/handoff, MVCC hot caches, tid_granules, and probe_cache.

use core::ffi::{c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::HostBufFile;
use sift_f2_scope_store::chunk_wire::SIFT_SCOPE_CHUNK_MAX_RAW;

use crate::r3_f2_pc_ffi::pg_rs_call;

use super::CSiftScopeSection;
use super::chunk_cow::{
    CScopeCowDir, CScopeCowSpan, sift_rs_f2b_cow_copy_spans, sift_rs_f2b_cow_encode,
    sift_rs_f2b_cow_open, sift_rs_f2b_cow_read,
};
use super::chunk_cow_plan::{
    sift_rs_f2b_cow_dead_bytes, sift_rs_f2b_cow_link, sift_rs_f2b_cow_needs_repack,
    sift_rs_f2b_cow_plan, sift_rs_f2b_cow_repack, sift_rs_f2b_cow_write,
};
use super::chunk_pack_main::sift_rs_f2b_ctree_pack_impl;
use super::chunk_part_pack::sift_rs_f2b_lz4_pack;
use super::chunk_tree_opt::{sift_rs_f2b_ctree_read, sift_rs_f2b_ctree_read_em_dir};
use super::chunk_tree_types::CScopeChunkReader;
use super::hot_cache_ffi::{CSiftDvDeltaKey, CSiftLiveCubeKey, CSiftSlabCacheKey};
use super::hot_cache_mvcc::{
    sift_rs_f2b_dv_delta_put, sift_rs_f2b_live_cube_get, sift_rs_f2b_live_cube_put,
    sift_rs_f2b_slab_cache_put,
};
use super::over_probe_cache::sift_rs_f2b_probe_cache_get;
use super::pack_open::{
    CSiftManifestScopeRef, sift_rs_f2b_ctree_open, sift_rs_f2b_scope_file_read,
    sift_rs_f2b_scope_file_seek, sift_rs_f2b_scope_open_part, sift_rs_f2b_scope_open_ref,
    sift_rs_f2b_scope_pack,
};
use super::scope_caches::sift_rs_f2b_tid_granules;
use super::spill_handoff::{
    CSiftHandoffLen, CSiftHandoffReader, CSiftHandoffWriter, sift_rs_f2b_handoff_finish,
    sift_rs_f2b_handoff_read, sift_rs_f2b_handoff_reader_close, sift_rs_f2b_handoff_reader_open,
    sift_rs_f2b_handoff_write, sift_rs_f2b_lz4r_close, sift_rs_f2b_lz4r_open,
    sift_rs_f2b_lz4r_read, sift_rs_f2b_lz4w_finish, sift_rs_f2b_lz4w_init, sift_rs_f2b_lz4w_write,
};
use super::spool::{
    ScopeSpool, sift_rs_f2b_spool_new, sift_rs_f2b_spool_next, sift_rs_f2b_spool_put,
    sift_rs_f2b_spool_seek, sift_rs_f2b_spool_sort,
};

/// Prefix of `SiftF2ScopeParts` for reading `rel`.
#[repr(C)]
struct ScopePartsRelPrefix {
    _predicate: *mut c_void,
    rel: *mut c_void,
}

/* ---- chunk_part_pack / chunk_cow / pack_open / chunk_tree ---- */

/// LZ4-packs a buffer into a PG `StringInfo` (`sift_scope_lz4_pack`).
///
/// # Safety
/// `raw` (`len` bytes) and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_lz4_pack(raw: *const u8, len: u64, out: *mut c_void) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4_pack(raw, len, out, eb)
        })
    };
}

/// Encodes a COW directory (`sift_scope_cow_encode`).
///
/// # Safety
/// `dir` and `len` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cow_encode(
    dir: *const CScopeCowDir,
    len: *mut u64,
) -> *mut c_void {
    let mut p: *mut c_void = ptr::null_mut();
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_cow_encode(dir, len, &mut p, eb)
        })
    };
    p
}

/// Opens a COW directory (`sift_scope_cow_open`).
///
/// # Safety
/// `rel`, `root`, and `data` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cow_open(
    rel: *mut c_void,
    root: *const c_void,
    data: *const c_void,
) -> *const CScopeCowDir {
    let mut d: *const CScopeCowDir = ptr::null();
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| sift_rs_f2b_cow_open(rel, root, data, &mut d, eb)) };
    d
}

/// Copies COW spans (`sift_scope_cow_copy_spans`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cow_copy_spans(
    prior: *const CScopeCowDir,
    old_off: u64,
    len: u64,
    tag: u16,
    new_off: u64,
    spans: *mut *mut CScopeCowSpan,
    span_borrowed: *mut *mut u64,
    nspans: *mut u32,
    cap: *mut u32,
    borrowed_total: *mut u64,
    mcxt: *mut c_void,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_cow_copy_spans(
                prior,
                old_off,
                len,
                tag,
                new_off,
                spans,
                span_borrowed,
                nspans,
                cap,
                borrowed_total,
                mcxt,
                &mut ok,
                eb,
            )
        });
    }
    ok
}

/// Reads from a COW chunk reader (`sift_scope_cow_read`).
///
/// # Safety
/// `r` and `dst` (`len` bytes) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cow_read(
    r: *mut CScopeChunkReader,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    // SAFETY: reads `r->rel` and invokes Rust implementation under `pg_rs_call`.
    unsafe {
        let rel = (*r).rel;
        pg_rs_call(rel, |eb| sift_rs_f2b_cow_read(r.cast(), off, len, dst, eb));
    }
}

/// Plans a COW directory (`sift_scope_cow_plan`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cow_plan(
    rel: *mut c_void,
    packed: *const c_void,
    old: *mut c_void,
    spans: *const CScopeCowSpan,
    nspans: i32,
    local: *mut c_void,
    cost: *mut u64,
) -> *mut CScopeCowDir {
    let mut d: *mut CScopeCowDir = ptr::null_mut();
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_cow_plan(rel, packed, old, spans, nspans, local, cost, &mut d, eb)
        });
    }
    d
}

/// Writes COW chunk batches (`sift_scope_cow_write`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cow_write(
    rel: *mut c_void,
    build: *mut c_void,
    packed: *const c_void,
    dir: *mut CScopeCowDir,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| sift_rs_f2b_cow_write(rel, build, packed, dir, eb)) };
}

/// Checks whether a COW root needs repacking (`sift_scope_cow_needs_repack`).
///
/// # Safety
/// `rel` and `root` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cow_needs_repack(
    rel: *mut c_void,
    root: *const c_void,
) -> bool {
    let mut need = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_cow_needs_repack(rel, root, &mut need, eb)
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
    rel: *mut c_void,
    root: *const c_void,
    dead_bytes: *mut u64,
    total_bytes: *mut u64,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_cow_dead_bytes(rel, root, dead_bytes, total_bytes, eb)
        });
    }
}

/// Repacks a fragmented COW root (`sift_scope_cow_repack`).
///
/// # Safety
/// `rel`, `build`, and `root` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cow_repack(
    rel: *mut c_void,
    build: *mut c_void,
    root: *mut c_void,
    publication_cost: u64,
    started: u64,
) -> bool {
    let mut done = true;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_cow_repack(rel, build, root, publication_cost, started, &mut done, eb)
        });
    }
    done
}

/// Links COW child parts into a derived build (`sift_scope_cow_link`).
///
/// # Safety
/// `rel`, `root`, and `build` must be valid; `staging` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cow_link(
    rel: *mut c_void,
    root: *const c_void,
    staging: *const c_void,
    build: *mut c_void,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_cow_link(rel, root, staging, build, eb)
        })
    };
}

/// Seeks a scope BufFile (`sift_f2_scope_file_seek`).
///
/// # Safety
/// `file` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_file_seek(file: *mut c_void, off: u64) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_scope_file_seek(file, off, eb)
        })
    };
}

/// Reads from a scope BufFile (`sift_f2_scope_file_read`).
///
/// # Safety
/// `arg` and `out` (`len` bytes) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_file_read(
    arg: *mut c_void,
    off: u64,
    len: u64,
    out: *mut u8,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_scope_file_read(arg, off, len, out, eb)
        });
    }
}

/// Packs a flat StringInfo scope object (`sift_f2_scope_pack`).
///
/// # Safety
/// `obj` and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_pack(obj: *const c_void, out: *mut c_void) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2b_scope_pack(obj, out, eb)) };
}

/// Opens a scope summary part (`sift_f2_scope_open_part`).
///
/// # Safety
/// `rel`, `part`, and `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_open_part(
    rel: *mut c_void,
    part: *const c_void,
    m: *mut c_void,
    flags: u32,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_scope_open_part(rel, part, m, flags, &mut ok, eb)
        });
    }
    ok
}

/// Opens a scope summary by manifest ref (`sift_f2_scope_open_ref`).
///
/// # Safety
/// `rel`, `sref`, and `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_open_ref(
    rel: *mut c_void,
    sref: *const CSiftManifestScopeRef,
    m: *mut c_void,
    flags: u32,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_scope_open_ref(rel, sref, m, flags, eb)
        })
    };
}

/// Opens a chunk-tree scope summary (`sift_scope_ctree_open`).
///
/// # Safety
/// `rel`, `part`, and `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_ctree_open(
    rel: *mut c_void,
    part: *const c_void,
    m: *mut c_void,
    flags: u32,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_ctree_open(rel, part, m, flags, &mut ok, eb)
        });
    }
    ok
}

/// Reads the entity-month directory of a chunk tree (`sift_scope_ctree_read_em_directory`).
///
/// # Safety
/// `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_ctree_read_em_directory(
    r: *mut CScopeChunkReader,
    packed_len: u64,
) -> bool {
    let mut ok = false;
    // SAFETY: reads `r->rel` and invokes Rust implementation under `pg_rs_call`.
    unsafe {
        let rel = (*r).rel;
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_ctree_read_em_dir(r, packed_len, &mut ok, eb)
        });
    }
    ok
}

/// Reads raw bytes from a chunk tree (`sift_ctree_read`).
///
/// # Safety
/// `arg` (`ScopeChunkReader *`) and `out` (`len` bytes) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ctree_read(arg: *mut c_void, off: u64, len: u64, out: *mut c_void) {
    let r = arg.cast::<CScopeChunkReader>();
    // SAFETY: reads `r->rel` and invokes Rust implementation under `pg_rs_call`.
    unsafe {
        let rel = (*r).rel;
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_ctree_read(r, off, len, out.cast(), eb)
        });
    }
}

/// Packs a scope object into a chunk tree (`sift_scope_ctree_pack`).
///
/// # Safety
/// `raw_obj` and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_ctree_pack(
    raw_obj: *const CSiftScopeSection,
    out: *mut c_void,
    old_ctree: *mut CScopeChunkReader,
    chunk_dirty: *const bool,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_ctree_pack_impl(
                raw_obj,
                out,
                old_ctree,
                chunk_dirty,
                SIFT_SCOPE_CHUNK_MAX_RAW,
                false,
                &mut ok,
                eb,
            )
        });
    }
    ok
}

/// Packs a prebuilt scope object into a chunk tree (`sift_scope_ctree_pack_prebuilt`).
///
/// # Safety
/// `raw_obj` and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_ctree_pack_prebuilt(
    raw_obj: *const CSiftScopeSection,
    out: *mut c_void,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_ctree_pack_impl(
                raw_obj,
                out,
                ptr::null_mut(),
                ptr::null(),
                SIFT_SCOPE_CHUNK_MAX_RAW,
                true,
                &mut ok,
                eb,
            )
        });
    }
    ok
}

/* ---- spool / lz4file / handoff ---- */

/// Creates a pair spool (`sift_scope_spool_new`).
///
/// # Safety
/// `mem` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_spool_new(mem: *mut c_void, kind: i32) -> *mut ScopeSpool {
    let mut s: *mut ScopeSpool = ptr::null_mut();
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_spool_new(mem, kind, &mut s, eb)
        })
    };
    s
}

/// Appends one pair to a spool (`sift_scope_spool_put`).
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_spool_put(s: *mut ScopeSpool, a: i64, b: i64) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2b_spool_put(s, a, b, eb)) };
}

/// Sorts a pair spool (`sift_scope_spool_sort`).
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_spool_sort(s: *mut ScopeSpool) -> *mut ScopeSpool {
    let mut k: *mut ScopeSpool = ptr::null_mut();
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2b_spool_sort(s, &mut k, eb)) };
    k
}

/// Seeks a sorted pair spool (`sift_scope_spool_seek`).
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_spool_seek(s: *mut ScopeSpool, row: u64) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2b_spool_seek(s, row, eb)) };
}

/// Reads the next pair from a spool (`sift_scope_spool_next`).
///
/// # Safety
/// `s`, `a`, and `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_spool_next(
    s: *mut ScopeSpool,
    a: *mut i64,
    b: *mut i64,
) -> bool {
    let mut has = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_spool_next(s, a, b, &mut has, eb)
        })
    };
    has
}

/// Initializes an LZ4 stream writer (`sift_lz4w_init`).
///
/// # Safety
/// `w`, `f`, and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lz4w_init(w: *mut c_void, f: *mut HostBufFile, mcxt: *mut c_void) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2b_lz4w_init(w, f, mcxt, eb)) };
}

/// Writes bytes to an LZ4 stream writer (`sift_lz4w_write`).
///
/// # Safety
/// `arg` and `bytes` (`len` bytes) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lz4w_write(arg: *mut c_void, bytes: *const c_void, len: u64) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4w_write(arg, bytes, len, eb)
        })
    };
}

/// Finishes an LZ4 stream writer (`sift_lz4w_finish`).
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lz4w_finish(w: *mut c_void) -> u64 {
    let mut total = 0u64;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4w_finish(w, &mut total, eb)
        })
    };
    total
}

/// Opens an LZ4 stream reader (`sift_lz4r_open`).
///
/// # Safety
/// `r` and `f` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lz4r_open(r: *mut c_void, f: *mut HostBufFile, disk_len: u64) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4r_open(r, f, disk_len, eb)
        })
    };
}

/// Reads from an LZ4 stream reader (`sift_lz4r_read`).
///
/// # Safety
/// `arg` and `dst` (`len` bytes) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lz4r_read(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4r_read(arg, off, len, dst, eb)
        })
    };
}

/// Closes an LZ4 stream reader (`sift_lz4r_close`).
///
/// # Safety
/// `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lz4r_close(r: *mut c_void) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2b_lz4r_close(r, eb)) };
}

/// Writes to a handoff writer (`sift_handoff_write`).
///
/// # Safety
/// `arg` and `bytes` (`len` bytes) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_handoff_write(arg: *mut c_void, bytes: *const c_void, len: u64) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_handoff_write(arg.cast::<CSiftHandoffWriter>(), bytes.cast(), len, eb)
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_handoff_finish(w, out.as_mut_ptr(), eb)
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
    fs: *mut c_void,
    name: *const c_char,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_handoff_reader_open(r, shm.cast(), len, fs, name, eb)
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_handoff_read(arg.cast::<CSiftHandoffReader>(), off, len, dst, eb)
        });
    }
}

/// Closes a handoff reader (`sift_handoff_reader_close`).
///
/// # Safety
/// `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_handoff_reader_close(r: *mut CSiftHandoffReader) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_handoff_reader_close(r, eb)
        })
    };
}

/* ---- MVCC hot caches / tid_granules / probe_cache ---- */

/// Inserts a DV delta entry into the MVCC cache (`sift_scope_dv_delta_put`).
///
/// # Safety
/// `key`, `snap`, and `val` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_dv_delta_put(
    key: *const CSiftDvDeltaKey,
    snap: *const c_void,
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_slab_cache_put(
    key: *const CSiftSlabCacheKey,
    snap: *const c_void,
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_live_cube_get(
    key: *const CSiftLiveCubeKey,
    snap: *const c_void,
    snap_xmin: u64,
    out: *mut c_void,
    is_empty: *mut bool,
) -> bool {
    let mut found = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_live_cube_get(key, snap, snap_xmin, out, is_empty, &mut found, eb)
        });
    }
    found
}

/// Stores a live cube in the MVCC cache (`sift_scope_live_cube_put`).
///
/// # Safety
/// `key` and `snap` must be valid; `cube` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_live_cube_put(
    key: *const CSiftLiveCubeKey,
    snap: *const c_void,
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

/// Resolves TIDs to granule ids (`sift_f2s_tid_granules`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_tid_granules(
    p: *mut c_void,
    s: *mut c_void,
    tids: *mut u64,
    n: u32,
    gran: *mut *mut u32,
    ngran: *mut u32,
) -> bool {
    let mut ok = false;
    // SAFETY: reads `p->rel` and invokes Rust implementation under `pg_rs_call`.
    unsafe {
        let rel = (*p.cast::<ScopePartsRelPrefix>()).rel;
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_tid_granules(p, s, tids, n, gran, ngran, &mut ok, eb)
        });
    }
    ok
}

/// Looks up cached pair-probe results (`sift_f2s_probe_cache_get`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_probe_cache_get(
    rel: *mut c_void,
    ix: *mut c_void,
    a_att: i16,
    b_att: i16,
    key: i64,
    snap: *const c_void,
    vals: *mut *const i64,
    n: *mut u32,
    pin: *mut *mut c_void,
) -> bool {
    let mut hit = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_probe_cache_get(
                rel, ix, a_att, b_att, key, snap, vals, n, pin, &mut hit, eb,
            )
        });
    }
    hit
}
