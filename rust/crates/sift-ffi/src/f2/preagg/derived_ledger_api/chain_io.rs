//! Legacy F2.0 derived link chain read/write and atomic ledger publish
//! orchestration, replacing ~310 LOC previously in `src/host_pg/f2_derived_pg.c`.

use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_check_kind;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_ledger_crash_and_phase;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_read_link_page_raw;

#[inline]
unsafe fn sift_host_derived_run_with_try_post(
    body: unsafe extern "C" fn(*mut c_void),
    on_catch_pre: unsafe extern "C" fn(*mut c_void),
    on_catch_post: unsafe extern "C" fn(*mut c_void),
    ctx: *mut c_void,
) {
    unsafe {
        crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_run_with_try_post(
            body,
            Some(on_catch_pre),
            Some(on_catch_post),
            ctx,
        )
    }
}
#[inline]
unsafe fn sift_host_derived_meta_xlog_begin(
    index: *mut c_void,
    xlog_out: *mut CXlogBuf,
    horizon_out: *mut u64,
) -> *mut u8 {
    unsafe {
        crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_meta_xlog_begin(
            index,
            xlog_out.cast(),
            horizon_out,
        )
    }
}
use crate::f2::manifest::core_io_ops::sift_page_seal;
use crate::f2::manifest::fsm_rt_release::sift_fsm_meta_pool_drain;
use crate::f2::manifest::rt_io_meta::sift_f2_track_metadata;
use crate::maint_pg_ffi::runtime_loops::sift_maint_step_active;

#[inline]
unsafe fn sift_f2_chain_read(rel: *mut c_void, head: u32, spec: *const CChainReadSpec) {
    unsafe { crate::f2::manifest::rt_bulk::sift_f2_chain_read(rel, head, spec.cast()) }
}
#[inline]
unsafe fn sift_f2_chain_write(rel: *mut c_void, spec: *const CChainSpec) -> u32 {
    unsafe { crate::f2::manifest::rt_bulk::sift_f2_chain_write(rel, spec.cast()) }
}
#[inline]
unsafe fn sift_page_init_part(img: *mut u8, ptype: c_int, pgen: u64, part_id: u32) {
    unsafe { crate::f2::manifest::rt_io_meta::sift_page_init_part(img, ptype as _, pgen, part_id) }
}
#[inline]
unsafe fn sift_uncommitted_guard_alloc_meta(guard: *mut c_void, rel: *mut c_void) -> u32 {
    unsafe { crate::f2::manifest::fsm_entry::sift_uncommitted_guard_alloc_meta(guard.cast(), rel) }
}
#[inline]
unsafe fn sift_scope_plan_synopsis_build(
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
    out: *mut CScopePlanSynopsisBuf,
) -> bool {
    unsafe {
        crate::f2::scope::store::io_api::sift_scope_plan_synopsis_build(
            index,
            ledger.cast(),
            out.cast(),
        )
    }
}
#[inline]
unsafe fn sift_scope_plan_synopsis_apply(
    page: *mut u8,
    syn: *const CScopePlanSynopsisBuf,
    has_syn: bool,
) {
    unsafe {
        crate::f2::scope::store::io_api::sift_scope_plan_synopsis_apply(
            page.cast(),
            syn.cast(),
            has_syn,
        )
    }
}
#[inline]
unsafe fn sift_xlog_done(x: *mut CXlogBuf) {
    unsafe { crate::f2::manifest::rt_io_meta::sift_xlog_done(x.cast()) }
}
use crate::f2::manifest::fsm_release_guard::sift_uncommitted_guard_disarm;
use crate::f2::manifest::fsm_release_guard::sift_uncommitted_guard_finish;
use crate::f2::manifest::fsm_release_guard::sift_uncommitted_guard_init;
use crate::f2::preagg::inline_compat::preagg_cost_synopsis_may_carry as sift_preagg_cost_synopsis_may_carry;
use crate::f2::preagg::inline_compat::sift_f2d_f24_ext_write_allowed as sift_f24_ext_write_allowed;
use crate::f2::preagg::inline_compat::sift_host_f25_write_allowed as sift_f25_write_allowed;
use crate::f2::scope::store::plan_synopsis::sift_scope_plan_synopsis_decode;
use crate::r3_apc_ffi::bsort::sift_bsort_end;
use crate::r3_core_ffi::meta_peek::sift_meta_memo_inval;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;

