//! Live C-ABI cutover for `src/table/f2/col_delta/scan.c`.

use crate::r3_core_ffi::cachebudget_evict::sift_cache_scan_bytes;
use core::ffi::{c_int, c_void};
use core::ptr;
use std::collections::{HashMap, VecDeque};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::cd_dir_cov::CSiftColDeltaPrune;
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;
use crate::r3_tbl2_ffi::err_from_buf;
use crate::r3_tbl2_ffi::{SIFT_PARTENTRY_HAS_COL_DELTA, SNAPSHOT_ANY, SNAPSHOT_MVCC};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScanMapKey {
    pub part_id: u64,
    pub part_gen: u64,
    pub manifest_gen: u64,
    pub manifest_blk: u32,
    pub tail_blk: u32,
    pub one_granule: bool,
    pub granule: u32,
    pub anchor_magic: u32,
    pub anchor_ver: u16,
    pub anchor_npages: u16,
    pub anchor_head: u32,
    pub anchor_flags: u16,
    pub anchor_min_xid: u64,
    pub anchor_max_xid: u64,
    pub appends: u64,
    pub recovery: bool,
    pub head_gen: u64,
    pub head_lsn: u64,
    pub head_used: u32,
    pub head_crc: u32,
    pub snap_xcc: u64,
    pub snap_xmin: u32,
    pub snap_xmax: u32,
    pub curcid: u32,
    pub subxid: u32,
}

impl CScanMapKey {
    fn same(&self, other: &Self, check_completions: bool) -> bool {
        self.part_id == other.part_id
            && self.part_gen == other.part_gen
            && self.one_granule == other.one_granule
            && self.granule == other.granule
            && self.manifest_gen == other.manifest_gen
            && self.manifest_blk == other.manifest_blk
            && self.tail_blk == other.tail_blk
            && self.recovery == other.recovery
            && self.appends == other.appends
            && self.anchor_magic == other.anchor_magic
            && self.anchor_ver == other.anchor_ver
            && self.anchor_npages == other.anchor_npages
            && self.anchor_head == other.anchor_head
            && self.anchor_flags == other.anchor_flags
            && self.anchor_min_xid == other.anchor_min_xid
            && self.anchor_max_xid == other.anchor_max_xid
            && self.head_gen == other.head_gen
            && self.head_lsn == other.head_lsn
            && self.head_used == other.head_used
            && self.head_crc == other.head_crc
            && (!check_completions || self.snap_xcc == other.snap_xcc)
            && self.snap_xmin == other.snap_xmin
            && self.snap_xmax == other.snap_xmax
            && self.curcid == other.curcid
            && self.subxid == other.subxid
    }
}

#[derive(Copy, Clone, Debug)]
struct ScanPart {
    valid: bool,
    retained: bool,
    key: CScanMapKey,
    map: *mut c_void,
    map_bytes: usize,
}

#[derive(Debug)]
pub struct SiftColDeltaScanRs {
    rel: *mut c_void,
    vis: *mut c_void,
    cx: *mut c_void,
    view: *const c_void,
    par_view_holder: *mut c_void,
    point_tail_holder: *mut c_void,
    point_lookup: bool,
    attnum_bloom: u64,
    cur_key: Option<(u64, u64)>,
    parts: HashMap<(u64, u64), ScanPart>,
    lru: VecDeque<(u64, u64)>,
    bytes: usize,
}

use crate::r3_tbl2_ffi::pg_leaf::cd_exec::{
    cdp_inc_v2_neg as sift_r3_cds_inc_v2_neg,
    cds_alloc_holders_try as sift_r3_cds_alloc_holders_try,
    cds_attach_gb_try as sift_r3_cds_attach_gb_try,
    cds_entry_pin_info as sift_r3_cds_entry_pin_info,
    cds_gate_scan_view as sift_r3_cds_gate_scan_view, cds_gb_pin_gran as sift_r3_cds_gb_pin_gran,
    cds_gran_changes as sift_r3_cds_gran_changes, cds_load_map_try as sift_r3_cds_load_map_try,
    cds_map_key_now_try as sift_r3_cds_map_key_now_try,
    cds_point_read_try as sift_r3_cds_point_read_try, cds_set_par_tail as sift_r3_cds_set_par_tail,
    cds_view_tail as sift_r3_cds_view_tail, cds_vis_info as sift_r3_cds_vis_info,
};

unsafe extern "C" {
    fn sift_col_delta_part_map_unref(map: *mut c_void);
}

const _: () = {
    let _ = (
        core::mem::size_of::<CSiftColDeltaAnchor>(),
        core::mem::size_of::<CSiftColDeltaPrune>(),
    );
};

#[inline]
fn part_bytes(sp: &ScanPart) -> usize {
    core::mem::size_of::<ScanPart>() + 32 + sp.map_bytes
}

