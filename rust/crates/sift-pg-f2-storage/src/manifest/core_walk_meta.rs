//! Thin C-ABI FFI shims backed by `#![forbid(unsafe_code)]`
//! `sift_f2_manifest::{block_walk_ops,inspect_ops,vm_page}` for
//! `src/core/f2/{block_walk.c,inspect.c,meta.c,vm_xlog.c,progress.c}`.

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::block_walk_ops::{
    WalkChainSpec, check_page_expect, default_known_compat, validate_meta_compat,
    validate_store_open_meta, walk_allocator_blocks, walk_check_and_decode_tail,
    walk_journal_blocks, walk_linked_chain, walk_partdir_all, walk_partlist_chain_blks,
};
use sift_f2_manifest::inspect_ops::{
    f2_build_phase_name, f2_codec_class, io_stream_mode_policy, vm_xlog_identify,
};
use sift_f2_manifest::vm_page::{vm_page_filter_set, vm_page_redo_set_payload};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_f2_wire::page::BLCKSZ;
use sift_host::{Host, SiftError};

use crate::c_host::CAbiHost;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use super::fsm_rt_r3::read_list_page_copy;
use super::rt_walk::bw_emit_blk_inner;
use super::{CSiftPartTailView, check_c_interrupts, page_mut, page_ref, req_mut};

fn cstr_of_walk_why(why: &'static str) -> *const c_char {
    match why {
        "a chain page is not what its link says, or the chain loops" => {
            c"a chain page is not what its link says, or the chain loops".as_ptr()
        }
        "a page reference lies past the end of the file" => {
            c"a page reference lies past the end of the file".as_ptr()
        }
        "a chain is a shard directory" => c"a chain is a shard directory".as_ptr(),
        "the directory of the partitions has more levels than the format" => {
            c"the directory of the partitions has more levels than the format".as_ptr()
        }
        "a part list chain loops" => c"a part list chain loops".as_ptr(),
        "a part list page is not the partition's" => {
            c"a part list page is not the partition's".as_ptr()
        }
        "a partition lists other parts than its entry counts" => {
            c"a partition lists other parts than its entry counts".as_ptr()
        }
        "a partition tail page is damaged" => c"a partition tail page is damaged".as_ptr(),
        "the key journal header is not what the metapage says" => {
            c"the key journal header is not what the metapage says".as_ptr()
        }
        "a directory page does not match its level or its entry count" => {
            c"a directory page does not match its level or its entry count".as_ptr()
        }
        _ => c"a page is not what its reference says".as_ptr(),
    }
}

fn read_raw_page(rel: *mut c_void, blk: u32) -> Result<[u8; BLCKSZ], SiftError> {
    let mut buf = [0u8; BLCKSZ];
    CAbiHost.read_page(
        sift_host::RelHandle::from_raw(rel.cast::<sift_abi::HostRel>()),
        blk,
        &mut buf,
    )?;
    Ok(buf)
}

fn finish_walk_blks(
    emit_ctx: *mut c_void,
    kind: u32,
    blks: Vec<u32>,
    res: Result<(), &'static str>,
    ok_dst: &mut bool,
    why_dst: &mut *const c_char,
) {
    for b in blks {
        // SAFETY: `emit_ctx` is a valid C `SiftF2BlockWalk *`.
        unsafe { bw_emit_blk_inner(emit_ctx, kind, 0, b, 1) };
    }
    match res {
        Ok(()) => {
            *ok_dst = true;
            *why_dst = ptr::null();
        }
        Err(why) => {
            *ok_dst = false;
            *why_dst = cstr_of_walk_why(why);
        }
    }
}

/// Walks a linked chain (`walk_chain` in `block_walk.c`) and emits each page via `sift_bw_emit_blk`.
///
/// # Safety
/// `rel`, `emit_ctx`, `out_ok`, `out_why`, `err` valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_bw_walk_chain(
    rel: *mut c_void,
    emit_ctx: *mut c_void,
    kind: u32,
    head: u32,
    nblocks: u32,
    page_type: u16,
    magic: u32,
    verify_sum: bool,
    link_off: u32,
    flags_off: i32,
    unsupported: u16,
    out_ok: *mut bool,
    out_why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid output pointers.
        let (ok_dst, why_dst) = unsafe {
            (
                req_mut(out_ok, "sift_rs_bw_walk_chain")?,
                req_mut(out_why, "sift_rs_bw_walk_chain")?,
            )
        };
        let spec = WalkChainSpec {
            page_type,
            magic,
            verify_sum,
            link_off: link_off as usize,
            flags_off: (flags_off >= 0).then_some(flags_off as usize),
            unsupported_flags: unsupported,
        };
        let mut blks = Vec::new();
        let res = walk_linked_chain(
            head,
            nblocks,
            spec,
            |blk| read_raw_page(rel, blk),
            check_c_interrupts,
            &mut blks,
        )?;
        finish_walk_blks(emit_ctx, kind, blks, res, ok_dst, why_dst);
        Ok(())
    })
}

