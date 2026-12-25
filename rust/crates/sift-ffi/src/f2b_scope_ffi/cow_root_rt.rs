//! Pure-Rust COW object write orchestration (`sift_f2b_hook_cow_write_object_run`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use sift_abi::ffi::CSiftSecDirEntry;
use sift_abi::format::{SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5};
use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::SIFT_SCOPE_CHUNK_MAX_RAW;

use crate::f2a_cube_ffi::build_run::sift_rs_f2a_scope_inline_pool_cap;
use crate::f2a_cube_ffi::pool::{sift_scpool_close, sift_scpool_close_unwind, sift_scpool_section};

use super::chunk_cow::{CScopeCowDir, CScopeCowSpan, sift_rs_f2b_cow_encode};
use super::chunk_cow_plan::{sift_rs_f2b_cow_plan, sift_rs_f2b_cow_write};
use super::chunk_pack_main::sift_rs_f2b_ctree_pack_impl;
use super::chunk_tree_types::{CScopeChunkReader, CScopeChunkTreeHdr};
use super::cow_packed_rt::{
    PackedOut, enable_meas_only, file_read_fill_cb, fits_inl, pappend_cb, part_cost, pmark_cb,
    pmark_reused_cb, pread_cb, pwrite_at_cb, spent_cb, write_root_object,
};
use super::dj_rt::sift_pg_col_meta_upgrade_minor;
use super::pack_open::CSiftManifestScopeRef;
use super::pg_leaf::{
    sift_host_current_mcxt, sift_pg_chunk_stats_add, sift_pg_col_meta_caps, sift_pg_debug1,
    sift_pg_maint_can_write_since, sift_pg_manifest_new_gen, sift_pg_part_write_cost,
};
use super::scan_storage_ffi::sift_rs_f2b_write_sections;
use super::store_structs::{
    CDerivedBuildCow, CPartHeaderData, CScopeObjectOutput, CScopeStorageFull, CScopeWrite,
    CSiftExtent, CSiftSecInput, extent_slots, payload_pages, sift_pg_mem_budget_maint,
};
use super::{CSiftScopeSection, SIFT_PAGE_PAYLOAD, SIFT_SCOPE_CHUNK_BYTES};