use sift_abi::format::{SIFT_F2_FMT_2_4, SIFT_PAGE_PAYLOAD};
use sift_abi::pg::{INVALID_BLOCK_NUMBER, PG_MAX_ALLOC_SIZE};
use sift_f2_derived::record::is_synthetic_gen;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::api::abi::CColMetaPageData;
use super::super::api::synopsis_kll::{
    sift_preagg_cost_synopsis_apply, sift_preagg_cost_synopsis_build,
    sift_preagg_cost_synopsis_decode,
};
use super::super::corr::SiftPreaggCostSynopsisC;
use super::super::derived_abi::{SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord};
use super::super::derived_ledger::{
    sift_rs_derived_check_legacy_link_header, sift_rs_derived_ledger_publish_meta,
};
use super::super::derived_v4::sift_derived_dir_wants_v4;
use super::dir::{
    CDerivedMetaInfo, MemoryContextSwitchTo, sift_host_derived_corrupt,
    sift_host_derived_corrupt_blk, sift_spool_rewind, sift_spool_write,
};
use super::epochs::{
    sift_derived_dir_write, sift_rs_derived_retire_records, sift_rs_derived_retirement_diff_build,
};
use super::{CDerivedOutput, sift_derived_record_cmp};

#[allow(unused_imports)]
use crate::abi::consts::SIFT_PAGE_DATA_OFFSET;
const SIFT_PT_DERIVED_LINK: u16 = 50;
const SIFT_DERIVED_LINK_MAGIC: u32 = 0x444c_4e4b;
const LINK_HEADER_SIZE: usize = 64;
const LEGACY_RECORD_BYTES: usize = 344;
const LINK_CAP: usize = (SIFT_PAGE_PAYLOAD - LINK_HEADER_SIZE) / LEGACY_RECORD_BYTES;
const SIFT_DERIVED_PART_1TO1: u8 = 1;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_COMPAT_PACK_OWNERS;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_CONTRIB_NODE;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_PAYLOAD_SLICE;
use crate::f2::preagg::common::SIFT_AM_PREAGG;
use crate::f2::preagg::common::SIFT_AM_SCOPE;
use crate::f2::preagg::common::SIFT_DERIVED_LOOKUP_REFS;
use crate::f2::preagg::common::SIFT_F21_PREAGG_GRANULE_DIR;
use crate::f2::preagg::common::SIFT_F23_DERIVED_DIR_V3;
use crate::f2::preagg::common::SIFT_F24_DERIVED_PAYLOAD_SLICES;
use crate::f2::preagg::common::SIFT_F25_DERIVED_EPOCH_TREE;
use crate::f2::preagg::common::UNCOMMITTED_GUARD_BYTES;
const GUARD_CX_OFF: usize = 8;
use crate::f2::preagg::common::GUARD_ARMED_OFF;

#[repr(C)]
#[derive(Copy, Clone)]
struct CDerivedLinkPageHdr {
    magic: u32,
    n: u16,
    reserved: u16,
    crc32c: u32,
    next: u32,
    header: SiftDerivedLinkHeader,
}
const _: () = assert!(size_of::<CDerivedLinkPageHdr>() == LINK_HEADER_SIZE);