/// Walks the `PartDir` tree (`walk_tree` in `block_walk.c`), emitting dir blocks and returning
/// a Rust-owned `SiftPartitionEntry` array (freed via `sift_rs_bw_free_entries`).
///
/// # Safety
/// `rel`, `emit_ctx`, `out_entries`, `out_n`, `out_ok`, `out_why`, `err` valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_bw_walk_partdir(
    rel: *mut c_void,
    emit_ctx: *mut c_void,
    dir_kind: u32,
    root_blk: u32,
    root_level: u32,
    nblocks: u32,
    out_entries: *mut *mut SiftPartitionEntry,
    out_n: *mut i32,
    out_ok: *mut bool,
    out_why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid output pointers.
        let (Some(e_dst), Some(n_dst), Some(ok_dst), Some(why_dst)) = (
            unsafe { out_entries.as_mut() },
            unsafe { out_n.as_mut() },
            unsafe { out_ok.as_mut() },
            unsafe { out_why.as_mut() },
        ) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_bw_walk_partdir: null output".to_owned(),
            });
        };
        match walk_partdir_all(root_blk, root_level, nblocks, |blk| read_raw_page(rel, blk))? {
            Ok(mut walked) => {
                for b in walked.dir_blks {
                    // SAFETY: `emit_ctx` is a valid C `SiftF2BlockWalk *`.
                    unsafe { bw_emit_blk_inner(emit_ctx, dir_kind, 0, b, 1) };
                }
                walked.entries.shrink_to_fit();
                let len = walked.entries.len();
                let p = if len == 0 {
                    ptr::null_mut()
                } else {
                    let raw = walked.entries.as_mut_ptr();
                    core::mem::forget(walked.entries);
                    raw
                };
                *e_dst = p;
                *n_dst = len as i32;
                *ok_dst = true;
                *why_dst = ptr::null();
            }
            Err(why) => {
                *e_dst = ptr::null_mut();
                *n_dst = 0;
                *ok_dst = false;
                *why_dst = cstr_of_walk_why(why);
            }
        }
        Ok(())
    })
}

/// Frees the partition-entry array returned by `sift_rs_bw_walk_partdir`.
///
/// # Safety
/// `(ptr, n)` must have been returned by `sift_rs_bw_walk_partdir`.
pub unsafe extern "C" fn sift_rs_bw_free_entries(ptr: *mut SiftPartitionEntry, n: i32) {
    if !ptr.is_null() && n > 0 {
        let len = n as usize;
        // SAFETY: allocated with `Vec::shrink_to_fit` in `sift_rs_bw_walk_partdir`.
        let _ = unsafe { Vec::from_raw_parts(ptr, len, len) };
    }
}

/// Walks a partition's `PartList` chain (`walk_partition` partlist loop in `block_walk.c`).
///
/// # Safety
/// `rel`, `emit_ctx`, `out_ok`, `out_why`, `err` valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_bw_walk_partlist(
    rel: *mut c_void,
    emit_ctx: *mut c_void,
    list_kind: u32,
    manifest_blk: u32,
    part_id: u64,
    entry_nparts: u32,
    nblocks: u32,
    out_ok: *mut bool,
    out_why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid output pointers.
        let (ok_dst, why_dst) = unsafe {
            (
                req_mut(out_ok, "sift_rs_bw_walk_partlist")?,
                req_mut(out_why, "sift_rs_bw_walk_partlist")?,
            )
        };
        let mut blks = Vec::new();
        let res = walk_partlist_chain_blks(
            manifest_blk,
            part_id,
            entry_nparts,
            nblocks,
            |blk| read_raw_page(rel, blk),
            check_c_interrupts,
            &mut blks,
        )?;
        finish_walk_blks(emit_ctx, list_kind, blks, res, ok_dst, why_dst);
        Ok(())
    })
}

