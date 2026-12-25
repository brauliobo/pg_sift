//! Direct C-ABI entrypoints for `scope_storage_api`.

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;

use crate::r3_f2_pc_ffi::pg_rs_call;

use super::chunk_tree_types::CScopeChunkReader;
use super::cow_root_ffi::{
    CScopeChunkExtent, sift_rs_f2b_move_chunk, sift_rs_f2b_obj_append, sift_rs_f2b_obj_close,
    sift_rs_f2b_obj_init, sift_rs_f2b_obj_read, sift_rs_f2b_publish_borrowed_object,
    sift_rs_f2b_reserve_publication, sift_rs_f2b_scope_extent_open, sift_rs_f2b_scope_extent_read,
    sift_rs_f2b_scope_part_blocks, sift_rs_f2b_scope_root_read, sift_rs_f2b_write_object,
    sift_rs_f2b_write_root_header,
};
use super::pack_open::CSiftManifestScopeRef;
use super::pairs_probe_ffi::{
    CSiftScopeMergeSrc, CSiftScopePartMapEntry, sift_rs_f2b_build_pairs,
    sift_rs_f2b_fuse_build_part_map, sift_rs_f2b_fuse_par_cleanup, sift_rs_f2b_fuse_par_leader,
    sift_rs_f2b_fuse_par_worker, sift_rs_f2b_fuse_parts_gen_map, sift_rs_f2b_fuse_srcs_close,
    sift_rs_f2b_fuse_srcs_open, sift_rs_f2b_key_map, sift_rs_f2b_object_pairs,
    sift_rs_f2b_pair_pages,
};
use super::scan_storage_ffi::{
    CSiftScopeStorage, sift_rs_f2b_capture, sift_rs_f2b_commit_scopes,
    sift_rs_f2b_commit_scopes_cas, sift_rs_f2b_cursor_begin_pass, sift_rs_f2b_cursor_close,
    sift_rs_f2b_cursor_find, sift_rs_f2b_cursor_part, sift_rs_f2b_derived_readiness,
    sift_rs_f2b_expect_refs, sift_rs_f2b_readiness_memo, sift_rs_f2b_relocate_tail,
    sift_rs_f2b_scan, sift_rs_f2b_snapshot, sift_rs_f2b_storage_open, sift_rs_f2b_storage_publish,
    sift_rs_f2b_storage_ref, sift_rs_f2b_write_sections,
};