#[repr(C)]
struct CChainReadSpec {
    what: *const c_char,
    ptype: u16,
    _pad0: u16,
    magic: u32,
    pgen: u64,
    part_id: u32,
    _pad1: u32,
    pages: *mut c_int,
    on_page: unsafe extern "C" fn(*mut c_void, u32, *mut u8, *mut c_void) -> u32,
    arg: *mut c_void,
}
const _: () = assert!(size_of::<CChainReadSpec>() == 56);
const _: () = assert!(offset_of!(CChainReadSpec, on_page) == 40);

#[repr(C)]
struct CChainSpec {
    n: c_int,
    cap: c_int,
    alloc: unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32,
    alloc_arg: *mut c_void,
    fill: unsafe extern "C" fn(*mut u8, c_int, c_int, u32, *mut c_void),
    arg: *mut c_void,
}
const _: () = assert!(size_of::<CChainSpec>() == 40);
const _: () = assert!(offset_of!(CChainSpec, fill) == 24);

use crate::f2::manifest::core_f2_leaf::sift_manifest_publish_unlock;
use crate::f2::manifest::mf_io::CSiftManifestPublish as CManifestPublish;

#[repr(C)]
struct CXlogBuf {
    _raw: [u64; 10],
}
const _: () = assert!(size_of::<CXlogBuf>() == 80);

#[repr(C)]
struct CScopePlanSynopsisBuf {
    _raw: [u64; 254],
}
const _: () = assert!(size_of::<CScopePlanSynopsisBuf>() == 2032);

#[allow(clashing_extern_declarations)]
unsafe extern "C" {

    fn sift_manifest_publish_lock(index: *mut c_void, mode: c_int) -> CManifestPublish;

    static sift_format_write_ceiling: c_int;
    static sift_format_version: c_int;
    #[cfg(feature = "testing")]
    static mut sift_test_full_ledger_walks: u64;
}

use crate::f2::preagg::common::sift_manifest_new_gen;

#[inline]
unsafe fn page_used(page: *const u8) -> u32 {
    // SAFETY: `PageHeaderData.pd_lower` is `u16` at byte offset 12.
    let lower = unsafe { ptr::read_unaligned(page.add(12).cast::<u16>()) };
    u32::from(lower).saturating_sub(SIFT_PAGE_DATA_OFFSET as u32)
}

#[inline]
unsafe fn page_set_used(page: *mut u8, used: usize) {
    // SAFETY: `PageHeaderData.pd_lower` is `u16` at byte offset 12.
    let lower = (SIFT_PAGE_DATA_OFFSET + used) as u16;
    unsafe { ptr::write_unaligned(page.add(12).cast::<u16>(), lower) };
}

#[inline]
fn col_meta_base_size(m: &CColMetaPageData) -> usize {
    let base = size_of::<CColMetaPageData>()
        + if (m.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0 {
            16
        } else {
            0
        };
    base + usize::from(m.inline_len)
}

/// Extracts compact metadata from `SiftColMetaPageData` (`sift_host_derived_meta_info`).
pub(super) unsafe fn sift_host_derived_meta_info(
    index: *mut c_void,
    meta: *const c_void,
    out: *mut CDerivedMetaInfo,
) {
    // SAFETY: `meta` and `out` are valid.
    unsafe {
        let m = &*meta.cast::<CColMetaPageData>();
        let kind = sift_host_derived_check_kind(index);
        let dir_mask =
            SIFT_F21_PREAGG_GRANULE_DIR | SIFT_F23_DERIVED_DIR_V3 | SIFT_F25_DERIVED_EPOCH_TREE;
        *out = CDerivedMetaInfo {
            derived_link_blk: m.derived_link_blk,
            derived_links: m.nderived_links,
            derived_link_gen: m.derived_link_gen,
            compat_flags: m.compat_flags,
            ro_compat_flags: m.ro_compat_flags,
            has_dir: (m.compat_flags & dir_mask) != 0,
            is_scope: kind == SIFT_AM_SCOPE,
            is_preagg: kind == SIFT_AM_PREAGG,
            _pad0: [0; 5],
        };
    }
}

unsafe fn check_legacy_header(
    rel: *mut c_void,
    page: *const u8,
    blk: u32,
) -> *const CDerivedLinkPageHdr {
    // SAFETY: `page` is an 8 KiB page buffer.
    unsafe {
        let p = page
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<CDerivedLinkPageHdr>();
        let hdr = &*p;
        let mut ok = false;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_check_legacy_link_header(
                page_used(page) as usize,
                LINK_HEADER_SIZE,
                LEGACY_RECORD_BYTES,
                LINK_CAP,
                hdr.n,
                hdr.header.derived_state,
                hdr.header.link_mode,
                &mut ok,
                eb,
            )
        });
        if !ok {
            sift_host_derived_corrupt_blk(
                rel,
                blk,
                c"Block %u has an invalid derived link page header.".as_ptr(),
            );
        }
        p
    }
}