const SIFT_SCOPE_COMPACT_BYTES: u64 = 2 * (SIFT_SCOPE_CHUNK_BYTES as u64);
const SIFT_SCOPE_CTREE_VER_OPT_SPLIT: u16 = 6;
const SEC_SCOPE_HDR: u16 = 1025;
const SEC_SCOPE_COW_DIR: u16 = 0x0415;
const SIFT_SEC_FLAG_REQUIRED: u16 = 1;
const SIFT_SMETA_L1_MEAS_ONLY: u32 = 1 << 21;
const SIFT_SMETA_NATIVE_V3: u32 = 1 << 24;
const SIFT_F21_L1_MEAS_ONLY: u64 = 1u64 << 13;
const SIFT_F21_SCOPE_COW_V2: u64 = 1u64 << 19;
const SIFT_F23_SCOPE_NATIVE: u64 = 1u64 << 34;
const SIFT_F23_PAIR_JOURNAL: u64 = 1u64 << 35;
const SIFT_F24_SMP2: u64 = 1u64 << 41;
const SIFT_F24_REVERSE_DEP_POSTINGS: u64 = 1u64 << 42;
const SIFT_F25_SCOPE_OPT_SPLIT: u64 = 1u64 << 56;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_cow_write_object_run(
    st_ptr: *const c_void,
    ord: i32,
    obj_ptr: *mut c_void,
    mut gen_id: u64,
    nk: u32,
    fl: u32,
    old_ptr: *mut c_void,
    cd: *const bool,
    preb: bool,
    pt: *mut c_void,
    started: u64,
    ref_out: *mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ref_out = CSiftManifestScopeRef::default() };
    let mut reserved = false;
    let st = unsafe {
        super::cow_ext_rt::sift_f2b_hook_cow_reserve_pub(st_ptr, started, &mut reserved, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let obj = unsafe { &mut *obj_ptr.cast::<CScopeObjectOutput>() };
    if !reserved {
        unsafe { sift_scpool_close(&mut obj.pool) };
        return SiftStatus::Ok;
    }
    let storage = unsafe { &*st_ptr.cast::<CScopeStorageFull>() };
    let rel = storage.summaries;
    let bld = storage.build;
    let cx = unsafe { sift_host_current_mcxt() }.cast::<c_void>();
    let raw_c = unsafe { sift_scpool_section(&obj.pool) };
    let raw: CSiftScopeSection = unsafe { ptr::read((&raw const raw_c).cast()) };
    let (mut is_scope_am, mut minor, mut _ext, mut f25_ok) = (false, 0u16, false, false);
    unsafe { sift_pg_col_meta_caps(rel, &mut is_scope_am, &mut minor, &mut _ext, &mut f25_ok) };
    let cow = bld.is_null() && !is_scope_am && minor >= SIFT_F2_FMT_2_1;
    let old = old_ptr.cast::<CScopeChunkReader>();
    let prior = if old.is_null() {
        ptr::null()
    } else {
        unsafe { (*old).cow }
    };
    let pk_lim = obj
        .limit
        .max(unsafe { sift_rs_f2a_scope_inline_pool_cap(sift_pg_mem_budget_maint(2, 1)) });
    let mut pk = Box::new(PackedOut::new(pk_lim, cx, prior));
    let mut loc = if !bld.is_null() {
        Some(Box::new(PackedOut::new(pk_lim, cx, ptr::null())))
    } else {
        None
    };
    let mut pw = CScopeWrite {
        append: Some(pappend_cb),
        arg: (&raw mut *pk).cast(),
        len: 0,
        read: Some(pread_cb),
        write_at: Some(pwrite_at_cb),
        stop: Some(spent_cb),
        mark: if !bld.is_null() { Some(pmark_cb) } else { None },
        mark_reused: if !bld.is_null() && !prior.is_null() {
            Some(pmark_reused_cb)
        } else {
            None
        },
        reference_reused: cow,
        _pad: [0; 7],
        borrow: ptr::null(),
        borrow_source: ptr::null(),
    };
    let mut comp = false;
    let pack_st = unsafe {
        sift_rs_f2b_ctree_pack_impl(
            &raw const raw,
            (&raw mut pw).cast(),
            if preb {
                ptr::null_mut()
            } else {
                old_ptr.cast()
            },
            if preb { ptr::null() } else { cd },
            SIFT_SCOPE_CHUNK_MAX_RAW,
            preb,
            &mut comp,
            err,
        )
    };
    if pack_st != SiftStatus::Ok {
        unsafe {
            sift_scpool_close_unwind(&mut obj.pool);
            if let Some(l) = loc.as_mut() {
                l.close(true, err);
            }
            pk.close(true, err);
        }
        return pack_st;
    }
    unsafe { sift_scpool_close(&mut obj.pool) };
    let mut op_st = SiftStatus::Ok;
    if comp {
        if let Some(l) = loc.as_mut() {
            let mut res2 = false;
            op_st = unsafe {
                super::cow_ext_rt::sift_f2b_hook_cow_reserve_pub(st_ptr, started, &mut res2, err)
            };
            if op_st == SiftStatus::Ok && res2 {
                let mut lw = CScopeWrite {
                    append: Some(pappend_cb),
                    arg: (&raw mut **l).cast(),
                    len: 0,
                    read: None,
                    write_at: None,
                    stop: None,
                    mark: None,
                    mark_reused: None,
                    reference_reused: false,
                    _pad: [0; 7],
                    borrow: ptr::null(),
                    borrow_source: ptr::null(),
                };
                let mut cost = 0u64;
                let mut dir: *mut CScopeCowDir = ptr::null_mut();
                op_st = unsafe {
                    sift_rs_f2b_cow_plan(
                        rel,
                        (&raw const pw).cast(),
                        old_ptr.cast(),
                        pk.spans,
                        pk.nspans as i32,
                        (&raw mut lw).cast(),
                        &mut cost,
                        &mut dir,
                        err,
                    )
                };
                if op_st == SiftStatus::Ok {
                    let dir_n = unsafe { (*dir).n };
                    let mut secs = [
                        CSiftSecInput {
                            tag: SEC_SCOPE_HDR,
                            flags: SIFT_SEC_FLAG_REQUIRED,
                            _pad0: 0,
                            data: if l.file.is_null() {
                                l.bytes.as_ptr().cast()
                            } else {
                                ptr::null()
                            },
                            len: lw.len,
                            inline_in_header: false,
                            _pad1: [0; 7],
                            fill: if l.file.is_null() {
                                None
                            } else {
                                Some(file_read_fill_cb)
                            },
                            fill_arg: l.file,
                        },
                        CSiftSecInput {
                            tag: SEC_SCOPE_COW_DIR,
                            flags: SIFT_SEC_FLAG_REQUIRED,
                            _pad0: 0,
                            data: ptr::null(),
                            len: size_of::<CScopeCowDir>() as u64
                                + u64::from(dir_n) * (size_of::<CScopeCowSpan>() as u64),
                            inline_in_header: false,
                            _pad1: [0; 7],
                            fill: None,
                            fill_arg: ptr::null_mut(),
                        },
                    ];
                    let aligned_s1 = (secs[1].len + 7) & !7;
                    let ninline = ((SIFT_PAGE_PAYLOAD
                        - size_of::<CPartHeaderData>()
                        - 2 * size_of::<CSiftSecDirEntry>())
                        / size_of::<CSiftExtent>()) as u32;
                    cost += unsafe {
                        sift_pg_part_write_cost(rel, payload_pages(lw.len + aligned_s1), ninline)
                    } + storage.publication_cost;
                    if unsafe { sift_pg_maint_can_write_since(cost, true, started) } {
                        let mut tr = CScopeChunkTreeHdr::default();
                        unsafe {
                            pread_cb(
                                pw.arg,
                                0,
                                size_of::<CScopeChunkTreeHdr>() as u64,
                                (&raw mut tr).cast(),
                            )
                        };
                        let ov2 = tr.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT;
                        let cmt = SIFT_F21_SCOPE_COW_V2
                            | SIFT_F23_PAIR_JOURNAL
                            | SIFT_F24_REVERSE_DEP_POSTINGS
                            | if minor >= SIFT_F2_FMT_2_4 {
                                SIFT_F24_SMP2
                            } else {
                                0
                            }
                            | if ov2 { SIFT_F25_SCOPE_OPT_SPLIT } else { 0 }
                            | if (fl & SIFT_SMETA_L1_MEAS_ONLY) != 0 {
                                SIFT_F21_L1_MEAS_ONLY
                            } else {
                                0
                            }
                            | if (fl & SIFT_SMETA_NATIVE_V3) != 0 {
                                SIFT_F23_SCOPE_NATIVE
                            } else {
                                0
                            };
                        let tgt = if ov2 && f25_ok {
                            SIFT_F2_FMT_2_5
                        } else {
                            SIFT_F2_FMT_2_4
                        };
                        unsafe { sift_pg_col_meta_upgrade_minor(rel, tgt, cmt, err) };
                        if unsafe { (*err).status } != SiftStatus::Ok as u32 {
                            op_st = SiftStatus::ErrCorruptIndex;
                        }
                        if op_st == SiftStatus::Ok && gen_id == 0 {
                            op_st = unsafe { sift_pg_manifest_new_gen(rel, 1, &mut gen_id, err) };
                        }
                        if op_st == SiftStatus::Ok {
                            op_st = unsafe {
                                sift_rs_f2b_cow_write(rel, bld, (&raw const pw).cast(), dir, err)
                            };
                        }
                        if op_st == SiftStatus::Ok {
                            unsafe { (*bld.cast::<CDerivedBuildCow>()).cow_clean = true };
                            let mut enc_ptr: *mut c_void = ptr::null_mut();
                            op_st = unsafe {
                                sift_rs_f2b_cow_encode(dir, &mut secs[1].len, &mut enc_ptr, err)
                            };
                            if op_st == SiftStatus::Ok {
                                secs[1].data = enc_ptr;
                                let mut rd: CSiftPartDesc = unsafe { core::mem::zeroed() };
                                op_st = unsafe {
                                    sift_rs_f2b_write_sections(
                                        rel,
                                        ord,
                                        secs.as_ptr().cast(),
                                        2,
                                        gen_id,
                                        nk,
                                        (&raw mut rd).cast(),
                                        ref_out,
                                        err,
                                    )
                                };
                                if op_st == SiftStatus::Ok && !pt.is_null() {
                                    unsafe { ptr::write(pt.cast::<CSiftPartDesc>(), rd) };
                                }
                                #[cfg(feature = "testing")]
                                if op_st == SiftStatus::Ok {
                                    unsafe {
                                        sift_pg_chunk_stats_add(13, pk.phys_len);
                                        sift_pg_chunk_stats_add(7, rd.nbytes);
                                        sift_pg_debug1(
                                            c"scope derived cow write complete".as_ptr(),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            let mut tr = CScopeChunkTreeHdr::default();
            unsafe {
                pread_cb(
                    pw.arg,
                    0,
                    size_of::<CScopeChunkTreeHdr>() as u64,
                    (&raw mut tr).cast(),
                )
            };
            let hb = u64::from(extent_slots(tr.version, tr.nchunks)) * (BLCKSZ as u64);
            let rmb = if preb {
                2 * hb
            } else {
                (2 * SIFT_SCOPE_COMPACT_BYTES).min(2 * hb)
            };
            let old_has_ext = !old.is_null() && unsafe { (*old).nextents != 0 };
            if cow && (pw.len >= SIFT_SCOPE_COMPACT_BYTES.max(rmb) || old_has_ext) {
                op_st = unsafe {
                    write_root_object(
                        rel, ord, &pw, old, gen_id, nk, fl, pt, started, tr, ref_out, err,
                    )
                };
            } else if unsafe {
                sift_pg_maint_can_write_since(
                    part_cost(rel, pw.len, pk.file.is_null() && fits_inl(pw.len))
                        + storage.publication_cost,
                    true,
                    started,
                )
            } {
                op_st = unsafe { enable_meas_only(rel, fl, err) };
                if op_st == SiftStatus::Ok && tr.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
                    let tgt = if f25_ok {
                        SIFT_F2_FMT_2_5
                    } else {
                        SIFT_F2_FMT_2_4
                    };
                    unsafe {
                        sift_pg_col_meta_upgrade_minor(rel, tgt, SIFT_F25_SCOPE_OPT_SPLIT, err)
                    };
                    if unsafe { (*err).status } != SiftStatus::Ok as u32 {
                        op_st = SiftStatus::ErrCorruptIndex;
                    }
                }
                if op_st == SiftStatus::Ok && gen_id == 0 {
                    op_st = unsafe { sift_pg_manifest_new_gen(rel, 1, &mut gen_id, err) };
                }
                if op_st == SiftStatus::Ok {
                    let sec = CSiftSecInput {
                        tag: SEC_SCOPE_HDR,
                        flags: SIFT_SEC_FLAG_REQUIRED,
                        _pad0: 0,
                        data: if pk.file.is_null() {
                            pk.bytes.as_ptr().cast()
                        } else {
                            ptr::null()
                        },
                        len: pw.len,
                        inline_in_header: false,
                        _pad1: [0; 7],
                        fill: if pk.file.is_null() {
                            None
                        } else {
                            Some(file_read_fill_cb)
                        },
                        fill_arg: pk.file,
                    };
                    op_st = unsafe {
                        sift_rs_f2b_write_sections(
                            rel,
                            ord,
                            (&raw const sec).cast(),
                            1,
                            gen_id,
                            nk,
                            pt,
                            ref_out,
                            err,
                        )
                    };
                }
            }
        }
    }
    let unwind = op_st != SiftStatus::Ok;
    unsafe {
        if let Some(l) = loc.as_mut() {
            l.close(unwind, err);
        }
        pk.close(unwind, err);
    }
    op_st
}
