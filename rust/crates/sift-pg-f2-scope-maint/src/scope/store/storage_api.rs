use super::pack_open::CSiftManifestScopeRef;
use super::pairs_probe::{
    CSiftScopePartMapEntry, sift_rs_f2b_build_pairs, sift_rs_f2b_fuse_par_cleanup,
    sift_rs_f2b_fuse_par_leader, sift_rs_f2b_fuse_par_worker, sift_rs_f2b_fuse_parts_gen_map,
    sift_rs_f2b_fuse_srcs_close, sift_rs_f2b_fuse_srcs_open, sift_rs_f2b_key_map,
    sift_rs_f2b_object_pairs, sift_rs_f2b_pair_pages,
};
use super::scan_storage::{
    CSiftScopeStorage, sift_rs_f2b_capture, sift_rs_f2b_commit_scopes,
    sift_rs_f2b_commit_scopes_cas, sift_rs_f2b_cursor_begin_pass, sift_rs_f2b_cursor_close,
    sift_rs_f2b_cursor_find, sift_rs_f2b_cursor_part, sift_rs_f2b_derived_readiness,
    sift_rs_f2b_expect_refs, sift_rs_f2b_readiness_memo, sift_rs_f2b_relocate_tail,
    sift_rs_f2b_scan, sift_rs_f2b_snapshot, sift_rs_f2b_storage_open, sift_rs_f2b_storage_publish,
    sift_rs_f2b_storage_ref, sift_rs_f2b_write_sections,
};
use crate::scope::store::cow::root::{
    CScopeChunkExtent, SiftRsF2bMoveChunkArgs, SiftRsF2bPublishBorrowedObjectArgs,
    sift_rs_f2b_move_chunk, sift_rs_f2b_obj_append, sift_rs_f2b_obj_close, sift_rs_f2b_obj_init,
    sift_rs_f2b_obj_read, sift_rs_f2b_publish_borrowed_object, sift_rs_f2b_reserve_publication,
    sift_rs_f2b_scope_extent_open, sift_rs_f2b_scope_part_blocks, sift_rs_f2b_scope_root_read,
    sift_rs_f2b_write_object,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::{SiftF2BuildRange, SiftF2BuildRangeOut, SiftF2ScopeFuse, SiftScopeMeta};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
pub(crate) unsafe fn sift_f2s_object_pairs(
    p: *mut crate::scope::store::structs::CScopeParts,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    unsafe {
        let rel = super::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_object_pairs(p, &mut ret_val, eb)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_key_map(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    write: bool,
) -> *mut sift_pg_base::abi::engine::CSiftKeyMap {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(index, |eb| {
            sift_rs_f2b_key_map(heap, index.cast(), spec.cast(), write, &mut ret_val, eb)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_pair_pages(
    pairs: *mut c_void,
    keys: *mut c_void,
    multiset: bool,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_pair_pages(pairs, keys, multiset, &mut ret_val, eb)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_build_pairs(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    sc: *const c_void,
    snap: *mut sift_abi::HostSnap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(index, |eb| {
            sift_rs_f2b_build_pairs(heap, index.cast(), sc, snap, km, &mut ret_val, eb)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_fuse_parts_gen_map(
    parts: *const CSiftScopePartMapEntry,
    nparts: u32,
    gm: *mut c_void,
) {
    unsafe {
        pg_global::result(|| sift_rs_f2b_fuse_parts_gen_map(parts, nparts, gm));
    }
}
pub(crate) struct SiftF2sFuseSrcsOpenArgs {
    pub(crate) h: *const c_void,
    pub(crate) s: i32,
    pub(crate) fs: *mut sift_abi::PgSharedFileSet,
    pub(crate) local: *const *mut sift_abi::HostBufFile,
    pub(crate) parts: *const CSiftScopePartMapEntry,
    pub(crate) nparts: u32,
    pub(crate) gm: *const c_void,
    pub(crate) out: *mut c_void,
}
pub(crate) unsafe fn sift_f2s_fuse_srcs_open(
    SiftF2sFuseSrcsOpenArgs {
        h,
        s,
        fs,
        local,
        parts,
        nparts,
        gm,
        out,
    }: SiftF2sFuseSrcsOpenArgs,
) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_fuse_srcs_open(
                crate::scope::store::fuse_rt::SiftF2bHookFuseSrcsOpenRunArgs {
                    h_ptr: h.cast(),
                    s,
                    fs,
                    local,
                    parts,
                    nparts,
                    gm,
                    out_ptr: out.cast(),
                    err: eb,
                },
            )
        });
    }
}
pub(crate) unsafe fn sift_f2s_fuse_srcs_close(
    srcs: *mut c_void,
    close_file: Option<unsafe extern "C" fn(*mut *mut sift_abi::HostBufFile)>,
) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_fuse_srcs_close(srcs.cast(), close_file, eb)
        });
    }
}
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
        let rel = super::fuse_index(fz.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_fuse_par_leader(
                crate::scope::store::fuse_rt::SiftF2bHookFuseParLeaderRunArgs {
                    fz_ptr: fz.cast(),
                    sfs,
                    dsa: dsa.cast(),
                    ranges: ranges.cast(),
                    rout: range_out.cast(),
                    nranges,
                    conc: concurrent,
                    err: eb,
                },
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
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_fuse_par_worker(fuse_shm.cast(), sfs, dsa.cast(), eb)
        });
    }
}
pub unsafe extern "C" fn sift_f2_scope_fuse_par_cleanup(
    fuse_shm: *mut c_void,
    dsa: *mut sift_abi::PgDsaArea,
) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_fuse_par_cleanup(fuse_shm.cast(), dsa.cast(), eb)
        });
    }
}
pub(crate) unsafe fn sift_f2s_snapshot(
    rel: *mut sift_abi::HostRel,
    version: &mut u64,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_snapshot(rel, version, &mut ret_val, eb)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_capture(
    scan: *mut sift_abi::handles::SiftAggScan,
    mr: *const c_void,
    flags: u32,
) {
    unsafe {
        let rel = super::cursor_rel(scan.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_capture(scan.cast(), mr.cast(), flags, eb)
        });
    }
}
pub(crate) unsafe fn sift_f2s_cursor_close(scan: *mut sift_abi::HostIndexScan) {
    unsafe {
        let rel = super::cursor_rel(scan.cast());
        crate::pg_status(rel.cast(), |eb| sift_rs_f2b_cursor_close(scan.cast(), eb));
    }
}
pub(crate) unsafe fn sift_f2s_cursor_part(
    scan: *mut sift_abi::HostIndexScan,
    i: u32,
) -> *mut crate::scope::store::structs::CScopeParts {
    let mut ret_val = ptr::null_mut();
    unsafe {
        let rel = super::cursor_rel(scan.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_cursor_part(scan.cast(), i, &mut ret_val, eb)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_cursor_find(
    scan: *mut sift_abi::handles::SiftAggScan,
    g: u32,
) -> u32 {
    let mut ret_val = 0u32;
    unsafe {
        let rel = super::cursor_rel(scan.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_cursor_find(scan.cast(), g, &mut ret_val, eb)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_cursor_begin_pass(scan: *mut sift_abi::HostIndexScan) {
    unsafe {
        let rel = super::cursor_rel(scan.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_cursor_begin_pass(scan.cast(), eb)
        });
    }
}
pub(crate) unsafe fn sift_f2s_scan(
    scan: *mut sift_abi::handles::SiftAggScan,
    b: *mut crate::cube::abi::RustScopeBuild,
    excl_leaf: i32,
    dims: *const c_void,
    first: u32,
    end: u32,
    mem: *mut c_void,
) {
    unsafe {
        let rel = super::cursor_rel(scan.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_scan(crate::scope::store::scan_rt::SiftF2bHookScanRunArgs {
                scan_ptr: scan.cast(),
                b,
                excl_leaf,
                dims,
                first,
                end,
                mem: mem.cast(),
                err: eb,
            })
        });
    }
}
pub(crate) unsafe fn sift_scope_storage_ref(
    storage: *const CSiftScopeStorage,
    base: *const u8,
    ord: i32,
) -> *const CSiftManifestScopeRef {
    let mut ret_val = ptr::null();
    unsafe {
        let rel = super::storage_summaries(storage);
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_storage_ref(storage, base, ord, &mut ret_val, eb)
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
    let mut ret_val = false;
    unsafe {
        let rel = super::storage_summaries(storage);
        crate::pg_result(rel.cast(), || {
            sift_rs_f2b_storage_open(storage, ord, meta.cast(), flags, &mut ret_val)
        });
    }
    ret_val
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_storage_publish(
    storage: *const CSiftScopeStorage,
    sref: &mut CSiftManifestScopeRef,
    expected: &CSiftManifestScopeRef,
) -> bool {
    let mut ret_val = false;
    unsafe {
        let rel = super::storage_summaries(storage);
        pg_rs_call(rel.cast(), |eb| {
            sift_rs_f2b_storage_publish(&*storage, sref, expected, &mut ret_val, eb)
        });
    }
    ret_val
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
    unsafe {
        call_sref_out(rel, |out, eb| {
            sift_rs_f2b_write_sections(
                crate::scope::store::storage_rt::SiftF2bHookWriteSectionsRunArgs {
                    rel,
                    ord,
                    sec: sec.cast(),
                    nsec,
                    gen_id,
                    nkeys,
                    part: part.cast(),
                    out,
                    err: eb,
                },
            )
        })
    }
}
unsafe fn call_sref_out(
    rel: *mut sift_abi::HostRel,
    f: impl FnOnce(*mut CSiftManifestScopeRef, &mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
) -> CSiftManifestScopeRef {
    let mut ret_val = CSiftManifestScopeRef::default();
    unsafe {
        pg_rs_call(rel, |eb| f(&raw mut ret_val, eb));
        ret_val
    }
}
pub(crate) unsafe fn sift_f2s_write_summary(
    rel: *mut sift_abi::HostRel,
    ord: i32,
    sec: *const c_void,
    gen_id: u64,
    nkeys: u32,
    part_out: *mut c_void,
) -> CSiftManifestScopeRef {
    unsafe { sift_f2s_write_sections(rel, ord, sec, 1, gen_id, nkeys, part_out.cast()) }
}
pub(crate) unsafe fn sift_f2s_expect_refs(
    rel: *mut sift_abi::HostRel,
    nscope: i32,
) -> *mut CSiftManifestScopeRef {
    let mut ret_val = ptr::null_mut();
    unsafe { crate::pg_result(rel, || sift_rs_f2b_expect_refs(rel, nscope, &mut ret_val)) };
    ret_val
}
pub(crate) unsafe fn sift_f2s_commit_scopes(
    rel: *mut sift_abi::HostRel,
    refs: *mut CSiftManifestScopeRef,
    nrefs: i32,
    committed: *mut bool,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_commit_scopes(rel, refs, nrefs, committed, &mut ret_val)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_commit_scopes_cas(
    rel: *mut sift_abi::HostRel,
    refs: *mut CSiftManifestScopeRef,
    expect: *const CSiftManifestScopeRef,
    nrefs: i32,
) -> bool {
    let mut ret_val = false;
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_f2b_commit_scopes_cas(rel, refs, expect, nrefs, &mut ret_val)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_readiness_memo(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
) -> i32 {
    let mut ret_val = 0i32;
    unsafe { crate::pg_result(rel, || sift_rs_f2b_readiness_memo(rel, snap, &mut ret_val)) };
    ret_val
}
pub unsafe extern "C" fn sift_f2s_derived_readiness(
    base: *mut sift_abi::HostRel,
    summary: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
) -> i32 {
    let mut ret_val = 0i32;
    unsafe {
        crate::pg_result(base.cast(), || {
            sift_rs_f2b_derived_readiness(base, summary, snap, &mut ret_val)
        });
    }
    ret_val
}
pub unsafe extern "C" fn sift_scope_relocate_tail(
    index: *mut sift_abi::HostRel,
    previous: *const crate::f2::preagg::derived::abi::SiftDerivedLedger,
    guard: *mut sift_abi::HostBuildGuard,
    skip_gen_from: u64,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_status(index, |eb| {
            sift_rs_f2b_relocate_tail(
                index.cast(),
                previous,
                guard,
                skip_gen_from,
                &mut ret_val,
                eb,
            )
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_obj_init(obj: *mut c_void, limit: u64) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_obj_init(obj.cast(), limit, eb)
        });
    }
}
pub(crate) unsafe fn sift_f2s_obj_close(obj: *mut c_void) {
    unsafe { crate::pg_status(ptr::null_mut(), |eb| sift_rs_f2b_obj_close(obj.cast(), eb)) };
}
pub(crate) unsafe extern "C" fn sift_f2s_obj_append(arg: *mut c_void, bytes: *const u8, len: u64) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_obj_append(arg.cast(), bytes.cast(), len, eb)
        });
    }
}
pub(crate) unsafe extern "C" fn sift_f2s_obj_read(
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_obj_read(arg.cast(), off, len, dst.cast(), eb)
        });
    }
}
pub(crate) unsafe fn sift_f2s_reserve_publication(storage: *const c_void, started: u64) -> bool {
    let mut ret_val = false;
    unsafe {
        let rel = super::storage_summaries(storage.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_reserve_publication(storage.cast(), started, &mut ret_val, eb)
        });
    }
    ret_val
}
pub(crate) struct SiftF2sWriteObjectArgs {
    pub(crate) storage: *const c_void,
    pub(crate) ord: i32,
    pub(crate) obj: *mut c_void,
    pub(crate) gen_id: u64,
    pub(crate) nkeys: u32,
    pub(crate) smeta_flags: u32,
    pub(crate) old_ctree: *mut c_void,
    pub(crate) chunk_dirty: *const bool,
    pub(crate) prebuilt: bool,
    pub(crate) part: *mut sift_abi::handles::SiftPart,
    pub(crate) started: u64,
}
pub(crate) unsafe fn sift_f2s_write_object(
    SiftF2sWriteObjectArgs {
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
    }: SiftF2sWriteObjectArgs,
) -> CSiftManifestScopeRef {
    let mut ret_val = CSiftManifestScopeRef::default();
    unsafe {
        let rel = super::storage_summaries(storage.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_write_object(
                crate::scope::store::cow::root_rt::SiftF2bHookCowWriteObjectRunArgs {
                    st_ptr: storage.cast(),
                    ord,
                    obj_ptr: obj.cast(),
                    gen_id,
                    nk: nkeys,
                    fl: smeta_flags,
                    old_ptr: old_ctree.cast(),
                    cd: chunk_dirty,
                    preb: prebuilt,
                    pt: part.cast(),
                    started,
                    ref_out: &raw mut ret_val,
                    err: eb,
                },
            )
        });
        ret_val
    }
}
pub(crate) struct SiftF2sPublishBorrowedObjectArgs {
    pub(crate) storage: *const c_void,
    pub(crate) ord: i32,
    pub(crate) old: *const c_void,
    pub(crate) out: *mut c_void,
    pub(crate) smeta_flags: u32,
    pub(crate) allow_borrow: bool,
    pub(crate) sref: *mut CSiftManifestScopeRef,
    pub(crate) summary: *mut c_void,
    pub(crate) started: u64,
}
pub(crate) unsafe fn sift_f2s_publish_borrowed_object(
    SiftF2sPublishBorrowedObjectArgs {
        storage,
        ord,
        old,
        out,
        smeta_flags,
        allow_borrow,
        sref,
        summary,
        started,
    }: SiftF2sPublishBorrowedObjectArgs,
) -> bool {
    let mut ret_val = false;
    unsafe {
        let rel = super::storage_summaries(storage.cast());
        pg_rs_call(rel.cast(), |eb| {
            sift_rs_f2b_publish_borrowed_object(SiftRsF2bPublishBorrowedObjectArgs {
                storage,
                ord,
                old,
                out,
                smeta_flags,
                allow_borrow,
                sref,
                summary,
                started,
                written_out: &mut ret_val,
                err: eb,
            })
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
    let mut ret_val = 0u32;
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_scope_root_read(rel, part, sec.cast(), out, count, &mut ret_val, eb)
        });
    }
    ret_val
}
pub unsafe extern "C" fn sift_scope_extent_open(
    rel: *mut sift_abi::HostRel,
    ext: *const CScopeChunkExtent,
) -> *mut sift_pg_col::host::types::CSiftPart {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_scope_extent_open(rel, ext, &mut ret_val, eb)
        });
    }
    ret_val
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
    let mut ret_val = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_move_chunk(SiftRsF2bMoveChunkArgs {
                rel,
                ord,
                slot,
                gen_id,
                header,
                cut,
                to: to.cast(),
                nto,
                root_to: root_to.cast(),
                nroot_to,
                applied_out: &mut ret_val,
                err: eb,
            })
        });
    }
    ret_val
}
pub unsafe extern "C" fn sift_scope_part_blocks(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    keep: *const sift_pg_col::host::types::CSiftPart,
    owned_only: bool,
    n: *mut i32,
) -> *mut sift_abi::ffi::CSiftExtent {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_scope_part_blocks(rel, part, keep, owned_only, n, &mut ret_val, eb)
        });
    }
    ret_val.cast()
}