/// Reads the header and optional first record from a legacy F2.0 chain page.
pub(super) unsafe fn sift_host_derived_chain_read_first(
    index: *mut c_void,
    meta: *const c_void,
    header: *mut SiftDerivedLinkHeader,
    first: *mut SiftDerivedRecord,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let m = &*meta.cast::<CColMetaPageData>();
        let blk = m.derived_link_blk;
        let mut page_buf = [0u8; 8192];
        let mut used: u32 = 0;
        sift_host_derived_read_link_page_raw(
            index,
            blk,
            m.derived_link_gen,
            page_buf.as_mut_ptr(),
            &mut used,
        );
        let p = check_legacy_header(index, page_buf.as_ptr(), blk);
        *header = (*p).header;
        let found = (*p).n > 0;
        if found && !first.is_null() {
            ptr::write_bytes(first, 0, 1);
            ptr::copy_nonoverlapping(
                p.cast::<u8>().add(LINK_HEADER_SIZE),
                first.cast::<u8>(),
                LEGACY_RECORD_BYTES,
            );
            if (*first).link.src_gen == 0 || (*first).link.derived_gen != (*first).part.part_gen {
                sift_host_derived_corrupt_blk(
                    index,
                    blk,
                    c"Block %u holds an invalid derived link.".as_ptr(),
                );
            }
        }
        found
    }
}

#[repr(C)]
struct LegacyLedgerRead {
    ledger: *mut SiftDerivedLedger,
    count: u32,
    _pad: u32,
    last: SiftDerivedRecord,
}

unsafe extern "C" fn legacy_read_page(
    index: *mut c_void,
    blk: u32,
    page: *mut u8,
    arg: *mut c_void,
) -> u32 {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let r = &mut *arg.cast::<LegacyLedgerRead>();
        let l = &mut *r.ledger;
        let p = check_legacy_header(index, page, blk);
        let ph = &*p;
        if l.nblocks == 0 {
            l.header = ph.header;
        }
        let max_blocks = (((r.count as usize) + LINK_CAP - 1) / LINK_CAP).max(1) as c_int;
        let hdr_same = core::slice::from_raw_parts(
            (&raw const ph.header).cast::<u8>(),
            size_of::<SiftDerivedLinkHeader>(),
        ) == core::slice::from_raw_parts(
            (&raw const l.header).cast::<u8>(),
            size_of::<SiftDerivedLinkHeader>(),
        );
        if l.nblocks >= max_blocks
            || l.n + c_int::from(ph.n) > r.count as c_int
            || (ph.next != INVALID_BLOCK_NUMBER && usize::from(ph.n) != LINK_CAP)
            || !hdr_same
        {
            sift_host_derived_corrupt_blk(
                index,
                blk,
                c"Block %u does not agree with the derived link ledger.".as_ptr(),
            );
        }
        let recs_base = p.cast::<u8>().add(LINK_HEADER_SIZE);
        for i in 0..usize::from(ph.n) {
            let prev = if l.n > 0 {
                &raw const r.last
            } else {
                ptr::null()
            };
            let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
            ptr::copy_nonoverlapping(
                recs_base.add(i * LEGACY_RECORD_BYTES),
                (&raw mut item).cast::<u8>(),
                LEGACY_RECORD_BYTES,
            );
            let bad_order = !prev.is_null()
                && (sift_derived_record_cmp(l, prev, &item) >= 0
                    || ((*prev).link.src_gen == item.link.src_gen
                        && ((*prev).link.derived_gen == 0
                            || l.header.link_mode == SIFT_DERIVED_PART_1TO1)));
            if item.link.src_gen == 0 || item.link.derived_gen != item.part.part_gen || bad_order {
                sift_host_derived_corrupt_blk(
                    index,
                    blk,
                    c"Block %u holds an invalid or unordered derived link.".as_ptr(),
                );
            }
            if !is_synthetic_gen(item.link.src_gen)
                && (prev.is_null() || (*prev).link.src_gen != item.link.src_gen)
            {
                l.gens += 1;
            }
            r.last = item;
            if !l.input.is_null() {
                sift_spool_write(
                    l.input,
                    (&raw const item).cast(),
                    size_of::<SiftDerivedRecord>(),
                );
            } else {
                *l.records.add(l.n as usize) = item;
            }
            l.n += 1;
        }
        *l.blocks.add(l.nblocks as usize) = blk;
        l.nblocks += 1;
        ph.next
    }
}

