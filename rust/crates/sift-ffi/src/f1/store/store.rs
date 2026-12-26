//! Live C-ABI cutover for `src/core/f1/store/dirmemo.c` and the read/check/meta paths
//! of `src/core/f1/store/store.c` (both deleted), backed by `sift-f1-store`.

use crate::f1::store::shims::{
    sift_f1c_buf_page_info, sift_f1c_dir_has_page_try, sift_f1c_dir_memo_cache_register,
    sift_f1c_dir_read_raw_try, sift_f1c_dir_reload_try, sift_f1c_dir_snap_copy_bytes_try,
    sift_f1c_dir_snap_info, sift_f1c_dir_version_pin_peek_try, sift_f1c_err_format_newer_try,
    sift_f1c_err_live_corrupt_try, sift_f1c_index_known_out_try, sift_f1c_limit_max_segments,
    sift_f1c_meta_peek_try, sift_f1c_meta_upgrade_bm25_f21_try, sift_f1c_new_gen_try,
    sift_f1c_recovery_in_progress, sift_f1c_rekey_layout_try, sift_f1c_rel_name,
    sift_f1c_rel_oid_file, sift_f1c_unlock_buf,
};
use crate::guard::host_try;
use crate::guard::opt_slice;
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::wire::{
    SIFT_DIR_FLAT_MAX, SIFT_DIR_WIDE_MAX, SIFT_DIRECTORY_BLKNO, SIFT_FORMAT_MAJOR,
    SIFT_FORMAT_MINOR_BM25_F21, SIFT_MAGIC, SiftPageType, SiftSegKind,
};
use sift_host::SiftError;

use crate::f1::common::corrupt_index_err;
use crate::f1::common::err_from_buf;
use crate::f1::common::pg_alloc_u8 as pg_alloc;
use crate::f1::consts::SIFT_BLCKSZ;
use crate::f1::consts::SIFT_PAGE_DATA_OFFSET;
use crate::f1::consts::SIFT_PAGE_SPECIAL_SIZE;
use crate::f1::store::types::CSiftSegEntry;
use crate::ffi_guard;

const DIR_MEMO_SIZE: usize = 8;
use crate::abi::consts::SIFT_META_BM25_64BIT;
use crate::f1::consts::SIFT_COL_META_FLAG;
const SIFT_DIR_POLICY_MAX: i64 = 1024;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSbRange {
    pub lo: u32,
    pub hi: u32,
}

#[repr(C)]
struct DirMemoSlot {
    index_oid: u32,
    rel_file: u32,
    used: u64,
    version: u32,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct DirMemoCache {
    registered: bool,
    slots: [Option<DirMemoSlot>; DIR_MEMO_SIZE],
}

thread_local! {
    static DIR_MEMO: RefCell<DirMemoCache> = RefCell::new(DirMemoCache::default());
}

use crate::r3_core_ffi::cachebudget_evict::sift_cache_tick;

fn sift_cache_room(bytes: usize) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `ok` and `eb` are valid stack locals.
    let st = unsafe {
        crate::r3_core_ffi::cachebudget_evict::sift_rs_r3_cache_room(bytes, &mut ok, &mut eb)
    };
    st == SiftStatus::Ok && ok
}

pub(crate) fn rel_name(index: *mut c_void) -> String {
    let mut buf = [0u8; 128];
    // SAFETY: reads relation name into stack buffer.
    unsafe { sift_f1c_rel_name(index, buf.as_mut_ptr(), buf.len()) };
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

fn page_corrupt(index: *mut c_void, ptype: u16, detail: String) -> SiftError {
    if ptype == SiftPageType::Live as u16 {
        let mut cmsg = detail.into_bytes();
        cmsg.push(0);
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: raises exact LIVE_CORRUPT error with hint via SIFT_HOST_TRY.
        let st = unsafe {
            sift_f1c_err_live_corrupt_try(index, cmsg.as_ptr().cast::<core::ffi::c_char>(), &mut eb)
        };
        err_from_buf(st, &eb)
    } else {
        corrupt_index_err(
            format!("sift index \"{}\" is corrupted", rel_name(index)),
            detail,
        )
    }
}

/// Callback for PG `SiftCacheKind.oldest` (`core_dir_memo`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_dir_memo_oldest() -> u64 {
    DIR_MEMO.with(|cell| {
        let c = cell.borrow();
        c.slots
            .iter()
            .flatten()
            .map(|s| s.used)
            .min()
            .unwrap_or(u64::MAX)
    })
}

