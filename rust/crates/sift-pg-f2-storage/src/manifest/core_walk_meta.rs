use super::{CSiftPartTailView, check_c_interrupts, page_mut, page_ref};
use crate::c::CAbiHost;
use crate::guard::opt_slice;
use crate::manifest::fsm::tree::read_list_page_copy;
use crate::manifest::rt::walk::bw_emit_blk_inner;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_f2_manifest::block_walk_ops::{
    WalkChainSpec, check_page_expect, default_known_compat, validate_meta_compat,
    validate_store_open_meta, walk_allocator_blocks, walk_check_and_decode_tail,
    walk_journal_blocks, walk_linked_chain, walk_partdir_all, walk_partlist_chain_blks,
};
use sift_f2_manifest::inspect::{
    f2_build_phase_name, f2_codec_class, io_stream_mode_policy, vm_xlog_identify,
};
use sift_f2_manifest::vm_page::{vm_page_filter_set, vm_page_redo_set_payload};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_f2_wire::page::BLCKSZ;
use sift_host::{Host, SiftError};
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
fn read_raw_page(rel: *mut HostRel, blk: u32) -> Result<[u8; BLCKSZ], SiftError> {
    let mut buf = [0u8; BLCKSZ];
    CAbiHost.read_page(sift_host::RelHandle::from_raw(rel), blk, &mut buf)?;
    Ok(buf)
}
fn finish_walk_blks(
    emit_ctx: *mut c_void,
    kind: u32,
    blks: Vec<u32>,
    res: Result<(), &'static str>,
) -> (bool, *const c_char) {
    for b in blks {
        unsafe { bw_emit_blk_inner(emit_ctx, kind, 0, b, 1) };
    }
    match res {
        Ok(()) => (true, ptr::null()),
        Err(why) => (false, cstr_of_walk_why(why)),
    }
}

pub unsafe fn sift_rs_bw_walk_chain(
    rel: *mut HostRel,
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
) -> Result<(bool, *const c_char), sift_host::SiftError> {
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
    Ok(finish_walk_blks(emit_ctx, kind, blks, res))
}

pub unsafe fn sift_rs_bw_walk_partdir(
    rel: *mut HostRel,
    emit_ctx: *mut c_void,
    dir_kind: u32,
    root_blk: u32,
    root_level: u32,
    nblocks: u32,
) -> Result<(Vec<SiftPartitionEntry>, bool, *const c_char), sift_host::SiftError> {
    unsafe {
        match walk_partdir_all(root_blk, root_level, nblocks, |blk| read_raw_page(rel, blk))? {
            Ok(walked) => {
                for b in walked.dir_blks {
                    bw_emit_blk_inner(emit_ctx, dir_kind, 0, b, 1);
                }
                Ok((walked.entries, true, ptr::null()))
            }
            Err(why) => Ok((Vec::new(), false, cstr_of_walk_why(why))),
        }
    }
}