/// Reads an entire legacy F2.0 derived link chain into `ledger`.
pub(super) unsafe fn sift_host_derived_chain_read_full(
    index: *mut c_void,
    meta: *const c_void,
    ledger: *mut SiftDerivedLedger,
    stream: bool,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let m = &*meta.cast::<CColMetaPageData>();
        let n = m.nderived_links;
        if (n as usize) > PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>() {
            sift_host_derived_corrupt(
                index,
                c"The derived link ledger has too many entries.".as_ptr(),
            );
        }
        let l = &mut *ledger;
        if !stream {
            l.records =
                host_alloc_bytes((n.max(1) as usize) * size_of::<SiftDerivedRecord>(), false)
                    .cast();
        }
        let nblks = (((n as usize) + LINK_CAP - 1) / LINK_CAP).max(1);
        l.blocks = host_alloc_bytes(nblks * size_of::<u32>(), false).cast();
        #[cfg(feature = "testing")]
        {
            sift_test_full_ledger_walks += 1;
        }
        let mut read_ctx = LegacyLedgerRead {
            ledger,
            count: n,
            _pad: 0,
            last: MaybeUninit::zeroed().assume_init(),
        };
        let spec = CChainReadSpec {
            what: c"the derived link ledger".as_ptr(),
            ptype: SIFT_PT_DERIVED_LINK,
            _pad0: 0,
            magic: SIFT_DERIVED_LINK_MAGIC,
            pgen: m.derived_link_gen,
            part_id: 0,
            _pad1: 0,
            pages: ptr::null_mut(),
            on_page: legacy_read_page,
            arg: (&raw mut read_ctx).cast(),
        };
        sift_f2_chain_read(index, m.derived_link_blk, &spec);
        if stream {
            sift_spool_rewind(l.input);
        }
        l.gens_valid = true;
        if l.n != n as c_int {
            sift_host_derived_corrupt(
                index,
                c"The derived link ledger entry count disagrees with the metapage.".as_ptr(),
            );
        }
    }
}

#[repr(C)]
struct LegacyLedgerWrite {
    ledger: *const SiftDerivedLedger,
    pgen: u64,
    guard: *mut c_void,
}

unsafe extern "C" fn legacy_alloc_page(index: *mut c_void, arg: *mut c_void) -> u32 {
    // SAFETY: `arg` is `LegacyLedgerWrite`.
    unsafe {
        let w = &*arg.cast::<LegacyLedgerWrite>();
        sift_uncommitted_guard_alloc_meta(w.guard, index)
    }
}

