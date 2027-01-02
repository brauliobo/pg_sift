//! PostgreSQL C-ABI leaf primitives for Format 2 deletion vectors, pending deletes,
//! and unique-index filter caches (ported from `postgres/buf/wal/xlog.c`).

use crate::f2::consts::{SIFT_PEND_DEL_CAP, SIFT_PEND_DEL_MAGIC};
use crate::f2::manifest::core_f2::sift_vm_rmgr_active;
use crate::f2::manifest::core_io::{sift_page_seal, sift_page_sum_ok};
use crate::f2::manifest::edit::{Lock, PgBuf, PgXlog};
use crate::f2::manifest::fsm::release_guard::{UncommittedGuard, sift_fsm_release_quiet};
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::manifest::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, CSiftXlog, GENERIC_XLOG_FULL_IMAGE, pg_call_res,
};
use crate::f2::manifest::rt::io_meta::{blk_new_inner, blk_read_inner, sift_page_expect, sift_page_init_part};
use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::abi::consts::SIFT_PEND_DEL_SEALED;
use crate::f2::storage::abi::plain::Plain;
use crate::f2::storage::build::du::{DeleteMetadata, WriteDeletes};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::compact::runner::vac::maint_api::sift_f2_maint_note_parts;
use crate::f2::storage::compact::runner::vac::req_plan_api::{sift_f2_maint_request, sift_f2_maint_wake};
use crate::f2::storage::l0::del::{CMetaNew, CPendDelPageData, CXlPdAppend, sift_pd_apply};
use crate::f2::storage::l0::delvec::write::sift_dv_write_streams_body;
use crate::f2::storage::l0::delvec::{
    CDvAppend, CDvCoverage, CDvHeaderData, CDvHorizon, CDvOps, CDvQPage, MAX_GENERIC_XLOG_PAGES, SIFT_F2_FMT_2_3,
    SIFT_F23_DV_V2, SIFT_H_COMMITTED_NEW, SIFT_H_COMMITTED_OLD, SIFT_PAGE_PAYLOAD, payload_page,
};
use crate::f2::storage::root::rel::meta::sift_col_meta_upgrade_minor;
use crate::f2::storage::store::sift_f2_store_open;
use core::cell::UnsafeCell;
use core::ffi::{CStr, c_char, c_int};
use core::mem::{offset_of, size_of};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::ffi::{CRelFileLocator, CSiftExtent};
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_compact::vac::orch::SIFT_MK_PEND_DEL_FOLD;
use sift_f2_wire::page::{SIFT_PAGE_DATA_OFFSET, SIFT_PART_ID_ANY, SiftPageType};
use sift_host::SiftError;
use sift_pg_base::abi::shared_types::{CCacheKind, SiftCacheLru, SiftCacheLruNode};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut, take_raw_box};
#[cfg(feature = "testing")]
use sift_pg_base::pg::{PgError, SqlCall, pg_entry, sql_call::IntoDatum};
use sift_pg_base::pg::{RelFields as _, dlist, guard};
use sift_pg_core::sys::common::CFullTransactionId;
use sift_pg_sys::pg;
use std::collections::HashMap;

#[cfg(feature = "testing")]
unsafe extern "C" {
    static mut sift_test_cddir_v2_neg_hits: u64;
    static mut sift_test_cddir_dsm_hits: u64;
    static sift_test_col_del_fold_gate: core::sync::atomic::AtomicI32;
}

#[cfg(feature = "testing")]
static DU_IMAGE_WALKS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_dv_appended: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_dv_v2_neg_hits: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_dv_full_loads: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_pend_del_reads: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "testing")]
struct RawArrayDatum(*mut u8);
#[cfg(feature = "testing")]
impl IntoDatum for RawArrayDatum {
    fn into_datum(self) -> Option<u64> {
        Some(self.0.addr() as u64)
    }
}

