use crate::cd::scan::SiftColDeltaScanRs;
use crate::common;
use crate::host::pg_drop_owned_slot;
use crate::leaf::slot_fetch::*;
use crate::types;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::executor::Slot;
use sift_pg_base::pg::mcxt::pg_own_box;
fn set_state(slot: &sift_abi::HostSlot, state: Option<&mut SlotStateRs>) {
    let raw = state.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe { types::wr_at(slot.as_ptr(), sift_pg_base::sys::pg_layout().slot_f2_rs, raw) }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_sl_init(s: Option<&mut sift_abi::HostSlot>) {
    let Some(slot) = s else { return };
    let si = slot_inspect(slot);
    unsafe {
        common::tbl_pg_void(None, || {
            let mut state = SlotStateRs::default();
            state.rowcx = crate::leaf::alloc_mcxt(&*si.mcxt, c"sift f2 slot row")?.as_ptr().cast();
            let (st, owner) = pg_own_box(si.mcxt, state)?;
            (*st).owner = owner.cast();
            set_state(slot, Some(&mut *st));
            Ok(())
        })
    };
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_sl_release(s: Option<&mut sift_abi::HostSlot>) {
    let Some(slot) = s else { return };
    let si = slot_inspect(slot);
    if si.f2_rs.is_null() {
        return;
    }
    let owner = unsafe {
        let ss = &mut *si.f2_rs.cast::<SlotStateRs>();
        set_state(slot, None);
        ss.drop_epq();
        ss.drop_loc();
        if !ss.rowcx.is_null() {
            pg_mcxt_delete(ss.rowcx);
        }
        ss.owner
    };
    sift_pg_base::kept::keep_err(pg_drop_owned_slot(owner.cast()));
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_sl_clear(s: Option<&mut sift_abi::HostSlot>) {
    let Some(slot) = s else { return };
    let si = slot_inspect(slot);
    unsafe {
        if !si.f2_rs.is_null() {
            let ss = &mut *si.f2_rs.cast::<SlotStateRs>();
            ss.drop_epq();
            ss.drop_loc();
            ss.gm = ptr::null();
            ss.sys_found = false;
            if ss.decoded_any {
                ss.decoded_ahead.fill(0);
                ss.decoded_any = false;
            }
            pg_mcxt_reset(ss.rowcx);
        }
        crate::common::tbl_pg_void(None, || slot_virtual_clear(slot));
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_sl_getsome(s: Option<&mut sift_abi::HostSlot>, n: c_int) {
    let Some(slot) = s else { return };
    let si = slot_inspect(slot);
    let lim = n.min(si.natts as c_int);
    unsafe {
        let ss = &mut *si.f2_rs.cast::<SlotStateRs>();
        crate::common::tbl_pg_void(ss.rel.as_ref(), || fill_atts(slot, ss, si.nvalid as c_int + 1, lim));
    }
    slot_set_nvalid(slot, lim as i16);
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_sl_getsys(s: Option<&mut sift_abi::HostSlot>, a: c_int, isn: Option<&mut bool>) -> usize {
    unsafe {
        let (Some(slot), Some(isn)) = (s, isn) else { return 0 };
        if a != MIN_XID_ATT && a != MIN_CID_ATT && a != MAX_XID_ATT && a != MAX_CID_ATT {
            let (val, is_null) = crate::common::tbl_pg_val(None, || slot_virtual_getsysattr(slot, a));
            *isn = is_null;
            return val;
        }
        *isn = false;
        let si = slot_inspect(slot);
        if !si.has_tid {
            return 0;
        }
        {
            let ss = &mut *si.f2_rs.cast::<SlotStateRs>();
            crate::common::tbl_pg_val(ss.rel.as_ref(), || {
                let act = active_snap_state()?;
                if !ss.sys_found || ss.sys_snap != act.snap.cast() || ss.sys_cid != act.cid {
                    let rel = sift_pg_base::pg::OpenRel::locked(si.table_oid)?;
                    let rs = sift_row_sysattr_read(&rel, si.tid, &*act.snap);
                    ss.sys_found = rs.found;
                    ss.sys_xmin = rs.xmin;
                    ss.sys_cmin = rs.cmin;
                    ss.sys_xmax = rs.xmax;
                    ss.sys_cmax = rs.cmax;
                    ss.sys_snap = act.snap.cast();
                    ss.sys_cid = act.cid;
                }
                Ok(match a {
                    MIN_XID_ATT => (if ss.sys_xmin != 0 { ss.sys_xmin } else { FROZEN_XID }) as usize,
                    MIN_CID_ATT => ss.sys_cmin as usize,
                    MAX_XID_ATT => ss.sys_xmax as usize,
                    _ => ss.sys_cmax as usize,
                })
            })
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_sl_is_cur(s: Option<&mut sift_abi::HostSlot>) -> bool {
    let mut i = false;
    let xm = sift_rs_f2_sl_getsys(s, MIN_XID_ATT, Some(&mut i)) as u32;
    (sift_f2_pg_xid_flags(xm) & 1) != 0
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_sl_fill_all(s: Option<&mut sift_abi::HostSlot>) {
    let Some(slot) = s else { return };
    let si = slot_inspect(slot);
    let (natts, prev) = (si.natts as c_int, si.nvalid as c_int);
    unsafe {
        let ss = &mut *si.f2_rs.cast::<SlotStateRs>();
        if ss.has_want {
            ss.has_want = false;
            for a in 1..=prev {
                let au = (a - 1) as usize;
                let wanted = ss.want_mask.get(au / 64).is_some_and(|&w| (w & (1u64 << (au % 64))) != 0);
                if !wanted {
                    crate::common::tbl_pg_void(ss.rel.as_ref(), || fill_atts(slot, ss, a, a));
                }
            }
        }
    }
    if prev < natts {
        sift_rs_f2_sl_getsome(Some(slot), natts);
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_sl_mat(s: Option<&mut sift_abi::HostSlot>) {
    let Some(slot) = s else { return };
    sift_rs_f2_sl_fill_all(Some(slot));
    let si = slot_inspect(slot);
    unsafe {
        let ss = &mut *si.f2_rs.cast::<SlotStateRs>();
        crate::common::tbl_pg_void(ss.rel.as_ref(), || slot_virtual_materialize(slot));
        ss.drop_loc();
        ss.gm = ptr::null();
        ss.drop_part_map();
    }
}
pub fn sift_f2_slot_mark_written(slot: &sift_abi::HostSlot, cid: u32) -> Result<(), SiftError> {
    let si = slot_inspect(slot);
    if !si.is_f2 {
        return Ok(());
    }
    let ss = unsafe { &mut *si.f2_rs.cast::<SlotStateRs>() };
    let act = active_snap_state()?;
    let (xid, _, _) = cur_xid_sub_trigs(None)?;
    ss.sys_found = true;
    ss.sys_xmin = xid;
    ss.sys_cmin = cid;
    ss.sys_xmax = 0;
    ss.sys_cmax = 0;
    ss.sys_snap = act.snap.cast();
    ss.sys_cid = act.cid;
    Ok(())
}
pub fn sift_f2_slot_note_epq_ack(slot: &sift_abi::HostSlot, l: RelFileLocator, t: u64, c: u32) {
    unsafe {
        let si = slot_inspect(slot);
        if !si.is_f2 {
            return;
        }
        let ss = &mut *si.f2_rs.cast::<SlotStateRs>();
        ss.epq_acked = true;
        ss.epq_loc = l;
        ss.epq_tid = t;
        ss.epq_cid = c;
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_slot_set_want(s: Option<&mut sift_abi::HostSlot>, want: Option<&sift_abi::PgBitmapset>) {
    let Some(slot) = s else { return };
    let si = slot_inspect(slot);
    if !si.is_f2 {
        return;
    }
    let want = want.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        let ss = &mut *si.f2_rs.cast::<SlotStateRs>();
        ss.want_mask.fill(0);
        for cur in sift_pg_base::pg::ast::bms_iter(want.cast()) {
            let x = cur as usize;
            if x >= 1 && x <= MAX_TUPLE_ATTS {
                if let Some(slot) = ss.want_mask.get_mut((x - 1) / 64) {
                    *slot |= 1u64 << ((x - 1) % 64);
                }
            }
        }
        ss.has_want = true;
    }
}
pub fn sl_getattr_single_try(slot: &sift_abi::HostSlot, a: c_int) -> Result<(usize, bool), SiftError> {
    unsafe {
        let si = slot_inspect(slot);
        if !si.is_f2 {
            return slot_getattr(slot, a as u32);
        }
        let ss = &mut *si.f2_rs.cast::<SlotStateRs>();
        let au = (a - 1) as usize;
        if a > si.nvalid as c_int && (ss.decoded_ahead[au / 64] & (1u64 << (au % 64))) == 0 {
            fill_atts(slot, ss, a, a)?;
            ss.decoded_ahead[au / 64] |= 1u64 << (au % 64);
            ss.decoded_any = true;
        }
        Ok((si.values.add(au).read_unaligned(), *si.isnull.add(au)))
    }
}
pub(crate) fn granule_tid(gb: &CSiftF2GranuleBuf, row: u16) -> Result<u64, SiftError> {
    unsafe { sift_r3_gbuf_tids(gb) }?
        .get(usize::from(row))
        .copied()
        .ok_or_else(|| SiftError::invariant("row outside fetch granule"))
}
#[derive(Debug)]
pub struct SlStoreSourceReq<'a> {
    pub slot: &'a sift_abi::HostSlot,
    pub rel: &'a sift_abi::HostRel,
    pub store: *mut types::CSiftF2Store,
    pub pin: *mut c_void,
    pub gid: u32,
    pub rw: u16,
    pub blk: *const c_void,
    pub br: u32,
    pub tid: u64,
    pub gb: *mut CSiftF2GranuleBuf,
    pub map: *mut c_void,
    pub gm: *const c_void,
    pub rcx: sift_pg_base::pg::McxtRef<'a>,
    pub frames: Option<KeptFrames<'a>>,
}
pub fn sl_store_source_try(
    SlStoreSourceReq { slot, rel, store, pin, gid, rw, blk, br, tid, gb, map, gm, rcx, frames }: SlStoreSourceReq<'_>,
) -> Result<(), sift_host::SiftError> {
    slot.clear()?;
    let si = slot_inspect(slot);
    unsafe {
        if !si.is_f2 {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(rcx.as_ptr());
            let rp = if let Some(block) = sift_pg_base::pg::borrow::PgRef::from_raw(blk.cast()) {
                sift_rs_row_pack_row(rcx, crate::row::pack_read::RowPackBlock::cached(block), br)?.into_raw().cast()
            } else {
                ptr::null()
            };
            let mut cur_gb = gb.cast::<CSiftF2GranuleBuf>();
            let res = (|| -> Result<(), SiftError> {
                let mut src =
                    CellSource { gb: &mut cur_gb, held: false, pin: pin.cast(), granule_id: gid, row: rw, rp, frames };
                let gm = gm.cast::<crate::types::CSiftColDeltaGranMap>().as_ref();
                for a in 1..=si.natts as c_int {
                    let _ = fill_att(rel, &*store, &mut src, gm, slot, a, rcx)?;
                }
                Ok(())
            })();
            if cur_gb.cast::<u8>() != gb.cast::<u8>() && !cur_gb.is_null() {
                sift_f2_gbuf_unref(&*cur_gb.cast());
            }
            drop(_old_mcxt);
            res?;
            slot_store_virtual_tuple(slot)?;
        } else {
            let ss = &mut *si.f2_rs.cast::<SlotStateRs>();
            ss.rel = rel.as_ptr();
            ss.store = store;
            ss.rp = if let Some(block) = sift_pg_base::pg::borrow::PgRef::from_raw(blk.cast()) {
                let _o_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ss.rowcx);
                let r = sift_rs_row_pack_row(&*ss.rowcx, crate::row::pack_read::RowPackBlock::cached(block), br)?
                    .into_raw()
                    .cast();
                drop(_o_mcxt);
                r
            } else {
                ptr::null()
            };
            ss.gb = if let Some(buffer) = PgRef::from_raw(gb.cast()) {
                crate::leaf::hold(crate::leaf::Hold::SharedGranule(buffer))?;
                buffer.as_ptr()
            } else {
                ptr::null_mut()
            };
            ss.pin = if !blk.is_null() {
                sift_f2_pin_hold_ref(&*pin.cast());
                pin.cast()
            } else {
                ptr::null_mut()
            };
            ss.granule_id = gid;
            ss.row = rw;
            ss.gm = gm;
            if !gm.is_null() && ss.part_map != map {
                let old_m = ss.part_map;
                crate::leaf::col_delta_part_map_ref(PgRef::from_raw(map.cast()));
                ss.part_map = map.cast();
                if !old_m.is_null() {
                    sift_col_delta_part_map_unref(old_m.cast());
                }
            }
            slot_mark_nonempty(slot);
        }
    }
    let rid = crate::leaf::rel_id(rel);
    slot_set_tid(slot, tid, rid);
    Ok(())
}
fn try_store_delta_point(
    f: &mut FetchStateRs,
    rel: &sift_abi::HostRel,
    store: sift_pg_base::pg::borrow::PgRef<'_, types::CSiftF2Store>,
    loc: &CSiftF2Loc,
    sl: &sift_abi::HostSlot,
    cur_cx: sift_pg_base::pg::McxtRef<'_>,
) -> Result<bool, SiftError> {
    let store = store.as_ptr();
    unsafe {
        let (mut gm, mut ok) = (ptr::null(), false);
        sift_rs_col_delta_scan_point(&mut *f.delta.cast(), &loc.entry, &*loc.gb.cast(), 0, &mut gm, &mut ok)?;
        if ok {
            let pm = sift_col_delta_scan_part_map(f.delta.cast::<SiftColDeltaScanRs>().as_ref());
            sift_rs_f2_slot_store(
                SlotStoreTarget { slot: sl, rel, store, rowcx: cur_cx },
                SlotDeltaCtx { gb: loc.gb, map: pm, gm },
                loc.row,
                None,
            )?;
        }
        Ok(ok)
    }
}
pub(crate) fn ft_store_locked_step_try(
    f: &mut FetchStateRs,
    rel: &sift_abi::HostRel,
    store: sift_pg_base::pg::borrow::PgRef<'_, CSiftF2Store>,
    loc: &mut CSiftF2Loc,
    slot: &sift_abi::HostSlot,
    locked: bool,
) -> Result<Option<bool>, sift_host::SiftError> {
    unsafe {
        let tid = granule_tid(&*loc.gb.cast(), loc.row)?;
        let snap = snapshot_any()?;
        ft_snap(f, snap)?;
        let cur_cx = &*sift_r3_mcxt_current();
        if !locked {
            if try_store_delta_point(f, rel, store, loc, slot, cur_cx)? {
                return Ok(Some(true));
            }
            crate::leaf::check_interrupts()?;
            let v = sift_vis_f2_manifest_now(rel.as_ptr());
            if let Some(now) = crate::leaf::cache::locate_cached(rel, store, tid)? {
                hold_location(&now)?;
                sift_f2_gbuf_unhold(&*loc.gb.cast());
                *loc = now;
            } else if entry_current_inner(rel, ptr::from_ref(&loc.entry).cast(), v, ptr::null_mut())? {
                return Ok(Some(false));
            }
            return Ok(None);
        }
        with_manifest_publish_shared(rel, || {
            let Some(now) = crate::leaf::cache::locate_cached(rel, store, tid)? else { return Ok(Some(false)) };
            hold_location(&now)?;
            sift_f2_gbuf_unhold(&*loc.gb.cast());
            *loc = now;
            Ok(try_store_delta_point(f, rel, store, loc, slot, cur_cx)?.then_some(true))
        })
    }
}