/// Reads, validates, and decodes a `PartTail` page during block walk (`block_walk.c`).
///
/// # Safety
/// `rel`, `out_tv`, `out_ok`, `out_why`, `err` valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_bw_read_tail(
    rel: *mut c_void,
    blk: u32,
    part_id: u32,
    nblocks: u32,
    out_tv: *mut CSiftPartTailView,
    out_ok: *mut bool,
    out_why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid output pointers.
        let (tv_dst, ok_dst, why_dst) = unsafe {
            (
                req_mut(out_tv, "sift_rs_bw_read_tail")?,
                req_mut(out_ok, "sift_rs_bw_read_tail")?,
                req_mut(out_why, "sift_rs_bw_read_tail")?,
            )
        };
        if blk >= nblocks {
            *ok_dst = false;
            *why_dst = cstr_of_walk_why("a page reference lies past the end of the file");
            return Ok(());
        }
        let page = read_raw_page(rel, blk)?;
        match walk_check_and_decode_tail(&page, blk, part_id) {
            Ok(v) => {
                *tv_dst = CSiftPartTailView::from(v);
                *ok_dst = true;
                *why_dst = ptr::null();
            }
            Err(why) => {
                *ok_dst = false;
                *why_dst = cstr_of_walk_why(why);
            }
        }
        Ok(())
    })
}

/// Reads and emits KeyJournal blocks during block walk (`walk_journal` in `block_walk.c`).
///
/// # Safety
/// `rel`, `emit_ctx`, `out_ok`, `out_why`, `err` valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_bw_walk_journal(
    rel: *mut c_void,
    emit_ctx: *mut c_void,
    jrnl_kind: u32,
    jrnl_blk: u32,
    nblocks: u32,
    out_ok: *mut bool,
    out_why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid output pointers.
        let (ok_dst, why_dst) = unsafe {
            (
                req_mut(out_ok, "sift_rs_bw_walk_journal")?,
                req_mut(out_why, "sift_rs_bw_walk_journal")?,
            )
        };
        if jrnl_blk == sift_host::BlockNo::INVALID.as_u32() {
            *ok_dst = true;
            *why_dst = ptr::null();
            return Ok(());
        }
        if jrnl_blk >= nblocks {
            *ok_dst = false;
            *why_dst = cstr_of_walk_why("a page reference lies past the end of the file");
            return Ok(());
        }
        let page = read_raw_page(rel, jrnl_blk)?;
        let (blks, res) = match walk_journal_blocks(&page, jrnl_blk) {
            Ok(blks) => (blks, Ok(())),
            Err(why) => (Vec::new(), Err(why)),
        };
        finish_walk_blks(emit_ctx, jrnl_kind, blks, res, ok_dst, why_dst);
        Ok(())
    })
}

/* ---- Metapage & Page Expect FFI (`meta.c`) ---- */

/// Checks `sift_page_expect_snap`: returns `0` OK, `1` bad layout, `2` opaque mismatch.
///
/// # Safety
/// `page` points to `BLCKSZ` readable bytes.
pub unsafe extern "C" fn sift_rs_f2_check_page_expect(
    page: *const u8,
    expect_type: u16,
    expect_gen: u64,
    expect_part_id: u32,
    part_id_any: u32,
) -> i32 {
    // SAFETY: caller provides a readable `BLCKSZ` page.
    let Ok(buf) = (unsafe { page_ref(page, "sift_rs_f2_check_page_expect") }) else {
        return 1;
    };
    match check_page_expect(buf, expect_type, expect_gen, expect_part_id, part_id_any) {
        Ok(()) => 0,
        Err(true) => 1,
        Err(false) => 2,
    }
}

/// Validates Block 0 metapage headers, CRC32C, version, and compat flags (`sift_store_open_meta`).
///
/// # Safety
/// `page` points to `BLCKSZ` readable bytes; `rel_name` and `index_ident` are NUL-terminated C strings.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2_validate_store_meta(
    page: *const u8,
    am_kind: u16,
    min_size: usize,
    for_write: bool,
    rel_name: *const c_char,
    is_table: bool,
    index_ident: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes readable `BLCKSZ` buffer and valid NUL-terminated C strings.
        let (buf, rname, ident) = unsafe {
            let buf = page_ref(page, "sift_rs_f2_validate_store_meta")?;
            let rname = if rel_name.is_null() {
                ""
            } else {
                CStr::from_ptr(rel_name).to_str().unwrap_or("")
            };
            let ident = if index_ident.is_null() {
                ""
            } else {
                CStr::from_ptr(index_ident).to_str().unwrap_or("")
            };
            (buf, rname, ident)
        };
        validate_store_open_meta(
            buf,
            am_kind,
            min_size,
            default_known_compat(),
            for_write,
            rname,
            is_table,
            ident,
        )
    })
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Validates compat/ro_compat bitmasks (`sift_meta_check_compat` in `meta.c`).
///
/// # Safety
/// `rel_name` is a NUL-terminated C string; `err` is null or writable.
pub(crate) unsafe fn sift_rs_f2_check_meta_compat(
    rel_name: *const c_char,
    compat_flags: u64,
    ro_compat_flags: u64,
    known_compat: u64,
    for_write: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes a valid NUL-terminated C string when non-null.
        let rname = unsafe {
            if rel_name.is_null() {
                ""
            } else {
                CStr::from_ptr(rel_name).to_str().unwrap_or("")
            }
        };
        validate_meta_compat(
            rname,
            compat_flags,
            ro_compat_flags,
            known_compat,
            for_write,
        )
    })
}