#[cfg(feature = "testing")]
fn int8_array_datum(counters: &mut [usize]) -> Result<RawArrayDatum, PgError> {
    Ok(RawArrayDatum(guard(|| unsafe {
        sift_pg_base::pg::externs::construct_array_builtin(
            counters.as_mut_ptr(),
            counters.len() as c_int,
            sift_abi::pg::INT8OID,
        )
    })?))
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_dv_counters(_call: SqlCall<'_>) -> Result<RawArrayDatum, PgError> {
    int8_array_datum(&mut [
        DU_IMAGE_WALKS.swap(0, Ordering::Relaxed) as usize,
        sift_test_dv_appended.swap(0, Ordering::Relaxed) as usize,
    ])
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_cddir_dv_v2_counters(_call: SqlCall<'_>) -> Result<RawArrayDatum, PgError> {
    let (c0, c1) = unsafe {
        (
            core::mem::replace(&mut *&raw mut sift_test_cddir_v2_neg_hits, 0) as usize,
            core::mem::replace(&mut *&raw mut sift_test_cddir_dsm_hits, 0) as usize,
        )
    };
    int8_array_datum(&mut [
        c0,
        c1,
        sift_test_dv_v2_neg_hits.swap(0, Ordering::Relaxed) as usize,
        sift_test_dv_full_loads.swap(0, Ordering::Relaxed) as usize,
    ])
}

#[cfg(feature = "testing")]
fn record_du_phase_visit(which: usize) {
    const DU_PHASES: [&[u8]; 6] = [
        b"dv_read_cov_pages.visits",
        b"dv_read_coverage.visits",
        b"dv_v2_dirty_granules.visits",
        b"dv_prepare_delta.visits",
        b"slab_grace.visits",
        b"dv_set_meta.visits",
    ];
    static DU_MAP: std::sync::OnceLock<[usize; 6]> = std::sync::OnceLock::new();
    let idx = DU_MAP.get_or_init(|| {
        let rows = sift_pg_base::pg::bounds::resources();
        DU_PHASES
            .map(|w| rows.iter().position(|r| r.id.get().is_some_and(|id| id.to_bytes() == w)).unwrap_or(usize::MAX))
    });
    if let Some(&rid) = idx.get(which).filter(|&&rid| rid < 4096) {
        unsafe {
            let slot = (&raw mut sift_pg_base::pg::bounds::sift_backend_visits).cast::<u64>().add(rid);
            slot.write(slot.read().wrapping_add(1));
        }
    }
}

#[inline]
fn page_set_used(page: &mut [u8; BLCKSZ], n: usize) {
    page[12..14].copy_from_slice(&((SIFT_PAGE_DATA_OFFSET + n) as u16).to_ne_bytes());
}
#[inline]
fn page_set_lsn(page: &mut [u8; BLCKSZ], lsn: u64) {
    page[0..4].copy_from_slice(&((lsn >> 32) as u32).to_ne_bytes());
    page[4..8].copy_from_slice(&(lsn as u32).to_ne_bytes());
}
#[inline]
fn rel_needs_wal(rel: &HostRel) -> bool {
    unsafe {
        let r = &*rel.as_ptr().cast::<pg::RelationData>();
        (*r.rd_rel).relpersistence == b'p' as c_char
            && (pg::wal_level >= 1 || (r.rd_createSubid == 0 && r.rd_firstRelfilelocatorSubid == 0))
    }
}

#[repr(C)]
struct UniqFilterKey {
    part_id: u64,
    locator: CRelFileLocator,
}
#[repr(C)]
struct UniqFilterEntry {
    key: UniqFilterKey,
    filter: *mut *mut HostMemCtx,
    node: SiftCacheLruNode,
    in_use: bool,
}

unsafe extern "C" fn du_filter_drop(entry: *mut core::ffi::c_void) {
    unsafe { (crate::host::bindings().crt.sift_cache_delete_context)(*(*entry.cast::<UniqFilterEntry>()).filter) };
}

const fn new_filter_lru(name: &'static CStr) -> SiftCacheLru {
    SiftCacheLru {
        name: name.as_ptr(),
        htab_name: ptr::null(),
        keysize: offset_of!(UniqFilterKey, locator) + size_of::<CRelFileLocator>(),
        entrysize: size_of::<UniqFilterEntry>(),
        node_off: offset_of!(UniqFilterEntry, node),
        drop_fn: Some(du_filter_drop),
        hold_in_xact: true,
        kind: ptr::null(),
        cx: ptr::null_mut(),
        htab: ptr::null_mut(),
        lru: dlist::EMPTY,
    }
}
const fn new_filter_kind(name: &'static CStr) -> CCacheKind {
    CCacheKind {
        name: name.as_ptr(),
        oldest: None,
        evict_one: None,
        evict_all: None,
        counts: ptr::null_mut(),
        bytes: None,
        ctx: ptr::null_mut(),
    }
}

sift_pg_base::pg_backend_local! {
    static DU_SLAB_FILTERS: UnsafeCell<SiftCacheLru> = const { UnsafeCell::new(new_filter_lru(c"sift cache unique slab filters")) };
    static DU_SLAB_KIND: UnsafeCell<CCacheKind> = const { UnsafeCell::new(new_filter_kind(c"col_f2_uniq_slab")) };
    static DU_PARTS_FILTERS: UnsafeCell<SiftCacheLru> = const { UnsafeCell::new(new_filter_lru(c"sift cache unique parts filters")) };
    static DU_PARTS_KIND: UnsafeCell<CCacheKind> = const { UnsafeCell::new(new_filter_kind(c"col_f2_uniq_parts")) };
}

pub(crate) fn with_uniq_filters<R>(parts: bool, f: impl FnOnce(&mut SiftCacheLru) -> R) -> R {
    let run = |lru: &UnsafeCell<SiftCacheLru>, kind: &UnsafeCell<CCacheKind>| {
        let cache = unsafe {
            let lru_p = lru.get();
            if (*lru_p).kind.is_null() {
                let (kind_p, root) = (kind.get(), &crate::host::bindings().root);
                ((*kind_p).oldest, (*kind_p).evict_one, (*kind_p).evict_all, (*kind_p).ctx) = (
                    Some(root.sift_cache_lru_oldest),
                    Some(root.sift_cache_lru_evict),
                    Some(root.sift_cache_lru_clear),
                    lru_p.cast(),
                );
                (*lru_p).kind = kind_p.cast();
            }
            &mut *lru_p
        };
        f(cache)
    };
    if parts {
        DU_PARTS_FILTERS.with(|l| DU_PARTS_KIND.with(|k| run(l, k)))
    } else {
        DU_SLAB_FILTERS.with(|l| DU_SLAB_KIND.with(|k| run(l, k)))
    }
}

pub(crate) fn uniq_filters_drop(parts: bool, locator: &CRelFileLocator) {
    with_uniq_filters(parts, |cache| unsafe {
        if cache.htab.is_null() {
            return;
        }
        let head = &raw mut cache.lru.head;
        let mut cur = (*head).next;
        while !cur.is_null() && cur != head {
            let (next, entry) =
                ((*cur).next, cur.cast::<u8>().sub(offset_of!(UniqFilterEntry, node)).cast::<UniqFilterEntry>());
            if !(*entry).in_use && (*entry).key.locator == *locator {
                (crate::host::bindings().root.sift_cache_lru_remove)(ptr::from_mut(cache), entry.cast());
            }
            cur = next;
        }
    });
}

unsafe extern "C" fn du_horizon_committed(ctx: *mut core::ffi::c_void, xmax: u32) -> bool {
    unsafe {
        let st = (crate::host::bindings().crt.sift_xid_horizon_status)(
            (&raw mut (*ctx.cast::<CDvHorizon>()).hc).cast(),
            xmax,
        );
        st == SIFT_H_COMMITTED_OLD || st == SIFT_H_COMMITTED_NEW
    }
}
unsafe extern "C" fn du_horizon_fxid(ctx: *mut core::ffi::c_void, xmax: u32) -> u64 {
    sift_f2_manifest::col_delta_helpers::xid_fxid_at(unsafe { &*ctx.cast::<CDvHorizon>() }.hc.next_fxid(), xmax)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_dvd_horizon_open(h: &mut CDvHorizon) {
    unsafe {
        (crate::host::bindings().crt.sift_xid_horizon_init)((&raw mut h.hc).cast(), CFullTransactionId { value: 0 })
    };
    h.ops = CDvOps { ctx: ptr::from_mut(h).cast(), committed: Some(du_horizon_committed), fxid: Some(du_horizon_fxid) };
}

fn du_write_queued_inner(rel: &HostRel, pages: &[CDvQPage]) -> Result<(), SiftError> {
    let mut x = PgXlog::start(rel)?;
    for qp in pages {
        let slot = x.register_new(PgBuf::new_blk(rel, qp.blk)?)?;
        let pg: &mut [u8; BLCKSZ] = x.page_mut(slot);
        sift_page_init_part(Some(pg), SiftPageType::Delvec as u32, qp.gen_id, qp.part_id);
        let n = qp.n as usize;
        if n > 0 {
            let src: *const u8 = qp.bytes.cast();
            pg[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + n].copy_from_slice(unsafe { opt_slice(src, n) });
        }
        page_set_used(pg, n);
    }
    x.finish()?;
    (crate::host::bindings().maint.sift_maint_written)((pages.len() as u64) * (BLCKSZ as u64));
    Ok(())
}

extern "C" fn noop_write_queued(_: *mut HostRel, _: *const CDvQPage, _: c_int) {}

fn du_write_streams(rel: &HostRel, r: &mut WriteDeletes) -> Result<(), SiftError> {
    let call = |g: Option<&mut UncommittedGuard>| {
        guard(|| unsafe {
            sift_dv_write_streams_body(
                rel,
                r.oid,
                r.snapshot.cast(),
                r.page.cast(),
                r.mode,
                g.map_or(ptr::null_mut(), |p| ptr::from_mut(p).cast()),
                noop_write_queued,
            );
        })
    };
    if !r.records.is_null() {
        return Ok(call(unsafe { r.records.cast::<UncommittedGuard>().as_mut() })?);
    }
    let mut local = UncommittedGuard::new(rel);
    match call(Some(&mut local)) {
        Ok(()) => {
            local.disarm();
            Ok(())
        }
        Err(err) => {
            local.abort();
            Err(err.into())
        }
    }
}

fn lock_pd_page_inner(rel: &HostRel, blk: u32, part_id: u32, lockmode: c_int) -> Result<i32, SiftError> {
    let buf = blk_read_inner(rel, blk, lockmode)?;
    unsafe {
        let page = &*pg::BufferGetPage(buf).cast::<[u8; BLCKSZ]>();
        let used = usize::from(sift_abi::bytes::u16_at(page, 12)).saturating_sub(SIFT_PAGE_DATA_OFFSET);
        let hdr_sz = size_of::<CPendDelPageData>();
        let held = used.saturating_sub(hdr_sz) / size_of::<CPendDelRec>();
        let check = guard(|| sift_page_expect(rel, page, blk, SiftPageType::PendDel as u32, 0, part_id))
            .map_err(SiftError::from)
            .and_then(|()| {
                let magic = sift_abi::bytes::u32_at(page, SIFT_PAGE_DATA_OFFSET);
                let nrecs = sift_abi::bytes::u16_at(page, SIFT_PAGE_DATA_OFFSET + offset_of!(CPendDelPageData, nrecs));
                if magic != SIFT_PEND_DEL_MAGIC
                    || !sift_page_sum_ok(Some(page))
                    || used < hdr_sz
                    || held > SIFT_PEND_DEL_CAP
                    || held > usize::from(nrecs)
                {
                    return Err(corrupt_err(format!(
                        "Block {blk}: the pending deletes of partition {part_id} are damaged."
                    )));
                }
                Ok(())
            });
        if let Err(err) = check {
            pg::UnlockReleaseBuffer(buf);
            return Err(err);
        }
    }
    Ok(buf)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pd_lock_page(rel: &HostRel, blk: u32, part_id: u32, lockmode: c_int) -> i32 {
    pg_call_res(Some(rel), || lock_pd_page_inner(rel, blk, part_id, lockmode))
}

fn pd_xlog_append(rel: &HostRel, buf: i32, rec: &CXlPdAppend, enc: &[CPendDelRec]) {
    unsafe {
        let page = &mut *pg::BufferGetPage(buf).cast::<[u8; BLCKSZ]>();
        let crit = (&raw const pg::CritSectionCount).cast_mut();
        crit.write(crit.read().wrapping_add(1));
        sift_pd_apply(page, rec, enc.as_ptr());
        pg::MarkBufferDirty(buf);
        if rel_needs_wal(rel) {
            pg::XLogBeginInsert();
            pg::XLogRegisterBuffer(0, buf, if rec.is_new != 0 { 0x06 } else { 0x08 });
            pg::XLogRegisterData(ptr::from_ref(rec).cast_mut() as _, size_of::<CXlPdAppend>() as u32);
            if rec.held > 0 {
                pg::XLogRegisterBufData(
                    0,
                    enc.as_ptr().cast_mut() as _,
                    (usize::from(rec.held) * size_of::<CPendDelRec>()) as u32,
                );
            }
            page_set_lsn(page, pg::XLogInsert(142, 0x60));
        }
        crit.write(crit.read().wrapping_sub(1));
    }
}

fn du_write_pd_batch(
    rel: &HostRel,
    meta: &[CMetaNew],
    recs: &mut [CXlPdAppend],
    enc: &[&[CPendDelRec]],
) -> Result<(), SiftError> {
    let n = meta.len();
    unsafe {
        if sift_vm_rmgr_active() {
            let mut bufs: Vec<PgBuf> = Vec::with_capacity(n);
            for m in meta {
                bufs.push(PgBuf::new_blk(rel, m.blk)?);
            }
            recs[0].is_new = n as u16;
            let crit = (&raw const pg::CritSectionCount).cast_mut();
            crit.write(crit.read().wrapping_add(1));
            for i in 0..n {
                sift_pd_apply(&mut *pg::BufferGetPage(bufs[i].raw()).cast::<[u8; BLCKSZ]>(), &recs[i], enc[i].as_ptr());
                pg::MarkBufferDirty(bufs[i].raw());
            }
            if rel_needs_wal(rel) {
                pg::XLogBeginInsert();
                pg::XLogRegisterData(recs.as_mut_ptr() as _, (n * size_of::<CXlPdAppend>()) as u32);
                for i in 0..n {
                    pg::XLogRegisterBuffer(i as u8, bufs[i].raw(), 0x06);
                    if recs[i].held > 0 {
                        pg::XLogRegisterBufData(
                            i as u8,
                            enc[i].as_ptr().cast_mut() as _,
                            (usize::from(recs[i].held) * size_of::<CPendDelRec>()) as u32,
                        );
                    }
                }
                let lsn = pg::XLogInsert(142, 0x60);
                for b in &bufs {
                    page_set_lsn(&mut *pg::BufferGetPage(b.raw()).cast::<[u8; BLCKSZ]>(), lsn);
                }
            }
            crit.write(crit.read().wrapping_sub(1));
            return Ok(());
        }
        let mut x = PgXlog::start(rel)?;
        for i in 0..n {
            let slot = x.register_new(PgBuf::new_blk(rel, meta[i].blk)?)?;
            let pg: &mut [u8; BLCKSZ] = x.page_mut(slot);
            sift_pd_apply(pg, &recs[i], enc[i].as_ptr());
        }
        x.finish()
    }
}

fn du_dv_write_delta(rel: &HostRel, d: &CSiftPartDesc, app: &CDvAppend, data: &[u8]) -> Result<(), SiftError> {
    let (h, oldlen) = (&app.header, app.oldlen);
    let (first, last) = (payload_page(u64::from(oldlen)) as u32, payload_page(u64::from(h.stream_len - 1)) as u32);
    let (mut x, mut slots) = (PgXlog::start(rel)?, [None; MAX_GENERIC_XLOG_PAGES]);
    for p in first.max(1)..=last {
        let blk = (u64::from(d.dv_blk) + u64::from(p)) as u32;
        let buf = PgBuf::read(rel, blk, Lock::Exclusive)?;
        guard(|| sift_page_expect(rel, buf.page(), blk, SiftPageType::Delvec as u32, d.dv_gen, SIFT_PART_ID_ANY))?;
        slots[(p - first) as usize] = Some(x.register(buf)?);
    }
    let root = PgBuf::read(rel, d.dv_blk, Lock::Exclusive)?;
    guard(|| sift_page_expect(rel, root.page(), d.dv_blk, SiftPageType::Delvec as u32, d.dv_gen, SIFT_PART_ID_ANY))?;
    #[cfg(feature = "testing")]
    let added = h.ndead_total.wrapping_sub(sift_abi::bytes::u64_at(
        &root.page()[SIFT_PAGE_DATA_OFFSET..],
        offset_of!(CDvHeaderData, ndead_total),
    ));
    let (head_slot, cov_bytes, hsz, csz) =
        (x.register(root)?, app.cov_bytes as usize, size_of::<CDvHeaderData>(), size_of::<CDvCoverage>());
    {
        let head: &mut [u8; BLCKSZ] = x.page_mut(head_slot);
        head[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + hsz].copy_from_slice(Plain::as_bytes(h));
        if app.has_cov {
            let co = SIFT_PAGE_DATA_OFFSET + hsz;
            app.cov.encode(&mut head[co..co + csz]);
            if cov_bytes > 0 {
                head[co + csz..co + csz + cov_bytes].copy_from_slice(&data[..cov_bytes]);
            }
        }
    }
    if first == 0 {
        slots[0] = Some(head_slot);
    }
    for p in first..=last {
        let (p_start, start, end) = (
            p as usize * SIFT_PAGE_PAYLOAD,
            (oldlen as usize).max(p as usize * SIFT_PAGE_PAYLOAD),
            (h.stream_len as usize).min((p as usize + 1) * SIFT_PAGE_PAYLOAD),
        );
        if start >= end {
            continue;
        }
        let (off, n) = (start - p_start, end - start);
        let at_slot =
            slots[(p - first) as usize].ok_or_else(|| SiftError::invariant("missing deletion vector page slot"))?;
        let pg: &mut [u8; BLCKSZ] = x.page_mut(at_slot);
        pg[SIFT_PAGE_DATA_OFFSET + off..SIFT_PAGE_DATA_OFFSET + off + n]
            .copy_from_slice(&data[cov_bytes + (start - oldlen as usize)..cov_bytes + (end - oldlen as usize)]);
        page_set_used(pg, off + n);
    }
    x.finish()?;
    #[cfg(feature = "testing")]
    sift_test_dv_appended.fetch_add(added, Ordering::Relaxed);
    Ok(())
}

fn du_link_forward_page(rel: &HostRel, part_id: u32, old: u32, blk: u32) -> Result<(), SiftError> {
    let res = (|| -> Result<(), SiftError> {
        let buf = unsafe { PgBuf::from_raw(lock_pd_page_inner(rel, old, part_id, BUFFER_LOCK_EXCLUSIVE)?) };
        let mut x = PgXlog::start(rel)?;
        let slot = x.register(buf)?;
        let pg: &mut [u8; BLCKSZ] = x.page_mut(slot);
        let (fo, no) = (
            SIFT_PAGE_DATA_OFFSET + offset_of!(CPendDelPageData, flags),
            SIFT_PAGE_DATA_OFFSET + offset_of!(CPendDelPageData, next_or_prev_blk),
        );
        pg[no..no + 4].copy_from_slice(&blk.to_ne_bytes());
        let flags = sift_abi::bytes::u16_at(pg, fo) | SIFT_PEND_DEL_SEALED;
        pg[fo..fo + 2].copy_from_slice(&flags.to_ne_bytes());
        sift_page_seal(Some(pg));
        x.finish()
    })();
    if let Err(err) = res {
        if blk != INVALID_BLOCK_NUMBER {
            sift_fsm_release_quiet(Some(rel), &[CSiftExtent { start: blk, nblocks: 1 }], 0);
        }
        note_orphans(rel);
        return Err(err);
    }
    Ok(())
}

pub(crate) fn du_fast_pg(op: u32, r: &mut DeleteMetadata) {
    let k = r.kind;
    unsafe {
        if op == 1 {
            r.mode = match k {
                0 => {
                    let rel = &*r.relation.cast::<pg::RelationData>();
                    i32::from((*rel.rd_rel).relkind == b'i' as c_char && !(*rel.rd_index).indisvalid)
                }
                1 => i32::from(pg::TransactionIdIsInProgress(r.oid)),
                2 => i32::from(pg::GlobalVisCheckRemovableFullXid(
                    ptr::null_mut(),
                    pg::FullTransactionId { value: r.value },
                )),
                3 => i32::from(pg::GlobalVisCheckRemovableXid(ptr::null_mut(), r.oid)),
                _ => i32::from((*(*r.relation.cast::<pg::RelationData>()).rd_rel).relkind == b'i' as c_char),
            };
        } else if op == 3 {
            #[cfg(feature = "testing")]
            match k {
                0 => {
                    DU_IMAGE_WALKS.fetch_add(1, Ordering::Relaxed);
                }
                1 => {
                    sift_pend_del_reads.fetch_add(1, Ordering::Relaxed);
                }
                _ => {
                    r.mode = i32::from(
                        r.oid != INVALID_BLOCK_NUMBER
                            && crate::f2::storage::l0::ops::pg::calls::test_fails(c"dv_replace_write"),
                    )
                }
            }
            #[cfg(not(feature = "testing"))]
            {
                r.mode = 0;
            }
        } else if op == 4 {
            match k {
                0 => pg::MemoryContextReset(r.relation.cast()),
                1 => pg::UnlockReleaseBuffer(r.mode),
                2 => {
                    *r = DeleteMetadata {
                        relation: pg::BufferGetPage(r.mode).cast(),
                        oid: pg::BufferGetBlockNumber(r.mode),
                        ..Default::default()
                    }
                }
                _ => {}
            }
        }
    }
}

pub(crate) fn du_fast_sift(op: u32, r: &mut DeleteMetadata) {
    let k = r.kind;
    unsafe {
        if op == 1 {
            r.mode = i32::from(if k == 4 {
                (crate::host::bindings().maint.sift_maint_step_can_write_est)(r.value, r.size, r.mode != 0)
            } else {
                sift_vm_rmgr_active()
            });
        } else if op == 2 {
            #[cfg(feature = "testing")]
            record_du_phase_visit(if (0..=3).contains(&k) { k as usize } else { 4 });
        } else if op == 4 {
            match k {
                3 => {
                    let _ = take_raw_box(r.relation.cast::<HashMap<u64, *const CSiftPartDesc>>());
                    r.relation = ptr::null_mut();
                }
                4 => {
                    r.value = (crate::host::bindings().crt.sift_part_appends)(&(*r.relation).locator(), r.value as u32)
                }
                5 => {
                    let rel = &*r.relation;
                    if r.mode > 0 {
                        let p: *const u32 = r.state.cast();
                        let exts: Vec<CSiftExtent> = opt_slice(p, r.mode as usize)
                            .iter()
                            .map(|&start| CSiftExtent { start, nblocks: 1 })
                            .collect();
                        sift_fsm_release_quiet(Some(rel), &exts, 0);
                    }
                    if r.result_code != 0 {
                        note_orphans(rel);
                    }
                }
                _ => {}
            }
        }
    }
}

fn du_op_del1_inner(r: &mut WriteDeletes) -> Result<(), SiftError> {
    unsafe {
        match r.kind {
            2 if (crate::host::bindings().crt.sift_meta_resolve_minor)(r.relation) >= SIFT_F2_FMT_2_3 => {
                guard(|| sift_col_meta_upgrade_minor(r.relation, SIFT_F2_FMT_2_3, SIFT_F23_DV_V2))?;
            }
            3 => {
                let qp: *const CDvQPage = r.page.cast();
                du_write_queued_inner(&*r.relation, opt_slice(qp, r.mode.max(0) as usize))?;
            }
            4 => du_write_streams(&*r.relation, r)?,
            7 => {
                let _ = (crate::host::bindings().crt.sift_wal_snapshot_conflict)(r.relation, r.oid, r.value);
            }
            8 => {
                #[cfg(feature = "testing")]
                record_du_phase_visit(5);
                let derived = (crate::host::bindings().root.sift_am_oid_is_derived)(
                    (*(*r.relation.cast::<pg::RelationData>()).rd_rel).relam,
                );
                r.mode = if !derived {
                    let st = guard(|| sift_f2_store_open(r.relation))?;
                    if !st.is_null() { c_int::from((*st).spec.time_cols[0]) - 1 } else { -1 }
                } else {
                    -1
                };
            }
            9 => {
                let app_ptr = r.page.cast::<CDvAppend>();
                let app = &*app_ptr;
                let dp: *const u8 = app_ptr.cast::<u8>().add(offset_of!(CDvAppend, cov_bytes) + size_of::<u32>());
                du_dv_write_delta(
                    &*r.relation,
                    &*r.snapshot.cast(),
                    app,
                    opt_slice(dp, app.cov_bytes as usize + (app.header.stream_len - app.oldlen) as usize),
                )?;
            }
            10 => {
                let p: *const CSiftPartDesc = r.snapshot.cast();
                let map: HashMap<u64, *const CSiftPartDesc> = opt_slice(p, r.mode.max(0) as usize)
                    .iter()
                    .map(|part| (part.part_gen, ptr::from_ref(part)))
                    .collect();
                r.relation = Box::into_raw(Box::new(map)).cast();
            }
            11 => {
                r.snapshot = (*r.relation.cast::<HashMap<u64, *const CSiftPartDesc>>())
                    .get(&r.value)
                    .copied()
                    .unwrap_or(ptr::null())
                    .cast_mut()
                    .cast();
            }
            12 => r.snapshot = guard(|| crate::host::sift_part_granule_dir(r.relation, r.snapshot.cast()))?.cast(),
            14 => {
                let rel = &*r.relation;
                let buf = PgBuf::read(rel, r.oid, Lock::Share)?;
                let pg: &[u8; BLCKSZ] = buf.page();
                guard(|| sift_page_expect(rel, pg, r.oid, SiftPageType::Delvec as u32, r.value, SIFT_PART_ID_ANY))?;
                Plain::as_bytes_mut(&mut *r.snapshot.cast::<CDvHeaderData>())
                    .copy_from_slice(&pg[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + size_of::<CDvHeaderData>()]);
                r.size = (u64::from(sift_abi::bytes::u32_at(pg, 0)) << 32) | u64::from(sift_abi::bytes::u32_at(pg, 4));
            }
            15 => guard(|| {
                (crate::host::bindings().preagg.sift_derived_request_for_base_part)(
                    &*r.relation,
                    if r.mode != 0 { 4 } else { 1 },
                    r.result_code as u64,
                )
            })?,
            16 => {
                #[cfg(feature = "testing")]
                guard(|| match r.mode {
                    0 => {
                        let key = i64::from(sift_test_col_del_fold_gate.load(Ordering::Relaxed));
                        if key > 0 {
                            pg::DirectFunctionCall1Coll(Some(pg::pg_advisory_lock_int8), 0, key as usize);
                            pg::DirectFunctionCall1Coll(Some(pg::pg_advisory_unlock_int8), 0, key as usize);
                        }
                    }
                    1 => sift_pg_base::pg::externs::sift_test_phase_wait(116),
                    _ => sift_pg_base::pg::externs::sift_test_phase_wait(63),
                })?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn du_op_del2_inner(r: &mut WriteDeletes) -> Result<(), SiftError> {
    unsafe {
        let rel = &*r.relation;
        match r.kind {
            0 => {
                let (n, mp, rp, ep) = (
                    r.mode.max(0) as usize,
                    r.snapshot.cast::<CMetaNew>(),
                    r.page.cast::<CXlPdAppend>(),
                    r.records.cast::<*const CPendDelRec>(),
                );
                let recs = opt_slice_mut(rp, n);
                let enc: Vec<&[CPendDelRec]> =
                    recs.iter().zip(opt_slice(ep, n)).map(|(rec, &p)| opt_slice(p, usize::from(rec.held))).collect();
                du_write_pd_batch(rel, opt_slice(mp, n), recs, &enc)?;
            }
            1 | 2 => {
                let buf =
                    lock_pd_page_inner(rel, r.oid, r.block, if r.kind == 1 { BUFFER_LOCK_SHARE } else { r.mode })?;
                let pg = pg::BufferGetPage(buf).cast::<u8>();
                if r.kind == 1 {
                    copy_opt(pg, r.snapshot.cast::<u8>(), BLCKSZ);
                    pg::UnlockReleaseBuffer(buf);
                } else {
                    (r.result_code, r.snapshot) = (buf, pg.cast());
                }
            }
            3 => {
                let mut x = PgXlog::start(rel)?;
                let slot =
                    x.register(PgBuf::from_raw(lock_pd_page_inner(rel, r.oid, r.block, BUFFER_LOCK_EXCLUSIVE)?))?;
                let pg: &mut [u8; BLCKSZ] = x.page_mut(slot);
                let off = SIFT_PAGE_DATA_OFFSET + offset_of!(CPendDelPageData, next_or_prev_blk);
                pg[off..off + 4].copy_from_slice(&INVALID_BLOCK_NUMBER.to_ne_bytes());
                sift_page_seal(Some(pg));
                x.finish()?;
            }
            4 | 5 => {
                let (buf, rec, ep) = (
                    if r.kind == 4 { r.mode } else { blk_new_inner(rel, r.oid)? },
                    &*r.snapshot.cast::<CXlPdAppend>(),
                    r.page.cast::<CPendDelRec>(),
                );
                let enc = opt_slice(ep, usize::from(rec.held));
                if r.kind == 4 && sift_vm_rmgr_active() {
                    pd_xlog_append(rel, buf, rec, enc);
                    pg::UnlockReleaseBuffer(buf);
                } else {
                    let mut x = PgXlog::start(rel)?;
                    let pg_buf = PgBuf::from_raw(buf);
                    let slot = if r.kind == 4 { x.register(pg_buf)? } else { x.register_new(pg_buf)? };
                    sift_pd_apply(&mut *x.page_mut(slot), rec, enc.as_ptr());
                    x.finish()?;
                }
            }
            6 => du_link_forward_page(rel, r.oid, r.block, r.part_id)?,
            7 => {
                let buf = if r.mode != 0 { r.result_code } else { blk_new_inner(rel, r.oid)? };
                let pg = crate::f2::manifest::core_f2_wrap::sift_f2_pg_xlog_register_try(
                    &mut *r.snapshot.cast::<CSiftXlog>(),
                    buf,
                    if r.mode != 0 { 0 } else { GENERIC_XLOG_FULL_IMAGE },
                )?;
                sift_pd_apply(&mut *pg, &*r.page.cast::<CXlPdAppend>(), r.records.cast::<CPendDelRec>());
                r.source = ptr::from_mut(pg).cast();
            }
            10 => {
                r.mode = i32::from(guard(|| {
                    if r.result_code != 0 {
                        sift_f2_maint_wake(r.relation, SIFT_MK_PEND_DEL_FOLD as c_int, r.value, r.snapshot.cast())
                    } else {
                        sift_f2_maint_request(r.relation, SIFT_MK_PEND_DEL_FOLD as c_int, r.value, r.snapshot.cast())
                    }
                })?)
            }
            11 => guard(|| sift_f2_maint_note_parts(r.relation, r.snapshot.cast(), 1, false))?,
            12 => {
                guard(|| (crate::host::bindings().maint.sift_f2_maint_note_flushes)(r.relation, r.snapshot.cast(), 1))?
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn du_op_vis(r: &mut WriteDeletes, err: Option<&mut SiftErrBuf>) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err.map_or(ptr::null_mut(), ptr::from_mut), || match r.kind {
            0 => {
                if let Some(f) = (*r.relation.cast::<CDvOps>()).fxid {
                    r.value = f((*r.relation.cast::<CDvOps>()).ctx, r.oid);
                }
            }
            1 => {
                if let Some(f) = (*r.relation.cast::<CDvOps>()).committed {
                    r.value = u64::from(f((*r.relation.cast::<CDvOps>()).ctx, r.oid));
                }
            }
            5 => sift_dvd_horizon_open(&mut *r.relation.cast::<CDvHorizon>()),
            6 => pg::CheckForSerializableConflictOut(r.relation.cast(), r.oid, r.snapshot.cast()),
            13 => {
                r.snapshot = pg::AllocSetContextCreateInternal(
                    r.relation.cast(),
                    r.page.cast(),
                    pg::ALLOCSET_SMALL_MINSIZE as usize,
                    pg::ALLOCSET_SMALL_INITSIZE as usize,
                    pg::ALLOCSET_SMALL_MAXSIZE as usize,
                )
                .cast()
            }
            _ => {}
        })
    }
}

pub(crate) fn du_op_del(which: u8, r: &mut WriteDeletes, err: Option<&mut SiftErrBuf>) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err.map_or(ptr::null_mut(), ptr::from_mut), || {
            if which == 1 { du_op_del1_inner(r) } else { du_op_del2_inner(r) }
        })
    }
}