unsafe extern "C" fn legacy_fill_page(
    img: *mut u8,
    from: c_int,
    count: c_int,
    next: u32,
    arg: *mut c_void,
) {
    // SAFETY: `img` is an 8 KiB page image; `arg` is `LegacyLedgerWrite`.
    unsafe {
        let w = &*arg.cast::<LegacyLedgerWrite>();
        let l = &*w.ledger;
        sift_page_init_part(img, c_int::from(SIFT_PT_DERIVED_LINK), w.pgen, 0);
        let p = img.add(SIFT_PAGE_DATA_OFFSET).cast::<CDerivedLinkPageHdr>();
        let n = if l.n == 0 { 0u16 } else { count as u16 };
        (*p).magic = SIFT_DERIVED_LINK_MAGIC;
        (*p).n = n;
        (*p).reserved = 0;
        (*p).crc32c = 0;
        (*p).next = next;
        (*p).header = l.header;
        let dst = p.cast::<u8>().add(LINK_HEADER_SIZE);
        for i in 0..usize::from(n) {
            ptr::copy_nonoverlapping(
                l.records.add((from as usize) + i).cast::<u8>(),
                dst.add(i * LEGACY_RECORD_BYTES),
                LEGACY_RECORD_BYTES,
            );
        }
        page_set_used(img, LINK_HEADER_SIZE + usize::from(n) * LEGACY_RECORD_BYTES);
        sift_page_seal(img);
    }
}

#[inline]
unsafe fn ledger_has_flag(ledger: *const SiftDerivedLedger, flag: u32) -> bool {
    // SAFETY: `ledger` is valid.
    unsafe {
        let l = &*ledger;
        if !l.output.is_null() {
            let out = &*l.output.cast::<CDerivedOutput>();
            return if flag == SIFT_DERIVED_LOOKUP_REFS {
                out.lookup_refs
            } else if flag == SIFT_DERIVED_CONTRIB_NODE {
                out.has_contrib_nodes
            } else {
                out.has_slices
            };
        }
        for i in 0..(l.n as usize) {
            if ((*l.records.add(i)).link.flags & flag) != 0 {
                return true;
            }
        }
        false
    }
}

#[repr(C)]
struct LedgerWriteCtx {
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    parts: *mut c_void,
    below: u32,
    reuse_syn: bool,
    guard: *mut c_void,
    old_track: *mut c_void,
    publish: CManifestPublish,
    diff: *mut c_void,
}