/* ---- Progress and VM Xlog FFI (`progress.c`, `vm_xlog.c`) ---- */

/// Live `sift_f2_ambuildphasename` backed by `f2_build_phase_name`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_ambuildphasename(phase: i64) -> *const c_char {
    match f2_build_phase_name(phase) {
        Some("initializing") => c"initializing".as_ptr(),
        Some("sampling schema and key order") => c"sampling schema and key order".as_ptr(),
        Some("scanning table") => c"scanning table".as_ptr(),
        Some("writing parts") => c"writing parts".as_ptr(),
        Some("building scope summaries") => c"building scope summaries".as_ptr(),
        Some("installing change tracking") => c"installing change tracking".as_ptr(),
        _ => ptr::null(),
    }
}

/// Returns `rm_identify` name for a `SIFT_XLOG_*` opcode (`vm_identify` in `vm_xlog.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_vm_identify(info: u8) -> *const c_char {
    match vm_xlog_identify(info) {
        Some("VM_SET") => c"VM_SET".as_ptr(),
        Some("VM_CLEAR") => c"VM_CLEAR".as_ptr(),
        Some("CD_APPEND") => c"CD_APPEND".as_ptr(),
        Some("CD_APPEND_ONE") => c"CD_APPEND_ONE".as_ptr(),
        Some("L0_APPEND") => c"L0_APPEND".as_ptr(),
        Some("PD_APPEND") => c"PD_APPEND".as_ptr(),
        Some("MF_INIT") => c"MF_INIT".as_ptr(),
        Some("STRUCT_REUSE") => c"STRUCT_REUSE".as_ptr(),
        Some("PART_TAIL_SET") => c"PART_TAIL_SET".as_ptr(),
        Some("CDDIR_APPEND") => c"CDDIR_APPEND".as_ptr(),
        _ => ptr::null(),
    }
}

/// Filters `(word_idx, bit_or)` to changed words on `page` (`sift_vm_apply_set` in `vm_xlog.c`).
///
/// # Safety
/// `page` is readable `BLCKSZ`; `word_idx`/`bit_or` hold `nwords` entries; `out_idx`/`out_bits`
/// hold `nwords` writable slots; `out_blank` writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_vm_filter_set(
    page: *const u8,
    word_idx: *const u16,
    bit_or: *const u64,
    nwords: i32,
    out_idx: *mut u16,
    out_bits: *mut u64,
    out_blank: *mut bool,
) -> i32 {
    let n = nwords.max(0) as usize;
    // SAFETY: caller provides readable `BLCKSZ` page and `n`-element input/output slices.
    let (buf, idx_in, bits_in) = unsafe {
        let Ok(buf) = page_ref(page, "sift_rs_vm_filter_set") else {
            return 0;
        };
        (buf, opt_slice(word_idx, n), opt_slice(bit_or, n))
    };
    let (f_idx, f_bits, blank) = vm_page_filter_set(buf, idx_in, bits_in);
    // SAFETY: caller provides writable `out_blank`, `out_idx[0..n]`, and `out_bits[0..n]`.
    let cnt = unsafe {
        if let Some(b_dst) = out_blank.as_mut() {
            *b_dst = blank;
        }
        let idx_dst = opt_slice_mut(out_idx, n);
        let bits_dst = opt_slice_mut(out_bits, n);
        let cnt = f_idx.len().min(idx_dst.len()).min(bits_dst.len());
        idx_dst[..cnt].copy_from_slice(&f_idx[..cnt]);
        bits_dst[..cnt].copy_from_slice(&f_bits[..cnt]);
        cnt
    };
    cnt as i32
}