/// MemoryContext reset callback for `SiftColDeltaScanRs`: unrefs all maps and drops Box.
///
/// # Safety
/// `arg` must be a valid `*mut SiftColDeltaScanRs` registered with PG MemoryContextCallback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_delta_scan_release(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: reclaims Box owned by the MemoryContext callback.
    let ds = unsafe { Box::from_raw(arg.cast::<SiftColDeltaScanRs>()) };
    for sp in ds.parts.values() {
        if !sp.map.is_null() {
            // SAFETY: releases reference held by scan.
            unsafe { sift_col_delta_part_map_unref(sp.map) };
        }
    }
}

/// Entrypoint for `sift_col_delta_scan_begin`.
///
/// # Safety
/// `rel`, `vis`, `cx`, `out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_col_delta_scan_begin(
    rel: *mut c_void,
    vis: *mut c_void,
    cx: *mut c_void,
    point_lookup: bool,
    out: *mut *mut SiftColDeltaScanRs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ds_box = Box::new(SiftColDeltaScanRs {
            rel,
            vis,
            cx,
            view: ptr::null(),
            par_view_holder: ptr::null_mut(),
            point_tail_holder: ptr::null_mut(),
            point_lookup,
            attnum_bloom: 0,
            cur_key: None,
            parts: HashMap::new(),
            lru: VecDeque::new(),
            bytes: 0,
        });
        let raw = Box::into_raw(ds_box);
        let mut par_h: *mut c_void = ptr::null_mut();
        let mut pt_h: *mut c_void = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: allocates PG-side scratch structs in `cx` and registers `sift_rs_col_delta_scan_release`.
        let st = unsafe {
            sift_r3_cds_alloc_holders_try(cx, raw.cast(), &mut par_h, &mut pt_h, &mut eb)
        };
        if st != SiftStatus::Ok {
            // SAFETY: frees `raw` on failure before callback registered.
            drop(unsafe { Box::from_raw(raw) });
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: `raw` is freshly allocated and non-null.
        unsafe {
            (*raw).par_view_holder = par_h;
            (*raw).point_tail_holder = pt_h;
            *out = raw;
        }
        Ok(())
    })
}

/// Resets validity of cached scan parts.
///
/// # Safety
/// `ds` must be a valid `SiftColDeltaScanRs *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_scan_reset(ds: *mut SiftColDeltaScanRs) {
    if ds.is_null() {
        return;
    }
    // SAFETY: `ds` is non-null.
    let s = unsafe { &mut *ds };
    for sp in s.parts.values_mut() {
        sp.valid = false;
    }
}

/// Sets the active plan snapshot view on `ds`.
///
/// # Safety
/// `ds` may be null or valid; `view` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_scan_set_view(
    ds: *mut SiftColDeltaScanRs,
    view: *const c_void,
) -> *const c_void {
    if !ds.is_null() {
        // SAFETY: `ds` is non-null.
        let s = unsafe { &mut *ds };
        if s.view != view {
            s.view = view;
            // SAFETY: triggers test gate if configured.
            unsafe { sift_r3_cds_gate_scan_view() };
        }
    }
    view
}

/// Sets single-partition parallel tail view on `ds`.
///
/// # Safety
/// `ds` may be null or valid; `e` and `tv` must be valid when `ds` is non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_scan_set_tail(
    ds: *mut SiftColDeltaScanRs,
    e: *const c_void,
    tv: *const c_void,
    manifest_ver: u64,
) {
    if ds.is_null() {
        return;
    }
    // SAFETY: copies entry/tv into `par_view_holder` and returns pointer to `SiftPlanSnapshot`.
    unsafe {
        let s = &mut *ds;
        s.view = sift_r3_cds_set_par_tail(s.par_view_holder, e, tv, manifest_ver);
    }
}

/// Sets projected attribute bloom filter on `ds` and clears cached part maps.
///
/// # Safety
/// `ds` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_scan_set_attnums(
    ds: *mut SiftColDeltaScanRs,
    attnum_bloom: u64,
) {
    // SAFETY: `ds` is valid.
    let s = unsafe { &mut *ds };
    let mut snap_type = 0;
    let mut serializable = false;
    // SAFETY: reads visibility flags.
    unsafe { sift_r3_cds_vis_info(s.vis, &mut snap_type, &mut serializable) };
    s.attnum_bloom = if serializable { 0 } else { attnum_bloom | 1 };
    let parts = core::mem::take(&mut s.parts);
    let _ = core::mem::take(&mut s.lru);
    s.bytes = 0;
    s.cur_key = None;
    for sp in parts.into_values() {
        if !sp.map.is_null() {
            // SAFETY: releases reference held by scan.
            unsafe { sift_col_delta_part_map_unref(sp.map) };
        }
    }
}