unsafe extern "C" fn ledger_write_body(arg: *mut c_void) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let c = &mut *arg.cast::<LedgerWriteCtx>();
        let index = c.index;
        let ledger = c.ledger;
        let l = &*ledger;
        let previous = c.previous;
        let pgen = sift_manifest_new_gen(index, 1);
        let mut blocks: *mut u32 = ptr::null_mut();
        let mut nblocks: c_int = 0;
        let has_lookup_refs = ledger_has_flag(ledger, SIFT_DERIVED_LOOKUP_REFS);
        let has_slices = ledger_has_flag(ledger, SIFT_DERIVED_PAYLOAD_SLICE);
        let is_scope = sift_host_derived_check_kind(index) == SIFT_AM_SCOPE;
        #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
        let mut directory = !is_scope;
        #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
        let mut v3 = directory;
        #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
        let mut v4 = directory && sift_derived_dir_wants_v4(ledger, previous);
        #[cfg(feature = "testing")]
        {
            if l.legacy == 20 {
                directory = false;
                v3 = false;
                v4 = false;
            } else if l.legacy == 23 {
                v4 = false;
            } else if l.legacy == 25 {
                v4 = directory;
            } else if l.legacy != 0 {
                v3 = false;
                v4 = false;
            }
        }
        let has_diag = v3 && l.has_diag && sift_f24_ext_write_allowed();
        c.diff = sift_rs_derived_retirement_diff_build(ledger, previous);
        let blk = if directory {
            sift_derived_dir_write(
                index,
                ledger,
                previous,
                pgen,
                c.guard,
                &mut blocks,
                &mut nblocks,
                c.below,
            )
        } else {
            let mut w = LegacyLedgerWrite {
                ledger,
                pgen,
                guard: c.guard,
            };
            let spec = CChainSpec {
                n: l.n.max(1),
                cap: LINK_CAP as c_int,
                alloc: legacy_alloc_page,
                alloc_arg: (&raw mut w).cast(),
                fill: legacy_fill_page,
                arg: (&raw mut w).cast(),
            };
            sift_f2_chain_write(index, &spec)
        };
        let carry_syn =
            !c.reuse_syn && !is_scope && sift_preagg_cost_synopsis_may_carry(ledger, previous);
        let mut synopsis = MaybeUninit::<SiftPreaggCostSynopsisC>::zeroed().assume_init();
        let mut scope_syn = MaybeUninit::<CScopePlanSynopsisBuf>::zeroed().assume_init();
        let mut has_synopsis = false;
        let mut has_scope_syn = false;
        if !c.reuse_syn && !carry_syn {
            if is_scope {
                has_scope_syn = sift_scope_plan_synopsis_build(index, ledger, &mut scope_syn);
            } else {
                let dflags = if v4 {
                    SIFT_F23_DERIVED_DIR_V3 | SIFT_F25_DERIVED_EPOCH_TREE
                } else if v3 {
                    SIFT_F23_DERIVED_DIR_V3
                } else if directory {
                    SIFT_F21_PREAGG_GRANULE_DIR
                } else {
                    0
                } | if has_slices {
                    SIFT_F24_DERIVED_PAYLOAD_SLICES
                } else {
                    0
                };
                has_synopsis = sift_preagg_cost_synopsis_build(
                    index,
                    ledger,
                    blk,
                    pgen,
                    dflags,
                    &mut synopsis,
                );
            }
        }
        sift_host_derived_ledger_crash_and_phase(0, c.below != INVALID_BLOCK_NUMBER);
        c.publish = sift_manifest_publish_lock(index, 0);
        let mut xlog = MaybeUninit::<CXlogBuf>::zeroed().assume_init();
        let mut horizon: u64 = 0;
        let page = sift_host_derived_meta_xlog_begin(index, &mut xlog, &mut horizon);
        let meta = &mut *page.add(SIFT_PAGE_DATA_OFFSET).cast::<CColMetaPageData>();
        if c.reuse_syn || carry_syn {
            let base_end = col_meta_base_size(meta);
            let ss = usize::from(meta.struct_size);
            let tlen = ss.saturating_sub(base_end);
            if tlen > 0 {
                let tail = page.add(SIFT_PAGE_DATA_OFFSET + base_end).cast::<c_void>();
                if is_scope {
                    has_scope_syn = sift_scope_plan_synopsis_decode(
                        (meta as *const CColMetaPageData).cast(),
                        tail,
                        tlen,
                        (&raw mut scope_syn).cast(),
                    );
                } else if sift_preagg_cost_synopsis_decode(
                    (meta as *const CColMetaPageData).cast(),
                    tail,
                    tlen,
                    &mut synopsis,
                ) {
                    has_synopsis = true;
                    if carry_syn {
                        synopsis.hdr.link_hdr = l.header;
                        synopsis.hdr.derived_link_gen = pgen;
                    }
                }
            }
        }
        let f24_ok = (sift_format_write_ceiling as u32) >= u32::from(SIFT_F2_FMT_2_4)
            && (sift_format_version as u32) >= u32::from(SIFT_F2_FMT_2_4);
        let has_contrib = ledger_has_flag(ledger, SIFT_DERIVED_CONTRIB_NODE);
        let f25_ok = sift_f25_write_allowed();
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_ledger_publish_meta(
                &mut meta.compat_flags,
                &mut meta.ro_compat_flags,
                &mut meta.format_minor,
                directory,
                v3,
                v4,
                has_diag,
                has_lookup_refs,
                has_slices,
                has_contrib,
                l.header.link_mode,
                l.corr_ack_seq,
                l.next_slice_id,
                l.links_base_rows,
                l.scope_absorbed,
                f25_ok,
                f24_ok,
                eb,
            )
        });
        meta.derived_link_blk = blk;
        meta.nderived_links = l.n as u32;
        meta.derived_link_gen = pgen;
        meta.manifest_version = meta.manifest_version.wrapping_add(1);
        meta.total_rows = l.header.total_linked_rows;
        meta.total_bytes = l.header.total_derived_bytes;
        if is_scope {
            sift_scope_plan_synopsis_apply(page, &scope_syn, has_scope_syn);
        } else {
            sift_preagg_cost_synopsis_apply(page.cast(), &synopsis, has_synopsis);
        }
        sift_xlog_done(&mut xlog);
        sift_meta_memo_inval(index);
        sift_manifest_publish_unlock(c.publish);
        c.publish.lock = ptr::null_mut();
        sift_uncommitted_guard_disarm(c.guard.cast());
        sift_uncommitted_guard_disarm(c.parts.cast());
        if !previous.is_null() && ((*previous).n != 0 || (*previous).nblocks != 0) {
            let sort = c.diff;
            c.diff = ptr::null_mut();
            sift_host_derived_ledger_crash_and_phase(1, true);
            sift_fsm_meta_pool_drain(index);
            sift_rs_derived_retire_records(index, sort, previous, horizon, blocks, nblocks);
            sift_host_derived_ledger_crash_and_phase(2, true);
        }
    }
}