/// Unpacks and applies a `SIFT_XLOG_VM_SET` payload onto `page` (`redo_set` in `vm_xlog.c`).
/// Returns `0` on success, else `bad_word + 1` (or `u16::MAX as i32 + 1` on bad length).
///
/// # Safety
/// `page` is writable `BLCKSZ`; `payload` holds `payload_len` readable bytes.
pub(crate) unsafe fn sift_rs_vm_redo_set(
    page: *mut u8,
    nwords: u16,
    payload: *const u8,
    payload_len: usize,
) -> i32 {
    // SAFETY: caller provides writable `BLCKSZ` page and readable `payload`.
    let (buf, bytes) = unsafe {
        let Ok(buf) = page_mut(page, "sift_rs_vm_redo_set") else {
            return i32::from(u16::MAX) + 1;
        };
        (buf, opt_slice(payload, payload_len))
    };
    match vm_page_redo_set_payload(buf, usize::from(nwords), bytes) {
        Ok(()) => 0,
        Err(bad) => i32::from(bad) + 1,
    }
}

/// Walks the FSM root, slab chain, free/quarantine/struct lists, and slab free runs
/// (`walk_allocator` in `block_walk.c`), emitting every block via `sift_bw_emit_blk`.
///
/// # Safety
/// `rel`, `emit_ctx`, `root_page` (BLCKSZ), `out_pool_lo`, `out_pool_mask`, `err` valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_bw_walk_allocator(
    rel: *mut c_void,
    emit_ctx: *mut c_void,
    root_page: *const u8,
    nblocks: u32,
    walk_free: bool,
    kind_struct: u32,
    kind_list: u32,
    kind_free: u32,
    kind_slab_free: u32,
    out_pool_lo: *mut u32,
    out_pool_mask: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a readable `BLCKSZ` root page and writable outputs.
        let (rbuf, lo_dst, mask_dst) = unsafe {
            let rbuf = page_ref(root_page, "sift_rs_bw_walk_allocator")?;
            let (Some(lo), Some(mask)) = (out_pool_lo.as_mut(), out_pool_mask.as_mut()) else {
                return Err(SiftError::InvalidParam {
                    msg: "sift_rs_bw_walk_allocator: null output".to_owned(),
                });
            };
            (rbuf, lo, mask)
        };
        let out = walk_allocator_blocks(
            rbuf,
            nblocks,
            walk_free,
            |blk| read_raw_page(rel, blk),
            |blk, cls| {
                let mut buf = [0u8; BLCKSZ];
                // SAFETY: `rel` is a valid `Relation` and `buf` is writable `BLCKSZ`.
                read_list_page_copy(rel, blk, core::ffi::c_int::from(cls), &mut buf)?;
                Ok(buf)
            },
            || {
                if CAbiHost.interrupt_pending() {
                    CAbiHost.check_interrupts_slow()?;
                }
                Ok(())
            },
        )?;
        *lo_dst = out.pool_lo;
        *mask_dst = out.pool_mask;
        for (start, nb) in out.struct_extents {
            // SAFETY: `emit_ctx` is a valid C `SiftF2BlockWalk *`.
            unsafe { bw_emit_blk_inner(emit_ctx, kind_struct, 0, start, nb) };
        }
        for blk in out.list_pages {
            // SAFETY: `emit_ctx` is a valid C `SiftF2BlockWalk *`.
            unsafe { bw_emit_blk_inner(emit_ctx, kind_list, 0, blk, 1) };
        }
        for (start, nb) in out.free_extents {
            // SAFETY: `emit_ctx` is a valid C `SiftF2BlockWalk *`.
            unsafe { bw_emit_blk_inner(emit_ctx, kind_free, 0, start, nb) };
        }
        for (start, nb) in out.slab_free_runs {
            // SAFETY: `emit_ctx` is a valid C `SiftF2BlockWalk *`.
            unsafe { bw_emit_blk_inner(emit_ctx, kind_slab_free, 0, start, nb) };
        }
        Ok(())
    })
}

/// Maps granule chunk encoding (`ref->enc`) to `SiftF2CodecClass` (`progress.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_codec_class(enc: u16) -> u32 {
    f2_codec_class(enc)
}

/// Computes `ReadStream` policy for `io_stream.c:begin`.
///
/// # Safety
/// Output pointers must be writable.
pub unsafe extern "C" fn sift_rs_ios_mode_policy(
    mode: u32,
    nblocks: u64,
    nbuffers: i32,
    out_flag_kind: *mut u8,
    out_paced: *mut bool,
    out_strat_kind: *mut u8,
) {
    let (fk, paced, sk) = io_stream_mode_policy(mode, nblocks, nbuffers);
    // SAFETY: caller passes valid optional writable outputs.
    unsafe {
        if let Some(d) = out_flag_kind.as_mut() {
            *d = fk;
        }
        if let Some(d) = out_paced.as_mut() {
            *d = paced;
        }
        if let Some(d) = out_strat_kind.as_mut() {
            *d = sk;
        }
    }
}
