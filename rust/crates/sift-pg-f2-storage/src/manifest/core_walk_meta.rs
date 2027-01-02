use super::{CSiftPartTailView, check_c_interrupts};
use crate::c::CAbiHost;
use crate::f2::manifest::edit::Lock;
use crate::f2::manifest::page::Page;
use crate::manifest::fsm::rt::read_list_page;
use crate::manifest::rt::walk::{CSiftF2BlockWalk, emit_one};
use core::ffi::c_char;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_manifest::block_walk_ops::{
    WalkChainSpec, walk_allocator_blocks, walk_check_and_decode_tail, walk_journal_blocks, walk_linked_chain,
    walk_partdir_all, walk_partlist_chain_blks,
};
use sift_f2_manifest::inspect::{f2_build_phase_name, f2_codec_class, io_stream_mode_policy, vm_xlog_identify};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_f2_wire::page::BLCKSZ;
use sift_host::Host as _;
use sift_host::SiftError;
fn read_raw_page(rel: &HostRel, blk: u32) -> Result<[u8; BLCKSZ], SiftError> {
    let mut buf = [0u8; BLCKSZ];
    CAbiHost.read_page(sift_host::RelHandle::from_raw(rel.as_ptr()), blk, &mut buf)?;
    Ok(buf)
}
fn finish_walk_blks(
    walk: &mut CSiftF2BlockWalk<'_>,
    kind: u32,
    blks: Vec<u32>,
    res: Result<(), &'static str>,
) -> Option<&'static str> {
    for b in blks {
        emit_one(walk, kind, 0, b, 1);
    }
    res.err()
}

pub fn sift_rs_bw_walk_chain(
    rel: &HostRel,
    walk: &mut CSiftF2BlockWalk<'_>,
    kind: u32,
    head: u32,
    nblocks: u32,
    page_type: u16,
    magic: u32,
    verify_sum: bool,
    link_off: u32,
    flags_off: i32,
    unsupported: u16,
) -> Result<Option<&'static str>, SiftError> {
    let spec = WalkChainSpec {
        page_type,
        magic,
        verify_sum,
        link_off: link_off as usize,
        flags_off: (flags_off >= 0).then_some(flags_off as usize),
        unsupported_flags: unsupported,
    };
    let mut blks = Vec::new();
    let res = walk_linked_chain(head, nblocks, spec, |blk| read_raw_page(rel, blk), check_c_interrupts, &mut blks)?;
    Ok(finish_walk_blks(walk, kind, blks, res))
}

pub fn sift_rs_bw_walk_partdir(
    rel: &HostRel,
    walk: &mut CSiftF2BlockWalk<'_>,
    dir_kind: u32,
    root_blk: u32,
    root_level: u32,
    nblocks: u32,
) -> Result<Result<Vec<SiftPartitionEntry>, &'static str>, SiftError> {
    Ok(walk_partdir_all(root_blk, root_level, nblocks, |blk| read_raw_page(rel, blk))?.map(|walked| {
        for b in walked.dir_blks {
            emit_one(walk, dir_kind, 0, b, 1);
        }
        walked.entries
    }))
}
pub fn sift_rs_bw_walk_partlist(
    rel: &HostRel,
    walk: &mut CSiftF2BlockWalk<'_>,
    list_kind: u32,
    manifest_blk: u32,
    part_id: u64,
    entry_nparts: u32,
    nblocks: u32,
) -> Result<Option<&'static str>, SiftError> {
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
    Ok(finish_walk_blks(walk, list_kind, blks, res))
}
pub(crate) const PAGE_PAST_EOF: &str = "a page reference lies past the end of the file";
pub fn sift_rs_bw_read_tail(
    rel: &HostRel,
    blk: u32,
    part_id: u32,
    nblocks: u32,
) -> Result<Result<CSiftPartTailView, &'static str>, SiftError> {
    if blk >= nblocks {
        return Ok(Err(PAGE_PAST_EOF));
    }
    let page = read_raw_page(rel, blk)?;
    Ok(walk_check_and_decode_tail(&page, blk, part_id).map(CSiftPartTailView::from))
}
pub fn sift_rs_bw_walk_journal(
    rel: &HostRel,
    walk: &mut CSiftF2BlockWalk<'_>,
    jrnl_kind: u32,
    jrnl_blk: u32,
    nblocks: u32,
) -> Result<Option<&'static str>, SiftError> {
    if jrnl_blk == sift_host::BlockNo::INVALID.as_u32() {
        return Ok(None);
    }
    if jrnl_blk >= nblocks {
        return Ok(Some(PAGE_PAST_EOF));
    }
    let page = read_raw_page(rel, jrnl_blk)?;
    let (blks, res) = match walk_journal_blocks(&page, jrnl_blk) {
        Ok(blks) => (blks, Ok(())),
        Err(why) => (Vec::new(), Err(why)),
    };
    Ok(finish_walk_blks(walk, jrnl_kind, blks, res))
}
/* ---- Metapage & Page Expect FFI (`meta.c`) ---- */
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

pub(crate) fn sift_rs_bw_walk_allocator(
    rel: &HostRel,
    root_page: &Page,
    nblocks: u32,
    walk_free: bool,
) -> Result<sift_f2_manifest::block_walk_ops::AllocatorWalkOutput, sift_host::SiftError> {
    walk_allocator_blocks(
        root_page,
        nblocks,
        walk_free,
        |blk| read_raw_page(rel, blk),
        |blk, cls| Ok(**read_list_page(rel, blk, cls, Lock::Share)?.page()),
        || {
            if CAbiHost.interrupt_pending() {
                CAbiHost.check_interrupts_slow()?;
            }
            Ok(())
        },
    )
}
pub extern "C" fn sift_rs_f2_codec_class(enc: u16) -> u32 {
    f2_codec_class(enc)
}
pub fn sift_rs_ios_mode_policy(mode: u32, nblocks: u64, nbuffers: i32) -> (u8, bool, u8) {
    io_stream_mode_policy(mode, nblocks, nbuffers)
}