unsafe extern "C" fn ledger_write_catch_pre(arg: *mut c_void) {
    // SAFETY: runs inside PG_CATCH before CopyErrorData/FlushErrorState.
    unsafe {
        let c = &mut *arg.cast::<LedgerWriteCtx>();
        sift_manifest_publish_unlock(c.publish);
        let _ = sift_f2_track_metadata(c.old_track);
        let guard_cx = *c.guard.cast::<u8>().add(GUARD_CX_OFF).cast::<*mut c_void>();
        let _ = MemoryContextSwitchTo(guard_cx);
    }
}

unsafe extern "C" fn ledger_write_catch_post(arg: *mut c_void) {
    // SAFETY: runs inside PG_CATCH after FlushErrorState, before rethrow.
    unsafe {
        let c = &mut *arg.cast::<LedgerWriteCtx>();
        if !c.diff.is_null() {
            sift_bsort_end(c.diff.cast());
            c.diff = ptr::null_mut();
        }
        let armed = *c.guard.cast::<u8>().add(GUARD_ARMED_OFF).cast::<bool>();
        sift_uncommitted_guard_finish(c.guard.cast(), !armed);
    }
}

/// Atomically writes and publishes a derived ledger (`sift_host_derived_ledger_write_below_pg`).
pub(super) unsafe fn sift_host_derived_ledger_write_below_pg(
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    parts: *mut c_void,
    below: u32,
    reuse_syn: bool,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let guard = host_alloc_bytes(UNCOMMITTED_GUARD_BYTES, true).cast::<c_void>();
        let track =
            if sift_maint_step_active() && sift_host_derived_check_kind(index) == SIFT_AM_SCOPE {
                index
            } else {
                ptr::null_mut()
            };
        let old_track = sift_f2_track_metadata(track);
        sift_uncommitted_guard_init(guard.cast(), index);
        let mut ctx = LedgerWriteCtx {
            index,
            ledger,
            previous,
            parts,
            below,
            reuse_syn,
            guard,
            old_track,
            publish: CManifestPublish::default(),
            diff: ptr::null_mut(),
        };
        sift_host_derived_run_with_try_post(
            ledger_write_body,
            ledger_write_catch_pre,
            ledger_write_catch_post,
            (&raw mut ctx).cast(),
        );
        let _ = sift_f2_track_metadata(old_track);
        sift_host_free(guard);
    }
}