/// Callback for PG `SiftCacheKind.evict` (`core_dir_memo`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_dir_memo_evict() -> bool {
    DIR_MEMO.with(|cell| {
        let mut c = cell.borrow_mut();
        let mut best: Option<(usize, u64)> = None;
        for (i, slot) in c.slots.iter().enumerate() {
            if let Some(s) = slot
                && best.is_none_or(|(_, u)| s.used < u)
            {
                best = Some((i, s.used));
            }
        }
        if let Some((idx, _)) = best {
            c.slots[idx] = None;
            true
        } else {
            false
        }
    })
}

/// Direct C export: `sift_dir_memo_drop`.
///
/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_memo_drop(index: *mut c_void) {
    let mut oid = 0u32;
    let mut file = 0u32;
    // SAFETY: reads relation OID and relNumber.
    unsafe { sift_f1c_rel_oid_file(index, &mut oid, &mut file) };
    DIR_MEMO.with(|cell| {
        let mut c = cell.borrow_mut();
        for slot in &mut c.slots {
            if let Some(s) = slot
                && s.index_oid == oid
                && s.rel_file == file
            {
                *slot = None;
                break;
            }
        }
    });
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_dir_read_memo`.
pub(crate) unsafe fn sift_rs_f1_dir_read_memo(
    index: *mut c_void,
    snap_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut oid = 0u32;
        let mut file = 0u32;
        // SAFETY: reads relation OID and relNumber.
        unsafe { sift_f1c_rel_oid_file(index, &mut oid, &mut file) };
        let candidate_ver = DIR_MEMO.with(|cell| {
            let c = cell.borrow();
            c.slots
                .iter()
                .flatten()
                .find(|s| s.index_oid == oid && s.rel_file == file)
                .map(|s| s.version)
        });
        if let Some(ver) = candidate_ver {
            let mut known_out = false;
            // SAFETY: checks quarantine state under SIFT_HOST_TRY.
            host_try(|eb| unsafe { sift_f1c_index_known_out_try(index, &mut known_out, eb) })?;
            if !known_out {
                let mut cur_ver = 0u32;
                // SAFETY: pins block 1 and peeks version under SIFT_HOST_TRY.
                host_try(|eb| unsafe {
                    sift_f1c_dir_version_pin_peek_try(index, &mut cur_ver, eb)
                })?;
                if cur_ver == ver {
                    let tick = sift_cache_tick();
                    let bytes = DIR_MEMO.with(|cell| {
                        let mut c = cell.borrow_mut();
                        for slot in &mut c.slots {
                            if let Some(s) = slot
                                && s.index_oid == oid
                                && s.rel_file == file
                            {
                                s.used = tick;
                                return Some(s.bytes.clone());
                            }
                        }
                        None
                    });
                    if let Some(b) = bytes {
                        // SAFETY: copies cached snapshot bytes into CurrentMemoryContext.
                        host_try(|eb| unsafe {
                            sift_f1c_dir_snap_copy_bytes_try(b.as_ptr(), b.len(), snap_out, eb)
                        })?;
                        return Ok(());
                    }
                }
            }
        }
        let mut snap: *mut c_void = ptr::null_mut();
        let mut nbytes: usize = 0;
        let mut ver: u32 = 0;
        let mut cacheable = false;
        // SAFETY: reads full directory snapshot under SIFT_HOST_TRY.
        host_try(|eb| unsafe {
            sift_f1c_dir_read_raw_try(
                index,
                true,
                ptr::null(),
                &mut snap,
                &mut nbytes,
                &mut ver,
                &mut cacheable,
                eb,
            )
        })?;
        if cacheable && nbytes > 0 {
            // SAFETY: checks backend cache room.
            if sift_cache_room(nbytes) {
                // SAFETY: `snap` is valid for `nbytes` bytes.
                let raw = unsafe { slice::from_raw_parts(snap.cast::<u8>(), nbytes) }.to_vec();
                let tick = sift_cache_tick();
                let need_reg = DIR_MEMO.with(|cell| {
                    let mut c = cell.borrow_mut();
                    let first = !c.registered;
                    c.registered = true;
                    let target = c
                        .slots
                        .iter()
                        .position(|s| {
                            s.as_ref()
                                .is_some_and(|e| e.index_oid == oid && e.rel_file == file)
                        })
                        .or_else(|| c.slots.iter().position(Option::is_none))
                        .unwrap_or_else(|| {
                            c.slots
                                .iter()
                                .enumerate()
                                .min_by_key(|(_, s)| s.as_ref().map_or(u64::MAX, |e| e.used))
                                .map_or(0, |(i, _)| i)
                        });
                    c.slots[target] = Some(DirMemoSlot {
                        index_oid: oid,
                        rel_file: file,
                        used: tick,
                        version: ver,
                        bytes: raw,
                    });
                    first
                });
                if need_reg {
                    // SAFETY: registers `core_dir_memo` cache kind with PG cache budget.
                    unsafe { sift_f1c_dir_memo_cache_register() };
                }
            }
        }
        // SAFETY: `snap_out` is writable.
        unsafe { *snap_out = snap };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_dir_corpus_stats`.
pub(crate) unsafe fn sift_rs_f1_dir_corpus_stats(
    index: *mut c_void,
    ndocs_out: *mut u64,
    sum_dl_out: *mut u64,
    seg_bytes_out: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut snap: *mut c_void = ptr::null_mut();
        // SAFETY: calls `sift_rs_f1_dir_read_memo` with the same `err` buffer.
        let st = unsafe { sift_rs_f1_dir_read_memo(index, &mut snap, err) };
        if st != SiftStatus::Ok {
            // SAFETY: `err` is valid when passed from `SIFT_RS_CALL`.
            let eb_ref = unsafe { &*err };
            return Err(err_from_buf(st, eb_ref));
        }
        if snap.is_null() {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        }
        let mut ndocs = 0u64;
        let mut sum_dl = 0u64;
        let mut nsegs = 0i32;
        let mut segs_ptr: *const CSiftSegEntry = ptr::null();
        // SAFETY: reads snapshot header and segment slice.
        unsafe { sift_f1c_dir_snap_info(snap, &mut ndocs, &mut sum_dl, &mut nsegs, &mut segs_ptr) };
        if ndocs == 0 || sum_dl == 0 {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        }
        // SAFETY: `segs_ptr` holds `nsegs` entries.
        let segs = unsafe { opt_slice(segs_ptr, nsegs.max(0) as usize) };
        let bytes: u64 = segs.iter().map(|s| s.bytes).sum();
        // SAFETY: output pointers are writable.
        unsafe {
            *ndocs_out = ndocs;
            *sum_dl_out = sum_dl;
            *seg_bytes_out = bytes;
            *ok_out = true;
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_dir_shared_sbs`.
pub(crate) unsafe fn sift_rs_f1_dir_shared_sbs(
    segs_ptr: *const CSiftSegEntry,
    nsegs: i32,
    ranges_out: *mut *mut CSiftSbRange,
    nranges_out: *mut i32,
    listed_out: *mut u64,
    shared_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `segs_ptr` holds `nsegs` entries.
        let segs = unsafe { opt_slice(segs_ptr, nsegs.max(0) as usize) };
        let mut edges: Vec<(u64, i32)> = Vec::with_capacity(segs.len() * 2);
        for s in segs {
            if s.kind == SiftSegKind::Immutable as u8 {
                edges.push((u64::from(s.sb_lo), 1));
                edges.push((u64::from(s.sb_hi) + 1, -1));
            }
        }
        edges.sort_unstable_by_key(|&(sb, _)| sb);
        let mut ranges: Vec<CSiftSbRange> = Vec::new();
        let mut cover = 0i32;
        let mut shared = 0u64;
        let mut listed = 0u64;
        let mut i = 0usize;
        while i < edges.len() {
            let sb = edges[i].0;
            let before = cover;
            while i < edges.len() && edges[i].0 == sb {
                cover += edges[i].1;
                i += 1;
            }
            if !ranges_out.is_null() {
                if before < 2 && cover >= 2 {
                    ranges.push(CSiftSbRange {
                        lo: sb as u32,
                        hi: 0,
                    });
                } else if before >= 2
                    && cover < 2
                    && let Some(last) = ranges.last_mut()
                {
                    last.hi = (sb - 1) as u32;
                }
            }
            if cover >= 2 && i < edges.len() {
                let span = edges[i].0 - sb;
                shared += span;
                listed += span * (cover as u64);
            }
        }
        if !ranges_out.is_null() {
            let alloc_n = ranges.len().max(segs.len()).max(1);
            // SAFETY: allocates output range array in CurrentMemoryContext.
            let out_p =
                unsafe { pg_alloc(ptr::null_mut(), alloc_n * size_of::<CSiftSbRange>(), false) }?
                    .cast::<CSiftSbRange>();
            if !ranges.is_empty() {
                // SAFETY: copies range elements into `out_p`.
                unsafe { ptr::copy_nonoverlapping(ranges.as_ptr(), out_p, ranges.len()) };
            }
            // SAFETY: `ranges_out` is writable.
            unsafe { *ranges_out = out_p };
        }
        if !nranges_out.is_null() {
            // SAFETY: `nranges_out` is writable.
            unsafe { *nranges_out = ranges.len() as i32 };
        }
        if !listed_out.is_null() {
            // SAFETY: `listed_out` is writable.
            unsafe { *listed_out = listed };
        }
        // SAFETY: `shared_out` is writable.
        unsafe { *shared_out = shared };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_store_check_page`.
pub(crate) unsafe fn sift_rs_f1_store_check_page(
    index: *mut c_void,
    buf: i32,
    ptype: u16,
    generation: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut blkno = 0u32;
        let mut page = [0u8; SIFT_BLCKSZ];
        let mut layout_ok = false;
        // SAFETY: copies locked page image and layout validity flag.
        unsafe { sift_f1c_buf_page_info(buf, &mut blkno, page.as_mut_ptr(), &mut layout_ok) };
        let (f_type, f_flags, f_part, f_gen) = if layout_ok {
            let sp = &page[SIFT_BLCKSZ - SIFT_PAGE_SPECIAL_SIZE..];
            (u16_at(sp, 0), u16_at(sp, 2), u32_at(sp, 4), u64_at(sp, 8))
        } else {
            (0, 0, 0, 0)
        };
        if layout_ok && f_type == ptype && f_gen == generation {
            if f_flags == 0 && f_part == 0 {
                return Ok(());
            }
            return Err(page_corrupt(
                index,
                ptype,
                format!(
                    "Block {blkno}: the page flags ({f_flags}) or partition word ({f_part}) of the special space are not zero."
                ),
            ));
        }
        // SAFETY: checks `RecoveryInProgress()`.
        if unsafe { sift_f1c_recovery_in_progress() } && generation != 0 {
            // SAFETY: unlocks `buf` before consulting directory on standby (matches P5).
            unsafe { sift_f1c_unlock_buf(buf) };
            let mut found = false;
            // SAFETY: checks if directory still lists `(generation, ptype, blkno)` under SIFT_HOST_TRY.
            host_try(|eb| unsafe {
                sift_f1c_dir_has_page_try(index, generation, ptype, blkno, &mut found, eb)
            })?;
            if !found {
                return Err(SiftError::Serialization {
                    msg: "sift segment recycled during scan, retry".to_owned(),
                });
            }
        }
        if !layout_ok {
            let pd_lower = u16_at(&page, 12);
            let pd_upper = u16_at(&page, 14);
            let pd_special = u16_at(&page, 16);
            return Err(page_corrupt(
                index,
                ptype,
                format!(
                    "Block {blkno} has an invalid page layout (lower {pd_lower}, upper {pd_upper}, special {pd_special})."
                ),
            ));
        }
        Err(page_corrupt(
            index,
            ptype,
            format!(
                "Block {blkno}: expected page type {ptype} generation {generation}, found type {f_type} generation {f_gen}."
            ),
        ))
    })
}

/// Validates a metapage payload (`check_meta`).
///
/// # Safety
/// Called via `SIFT_RS_CALL` from `r3_core_store_pg.c` after `sift_store_check_page`.
pub unsafe extern "C" fn sift_rs_f1_check_meta_payload(
    index: *mut c_void,
    page: *const u8,
    used: u32,
    meta_format_size: u32,
    meta_base_size: u32,
    meta_full_size: u32,
    max_minor: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `page` points to an 8 KiB PG page.
        let pg = unsafe { slice::from_raw_parts(page, SIFT_BLCKSZ) };
        let data = &pg[SIFT_PAGE_DATA_OFFSET..];
        let magic = u32_at(data, 0);
        let major = u16_at(data, 4);
        let minor = u16_at(data, 6);
        let hwm = u32_at(data, 52);
        if used < meta_format_size || magic != SIFT_MAGIC {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!("Bad metapage (magic 0x{magic:08x}, {used} bytes)."),
            ));
        }
        if major != SIFT_FORMAT_MAJOR || minor > max_minor {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: raises exact ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE via SIFT_HOST_TRY.
            let st = unsafe { sift_f1c_err_format_newer_try(index, major, minor, &mut eb) };
            return Err(err_from_buf(st, &eb));
        }
        if used < meta_base_size || used > meta_full_size {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!("Bad metapage (magic 0x{magic:08x}, {used} bytes)."),
            ));
        }
        let first_data = SIFT_DIRECTORY_BLKNO + 1;
        if hwm < first_data {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!("High-water mark {hwm} is below the first data block."),
            ));
        }
        Ok(())
    })
}

