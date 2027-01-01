use super::{pg, pg_err, pg_sqlstate, sift_r3_host_check_interrupts};
use crate::abi::pg_types::CMetaRelInfoOut;
use crate::crt::meta_peek::{
    CMetaPeek, SIFT_FMT_EMPTY, SIFT_FORMAT2_MAJOR, resolve_version, sift_rs_r3_maint_storage_failed,
    sift_rs_r3_maint_storage_step, sift_rs_r3_quar_meta_info,
};
use crate::crt::pg_rs_call;
use crate::crt::verify::{
    CExtent, CExtentVisitFn, CFreeExtent, CSegEntry, sift_rs_r3_store_extent_map, sift_rs_r3_store_immutable_extents,
    sift_rs_r3_store_verify,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_host::{RelHandle, SiftError};
use sift_page::page::{SiftPageOpaque, page_layout_ok};
use sift_page::{PageAt, PageSource, PinnedPage};
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
use sift_pg_base::pg::pages::PgPages;
use sift_pg_f2_storage::manifest::legacy_fsm::mf_rt_read;
use sift_pg_f2_storage::storage::common::pg_rs_call_out;
use sift_pg_f2_storage::storage::meta::plan;
super::host_fns! {
    pub(crate) fn sift_r3_host_verify_hwm(index: &HostRel) -> Result<u32, SiftError> => unsafe { pg::sift_crt_pg_walk_freelist(index.as_ptr().cast(), ptr::null_mut(), ptr::null_mut()).map(|v| v as u32) };
    pub(crate) fn sift_r3_host_store_removable(index: &HostRel, fxid: u64) -> Result<bool, SiftError> => unsafe { pg::sift_crt_pg_removable(index.as_ptr().cast(), fxid) };
}
super::host_fns! { unsafe
    pub(crate) fn sift_r3_host_verify_freelist_walk(index: &HostRel, cb: unsafe extern "C" fn(u32, *const CFreeExtent, u32, *mut c_void) -> bool, arg: *mut u8) -> Result<u32, SiftError> => pg::sift_crt_pg_walk_freelist(index.as_ptr().cast(), (cb as *mut u8).cast(), arg.cast()).map(|v| v as u32);
    pub(crate) fn sift_r3_host_verify_read_view(index: &HostRel) -> Result<*mut sift_pg_base::abi::engine::CSiftDirSnapshot, SiftError> => pg::sift_crt_pg_read_view(index.as_ptr().cast()).map(|v| v.cast());
    pub(crate) fn sift_r3_host_verify_release_view(index: &HostRel, snap: *mut sift_abi::HostSnap) => { pg::sift_crt_pg_release_view(index.as_ptr().cast(), snap.cast()); };
    pub(crate) fn sift_r3_host_verify_dir_read(index: &HostRel) -> Result<*mut sift_pg_base::abi::engine::CSiftDirSnapshot, SiftError> => pg::sift_crt_pg_read_dir(index.as_ptr().cast()).map(|p| p.cast());
    pub(crate) fn sift_r3_host_verify_dir_free(snap: *mut sift_abi::HostSnap) => { super::pg_syms::sift_dir_free(snap.cast()); };
}
fn read_checked_page(
    index: &HostRel,
    seg: &CSegEntry,
    page_type: i32,
    page: &mut [u8; SIFT_PAGE_PAYLOAD],
) -> Result<usize, SiftError> {
    let mut used = 0u32;
    // SAFETY: the relation is open, and the buffer holds the payload of a page.
    unsafe {
        pg::sift_crt_pg_read_page(
            index.as_ptr(),
            page.as_mut_ptr(),
            seg.header_blk,
            seg.gen_id,
            page_type,
            &mut used,
        )?;
    }
    Ok(used as usize)
}
fn word_at(page: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(page[at..at + 4].try_into().unwrap_or_default())
}
fn corrupt_page(message: String) -> SiftError {
    pg_err(pg_sqlstate(b"XX002"), &message, None, None)
}
pub(crate) fn sift_r3_host_verify_read_seg_extents(
    index: &HostRel,
    s: &CSegEntry,
) -> Result<(*mut CExtent, u32, u32, u32), SiftError> {
    let mut page = [0u8; SIFT_PAGE_PAYLOAD];
    let used = read_checked_page(index, s, 3, &mut page)?;
    let n = word_at(&page, 128);
    if n > 1000 || used < 132 + (n as usize) * 8 {
        return Err(corrupt_page(format!(
            "Segment header block {} lists {n} extents in {used} bytes.",
            s.header_blk
        )));
    }
    let bytes = (n.max(1) as usize) * 8;
    // SAFETY: the source holds `bytes` bytes of the page.
    let extents = unsafe { crate::crt::host::palloc_copy_bytes(page[132..132 + bytes].as_ptr(), bytes)? };
    Ok((extents.cast(), n, word_at(&page, 44), word_at(&page, 48)))
}
pub(crate) fn sift_r3_host_verify_read_wbuf_lanes(
    index: &HostRel,
    s: &CSegEntry,
    heads: &mut [u32; crate::abi::consts::SIFT_LANES],
) -> Result<(), SiftError> {
    let mut page = [0u8; SIFT_PAGE_PAYLOAD];
    if read_checked_page(index, s, 6, &mut page)? < 104 {
        return Err(corrupt_page(format!("Write buffer header block {} is truncated.", s.header_blk)));
    }
    for (lane, head) in heads.iter_mut().enumerate() {
        *head = word_at(&page, 8 + lane * 12);
    }
    Ok(())
}
pub(crate) fn sift_r3_host_verify_wbuf_next(index: &HostRel, blk: u32, gen_id: u64) -> Result<u32, SiftError> {
    let mut page = [0u8; SIFT_PAGE_PAYLOAD];
    // SAFETY: the relation is open, and the buffer holds the payload of a page.
    unsafe { pg::sift_crt_pg_read_page(index.as_ptr(), page.as_mut_ptr(), blk, gen_id, 7, &mut 0)? };
    Ok(word_at(&page, 0))
}
pub(crate) struct CSnapInfoOut {
    pub(crate) segs: *const CSegEntry,
    pub(crate) nsegs: i32,
    pub(crate) nchain: i32,
    pub(crate) chain: *const u32,
    pub(crate) version: u32,
    pub(crate) hwm: u32,
    pub(crate) next_gen: u64,
}

pub(crate) unsafe fn sift_r3_host_verify_snap_info(
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
) -> CSnapInfoOut {
    let mut o = [0u64; 5];
    // SAFETY: the caller holds the snapshot, and the record is writable.
    unsafe { pg::sift_crt_pg_dir_info(snap.cast(), o.as_mut_ptr().cast()) };
    CSnapInfoOut {
        segs: ptr::with_exposed_provenance(o[0] as usize),
        nsegs: o[1] as i32,
        nchain: (o[1] >> 32) as i32,
        chain: ptr::with_exposed_provenance(o[2] as usize),
        version: o[3] as u32,
        hwm: (o[3] >> 32) as u32,
        next_gen: o[4],
    }
}
pub(crate) fn sift_r3_host_verify_page_in_flight(index: &HostRel, blk: u32) -> Result<Option<(u16, u64)>, SiftError> {
    let pages = unsafe { PgPages::new(RelHandle::from_raw(index.as_ptr()), |_, _, _, found| found) };
    let pin = pages.pin(PageAt::main(blk))?;
    let page = pin.read()?;
    let id = SiftPageOpaque::decode(&page);
    Ok(page_layout_ok(&page).then_some((id.page_type, id.generation)))
}
pub(crate) fn sift_r3_host_verify_gate19() -> Result<(), SiftError> {
    unsafe { pg::sift_crt_pg_gate_verify() }
}
pub(crate) unsafe fn sift_r3_host_verify_call_visit(
    visit: CExtentVisitFn,
    arg: *mut u8,
    what: *const c_char,
    gen_id: u64,
    start: u32,
    n: u64,
    pending: bool,
) -> Result<(), SiftError> {
    let Some(f) = visit else {
        return Ok(());
    };
    unsafe { sift_pg_base::pg::pg_try_call(|| f(arg.cast(), what, gen_id, start, n, pending)) }
}
pub(crate) unsafe fn sift_r3_host_bms_add(bms: &mut *mut u8, b: u32) -> Result<(), SiftError> {
    *bms = unsafe { pg::sift_crt_pg_bms_add((*bms).cast(), u64::from(b)) }?.cast();
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_host_bms_next(bms: *const sift_abi::PgBitmapset, prev: i32) -> i32 {
    unsafe { sift_pg_base::pg::ast::bms_iter(bms.cast()) }.find(|&x| x > prev).unwrap_or(-1)
}
pub unsafe extern "C" fn sift_store_immutable_extents(
    index: *mut HostRel,
    s: *const CSegEntry,
    nextents: *mut c_int,
) -> *mut CExtent {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            sift_rs_r3_store_immutable_extents(index, s, nextents, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_store_extent_map(index: *mut HostRel, visit: CExtentVisitFn, arg: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_rs_r3_store_extent_map(index, visit, arg, eb)) };
}
pub unsafe extern "C" fn sift_store_verify(index: *mut HostRel) {
    unsafe { pg_rs_call(index, |eb| sift_rs_r3_store_verify(index, eb)) };
}
super::host_fns! {
    pub(crate) fn sift_r3_host_meta_major_memo_slot() -> usize => unsafe { pg::sift_crt_pg_memo_slot() as usize };
    pub(crate) fn sift_r3_host_meta_base_size() -> u32 => unsafe { pg::sift_crt_pg_meta_size() as u32 };
    pub(crate) fn sift_r3_host_meta_module_version() -> *const c_char => unsafe { pg::sift_crt_pg_module_version() };
    pub(crate) fn sift_r3_host_meta_new_format_journal() -> bool => unsafe { super::pg_syms::sift_new_format_journal };
    pub(crate) fn sift_r3_host_meta_test_create_f1() -> bool => test_create_format1();
    pub(crate) fn sift_r3_host_meta_format_version() -> i32 => unsafe { super::pg_syms::sift_format_version };
    pub(crate) fn sift_r3_host_meta_format_write_ceiling() -> i32 => unsafe { super::pg_syms::sift_format_write_ceiling };
}
fn test_create_format1() -> bool {
    #[cfg(feature = "testing")]
    // SAFETY: a setting of this backend.
    let on = unsafe { super::pg_syms::sift_test_create_format1 };
    #[cfg(not(feature = "testing"))]
    let on = false;
    on
}
pub(crate) fn sift_r3_host_meta_rel_info(rel: &HostRel) -> CMetaRelInfoOut {
    let mut o = [0u32; 5];
    // SAFETY: the relation is open, and the record is writable.
    unsafe { pg::sift_crt_pg_locator(rel.as_ptr().cast(), o.as_mut_ptr().cast()) };
    CMetaRelInfoOut {
        oid: o[0],
        loc: CRelFileLocator { spc_oid: o[1], db_oid: o[2], rel_number: o[3] },
        rk: o[4] as u8 as c_char,
        pers: (o[4] >> 8) as u8 as c_char,
        has_storage: (o[4] >> 16) & 1 != 0,
    }
}
pub(crate) fn sift_r3_host_meta_peek_block0(rel: &HostRel) -> Result<CMetaPeek, SiftError> {
    let info = sift_r3_host_meta_rel_info(rel);
    if !info.has_storage {
        return Ok(CMetaPeek { status: SIFT_FMT_EMPTY, ..Default::default() });
    }
    // SAFETY: the locator is the one of the open relation, and the cache writes the record only on a hit.
    unsafe {
        if !mf_rt_read::sift_struct_read_active() {
            let mut cached = CMetaPeek::default();
            if plan::sift_col_meta_plan_cache_peek((&raw const info.loc).cast(), (&raw mut cached).cast()) {
                return Ok(cached);
            }
        }
    }
    peek_meta_page(rel)
}
pub(crate) fn peek_meta_page(rel: &HostRel) -> Result<CMetaPeek, SiftError> {
    let index = rel.as_ptr().cast();
    // SAFETY: the relation is open, and the buffers hold what the calls write.
    unsafe {
        if pg::sift_crt_pg_nblocks(index)? == 0 {
            return Ok(CMetaPeek { status: SIFT_FMT_EMPTY, ..Default::default() });
        }
        let held = mf_rt_read::sift_struct_read_meta(rel.as_ptr().cast());
        let mut page = [0u8; SIFT_PAGE_PAYLOAD];
        let (mut is_new, mut valid, mut kind, mut used) = (false, false, 0, 0);
        pg::sift_crt_pg_peek_meta(index, held, page.as_mut_ptr(), &mut is_new, &mut valid, &mut kind, &mut used)?;
        let peek = crate::crt::meta_peek::sift_rs_r3_meta_peek_page(is_new, valid, kind, used, page.as_ptr());
        if held == 0 {
            let loc = sift_r3_host_meta_rel_info(rel).loc;
            let cached: plan::CMetaPeek = ptr::read((&raw const peek).cast());
            plan::sift_col_meta_plan_cache_put_peek((&raw const loc).cast(), cached);
        }
        Ok(peek)
    }
}
pub(crate) fn sift_r3_host_meta_inspect_ops_ptrs() -> (*const u8, *const u8, *const u8) {
    (
        (&raw const super::pg_syms::sift_f2_inspect_ops).cast(),
        (&raw const super::pg_syms::sift_f1_table_inspect_ops).cast(),
        (&raw const super::pg_syms::sift_directory_inspect_ops).cast(),
    )
}
#[inline]
pub(crate) fn sift_r3_host_api_am_is_derived(am: i32) -> bool {
    matches!(am, 3..=5)
}
#[inline]
pub(crate) fn sift_r3_host_tbl_is_table(rel: &HostRel) -> bool {
    unsafe { super::pg_syms::sift_tbl_is_table(rel.as_ptr().cast()) }
}
#[inline]
pub(crate) fn sift_r3_host_col_is_index(rel: &HostRel) -> bool {
    unsafe { super::pg_syms::sift_col_is_index(rel.as_ptr().cast()) }
}
pub unsafe extern "C" fn sift_meta_peek_format(rel: *mut HostRel) -> CMetaPeek {
    unsafe {
        pg_result_out(rel, CMetaPeek { status: SIFT_FMT_EMPTY, ..Default::default() }, |out| {
            *out = sift_r3_host_meta_peek_block0(&*rel)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_meta_is_f2(rel: *mut HostRel) -> bool {
    unsafe { sift_meta_peek_format(rel).major == SIFT_FORMAT2_MAJOR }
}
pub unsafe extern "C" fn sift_meta_resolve_major(rel: *mut HostRel) -> u16 {
    unsafe {
        pg_result_out(rel, 0u16, |out| {
            *out = resolve_version(&*rel)?.0;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_meta_resolve_minor(rel: *mut HostRel) -> u16 {
    unsafe {
        pg_result_out(rel, 0u16, |out| {
            *out = resolve_version(&*rel)?.1;
            Ok(())
        })
    }
}
pub unsafe fn sift_maint_storage_failed(rel: &HostRel, ed: *const sift_abi::PgErrorData) {
    unsafe { pg_result(rel.as_ptr(), || sift_rs_r3_maint_storage_failed(&*rel.as_ptr(), ed.cast())) };
}
pub unsafe fn sift_maint_storage_step(rel: &HostRel, claim: *const sift_abi::handles::SiftMaintClaim) -> c_int {
    unsafe {
        let is_ts = pg::sift_crt_pg_track_seal(claim.cast());
        pg_result_out(rel.as_ptr(), 0, |out| {
            *out = sift_rs_r3_maint_storage_step(&*rel.as_ptr(), claim.cast(), is_ts)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_quar_meta_info(
    index: *mut HostRel,
    code: *mut c_int,
    reason: *mut c_char,
    len: usize,
) -> bool {
    unsafe {
        pg_result_out(index, false, |out| {
            *out = sift_rs_r3_quar_meta_info(&*index, code, reason, len)?;
            Ok(())
        })
    }
}
/// Starts a transaction and lists our indexes and tables in it.
unsafe fn sift_indexes() -> Result<Vec<u32>, SiftError> {
    // SAFETY: the catalog is set up, and each row of pg_class is read inside the scan.
    unsafe {
        pg::sift_crt_pg_start_tx()?;
        let cat = &*super::pg_syms::sift_catalog();
        let mut oids = Vec::new();
        crate::crt::host::leaf::op::scan_pg_class(|row| {
            let (oid, relam) = (word_at(row, 0), word_at(row, 84));
            let kind = row[sift_pg_base::sys::pg_layout().class_relkind];
            let index = kind == b'i'
                && (relam == cat.col_am || relam == cat.am || super::pg_syms::sift_am_oid_is_derived(relam));
            if index || (matches!(kind, b'r' | b'm') && relam == cat.tbl_am) {
                oids.push(oid);
            }
            Ok(())
        })?;
        Ok(oids)
    }
}
pub unsafe extern "C" fn sift_maint_rescan_db() {
    unsafe {
        pg_global::result(|| {
            for oid in sift_indexes()? {
                sift_pg_base::pg::pg_try(|eb| sift_r3_host_check_interrupts(eb))?;
                pg::sift_crt_pg_rescan_one(oid)?;
            }
            pg::sift_crt_pg_end_scan_tx()
        });
    }
}
pub unsafe fn sift_meta_restart_maintenance(index: &HostRel, col: bool) {
    unsafe {
        pg_result(index.as_ptr(), || {
            let is_der = super::pg_syms::sift_am_oid_is_derived(crate::crt::host::leaf::q_sql::sql_rel_am(index));
            if is_der {
                let mut wants = false;
                pg::sift_crt_pg_restart_derived(index.as_ptr(), &mut wants)?;
                if wants {
                    return pg::sift_crt_pg_derived_request(index.as_ptr().cast());
                }
                return Ok(());
            }
            if col && sift_r3_host_meta_peek_block0(&*index.as_ptr())?.major == SIFT_FORMAT2_MAJOR {
                return pg::sift_crt_pg_rescan(index.as_ptr().cast());
            }
            pg::sift_crt_pg_request_worker(index.as_ptr().cast(), u64::from(col))
        });
    }
}
super::host_fns! {
    pub(crate) fn sift_r3_host_verify_rel_nblocks(index: &HostRel) -> Result<u32, SiftError> => unsafe { pg::sift_crt_pg_nblocks(index.as_ptr().cast()) };
    pub(crate) fn sift_r3_host_palloc(bytes: usize) -> Result<*mut u8, SiftError> => unsafe { crate::crt::host::leaf::op::palloc(bytes as u64) };
    pub(crate) fn sift_r3_host_col_f1_track_step(rel: &HostRel) -> Result<i32, SiftError> => unsafe { pg::sift_crt_pg_track_step(rel.as_ptr().cast()) };
}
super::host_fns! { unsafe
    pub(crate) fn sift_r3_host_repalloc(ptr: *mut sift_abi::HostWriteTarget, bytes: usize) -> Result<*mut u8, SiftError> => pg::sift_crt_pg_resize(ptr, bytes as u64);
    pub(crate) fn sift_r3_host_col_meta_note_failure(rel: &HostRel, ed: *const u8) -> Result<(), SiftError> => pg::sift_crt_pg_col_failure(rel.as_ptr().cast(), crate::ffi_ptr(ed));
    pub(crate) fn sift_r3_host_f2_maint_step(rel: &HostRel, claim: *const u8) -> Result<i32, SiftError> => pg::sift_crt_pg_maint_step(rel.as_ptr().cast(), crate::ffi_ptr(claim)).map(|v| v as i32);
    pub(crate) fn sift_r3_host_f2_quarantine_info(index: &HostRel, sqlerrcode: *mut i32, reason: *mut c_char, reason_len: usize) -> Result<bool, SiftError> => pg::sift_crt_pg_quarantine_info(index.as_ptr().cast(), sqlerrcode.cast(), reason.cast(), reason_len as u64);
}