/// Direct C-ABI entrypoint `sift_f2s_object_pairs`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_object_pairs(p: *mut c_void) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_object_pairs` under `pg_rs_call`.
    unsafe {
        let rel = super::parts_rel(p);
        pg_rs_call(rel, |eb| sift_rs_f2b_object_pairs(p, &mut ret_val, eb));
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_key_map`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_key_map(
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const c_void,
    write: bool,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_key_map` under `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f2b_key_map(heap, index, spec, write, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_pair_pages`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_pair_pages(
    pairs: *mut c_void,
    keys: *mut c_void,
    multiset: bool,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_pair_pages` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_pair_pages(pairs, keys, multiset, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_build_pairs`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_build_pairs(
    heap: *mut c_void,
    index: *mut c_void,
    sc: *const c_void,
    snap: *mut c_void,
    km: *mut c_void,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_build_pairs` under `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f2b_build_pairs(heap, index, sc, snap, km, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_fuse_parts_gen_map`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_fuse_parts_gen_map(
    parts: *const CSiftScopePartMapEntry,
    nparts: u32,
    gm: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_fuse_parts_gen_map` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_fuse_parts_gen_map(parts, nparts, gm, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_fuse_build_part_map`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_fuse_build_part_map(
    m: *const c_void,
    parts: *const CSiftScopePartMapEntry,
    nparts: u32,
    gm: *const c_void,
    out: *mut CSiftScopeMergeSrc,
) {
    // SAFETY: invokes `sift_rs_f2b_fuse_build_part_map` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_fuse_build_part_map(m, parts, nparts, gm, out, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_fuse_srcs_open`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_fuse_srcs_open(
    h: *const c_void,
    s: i32,
    fs: *mut c_void,
    local: *const *mut c_void,
    parts: *const CSiftScopePartMapEntry,
    nparts: u32,
    gm: *const c_void,
    out: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_fuse_srcs_open` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_fuse_srcs_open(h, s, fs, local, parts, nparts, gm, out, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_fuse_srcs_close`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_fuse_srcs_close(
    srcs: *mut c_void,
    close_file: Option<unsafe extern "C" fn(*mut *mut c_void)>,
) {
    // SAFETY: invokes `sift_rs_f2b_fuse_srcs_close` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_fuse_srcs_close(srcs, close_file, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2_scope_fuse_par_leader`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_par_leader(
    fz: *mut c_void,
    sfs: *mut c_void,
    dsa: *mut c_void,
    ranges: *const c_void,
    range_out: *const c_void,
    nranges: i32,
    concurrent: bool,
) {
    // SAFETY: invokes `sift_rs_f2b_fuse_par_leader` under `pg_rs_call`.
    unsafe {
        let rel = super::fuse_index(fz);
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_fuse_par_leader(fz, sfs, dsa, ranges, range_out, nranges, concurrent, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2_scope_fuse_par_worker`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_par_worker(
    fuse_shm: *mut c_void,
    sfs: *mut c_void,
    dsa: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_fuse_par_worker` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_fuse_par_worker(fuse_shm, sfs, dsa, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2_scope_fuse_par_cleanup`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_par_cleanup(fuse_shm: *mut c_void, dsa: *mut c_void) {
    // SAFETY: invokes `sift_rs_f2b_fuse_par_cleanup` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_fuse_par_cleanup(fuse_shm, dsa, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_snapshot`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_snapshot(rel: *mut c_void, version: *mut u64) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_snapshot` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_snapshot(rel, version, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_capture`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_capture(scan: *mut c_void, mr: *const c_void, flags: u32) {
    // SAFETY: invokes `sift_rs_f2b_capture` under `pg_rs_call`.
    unsafe {
        let rel = super::cursor_rel(scan);
        pg_rs_call(rel, |eb| sift_rs_f2b_capture(scan, mr, flags, eb));
    }
}

/// Direct C-ABI entrypoint `sift_f2s_cursor_close`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_cursor_close(scan: *mut c_void) {
    // SAFETY: invokes `sift_rs_f2b_cursor_close` under `pg_rs_call`.
    unsafe {
        let rel = super::cursor_rel(scan);
        pg_rs_call(rel, |eb| sift_rs_f2b_cursor_close(scan, eb));
    }
}

/// Direct C-ABI entrypoint `sift_f2s_cursor_part`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_cursor_part(scan: *mut c_void, i: u32) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_cursor_part` under `pg_rs_call`.
    unsafe {
        let rel = super::cursor_rel(scan);
        pg_rs_call(rel, |eb| sift_rs_f2b_cursor_part(scan, i, &mut ret_val, eb));
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_cursor_find`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_cursor_find(scan: *mut c_void, g: u32) -> u32 {
    let mut ret_val = 0u32;
    // SAFETY: invokes `sift_rs_f2b_cursor_find` under `pg_rs_call`.
    unsafe {
        let rel = super::cursor_rel(scan);
        pg_rs_call(rel, |eb| sift_rs_f2b_cursor_find(scan, g, &mut ret_val, eb));
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_cursor_begin_pass`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_cursor_begin_pass(scan: *mut c_void) {
    // SAFETY: invokes `sift_rs_f2b_cursor_begin_pass` under `pg_rs_call`.
    unsafe {
        let rel = super::cursor_rel(scan);
        pg_rs_call(rel, |eb| sift_rs_f2b_cursor_begin_pass(scan, eb));
    }
}

/// Direct C-ABI entrypoint `sift_f2s_scan`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_scan(
    scan: *mut c_void,
    b: *mut c_void,
    excl_leaf: i32,
    dims: *const c_void,
    first: u32,
    end: u32,
    mem: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_scan` under `pg_rs_call`.
    unsafe {
        let rel = super::cursor_rel(scan);
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_scan(scan, b, excl_leaf, dims, first, end, mem, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_scope_storage_ref`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_storage_ref(
    storage: *const CSiftScopeStorage,
    base: *const c_void,
    ord: i32,
) -> *const CSiftManifestScopeRef {
    let mut ret_val = ptr::null();
    // SAFETY: invokes `sift_rs_f2b_storage_ref` under `pg_rs_call`.
    unsafe {
        let rel = super::storage_summaries(storage.cast());
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_storage_ref(storage, base, ord, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_scope_storage_open`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_storage_open(
    storage: *const CSiftScopeStorage,
    ord: i32,
    meta: *mut c_void,
    flags: u32,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_storage_open` under `pg_rs_call`.
    unsafe {
        let rel = super::storage_summaries(storage.cast());
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_storage_open(storage, ord, meta, flags, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_scope_storage_publish`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_storage_publish(
    storage: *const CSiftScopeStorage,
    sref: *mut CSiftManifestScopeRef,
    expected: *const CSiftManifestScopeRef,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_storage_publish` under `pg_rs_call`.
    unsafe {
        let rel = super::storage_summaries(storage.cast());
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_storage_publish(storage, sref, expected, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_write_sections`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_write_sections(
    rel: *mut c_void,
    ord: i32,
    sec: *const c_void,
    nsec: i32,
    gen_id: u64,
    nkeys: u32,
    part: *mut c_void,
) -> CSiftManifestScopeRef {
    let mut ret_val = MaybeUninit::<CSiftManifestScopeRef>::zeroed();
    // SAFETY: initializes `ret_val` via `sift_rs_f2b_write_sections` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_write_sections(
                rel,
                ord,
                sec,
                nsec,
                gen_id,
                nkeys,
                part,
                ret_val.as_mut_ptr(),
                eb,
            )
        });
        ret_val.assume_init()
    }
}

/// Direct C-ABI entrypoint `sift_f2s_write_summary`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_write_summary(
    rel: *mut c_void,
    ord: i32,
    sec: *const c_void,
    gen_id: u64,
    nkeys: u32,
    part_out: *mut c_void,
) -> CSiftManifestScopeRef {
    // SAFETY: forwards to `sift_f2s_write_sections` with `nsec = 1`.
    unsafe { sift_f2s_write_sections(rel, ord, sec, 1, gen_id, nkeys, part_out) }
}

/// Direct C-ABI entrypoint `sift_f2s_expect_refs`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_expect_refs(
    rel: *mut c_void,
    nscope: i32,
) -> *mut CSiftManifestScopeRef {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_expect_refs` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_expect_refs(rel, nscope, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_commit_scopes`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_commit_scopes(
    rel: *mut c_void,
    refs: *mut CSiftManifestScopeRef,
    nrefs: i32,
    committed: *mut bool,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_commit_scopes` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_commit_scopes(rel, refs, nrefs, committed, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_commit_scopes_cas`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_commit_scopes_cas(
    rel: *mut c_void,
    refs: *mut CSiftManifestScopeRef,
    expect: *const CSiftManifestScopeRef,
    nrefs: i32,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_commit_scopes_cas` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_commit_scopes_cas(rel, refs, expect, nrefs, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_readiness_memo`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_readiness_memo(rel: *mut c_void, snap: *mut c_void) -> i32 {
    let mut ret_val = 0i32;
    // SAFETY: invokes `sift_rs_f2b_readiness_memo` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_readiness_memo(rel, snap, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_derived_readiness`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_derived_readiness(
    base: *mut c_void,
    summary: *mut c_void,
    snap: *mut c_void,
) -> i32 {
    let mut ret_val = 0i32;
    // SAFETY: invokes `sift_rs_f2b_derived_readiness` under `pg_rs_call`.
    unsafe {
        pg_rs_call(base, |eb| {
            sift_rs_f2b_derived_readiness(base, summary, snap, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_scope_relocate_tail`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_relocate_tail(
    index: *mut c_void,
    previous: *const c_void,
    guard: *mut c_void,
    skip_gen_from: u64,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_relocate_tail` under `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f2b_relocate_tail(index, previous, guard, skip_gen_from, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_obj_init`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_obj_init(obj: *mut c_void, limit: u64) {
    // SAFETY: invokes `sift_rs_f2b_obj_init` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2b_obj_init(obj, limit, eb));
    }
}

/// Direct C-ABI entrypoint `sift_f2s_obj_close`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_obj_close(obj: *mut c_void) {
    // SAFETY: invokes `sift_rs_f2b_obj_close` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2b_obj_close(obj, eb));
    }
}

/// Direct C-ABI entrypoint `sift_f2s_obj_append`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_obj_append(arg: *mut c_void, bytes: *const c_void, len: u64) {
    // SAFETY: invokes `sift_rs_f2b_obj_append` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_obj_append(arg, bytes, len, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_obj_read`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_obj_read(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    // SAFETY: invokes `sift_rs_f2b_obj_read` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_obj_read(arg, off, len, dst, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_reserve_publication`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_reserve_publication(
    storage: *const c_void,
    started: u64,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_reserve_publication` under `pg_rs_call`.
    unsafe {
        let rel = super::storage_summaries(storage.cast());
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_reserve_publication(storage, started, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_write_object`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_write_object(
    storage: *const c_void,
    ord: i32,
    obj: *mut c_void,
    gen_id: u64,
    nkeys: u32,
    smeta_flags: u32,
    old_ctree: *mut c_void,
    chunk_dirty: *const bool,
    prebuilt: bool,
    part: *mut c_void,
    started: u64,
) -> CSiftManifestScopeRef {
    let mut ret_val = MaybeUninit::<CSiftManifestScopeRef>::zeroed();
    // SAFETY: initializes `ret_val` via `sift_rs_f2b_write_object` under `pg_rs_call`.
    unsafe {
        let rel = super::storage_summaries(storage.cast());
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_write_object(
                storage,
                ord,
                obj,
                gen_id,
                nkeys,
                smeta_flags,
                old_ctree,
                chunk_dirty,
                prebuilt,
                part,
                started,
                ret_val.as_mut_ptr(),
                eb,
            )
        });
        ret_val.assume_init()
    }
}

/// Direct C-ABI entrypoint `sift_f2s_publish_borrowed_object`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_publish_borrowed_object(
    storage: *const c_void,
    ord: i32,
    old: *const c_void,
    out: *mut c_void,
    smeta_flags: u32,
    allow_borrow: bool,
    sref: *mut CSiftManifestScopeRef,
    summary: *mut c_void,
    started: u64,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_publish_borrowed_object` under `pg_rs_call`.
    unsafe {
        let rel = super::storage_summaries(storage.cast());
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_publish_borrowed_object(
                storage,
                ord,
                old,
                out,
                smeta_flags,
                allow_borrow,
                sref,
                summary,
                started,
                &mut ret_val,
                eb,
            )
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_scope_root_read`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_root_read(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const c_void,
    out: *mut *mut CScopeChunkExtent,
    count: *mut u32,
) -> u32 {
    let mut ret_val = 0u32;
    // SAFETY: invokes `sift_rs_f2b_scope_root_read` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_scope_root_read(rel, part, sec, out, count, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_scope_extent_open`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_extent_open(
    rel: *mut c_void,
    ext: *const CScopeChunkExtent,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_scope_extent_open` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_scope_extent_open(rel, ext, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_scope_extent_read`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_extent_read(
    r: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_scope_extent_read` under `pg_rs_call`.
    unsafe {
        let rel = (*r.cast::<CScopeChunkReader>()).rel;
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_scope_extent_read(r, off, len, dst, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_write_root_header`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_write_root_header(
    rel: *mut c_void,
    ord: i32,
    old: *mut c_void,
    tree: *const c_void,
    hot: *const u8,
    gen_id: u64,
    nkeys: u32,
) -> CSiftManifestScopeRef {
    let mut ret_val = MaybeUninit::<CSiftManifestScopeRef>::zeroed();
    // SAFETY: initializes `ret_val` via `sift_rs_f2b_write_root_header` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_write_root_header(
                rel,
                ord,
                old,
                tree,
                hot,
                gen_id,
                nkeys,
                ret_val.as_mut_ptr(),
                eb,
            )
        });
        ret_val.assume_init()
    }
}

/// Direct C-ABI entrypoint `sift_f2_scope_move_chunk`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_scope_move_chunk(
    rel: *mut c_void,
    ord: i32,
    slot: u32,
    gen_id: u64,
    header: u32,
    cut: u32,
    to: *const c_void,
    nto: i32,
    root_to: *const c_void,
    nroot_to: i32,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_move_chunk` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_move_chunk(
                rel,
                ord,
                slot,
                gen_id,
                header,
                cut,
                to,
                nto,
                root_to,
                nroot_to,
                &mut ret_val,
                eb,
            )
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_scope_part_blocks`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_part_blocks(
    rel: *mut c_void,
    part: *const c_void,
    keep: *const c_void,
    owned_only: bool,
    n: *mut i32,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_scope_part_blocks` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_scope_part_blocks(rel, part, keep, owned_only, n, &mut ret_val, eb)
        });
    }
    ret_val
}