/// Validates a directory page payload (`check_dir`).
///
/// # Safety
/// Called via `SIFT_RS_CALL` from `r3_core_store_pg.c` after `sift_store_check_page`.
pub unsafe extern "C" fn sift_rs_f1_check_dir_payload(
    index: *mut c_void,
    page: *const u8,
    used: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `page` points to an 8 KiB PG page.
        let pg = unsafe { slice::from_raw_parts(page, SIFT_BLCKSZ) };
        let data = &pg[SIFT_PAGE_DATA_OFFSET..];
        let nsegs = u16_at(data, 4);
        let reserved = u16_at(data, 6);
        let chained = (reserved & 1) != 0;
        if (reserved & !1u16) != 0 || (chained && nsegs != 0) {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!("Directory holds {nsegs} segments with the flags {reserved}."),
            ));
        }
        let expected_used = if chained {
            12u32
        } else {
            8 + u32::from(nsegs) * (size_of::<CSiftSegEntry>() as u32)
        };
        if usize::from(nsegs) > SIFT_DIR_FLAT_MAX || used != expected_used {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!("Directory holds {nsegs} segments in {used} bytes."),
            ));
        }
        if chained {
            let root = u32_at(data, 8);
            if root <= SIFT_DIRECTORY_BLKNO || root == u32::MAX {
                return Err(corrupt_index_err(
                    format!("sift index \"{}\" is corrupted", rel_name(index)),
                    format!("The directory names the chain root {root}."),
                ));
            }
        }
        Ok(())
    })
}

