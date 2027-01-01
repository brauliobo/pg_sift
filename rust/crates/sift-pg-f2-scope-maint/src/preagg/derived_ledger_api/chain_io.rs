use super::super::api::abi::CColMetaPageData;
use super::super::api::synopsis_kll::{
    sift_preagg_cost_synopsis_apply, sift_preagg_cost_synopsis_build, sift_preagg_cost_synopsis_decode,
};
use super::super::corr::SiftPreaggCostSynopsisC;
use super::dir::{CDerivedMetaInfo, sift_host_derived_corrupt, sift_host_derived_corrupt_blk};
use super::epochs::{sift_derived_dir_write, sift_rs_derived_retire_records, sift_rs_derived_retirement_diff_build};
use super::sift_derived_record_cmp;
use crate::abi::consts::SIFT_PAGE_DATA_OFFSET;
use crate::f2::preagg::part::preagg_cost_synopsis_may_carry as sift_preagg_cost_synopsis_may_carry;
use crate::f2::preagg::part::sift_f2d_f24_ext_write_allowed as sift_f24_ext_write_allowed;
use crate::f2::preagg::part::sift_host_f25_write_allowed as sift_f25_write_allowed;
use crate::f2::preagg::pdl::derived_run::{
    run_with_try_with, sift_host_derived_check_kind, sift_host_derived_ledger_crash_and_phase,
    sift_host_derived_meta_xlog_begin, sift_host_derived_read_link_page_raw,
};
use crate::f2::scope::store::plan_synopsis::sift_scope_plan_synopsis_decode;
use crate::host::UncommittedGuard;
use crate::host::{sift_bsort_end, sift_meta_memo_inval};
use crate::host::{sift_f2_track_metadata, sift_fsm_meta_pool_drain, sift_maint_step_active};
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord};
use crate::preagg::derived::v4::sift_derived_dir_wants_v4;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, PG_MAX_ALLOC_SIZE};
use sift_f2_derived::ledger_ops::{
    ComputeLedgerPublishMetaArgs, check_legacy_link_page_header, compute_ledger_publish_meta,
};
use sift_f2_derived::record::is_synthetic_gen;
use sift_f2_wire::page::{BLCKSZ, page_init, page_seal, page_set_used, page_used};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
const SIFT_PT_DERIVED_LINK: u16 = 50;
const SIFT_DERIVED_LINK_MAGIC: u32 = 0x444c_4e4b;
const LINK_HEADER_SIZE: usize = 64;
const LEGACY_RECORD_BYTES: usize = 344;
use crate::f2::consts::LINK_CAP;
const SIFT_DERIVED_PART_1TO1: u8 = 1;
use crate::f2::consts::{SIFT_COMPAT_PACK_OWNERS, SIFT_DERIVED_CONTRIB_NODE, SIFT_DERIVED_PAYLOAD_SLICE};
use crate::f2::preagg::common::{
    SIFT_AM_PREAGG, SIFT_AM_SCOPE, SIFT_DERIVED_LOOKUP_REFS, SIFT_F21_PREAGG_GRANULE_DIR, SIFT_F23_DERIVED_DIR_V3,
    SIFT_F24_DERIVED_PAYLOAD_SLICES, SIFT_F25_DERIVED_EPOCH_TREE,
};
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
    on_page: unsafe extern "C" fn(*mut sift_abi::HostRel, u32, *mut u8, *mut c_void) -> u32,
    arg: *mut c_void,
}
const _: () = assert!(size_of::<CChainReadSpec>() == 56);
const _: () = assert!(offset_of!(CChainReadSpec, on_page) == 40);
#[repr(C)]
struct CChainSpec {
    n: c_int,
    cap: c_int,
    alloc: unsafe extern "C" fn(*mut sift_abi::HostRel, *mut c_void) -> u32,
    alloc_arg: *mut c_void,
    fill: unsafe extern "C" fn(*mut u8, c_int, c_int, u32, *mut c_void),
    arg: *mut c_void,
}
const _: () = assert!(size_of::<CChainSpec>() == 40);
const _: () = assert!(offset_of!(CChainSpec, fill) == 24);
use crate::host::sift_manifest_publish_unlock;
use crate::shared::CSiftManifestPublish as CManifestPublish;
#[repr(C)]
struct CXlogBuf {
    _raw: [u64; 10],
}
sift_pg_base::from_zeros!(CXlogBuf);
const _: () = assert!(size_of::<CXlogBuf>() == 80);
use crate::scope::store::plan_synopsis::CScopePlanSynopsis;
use sift_pg_base::pg::externs::{sift_format_version, sift_format_write_ceiling};
unsafe extern "C" {
    fn sift_manifest_publish_lock(index: *mut sift_abi::HostRel, mode: c_int) -> CManifestPublish;
    #[cfg(feature = "testing")]
    static mut sift_test_full_ledger_walks: u64;
}
use crate::f2::preagg::common::sift_manifest_new_gen;
#[inline]
fn col_meta_base_size(m: &CColMetaPageData) -> usize {
    let base = size_of::<CColMetaPageData>() + if (m.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0 { 16 } else { 0 };
    base + usize::from(m.inline_len)
}
pub(super) unsafe fn sift_host_derived_meta_info(
    index: Option<&sift_abi::HostRel>,
    meta: *const CColMetaPageData,
    out: &mut CDerivedMetaInfo,
) {
    unsafe {
        let m = &*meta;
        let kind = sift_host_derived_check_kind(index);
        let dir_mask = SIFT_F21_PREAGG_GRANULE_DIR | SIFT_F23_DERIVED_DIR_V3 | SIFT_F25_DERIVED_EPOCH_TREE;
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
    rel: Option<&sift_abi::HostRel>,
    page: *const u8,
    blk: u32,
) -> *const CDerivedLinkPageHdr {
    unsafe {
        let p = page.add(SIFT_PAGE_DATA_OFFSET).cast::<CDerivedLinkPageHdr>();
        let hdr = &*p;
        let ok = check_legacy_link_page_header(
            page_used(&*page.cast::<[u8; BLCKSZ]>()),
            LINK_HEADER_SIZE,
            LEGACY_RECORD_BYTES,
            LINK_CAP,
            hdr.n,
            hdr.header.derived_state,
            hdr.header.link_mode,
        );
        if !ok {
            sift_host_derived_corrupt_blk(rel, blk, c"Block %u has an invalid derived link page header.".as_ptr());
        }
        p
    }
}
pub(super) unsafe fn sift_host_derived_chain_read_first(
    index: Option<&sift_abi::HostRel>,
    meta: *const CColMetaPageData,
    header: *mut SiftDerivedLinkHeader,
    first: *mut SiftDerivedRecord,
) -> bool {
    unsafe {
        let m = &*meta;
        let blk = m.derived_link_blk;
        let mut page_buf = sift_pg_core::sys::common::AlignedPage::zero();
        let mut used = 0u32;
        sift_host_derived_read_link_page_raw(index, blk, m.derived_link_gen, page_buf.0.as_mut_ptr(), &mut used);
        let p = check_legacy_header(index, page_buf.0.as_ptr(), blk);
        *header = (*p).header;
        let found = (*p).n > 0;
        if found && !first.is_null() {
            *first = sift_pg_base::zero::FromZeros::new_zeroed();
            sift_pg_base::guard::copy_opt(
                p.cast::<u8>().add(LINK_HEADER_SIZE),
                first.cast::<u8>(),
                LEGACY_RECORD_BYTES,
            );
            let first = &*first;
            if first.link.src_gen == 0 || first.link.derived_gen != first.part.part_gen {
                sift_host_derived_corrupt_blk(index, blk, c"Block %u holds an invalid derived link.".as_ptr());
            }
        }
        found
    }
}
#[repr(C)]
struct LegacyLedgerRead<'a> {
    ledger: &'a mut SiftDerivedLedger,
    cx: *mut sift_abi::HostMemCtx,
    count: u32,
    _pad: u32,
    last: SiftDerivedRecord,
}
unsafe extern "C" fn legacy_read_page(index: *mut sift_abi::HostRel, blk: u32, page: *mut u8, arg: *mut c_void) -> u32 {
    unsafe {
        let r = &mut *arg.cast::<LegacyLedgerRead<'_>>();
        let l = &mut *r.ledger;
        let p = check_legacy_header(index.cast::<sift_abi::HostRel>().as_ref(), page, blk);
        let ph = &*p;
        if l.blocks.is_empty() {
            l.header = ph.header;
        }
        let max_blocks = (r.count as usize).div_ceil(LINK_CAP).max(1);
        let hdr_same = ph.header == l.header;
        if l.blocks.len() >= max_blocks
            || l.n + c_int::from(ph.n) > r.count as i32
            || (ph.next != INVALID_BLOCK_NUMBER && usize::from(ph.n) != LINK_CAP)
            || !hdr_same
        {
            sift_host_derived_corrupt_blk(
                index.cast::<sift_abi::HostRel>().as_ref(),
                blk,
                c"Block %u does not agree with the derived link ledger.".as_ptr(),
            );
        }
        let cx = McxtRef::from_raw(r.cx);
        let recs_base = p.cast::<u8>().add(LINK_HEADER_SIZE);
        for i in 0..usize::from(ph.n) {
            let prev = if l.n > 0 { &raw const r.last } else { ptr::null() };
            let mut item = SiftDerivedRecord::default();
            sift_pg_base::guard::copy_opt(
                recs_base.add(i * LEGACY_RECORD_BYTES),
                (&raw mut item).cast::<u8>(),
                LEGACY_RECORD_BYTES,
            );
            let bad_order = !prev.is_null()
                && (sift_derived_record_cmp(l, &*prev, &item) >= 0
                    || ((*prev).link.src_gen == item.link.src_gen
                        && ((*prev).link.derived_gen == 0 || l.header.link_mode == SIFT_DERIVED_PART_1TO1)));
            if item.link.src_gen == 0 || item.link.derived_gen != item.part.part_gen || bad_order {
                sift_host_derived_corrupt_blk(
                    index.cast::<sift_abi::HostRel>().as_ref(),
                    blk,
                    c"Block %u holds an invalid or unordered derived link.".as_ptr(),
                );
            }
            if !is_synthetic_gen(item.link.src_gen) && (prev.is_null() || (*prev).link.src_gen != item.link.src_gen) {
                *l.gens.get_mut() += 1;
            }
            r.last = item;
            pg_global::result(|| match l.input {
                Some(spool) => spool.push(&item),
                None => l.records.push_sole(cx, item),
            });
            l.n += 1;
        }
        pg_global::result(|| l.blocks.push_sole(cx, blk));
        ph.next
    }
}
pub(super) unsafe fn sift_host_derived_chain_read_full(
    index: *mut sift_abi::HostRel,
    meta: *const CColMetaPageData,
    ledger: &mut SiftDerivedLedger,
) {
    unsafe {
        let m = &*meta;
        let n = m.nderived_links;
        if (n as usize) > PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>() {
            sift_host_derived_corrupt(index, c"The derived link ledger has too many entries.".as_ptr());
        }
        #[cfg(feature = "testing")]
        {
            sift_test_full_ledger_walks += 1;
        }
        let mut read_ctx = LegacyLedgerRead {
            ledger,
            cx: sift_pg_base::pg::mcxt_current(),
            count: n,
            _pad: 0,
            last: FromZeros::new_zeroed(),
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
        crate::host::sift_f2_chain_read(&*index, m.derived_link_blk, &*(&raw const spec).cast());
        ledger.gens_valid.set(true);
        if ledger.n != n as i32 {
            sift_host_derived_corrupt(
                index,
                c"The derived link ledger entry count disagrees with the metapage.".as_ptr(),
            );
        }
    }
}
#[repr(C)]
struct LegacyLedgerWrite<'a> {
    ledger: &'a SiftDerivedLedger,
    pgen: u64,
    guard: *mut UncommittedGuard,
}
unsafe extern "C" fn legacy_alloc_page(index: *mut sift_abi::HostRel, arg: *mut c_void) -> u32 {
    unsafe {
        let w = &*arg.cast::<LegacyLedgerWrite<'_>>();
        crate::pg_result_val(index.cast::<sift_abi::HostRel>().as_ref(), || (*w.guard).alloc_meta(&*index))
    }
}
unsafe extern "C" fn legacy_fill_page(img: *mut u8, from: c_int, count: c_int, next: u32, arg: *mut c_void) {
    unsafe {
        let w = &*arg.cast::<LegacyLedgerWrite<'_>>();
        let l = w.ledger;
        let page = &mut *img.cast::<[u8; BLCKSZ]>();
        page_init(page, SIFT_PT_DERIVED_LINK, w.pgen, 0);
        let p = img.add(SIFT_PAGE_DATA_OFFSET).cast::<CDerivedLinkPageHdr>();
        let n = if l.n == 0 { 0u16 } else { count as u16 };
        let p_ref = &mut *p;
        p_ref.magic = SIFT_DERIVED_LINK_MAGIC;
        p_ref.n = n;
        p_ref.reserved = 0;
        p_ref.crc32c = 0;
        p_ref.next = next;
        p_ref.header = l.header;
        let dst = p.cast::<u8>().add(LINK_HEADER_SIZE);
        for i in 0..usize::from(n) {
            sift_pg_base::guard::copy_opt(
                ptr::from_ref(&l.records[(from as usize) + i]).cast::<u8>(),
                dst.add(i * LEGACY_RECORD_BYTES),
                LEGACY_RECORD_BYTES,
            );
        }
        page_set_used(page, LINK_HEADER_SIZE + usize::from(n) * LEGACY_RECORD_BYTES);
        page_seal(page);
    }
}
fn ledger_has_flag(l: &SiftDerivedLedger, flag: u32) -> bool {
    match flag {
        _ if !l.output.open => l.records.iter().any(|record| (record.link.flags & flag) != 0),
        SIFT_DERIVED_LOOKUP_REFS => l.output.lookup_refs,
        SIFT_DERIVED_CONTRIB_NODE => l.output.has_contrib_nodes,
        _ => l.output.has_slices,
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn ledger_write_body(
    index: *mut sift_abi::HostRel,
    ledger: &SiftDerivedLedger,
    previous: Option<&SiftDerivedLedger>,
    parts: &mut UncommittedGuard,
    below: u32,
    reuse_syn: bool,
    guard: &mut UncommittedGuard,
    publish: &mut CManifestPublish,
    diff: &mut *mut c_void,
) {
    unsafe {
        let pgen = sift_manifest_new_gen(index, 1);
        let mut blocks: *mut u32 = ptr::null_mut();
        let mut nblocks: c_int = 0;
        let has_lookup_refs = ledger_has_flag(ledger, SIFT_DERIVED_LOOKUP_REFS);
        let has_slices = ledger_has_flag(ledger, SIFT_DERIVED_PAYLOAD_SLICE);
        let is_scope = sift_host_derived_check_kind(index.cast::<sift_abi::HostRel>().as_ref()) == SIFT_AM_SCOPE;
        #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
        let mut directory = !is_scope;
        #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
        let mut v3 = directory;
        #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
        let mut v4 = directory && sift_derived_dir_wants_v4(ledger, previous);
        #[cfg(feature = "testing")]
        {
            if ledger.legacy == 20 {
                directory = false;
                v3 = false;
                v4 = false;
            } else if ledger.legacy == 23 {
                v4 = false;
            } else if ledger.legacy == 25 {
                v4 = directory;
            } else if ledger.legacy != 0 {
                v3 = false;
                v4 = false;
            }
        }
        let has_diag = v3 && ledger.has_diag && sift_f24_ext_write_allowed();
        *diff = sift_rs_derived_retirement_diff_build(ledger, previous);
        let blk = if directory {
            sift_derived_dir_write(index, ledger, previous, pgen, guard, &mut blocks, &mut nblocks, below)
        } else {
            let mut w = LegacyLedgerWrite { ledger, pgen, guard: &raw mut *guard };
            let spec = CChainSpec {
                n: ledger.n.max(1),
                cap: LINK_CAP as i32,
                alloc: legacy_alloc_page,
                alloc_arg: (&raw mut w).cast(),
                fill: legacy_fill_page,
                arg: (&raw mut w).cast(),
            };
            crate::host::sift_f2_chain_write(&*index, &*(&raw const spec).cast())
        };
        let carry_syn = !reuse_syn && !is_scope && sift_preagg_cost_synopsis_may_carry(ledger, previous);
        let mut synopsis = <SiftPreaggCostSynopsisC as FromZeros>::new_zeroed();
        let mut scope_syn = <CScopePlanSynopsis as FromZeros>::new_zeroed();
        let (mut has_synopsis, mut has_scope_syn) = (false, false);
        if !reuse_syn && !carry_syn {
            if is_scope {
                has_scope_syn = crate::f2::scope::store::io_api::sift_scope_plan_synopsis_build(
                    index.cast::<sift_abi::HostRel>().as_ref(),
                    ptr::from_ref(ledger).cast(),
                    &mut scope_syn,
                );
            } else {
                let dflags = if v4 {
                    SIFT_F23_DERIVED_DIR_V3 | SIFT_F25_DERIVED_EPOCH_TREE
                } else if v3 {
                    SIFT_F23_DERIVED_DIR_V3
                } else if directory {
                    SIFT_F21_PREAGG_GRANULE_DIR
                } else {
                    0
                } | if has_slices { SIFT_F24_DERIVED_PAYLOAD_SLICES } else { 0 };
                has_synopsis = sift_preagg_cost_synopsis_build(
                    index.cast::<sift_abi::HostRel>().as_ref(),
                    ledger,
                    blk,
                    pgen,
                    dflags,
                    &mut synopsis,
                );
            }
        }
        sift_host_derived_ledger_crash_and_phase(0, below != INVALID_BLOCK_NUMBER);
        *publish = sift_manifest_publish_lock(index, 0);
        let mut xlog = <CXlogBuf as FromZeros>::new_zeroed();
        let mut horizon = 0u64;
        let page = sift_host_derived_meta_xlog_begin(
            index.cast::<sift_abi::HostRel>().as_ref(),
            (&raw mut xlog).cast(),
            &mut horizon,
        );
        let meta = &mut *page.add(SIFT_PAGE_DATA_OFFSET).cast::<CColMetaPageData>();
        if reuse_syn || carry_syn {
            let base_end = col_meta_base_size(meta);
            let ss = usize::from(meta.struct_size);
            let tlen = ss.saturating_sub(base_end);
            if tlen > 0 {
                let tail: *mut core::ffi::c_void = page.add(SIFT_PAGE_DATA_OFFSET + base_end).cast();
                if is_scope {
                    has_scope_syn = ss <= BLCKSZ - SIFT_PAGE_DATA_OFFSET
                        && sift_scope_plan_synopsis_decode(
                            &*core::ptr::from_ref(meta).cast(),
                            sift_pg_base::guard::opt_slice(tail.cast(), tlen),
                            &mut scope_syn,
                        );
                } else if sift_preagg_cost_synopsis_decode(core::ptr::from_ref(meta).cast(), tail, tlen, &mut synopsis)
                {
                    has_synopsis = true;
                    if carry_syn {
                        synopsis.hdr.link_hdr = ledger.header;
                        synopsis.hdr.derived_link_gen = pgen;
                    }
                }
            }
        }
        let f24_ok = (sift_format_write_ceiling as u32) >= u32::from(SIFT_F2_FMT_2_4)
            && (sift_format_version as u32) >= u32::from(SIFT_F2_FMT_2_4);
        let has_contrib = ledger_has_flag(ledger, SIFT_DERIVED_CONTRIB_NODE);
        let f25_ok = sift_f25_write_allowed();
        let published = compute_ledger_publish_meta(ComputeLedgerPublishMetaArgs {
            compat_flags: meta.compat_flags,
            ro_compat_flags: meta.ro_compat_flags,
            format_minor: meta.format_minor,
            directory,
            v3,
            v4,
            has_diag,
            has_lookup_refs,
            has_slices,
            has_contrib_node: has_contrib,
            link_mode: ledger.header.link_mode,
            corr_ack_seq: ledger.corr_ack_seq,
            next_slice_id: ledger.next_slice_id,
            links_base_rows: ledger.links_base_rows,
            scope_absorbed: ledger.scope_absorbed,
            f25_write_allowed: f25_ok,
            f24_write_allowed: f24_ok,
        });
        meta.compat_flags = published.compat_flags;
        meta.ro_compat_flags = published.ro_compat_flags;
        meta.format_minor = published.format_minor;
        meta.derived_link_blk = blk;
        meta.nderived_links = ledger.n as u32;
        meta.derived_link_gen = pgen;
        meta.manifest_version = meta.manifest_version.wrapping_add(1);
        meta.total_rows = ledger.header.total_linked_rows;
        meta.total_bytes = ledger.header.total_derived_bytes;
        if is_scope {
            crate::f2::scope::store::io_api::sift_scope_plan_synopsis_apply(
                &mut *page.cast::<[u8; BLCKSZ]>(),
                &scope_syn,
                has_scope_syn,
            );
        } else {
            sift_preagg_cost_synopsis_apply(page.cast(), &synopsis, has_synopsis);
        }
        crate::host::sift_xlog_done((&raw mut xlog).cast());
        sift_meta_memo_inval(index);
        sift_manifest_publish_unlock(*publish);
        publish.lock = ptr::null_mut();
        guard.disarm();
        parts.disarm();
        if let Some(prev) = previous.filter(|prev| prev.n != 0 || !prev.blocks.is_empty()) {
            let sort = *diff;
            *diff = ptr::null_mut();
            sift_host_derived_ledger_crash_and_phase(1, true);
            sift_fsm_meta_pool_drain(&*index);
            sift_rs_derived_retire_records(
                index.cast::<sift_abi::HostRel>().as_ref(),
                sort,
                prev,
                horizon,
                blocks,
                nblocks,
            );
            sift_host_derived_ledger_crash_and_phase(2, true);
        }
    }
}
pub(super) unsafe fn sift_host_derived_ledger_write_below_pg(
    index: Option<&sift_abi::HostRel>,
    ledger: &SiftDerivedLedger,
    previous: Option<&SiftDerivedLedger>,
    parts: &mut UncommittedGuard,
    below: u32,
    reuse_syn: bool,
) {
    unsafe {
        let track = if sift_maint_step_active() && sift_host_derived_check_kind(index) == SIFT_AM_SCOPE {
            index.map_or(::core::ptr::null_mut(), |r| r.as_ptr())
        } else {
            ptr::null_mut()
        };
        let old_track = sift_f2_track_metadata(track.as_ref());
        let mut state = (
            CManifestPublish::default(),
            ptr::null_mut::<c_void>(),
            UncommittedGuard::new(index.map_or(::core::ptr::null_mut(), |r| r.as_ptr())),
            parts,
        );
        run_with_try_with(
            &mut state,
            |(publish, diff, guard, parts)| {
                ledger_write_body(
                    index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                    ledger,
                    previous,
                    parts,
                    below,
                    reuse_syn,
                    guard,
                    publish,
                    diff,
                );
            },
            |(publish, diff, guard, _)| {
                sift_manifest_publish_unlock(*publish);
                let _ = sift_f2_track_metadata(old_track.as_ref());
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(guard.context());
                if !diff.is_null() {
                    sift_bsort_end((*diff).cast());
                    *diff = ptr::null_mut();
                }
                guard.finish(false);
            },
        );
        let _ = sift_f2_track_metadata(old_track.as_ref());
    }
}
