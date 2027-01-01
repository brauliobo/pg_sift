use crate::cd::dir_cov_pg::CSiftColDeltaPrune;
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::sift_col_delta_part_map_unref;
use crate::common::{SIFT_PARTENTRY_HAS_COL_DELTA, SNAPSHOT_ANY, SNAPSHOT_MVCC};
use crate::host::sift_cache_scan_bytes;
use crate::types::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, CSiftF2PartPin, CSiftPartTailView, CSiftPartitionEntry,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::borrow::PgRef;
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
    par_view_holder: Option<Box<CParViewHolder>>,
    point_tail_holder: Option<CPointTailHolder>,
    point_lookup: bool,
    attnum_bloom: u64,
    cur_key: Option<(u64, u64)>,
    parts: HashMap<(u64, u64), ScanPart>,
    lru: VecDeque<(u64, u64)>,
    bytes: usize,
}
use crate::leaf::cd_exec::{
    CParViewHolder, CPointTailHolder, CdsLoadMapReq, cdp_inc_v2_neg, cds_attach_gb, cds_entry_pin_info,
    cds_gate_scan_view, cds_load_map_try, cds_map_key_now_try, cds_point_read_try, cds_view_tail, cds_vis_info,
};
const _: () = {
    let _ = (core::mem::size_of::<CSiftColDeltaAnchor>(), core::mem::size_of::<CSiftColDeltaPrune>());
};
#[inline]
fn part_bytes(sp: &ScanPart) -> usize {
    core::mem::size_of::<ScanPart>() + 32 + sp.map_bytes
}
pub unsafe extern "C" fn sift_rs_col_delta_scan_release(arg: *mut c_void) {
    sift_pg_base::ffi_catch_or!((), unsafe {
        let Some(ds) = sift_pg_base::guard::take_raw_box(arg.cast::<SiftColDeltaScanRs>()) else {
            return;
        };
        for sp in ds.parts.values() {
            if !sp.map.is_null() {
                sift_col_delta_part_map_unref(sp.map.cast());
            }
        }
    });
}
pub unsafe fn sift_rs_col_delta_scan_begin(
    rel: &HostRel,
    vis: *mut c_void,
    cx: &HostMemCtx,
    point_lookup: bool,
    out: *mut *mut SiftColDeltaScanRs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ds_box = Box::new(SiftColDeltaScanRs {
            rel: rel.as_ptr(),
            vis,
            cx: cx.as_ptr(),
            view: ptr::null(),
            par_view_holder: None,
            point_tail_holder: None,
            point_lookup,
            attnum_bloom: 0,
            cur_key: None,
            parts: HashMap::new(),
            lru: VecDeque::new(),
            bytes: 0,
        });
        let raw = Box::into_raw(ds_box);
        if let Err(e) = sift_pg_base::host_result!(crate::types::sift_host_mcxt_register_cb(
            cx.as_ptr(),
            sift_rs_col_delta_scan_release,
            raw.cast()
        )) {
            sift_pg_base::guard::drop_raw_box(raw);
            return Err(e);
        }
        *out = raw;
        Ok(())
    }
}
pub fn sift_col_delta_scan_reset(ds: Option<&mut SiftColDeltaScanRs>) {
    let Some(ds) = ds else {
        return;
    };
    let s = &mut *ds;
    for sp in s.parts.values_mut() {
        sp.valid = false;
    }
}
pub unsafe fn sift_col_delta_scan_set_view(ds: *mut SiftColDeltaScanRs, view: *const c_void) -> *const c_void {
    unsafe {
        if let Some(s) = ds.as_mut()
            && s.view != view
        {
            s.view = view;
            sift_pg_base::pg::frame::global::result(cds_gate_scan_view);
        }
    }
    view
}
pub unsafe fn sift_col_delta_scan_view(ds: *const SiftColDeltaScanRs) -> *const sift_abi::handles::SiftPlanSnapshot {
    if ds.is_null() {
        return ptr::null();
    }
    unsafe { (*ds).view.cast() }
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
        s.view = ptr::from_ref(CParViewHolder::set(&mut s.par_view_holder, *e.cast(), *tv.cast(), manifest_ver)).cast();
    }
}
pub unsafe fn sift_col_delta_scan_set_attnums(ds: *mut SiftColDeltaScanRs, attnum_bloom: u64) {
    unsafe {
        let s = &mut *ds;
        let (_, serializable) = cds_vis_info(&*s.vis.cast());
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
pub fn sift_col_delta_scan_part_map(ds: Option<&SiftColDeltaScanRs>) -> *mut c_void {
    let Some(s) = ds else {
        return ptr::null_mut();
    };

    s.cur_key.and_then(|k| s.parts.get(&k)).map_or(ptr::null_mut(), |sp| sp.map)
}
struct ScanGranule<'a> {
    map: PgRef<'a, CSiftColDeltaPartMap>,
    changes: PgRef<'a, CSiftColDeltaGranMap>,
}
unsafe fn scan_granule_impl<'a>(
    s: &'a mut SiftColDeltaScanRs,
    entry: &CSiftPartitionEntry,
    pin: Option<&CSiftF2PartPin>,
    granule_id: u32,
    tv: Option<&CSiftPartTailView>,
    ver: u64,
) -> Result<Option<ScanGranule<'a>>, sift_host::SiftError> {
    unsafe {
        let (snap_type, serializable) = cds_vis_info(&*s.vis.cast());
        let mutable_snap = s.point_lookup && snap_type != SNAPSHOT_MVCC;
        let info = cds_entry_pin_info(entry, pin, tv, granule_id);
        let (part_id, entry_flags, part_gen, ngranules, tv_has_cd, tv_cov_clean) =
            (info.part_id, info.entry_flags, info.part_gen, info.ngranules, info.tv_has_cd, info.tv_cov_clean);
        let has_cd = if tv.is_some() { tv_has_cd } else { (entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 };
        let Some(pin) = pin.filter(|_| has_cd && part_gen != 0) else {
            s.cur_key = None;
            return Ok(None);
        };
        if tv_cov_clean {
            cdp_inc_v2_neg();
            s.cur_key = None;
            return Ok(None);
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
            let whole = !point && (sp_cur.valid || (latest && ngranules == 1) || (held && !sp_cur.key.one_granule));
            let key = cds_map_key_now_try(&*s.rel, &*s.vis.cast(), entry, pin, tv)?;
            let keyed = key.is_some();
            let mut now = key.unwrap_or(CScanMapKey { part_id, part_gen, ..Default::default() });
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
                let loaded = cds_load_map_try(CdsLoadMapReq {
                    rel: &*s.rel,
                    cx: s.cx,
                    vis: &mut *s.vis.cast(),
                    e: entry,
                    tv,
                    ver,
                    pg: part_gen,
                    ng: ngranules,
                    g: granule_id,
                    whole,
                    point,
                    bloom: s.attnum_bloom,
                })?;
                if keyed && loaded.from_cache && loaded.settled && !point {
                    now.one_granule = false;
                    now.granule = 0;
                }
                sp_new.map = loaded.map.cast();
                sp_new.map_bytes = loaded.bytes;
                sp_new.key = now;
                sp_new.retained = keyed && loaded.settled;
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
        let changes = crate::host::sift_cd_pg_delta_changes(pm.cast::<CSiftColDeltaPartMap>().as_ref(), granule_id)
            .and_then(|g| PgRef::from_raw(g));
        Ok(PgRef::from_raw(pm.cast()).zip(changes).map(|(map, changes)| ScanGranule { map, changes }))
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
        let (tv, ver) = cds_view_tail(s.view.cast::<crate::types::CSiftPlanSnapshot>().as_ref(), &*entry.cast());
        let gm = scan_granule_impl(s, &*entry.cast(), pin.cast::<CSiftF2PartPin>().as_ref(), granule_id, tv, ver)?;
        *out = gm.map_or(ptr::null(), |g| g.changes.as_ptr().cast());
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
        let gb = &*gb.cast::<crate::types::CSiftF2GranuleBuf>();
        *map_out = ptr::null();
        *current_out = true;
        let Some(pin) = gb.pin.as_ref().filter(|p| p.part_gen != 0) else {
            return Ok(());
        };
        let Some((_guard, now, tv)) = cds_point_read_try(
            &*s.rel,
            &*s.vis.cast(),
            &mut s.point_tail_holder,
            *entry.cast(),
            pin.part_gen,
            manifest_ver,
        )?
        else {
            *current_out = false;
            return Ok(());
        };
        *map_out = scan_granule_impl(s, &now, Some(pin), gb.granule_id, Some(&tv), 0)?
            .map_or(ptr::null(), |g| g.changes.as_ptr().cast());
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
        let Some(gb) = gb.cast::<crate::types::CSiftF2GranuleBuf>().as_mut() else {
            return Ok(());
        };
        let (tv, ver) = cds_view_tail(s.view.cast::<crate::types::CSiftPlanSnapshot>().as_ref(), &*entry.cast());
        if let Some(gm) = scan_granule_impl(s, &*entry.cast(), gb.pin.as_ref(), gb.granule_id, tv, ver)? {
            cds_attach_gb(gb, gm.map, gm.changes);
        }
        Ok(())
    }
}