pub unsafe fn sift_rs_bw_walk_partlist(
    rel: *mut HostRel,
    emit_ctx: *mut c_void,
    list_kind: u32,
    manifest_blk: u32,
    part_id: u64,
    entry_nparts: u32,
    nblocks: u32,
) -> Result<(bool, *const c_char), sift_host::SiftError> {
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
    Ok(finish_walk_blks(emit_ctx, list_kind, blks, res))
}
pub unsafe fn sift_rs_bw_read_tail(
    rel: *mut HostRel,
    blk: u32,
    part_id: u32,
    nblocks: u32,
) -> Result<(Option<CSiftPartTailView>, *const c_char), sift_host::SiftError> {
    if blk >= nblocks {
        return Ok((
            None,
            cstr_of_walk_why("a page reference lies past the end of the file"),
        ));
    }
    let page = read_raw_page(rel, blk)?;
    match walk_check_and_decode_tail(&page, blk, part_id) {
        Ok(v) => Ok((Some(CSiftPartTailView::from(v)), ptr::null())),
        Err(why) => Ok((None, cstr_of_walk_why(why))),
    }
}
pub unsafe fn sift_rs_bw_walk_journal(
    rel: *mut HostRel,
    emit_ctx: *mut c_void,
    jrnl_kind: u32,
    jrnl_blk: u32,
    nblocks: u32,
) -> Result<(bool, *const c_char), sift_host::SiftError> {
    if jrnl_blk == sift_host::BlockNo::INVALID.as_u32() {
        return Ok((true, ptr::null()));
    }
    if jrnl_blk >= nblocks {
        return Ok((
            false,
            cstr_of_walk_why("a page reference lies past the end of the file"),
        ));
    }
    let page = read_raw_page(rel, jrnl_blk)?;
    let (blks, res) = match walk_journal_blocks(&page, jrnl_blk) {
        Ok(blks) => (blks, Ok(())),
        Err(why) => (Vec::new(), Err(why)),
    };
    Ok(finish_walk_blks(emit_ctx, jrnl_kind, blks, res))
}
/* ---- Metapage & Page Expect FFI (`meta.c`) ---- */
pub unsafe fn sift_rs_f2_check_page_expect(
    page: *const u8,
    expect_type: u16,
    expect_gen: u64,
    expect_part_id: u32,
    part_id_any: u32,
) -> i32 {
    let Ok(buf) = (unsafe { page_ref(page, "sift_rs_f2_check_page_expect") }) else {
        return 1;
    };
    match check_page_expect(buf, expect_type, expect_gen, expect_part_id, part_id_any) {
        Ok(()) => 0,
        Err(true) => 1,
        Err(false) => 2,
    }
}
pub unsafe fn sift_rs_f2_validate_store_meta(
    page: *const u8,
    am_kind: u16,
    min_size: usize,
    for_write: bool,
    rel_name: *const c_char,
    is_table: bool,
    index_ident: *const c_char,
) -> Result<(), sift_host::SiftError> {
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
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_rs_f2_check_meta_compat(
    rel_name: *const c_char,
    compat_flags: u64,
    ro_compat_flags: u64,
    known_compat: u64,
    for_write: bool,
) -> Result<(), sift_host::SiftError> {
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
}
/* ---- Progress and VM Xlog FFI (`progress.c`, `vm_xlog.c`) ---- */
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
pub(crate) unsafe fn sift_rs_vm_filter_set(
    page: *const u8,
    word_idx: *const u16,
    bit_or: *const u64,
    nwords: i32,
    idx_dst: &mut [u16],
    bits_dst: &mut [u64],
) -> (i32, bool) {
    unsafe {
        let n = nwords.max(0) as usize;
        let Ok(buf) = page_ref(page, "sift_rs_vm_filter_set") else {
            return (0, false);
        };
        let (f_idx, f_bits, blank) =
            vm_page_filter_set(buf, opt_slice(word_idx, n), opt_slice(bit_or, n));
        let cnt = f_idx.len().min(idx_dst.len()).min(bits_dst.len());
        idx_dst[..cnt].copy_from_slice(&f_idx[..cnt]);
        bits_dst[..cnt].copy_from_slice(&f_bits[..cnt]);
        (cnt as i32, blank)
    }
}
pub(crate) unsafe fn sift_rs_vm_redo_set(
    page: *mut u8,
    nwords: u16,
    payload: *const u8,
    payload_len: usize,
) -> i32 {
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

pub unsafe fn sift_rs_bw_walk_allocator(
    rel: *mut HostRel,
    emit_ctx: *mut c_void,
    root_page: *const u8,
    nblocks: u32,
    walk_free: bool,
    kind_struct: u32,
    kind_list: u32,
    kind_free: u32,
    kind_slab_free: u32,
) -> Result<(u32, u32), sift_host::SiftError> {
    unsafe {
        let rbuf = page_ref(root_page, "sift_rs_bw_walk_allocator")?;
        let out = walk_allocator_blocks(
            rbuf,
            nblocks,
            walk_free,
            |blk| read_raw_page(rel, blk),
            |blk, cls| {
                let mut buf = [0u8; BLCKSZ];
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
        for (start, nb) in out.struct_extents {
            bw_emit_blk_inner(emit_ctx, kind_struct, 0, start, nb);
        }
        for blk in out.list_pages {
            bw_emit_blk_inner(emit_ctx, kind_list, 0, blk, 1);
        }
        for (start, nb) in out.free_extents {
            bw_emit_blk_inner(emit_ctx, kind_free, 0, start, nb);
        }
        for (start, nb) in out.slab_free_runs {
            bw_emit_blk_inner(emit_ctx, kind_slab_free, 0, start, nb);
        }
        Ok((out.pool_lo, out.pool_mask))
    }
}
pub extern "C" fn sift_rs_f2_codec_class(enc: u16) -> u32 {
    f2_codec_class(enc)
}
pub fn sift_rs_ios_mode_policy(mode: u32, nblocks: u64, nbuffers: i32) -> (u8, bool, u8) {
    io_stream_mode_policy(mode, nblocks, nbuffers)
}