/// Returns the part map from the most recent `sift_col_delta_scan_map` call.
///
/// # Safety
/// `ds` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_scan_part_map(
    ds: *const SiftColDeltaScanRs,
) -> *mut c_void {
    if ds.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `ds` is valid.
    let s = unsafe { &*ds };
    s.cur_key
        .and_then(|k| s.parts.get(&k))
        .map_or(ptr::null_mut(), |sp| sp.map)
}

fn scan_granule_impl(
    s: &mut SiftColDeltaScanRs,
    entry: *const c_void,
    pin: *const c_void,
    granule_id: u32,
    tv: *const c_void,
    ver: u64,
) -> Result<*const c_void, sift_host::SiftError> {
    let mut snap_type = 0;
    let mut serializable = false;
    // SAFETY: reads visibility flags.
    unsafe { sift_r3_cds_vis_info(s.vis, &mut snap_type, &mut serializable) };
    let mutable_snap = s.point_lookup && snap_type != SNAPSHOT_MVCC;

    let mut part_id = 0u64;
    let mut entry_flags = 0u32;
    let mut part_gen = 0u64;
    let mut ngranules = 0u32;
    let mut tv_has_cd = false;
    let mut tv_cov_clean = false;
    // SAFETY: reads entry/pin/tv fields.
    unsafe {
        sift_r3_cds_entry_pin_info(
            entry,
            pin,
            tv,
            &mut part_id,
            &mut entry_flags,
            &mut part_gen,
            &mut ngranules,
            &mut tv_has_cd,
            &mut tv_cov_clean,
            granule_id,
        );
    }
    let has_cd = if !tv.is_null() {
        tv_has_cd
    } else {
        (entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0
    };
    if !has_cd || pin.is_null() || part_gen == 0 {
        s.cur_key = None;
        return Ok(ptr::null());
    }
    if tv_cov_clean {
        // SAFETY: increments v2 negative hit counter.
        unsafe { sift_r3_cds_inc_v2_neg() };
        s.cur_key = None;
        return Ok(ptr::null());
    }

    let id = (part_id, part_gen);
    if !s.parts.contains_key(&id) {
        let sp = ScanPart {
            valid: false,
            retained: false,
            key: CScanMapKey::default(),
            map: ptr::null_mut(),
            map_bytes: 0,
        };
        s.bytes += part_bytes(&sp);
        s.parts.insert(id, sp);
        s.lru.push_back(id);
    }
    let sp_cur = s.parts[&id];
    let need_load = !sp_cur.valid
        || mutable_snap
        || serializable
        || (sp_cur.key.one_granule && sp_cur.key.granule != granule_id);
    if need_load {
        let latest = s.point_lookup && snap_type == SNAPSHOT_ANY;
        let point = latest && ngranules > 1;
        let held = (sp_cur.retained || (latest && sp_cur.valid))
            && (!sp_cur.key.one_granule || sp_cur.key.granule == granule_id);
        let whole = !point
            && (sp_cur.valid || (latest && ngranules == 1) || (held && !sp_cur.key.one_granule));
        let mut now = CScanMapKey {
            part_id,
            part_gen,
            ..Default::default()
        };
        let mut keyed = false;
        // SAFETY: computes current map key inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_cds_map_key_now_try(s.rel, s.vis, entry, pin, tv, &mut now, &mut keyed, eb)
        })?;
        now.one_granule = !whole;
        now.granule = if whole { 0 } else { granule_id };

        let mut sp_new = sp_cur;
        sp_new.valid = true;
        if !(held && keyed && now.same(&sp_cur.key, !(latest && sp_cur.retained))) {
            let old_map = if let Some(slot) = s.parts.get_mut(&id) {
                s.bytes = s.bytes.saturating_sub(slot.map_bytes);
                slot.map_bytes = 0;
                slot.valid = false;
                slot.retained = false;
                core::mem::replace(&mut slot.map, ptr::null_mut())
            } else {
                ptr::null_mut()
            };
            sp_new.map = ptr::null_mut();
            sp_new.map_bytes = 0;
            if !old_map.is_null() {
                // SAFETY: releases previous map reference after detaching it from `s.parts`.
                unsafe { sift_col_delta_part_map_unref(old_map) };
            }
            let mut loaded: *mut c_void = ptr::null_mut();
            let mut mbytes = 0usize;
            let mut settled = false;
            let mut from_cache = false;
            // SAFETY: loads map via mapcache or pruned chain read inside `SIFT_HOST_TRY`.
            host_try(|eb| unsafe {
                sift_r3_cds_load_map_try(
                    s.rel,
                    s.cx,
                    s.vis,
                    entry,
                    tv,
                    ver,
                    part_gen,
                    ngranules,
                    granule_id,
                    whole,
                    point,
                    s.attnum_bloom,
                    &mut loaded,
                    &mut mbytes,
                    &mut settled,
                    &mut from_cache,
                    eb,
                )
            })?;
            if from_cache && settled && !point {
                now.one_granule = false;
                now.granule = 0;
            }
            sp_new.map = loaded;
            sp_new.map_bytes = mbytes;
            sp_new.key = if keyed {
                now
            } else {
                CScanMapKey {
                    part_id,
                    part_gen,
                    one_granule: !whole,
                    granule: if whole { 0 } else { granule_id },
                    ..Default::default()
                }
            };
            sp_new.retained = keyed && settled;
            s.bytes += sp_new.map_bytes;
        }
        s.parts.insert(id, sp_new);
    }

    // Move `id` to tail of LRU and evict over budget
    if s.lru.back() != Some(&id) {
        s.lru.retain(|&x| x != id);
        s.lru.push_back(id);
    }
    let budget = sift_cache_scan_bytes();
    while (mutable_snap || s.bytes > budget) && s.lru.len() > 1 {
        let Some(&head) = s.lru.front() else {
            break;
        };
        if head == id {
            break;
        }
        s.lru.pop_front();
        if let Some(dropped) = s.parts.remove(&head) {
            s.bytes = s.bytes.saturating_sub(part_bytes(&dropped));
            if !dropped.map.is_null() {
                // SAFETY: releases evicted map reference.
                unsafe { sift_col_delta_part_map_unref(dropped.map) };
            }
        }
    }
    s.cur_key = Some(id);
    let pm = s.parts[&id].map;
    // SAFETY: returns granule map pointer (or null).
    Ok(unsafe { sift_r3_cds_gran_changes(pm, granule_id) })
}

