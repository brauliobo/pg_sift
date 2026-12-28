use crate::cd::dir_cov_pg::CSiftColDeltaPrune;
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::sift_col_delta_part_map_unref;
use crate::common::{SIFT_PARTENTRY_HAS_COL_DELTA, SNAPSHOT_ANY, SNAPSHOT_MVCC, err_from_buf};
use crate::host::sift_cache_scan_bytes;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use std::collections::{HashMap, VecDeque};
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
sift_pg_base::from_zeros!(CScanMapKey);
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
    rel: *mut HostRel,
    vis: *mut c_void,
    cx: *mut HostMemCtx,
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
use crate::leaf::cd_exec::{
    CdsEntryPinInfoArgs, CdsLoadMapTryArgs, CdsPointReadTryArgs, cdp_inc_v2_neg,
    cds_alloc_holders_try, cds_attach_gb_try, cds_entry_pin_info, cds_gate_scan_view,
    cds_gb_pin_gran, cds_gran_changes, cds_load_map_try,
    cds_map_key_now_try as sift_r3_cds_map_key_now_try,
    cds_point_read_try as sift_r3_cds_point_read_try, cds_set_par_tail, cds_view_tail,
    cds_vis_info,
};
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
pub unsafe extern "C" fn sift_rs_col_delta_scan_release(arg: *mut c_void) {
    unsafe {
        if arg.is_null() {
            return;
        }
        let ds = Box::from_raw(arg.cast::<SiftColDeltaScanRs>());
        for sp in ds.parts.values() {
            if !sp.map.is_null() {
                sift_col_delta_part_map_unref(sp.map.cast());
            }
        }
    }
}
pub unsafe fn sift_rs_col_delta_scan_begin(
    rel: *mut HostRel,
    vis: *mut c_void,
    cx: *mut HostMemCtx,
    point_lookup: bool,
    out: *mut *mut SiftColDeltaScanRs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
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
        let (mut par_h, mut pt_h) = (ptr::null_mut(), ptr::null_mut());
        let mut eb = SiftErrBuf::default();
        let st = cds_alloc_holders_try(cx, raw.cast(), &mut par_h, &mut pt_h, &mut eb);
        if st != SiftStatus::Ok {
            drop(Box::from_raw(raw));
            return Err(err_from_buf(st, &eb));
        }
        (*raw).par_view_holder = par_h;
        (*raw).point_tail_holder = pt_h;
        *out = raw;
        Ok(())
    }
}
pub unsafe fn sift_col_delta_scan_reset(ds: *mut SiftColDeltaScanRs) {
    if ds.is_null() {
        return;
    }
    let s = unsafe { &mut *ds };
    for sp in s.parts.values_mut() {
        sp.valid = false;
    }
}
pub unsafe extern "C" fn sift_col_delta_scan_set_view(
    ds: *mut SiftColDeltaScanRs,
    view: *const c_void,
) -> *const c_void {
    if !ds.is_null() {
        let s = unsafe { &mut *ds };
        if s.view != view {
            s.view = view;
            cds_gate_scan_view();
        }
    }
    view
}
pub unsafe fn sift_col_delta_scan_set_tail(
    ds: *mut SiftColDeltaScanRs,
    e: *const c_void,
    tv: *const c_void,
    manifest_ver: u64,
) {
    if ds.is_null() {
        return;
    }
    unsafe {
        let s = &mut *ds;
        s.view = cds_set_par_tail(s.par_view_holder.cast(), e.cast(), tv.cast(), manifest_ver);
    }
}
pub unsafe fn sift_col_delta_scan_set_attnums(ds: *mut SiftColDeltaScanRs, attnum_bloom: u64) {
    unsafe {
        let s = &mut *ds;
        let (mut snap_type, mut serializable) = (0, false);
        cds_vis_info(s.vis.cast(), &mut snap_type, &mut serializable);
        s.attnum_bloom = if serializable { 0 } else { attnum_bloom | 1 };
        let parts = core::mem::take(&mut s.parts);
        let _ = core::mem::take(&mut s.lru);
        s.bytes = 0;
        s.cur_key = None;
        for sp in parts.into_values() {
            if !sp.map.is_null() {
                sift_col_delta_part_map_unref(sp.map.cast());
            }
        }
    }
}
pub unsafe fn sift_col_delta_scan_part_map(ds: *const SiftColDeltaScanRs) -> *mut c_void {
    if ds.is_null() {
        return ptr::null_mut();
    }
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
    unsafe {
        let (mut snap_type, mut serializable) = (0, false);
        cds_vis_info(s.vis.cast(), &mut snap_type, &mut serializable);
        let mutable_snap = s.point_lookup && snap_type != SNAPSHOT_MVCC;
        let (mut part_id, mut entry_flags, mut part_gen) = (0u64, 0u32, 0u64);
        let (mut ngranules, mut tv_has_cd, mut tv_cov_clean) = (0u32, false, false);
        cds_entry_pin_info(CdsEntryPinInfoArgs {
            e_p: entry.cast(),
            pin_p: pin.cast(),
            tv_p: tv.cast(),
            pid: &mut part_id,
            ef: &mut entry_flags,
            pg: &mut part_gen,
            ng: &mut ngranules,
            thc: &mut tv_has_cd,
            tcc: &mut tv_cov_clean,
            g: granule_id,
        });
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
            cdp_inc_v2_neg();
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
                && (sp_cur.valid
                    || (latest && ngranules == 1)
                    || (held && !sp_cur.key.one_granule));
            let mut now = CScanMapKey {
                part_id,
                part_gen,
                ..Default::default()
            };
            let mut keyed = false;
            sift_r3_cds_map_key_now_try(
                s.rel,
                s.vis.cast(),
                entry.cast(),
                pin.cast(),
                tv.cast(),
                &mut now,
                &mut keyed,
            )?;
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
                    sift_col_delta_part_map_unref(old_map.cast());
                }
                let (mut loaded, mut mbytes, mut settled) = (ptr::null_mut(), 0usize, false);
                let mut from_cache = false;
                cds_load_map_try(CdsLoadMapTryArgs {
                    rel: s.rel,
                    cx: s.cx,
                    vis: s.vis.cast(),
                    e: entry.cast(),
                    tv: tv.cast(),
                    ver,
                    pg: part_gen,
                    ng: ngranules,
                    g: granule_id,
                    whole,
                    point,
                    bloom: s.attnum_bloom,
                    mo: &mut loaded,
                    mb: &mut mbytes,
                    set: &mut settled,
                    fc: &mut from_cache,
                })?;
                if from_cache && settled && !point {
                    now.one_granule = false;
                    now.granule = 0;
                }
                sp_new.map = loaded.cast();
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
                    sift_col_delta_part_map_unref(dropped.map.cast());
                }
            }
        }
        s.cur_key = Some(id);
        let pm = s.parts[&id].map;
        Ok(cds_gran_changes(pm.cast(), granule_id).cast())
    }
}
pub unsafe fn sift_rs_col_delta_scan_granule_tv(
    ds: *mut SiftColDeltaScanRs,
    entry: *const c_void,
    pin: *const c_void,
    granule_id: u32,
    tv: *const c_void,
    ver: u64,
    out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let gm = scan_granule_impl(&mut *ds, entry, pin, granule_id, tv, ver)?;
        *out = gm;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_scan_granule(
    ds: *mut SiftColDeltaScanRs,
    entry: *const c_void,
    pin: *const c_void,
    granule_id: u32,
    out: *mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &mut *ds;
        let mut ver = 0u64;
        let tv = cds_view_tail(s.view.cast(), entry.cast(), &mut ver);
        let gm = scan_granule_impl(s, entry, pin, granule_id, tv.cast(), ver)?;
        *out = gm;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_scan_point(
    ds: *mut SiftColDeltaScanRs,
    entry: *const c_void,
    gb: *const c_void,
    manifest_ver: u64,
    map_out: &mut *const c_void,
    current_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &mut *ds;
        s.cur_key = None;
        sift_r3_cds_point_read_try(CdsPointReadTryArgs {
            rel: s.rel,
            vis_p: s.vis.cast(),
            tail_p: s.point_tail_holder.cast(),
            entry_p: entry.cast(),
            gb_p: gb.cast(),
            ver: manifest_ver,
            ds: ds.cast(),
            mo: &mut *(&raw mut *map_out).cast(),
            cur: current_out,
        })?;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_scan_attach(
    ds: *mut SiftColDeltaScanRs,
    entry: *const c_void,
    gb: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &mut *ds;
        let (mut pin, mut gran) = (ptr::null(), 0u32);
        cds_gb_pin_gran(gb.cast_const().cast(), &mut pin, &mut gran);
        let mut ver = 0u64;
        let tv = cds_view_tail(s.view.cast(), entry.cast(), &mut ver);
        let gm = scan_granule_impl(s, entry, pin.cast(), gran, tv.cast(), ver)?;
        if gm.is_null() {
            return Ok(());
        }
        let pm = s
            .cur_key
            .and_then(|k| s.parts.get(&k))
            .map_or(ptr::null_mut(), |sp| sp.map);
        cds_attach_gb_try(gb.cast(), pm.cast(), gm.cast())?;
        Ok(())
    }
}