/// Direct C export: `sift_dir_cap`.
///
/// # Safety
/// `meta` must point to a valid `SiftMetaPageData`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_cap(meta: *const c_void) -> i32 {
    // SAFETY: `flags` is at byte offset 20 of `SiftMetaPageData`.
    let flags = unsafe { ptr::read_unaligned(meta.cast::<u8>().add(20).cast::<u32>()) };
    if (flags & SIFT_COL_META_FLAG) != 0 {
        SIFT_DIR_WIDE_MAX as i32
    } else {
        // SAFETY: reads `max_segments` limit.
        unsafe { sift_f1c_limit_max_segments(SIFT_DIR_POLICY_MAX) as i32 }
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_dir_reload`.
pub(crate) unsafe fn sift_rs_f1_dir_reload(
    index: *mut c_void,
    slot: *mut *mut c_void,
    cxt: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reloads directory snapshot into `cxt` under SIFT_HOST_TRY.
        host_try(|eb| unsafe { sift_f1c_dir_reload_try(index, slot, cxt, eb) })
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_store_meta_peek`.
pub(crate) unsafe fn sift_rs_f1_store_meta_peek(
    index: *mut c_void,
    hash_out: *mut u32,
    flags_out: *mut u32,
    written_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: peeks metapage hash/flags under SIFT_HOST_TRY.
        host_try(|eb| unsafe {
            sift_f1c_meta_peek_try(index, hash_out, flags_out, written_out, eb)
        })
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_store_meta_upgrade_bm25_f21`.
pub(crate) unsafe fn sift_rs_f1_store_meta_upgrade_bm25_f21(
    index: *mut c_void,
    changed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: updates metapage flags and format_minor under SIFT_HOST_TRY.
        host_try(|eb| unsafe {
            sift_f1c_meta_upgrade_bm25_f21_try(
                index,
                SIFT_META_BM25_64BIT,
                SIFT_FORMAT_MINOR_BM25_F21,
                changed_out,
                eb,
            )
        })
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_store_rekey_layout`.
pub(crate) unsafe fn sift_rs_f1_store_rekey_layout(
    index: *mut c_void,
    hash: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: updates `analyzer_hash` via `sift_dir_update` under SIFT_HOST_TRY.
        host_try(|eb| unsafe { sift_f1c_rekey_layout_try(index, hash, eb) })
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_store_new_gen`.
pub(crate) unsafe fn sift_rs_f1_store_new_gen(
    index: *mut c_void,
    gen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reserves next generation atomically under SIFT_HOST_TRY.
        host_try(|eb| unsafe { sift_f1c_new_gen_try(index, gen_out, eb) })
    })
}