/// Entrypoint for `sift_col_delta_scan_granule` (and helper for `scan_point`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_col_delta_scan_granule_tv(
    ds: *mut SiftColDeltaScanRs,
    entry: *const c_void,
    pin: *const c_void,
    granule_id: u32,
    tv: *const c_void,
    ver: u64,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ds` is valid.
        let gm = scan_granule_impl(unsafe { &mut *ds }, entry, pin, granule_id, tv, ver)?;
        // SAFETY: caller provides writable `out`.
        unsafe { *out = gm };
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_scan_granule`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_col_delta_scan_granule(
    ds: *mut SiftColDeltaScanRs,
    entry: *const c_void,
    pin: *const c_void,
    granule_id: u32,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ds` is valid.
        let s = unsafe { &mut *ds };
        let mut ver = 0u64;
        // SAFETY: looks up tail view from `s.view`.
        let tv = unsafe { sift_r3_cds_view_tail(s.view, entry, &mut ver) };
        let gm = scan_granule_impl(s, entry, pin, granule_id, tv, ver)?;
        // SAFETY: caller provides writable `out`.
        unsafe { *out = gm };
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_scan_point`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_col_delta_scan_point(
    ds: *mut SiftColDeltaScanRs,
    entry: *const c_void,
    gb: *const c_void,
    manifest_ver: u64,
    map_out: *mut *const c_void,
    current_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ds` is valid.
        let s = unsafe { &mut *ds };
        s.cur_key = None;
        // SAFETY: executes point tail read under `SiftStructRead` inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_cds_point_read_try(
                s.rel,
                s.vis,
                s.point_tail_holder,
                entry,
                gb,
                manifest_ver,
                ds.cast(),
                map_out,
                current_out,
                eb,
            )
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_scan_attach`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_col_delta_scan_attach(
    ds: *mut SiftColDeltaScanRs,
    entry: *const c_void,
    gb: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ds` is valid.
        let s = unsafe { &mut *ds };
        let mut pin: *const c_void = ptr::null();
        let mut gran = 0u32;
        // SAFETY: reads `gb->pin` and `gb->granule_id`.
        unsafe { sift_r3_cds_gb_pin_gran(gb, &mut pin, &mut gran) };
        let mut ver = 0u64;
        // SAFETY: looks up tail view.
        let tv = unsafe { sift_r3_cds_view_tail(s.view, entry, &mut ver) };
        let gm = scan_granule_impl(s, entry, pin, gran, tv, ver)?;
        if gm.is_null() {
            return Ok(());
        }
        // SAFETY: `s.cur_key` was just set by `scan_granule_impl`.
        let pm = s
            .cur_key
            .and_then(|k| s.parts.get(&k))
            .map_or(ptr::null_mut(), |sp| sp.map);
        // SAFETY: holds part map in `gb->cx` and sets patch callback inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_cds_attach_gb_try(gb, pm, gm, eb) })?;
        Ok(())
    })
}
