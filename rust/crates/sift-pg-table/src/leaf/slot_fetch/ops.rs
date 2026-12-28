use crate::common;
use crate::guard;
use crate::host::pg_drop_owned_slot;
use crate::leaf::slot_fetch::*;
use crate::types;
use sift_pg_base::pg::mcxt::pg_own_box;
use sift_pg_base::zero::FromZeros;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_sl_init(s: *mut c_void) {
    let Ok(si) = slot_info(s) else { return };
    unsafe {
        common::tbl_pg_void(ptr::null_mut(), || {
            let mut state = SlotStateRs::default();
            state.rowcx = crate::leaf::alloc_mcxt(si.p3.cast(), c"sift f2 slot row")?.cast();
            let (st, owner) = pg_own_box(si.p3.cast(), state)?;
            (*st).owner = owner;
            d2_op(
                2,
                &mut CSiftF2PgIo {
                    p1: s,
                    p2: st.cast(),
                    ..Default::default()
                },
            )
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_sl_release(s: *mut c_void) {
    unsafe {
        let Ok(si) = slot_info(s) else { return };
        if si.p2.is_null() {
            return;
        }
        let ss = &mut *si.p2.cast::<SlotStateRs>();
        let _ = d2_op(
            2,
            &mut CSiftF2PgIo {
                p1: s,
                p2: ptr::null_mut(),
                a: 0,
                ..Default::default()
            },
        );
        ss.drop_epq();
        ss.drop_loc();
        if !ss.rowcx.is_null() {
            pg_mcxt_delete(ss.rowcx);
        }
        let owner = ss.owner;
        let _ = pg_drop_owned_slot(owner.cast());
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_sl_clear(s: *mut c_void) {
    unsafe {
        let Ok(si) = slot_info(s) else { return };
        if !si.p2.is_null() {
            let ss = &mut *si.p2.cast::<SlotStateRs>();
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
        let _ = d2_op(
            2,
            &mut CSiftF2PgIo {
                p1: s,
                a: 1,
                ..Default::default()
            },
        );
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_sl_getsome(s: *mut c_void, n: c_int) {
    unsafe {
        let Ok(si) = slot_info(s) else { return };
        let lim = n.min(si.a as i32);
        let ss = &mut *si.p2.cast::<SlotStateRs>();
        common::tbl_pg_void(ss.rel, || fill_atts(s.cast(), ss, si.b as i32 + 1, lim));
        let _ = d2_op(
            2,
            &mut CSiftF2PgIo {
                p1: s,
                a: 3,
                b: lim as u32,
                ..Default::default()
            },
        );
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_sl_getsys(s: *mut c_void, a: c_int, isn: *mut bool) -> usize {
    unsafe {
        if a != MIN_XID_ATT && a != MIN_CID_ATT && a != MAX_XID_ATT && a != MAX_CID_ATT {
            let mut io = CSiftF2PgIo {
                p1: s,
                a: 8,
                b: a as u32,
                ..Default::default()
            };
            let _ = d2_op(2, &mut io);
            *isn = io.b0;
            return io.u0 as usize;
        }
        *isn = false;
        let Ok(si) = slot_info(s) else { return 0 };
        if !si.b1 {
            return 0;
        }
        let ss = &mut *si.p2.cast::<SlotStateRs>();
        let mut act = CSiftF2PgIo::default();
        let _ = d2_op(5, &mut act);
        if !ss.sys_found || ss.sys_snap != act.p1 || ss.sys_cid != act.a {
            let mut rio = CSiftF2PgIo {
                a: 0,
                b: si.c,
                ..Default::default()
            };
            if d2_op(7, &mut rio).is_ok() {
                let rs = sift_row_sysattr_read(rio.p1.cast(), si.u0, act.p1.cast());
                ss.sys_found = rs.found;
                ss.sys_xmin = rs.xmin;
                ss.sys_cmin = rs.cmin;
                ss.sys_xmax = rs.xmax;
                ss.sys_cmax = rs.cmax;
                ss.sys_snap = act.p1;
                ss.sys_cid = act.a;
                let _ = d2_op(
                    7,
                    &mut CSiftF2PgIo {
                        a: 1,
                        p1: rio.p1,
                        ..Default::default()
                    },
                );
            }
        }
        match a {
            MIN_XID_ATT => {
                (if ss.sys_xmin != 0 {
                    ss.sys_xmin
                } else {
                    FROZEN_XID
                }) as usize
            }
            MIN_CID_ATT => ss.sys_cmin as usize,
            MAX_XID_ATT => ss.sys_xmax as usize,
            _ => ss.sys_cmax as usize,
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_sl_is_cur(s: *mut c_void) -> bool {
    unsafe {
        let mut i = false;
        let xm = (sift_rs_f2_sl_getsys(s, MIN_XID_ATT, &mut i)) as u32;
        (sift_f2_pg_xid_flags(xm) & 1) != 0
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_sl_fill_all(s: *mut c_void) {
    unsafe {
        let Ok(si) = slot_info(s) else { return };
        let ss = &mut *si.p2.cast::<SlotStateRs>();
        let (natts, prev) = (si.a as i32, si.b as i32);
        if ss.has_want {
            ss.has_want = false;
            for a in 1..=prev {
                let au = (a - 1) as usize;
                let wanted = ss
                    .want_mask
                    .get(au / 64)
                    .is_some_and(|&w| (w & (1u64 << (au % 64))) != 0);
                if !wanted {
                    crate::common::tbl_pg_void(ss.rel, || fill_atts(s.cast(), ss, a, a));
                }
            }
            if prev < natts {
                sift_rs_f2_sl_getsome(s, natts);
            }
            return;
        }
        if prev < natts {
            sift_rs_f2_sl_getsome(s, natts);
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_sl_mat(s: *mut c_void) {
    unsafe {
        sift_rs_f2_sl_fill_all(s);
        let _ = d2_op(
            2,
            &mut CSiftF2PgIo {
                p1: s,
                a: 2,
                ..Default::default()
            },
        );
        if let Ok(si) = slot_info(s) {
            let ss = &mut *si.p2.cast::<SlotStateRs>();
            ss.drop_loc();
            ss.gm = ptr::null();
            ss.drop_part_map();
        }
    }
}
pub unsafe fn sift_f2_slot_mark_written(s: *mut c_void, cid: u32) {
    let Ok(si) = slot_info(s) else { return };
    if !si.b0 {
        return;
    }
    let ss = unsafe { &mut *si.p2.cast::<SlotStateRs>() };
    let mut act = CSiftF2PgIo::default();
    let _ = d2_op(5, &mut act);
    let mut xio = CSiftF2PgIo::default();
    let _ = d_op(3, &mut xio);
    ss.sys_found = true;
    ss.sys_xmin = xio.a;
    ss.sys_cmin = cid;
    ss.sys_xmax = 0;
    ss.sys_cmax = 0;
    ss.sys_snap = act.p1;
    ss.sys_cid = act.a;
}
pub unsafe fn sift_f2_slot_note_epq_ack(s: *mut c_void, l: *const RelFileLocator, t: u64, c: u32) {
    unsafe {
        let Ok(si) = slot_info(s) else { return };
        if !si.b0 {
            return;
        }
        let ss = &mut *si.p2.cast::<SlotStateRs>();
        ss.epq_acked = true;
        ss.epq_loc = *l;
        ss.epq_tid = t;
        ss.epq_cid = c;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_slot_set_want(s: *mut c_void, want: *const c_void) {
    if s.is_null() {
        return;
    }
    let Ok(si) = slot_info(s) else { return };
    if !si.b0 {
        return;
    }
    let ss = unsafe { &mut *si.p2.cast::<SlotStateRs>() };
    ss.want_mask.fill(0);
    let mut cur = -1i64;
    loop {
        let mut mio = CSiftF2PgIo {
            cp0: want,
            i0: cur,
            b0: false,
            ..Default::default()
        };
        if d_op(8, &mut mio).is_err() || mio.i0 < 0 {
            break;
        }
        cur = mio.i0;
        let x = cur as usize;
        if x >= 1 && x <= MAX_TUPLE_ATTS {
            if let Some(slot) = ss.want_mask.get_mut((x - 1) / 64) {
                *slot |= 1u64 << ((x - 1) % 64);
            }
        }
    }
    ss.has_want = true;
}
pub unsafe fn sl_getattr_single_try(
    s: *mut c_void,
    a: c_int,
    isn: *mut bool,
    o: *mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let si = slot_info(s)?;
        if !si.b0 {
            let mut gio = CSiftF2PgIo {
                p1: s,
                a: 7,
                b: a as u32,
                ..Default::default()
            };
            d2_op(2, &mut gio)?;
            *isn = gio.b0;
            *o = gio.u0 as usize;
            return Ok(());
        }
        let ss = &mut *si.p2.cast::<SlotStateRs>();
        let au = (a - 1) as usize;
        if a > si.b as i32 && (ss.decoded_ahead[au / 64] & (1u64 << (au % 64))) == 0 {
            fill_atts(s.cast(), ss, a, a)?;
            ss.decoded_ahead[au / 64] |= 1u64 << (au % 64);
            ss.decoded_any = true;
        }
        *isn = *si.cp0.cast::<bool>().add(au);
        *o = *si.p4.cast::<usize>().add(au);
        Ok(())
    }
}
pub unsafe fn sl_gbuf_tid_pin_gran(
    gb: *mut c_void,
    r: u16,
    po: &mut *mut c_void,
    go: &mut u32,
    to: &mut u64,
) {
    unsafe {
        let g = &*gb.cast::<CSiftF2GranuleBuf>();
        let mut tids = ptr::null();
        let mut eb = SiftErrBuf::default();
        let _ = guard::run_ffi(&mut eb, || sift_r3_gbuf_tids(gb, &mut tids));
        *po = g.pin.cast();
        *go = g.granule_id;
        *to = if tids.is_null() {
            0
        } else {
            *tids.add(usize::from(r))
        };
    }
}
#[derive(Debug)]
pub struct SlStoreSourceTryArgs {
    pub s: *mut c_void,
    pub rel: *mut sift_abi::HostRel,
    pub store: *mut types::CSiftF2Store,
    pub pin: *mut c_void,
    pub gid: u32,
    pub rw: u16,
    pub blk: *const c_void,
    pub br: u32,
    pub tid: u64,
    pub gb: *mut c_void,
    pub map: *mut c_void,
    pub gm: *const c_void,
    pub rcx: *mut sift_abi::HostMemCtx,
    pub fr: *mut *mut c_void,
}
pub unsafe fn sl_store_source_try(
    SlStoreSourceTryArgs {
        s,
        rel,
        store,
        pin,
        gid,
        rw,
        blk,
        br,
        tid,
        gb,
        map,
        gm,
        rcx,
        fr,
    }: SlStoreSourceTryArgs,
) -> Result<(), sift_host::SiftError> {
    c_op(
        28,
        &mut CSiftF2PgIo {
            p1: s,
            ..Default::default()
        },
    )?;
    let si = slot_info(s)?;
    if !si.b0 {
        let old = unsafe { sift_r3_mcxt_switch(rcx) };
        let rp = if !blk.is_null() {
            unsafe { sift_row_pack_row(blk.cast(), br) }.cast()
        } else {
            ptr::null()
        };
        let mut fr_cx = ptr::null_mut();
        if !fr.is_null() {
            let mut cio = CSiftF2PgIo {
                a: 3,
                p2: fr.cast(),
                ..Default::default()
            };
            d2_op(7, &mut cio)?;
            fr_cx = cio.p1;
        }
        let mut cur_gb = gb.cast::<CSiftF2GranuleBuf>();
        let res = (|| -> Result<(), SiftError> {
            let mut src = CellSource {
                gb: &mut cur_gb,
                held: false,
                pin: pin.cast(),
                granule_id: gid,
                row: rw,
                rp,
                frames: fr,
                frames_cx: fr_cx.cast(),
            };
            for a in 1..=si.a as i32 {
                let _ = fill_att(rel, store, &mut src, gm, s.cast(), a, rcx)?;
            }
            Ok(())
        })();
        if cur_gb.cast::<c_void>() != gb && !cur_gb.is_null() {
            unsafe { sift_f2_gbuf_unref(cur_gb.cast()) };
        }
        unsafe { sift_r3_mcxt_switch(old) };
        res?;
        d2_op(
            2,
            &mut CSiftF2PgIo {
                p1: s,
                a: 5,
                ..Default::default()
            },
        )?;
    } else {
        let ss = unsafe { &mut *si.p2.cast::<SlotStateRs>() };
        ss.rel = rel;
        ss.store = store;
        ss.rp = if !blk.is_null() {
            let o = unsafe { sift_r3_mcxt_switch(ss.rowcx) };
            let r = unsafe { sift_row_pack_row(blk.cast(), br) }.cast();
            unsafe { sift_r3_mcxt_switch(o) };
            r
        } else {
            ptr::null()
        };
        ss.gb = if !gb.is_null() {
            let held = crate::leaf::hold_gbuf_ref(gb)?;
            held.cast()
        } else {
            ptr::null_mut()
        };
        ss.pin = if !blk.is_null() {
            unsafe { sift_f2_pin_hold_ref(pin) }.cast()
        } else {
            ptr::null_mut()
        };
        ss.granule_id = gid;
        ss.row = rw;
        ss.gm = gm;
        if !gm.is_null() && ss.part_map != map {
            let old_m = ss.part_map;
            ss.part_map = unsafe { crate::leaf::col_delta_part_map_ref(map) };
            if !old_m.is_null() {
                unsafe { sift_col_delta_part_map_unref(old_m) };
            }
        }
        d2_op(
            2,
            &mut CSiftF2PgIo {
                p1: s,
                a: 4,
                ..Default::default()
            },
        )?;
    }
    let rid = crate::leaf::rel_id(rel);
    d_op(
        2,
        &mut CSiftF2PgIo {
            p1: s,
            u0: tid,
            a: rid,
            ..Default::default()
        },
    )
}
pub unsafe fn ft_materialize_slot_try(
    sl: *mut sift_abi::HostSlot,
) -> Result<(), sift_host::SiftError> {
    d2_op(
        2,
        &mut CSiftF2PgIo {
            p1: sl.cast(),
            a: 6,
            ..Default::default()
        },
    )
}
fn try_store_delta_point(
    f: &mut FetchStateRs,
    rel: *mut sift_abi::HostRel,
    store: *mut types::CSiftF2Store,
    loc: &CSiftF2Loc,
    sl: *mut sift_abi::HostSlot,
    cur_cx: *mut sift_abi::HostMemCtx,
) -> Result<bool, SiftError> {
    unsafe {
        let (mut gm, mut ok) = (ptr::null(), false);
        (sift_rs_col_delta_scan_point(
            f.delta.cast(),
            ptr::from_ref(&loc.entry).cast(),
            loc.gb,
            0,
            &mut gm,
            &mut ok,
        ))?;
        if ok {
            let pm = sift_col_delta_scan_part_map(f.delta.cast());
            sift_rs_f2_slot_store(crate::f2::slot_fetch::SiftRsF2SlotStoreArgs {
                slot: sl,
                rel,
                store,
                gb: loc.gb,
                row: loc.row,
                map: pm,
                gm,
                rowcx: cur_cx,
                frames: ptr::null_mut(),
            })?;
        }
        Ok(ok)
    }
}
pub unsafe fn ft_store_locked_step_try(
    f_sh: *mut c_void,
    rel: *mut sift_abi::HostRel,
    store: *mut types::CSiftF2Store,
    loc_p: *mut c_void,
    sl: *mut sift_abi::HostSlot,
    locked: bool,
    so: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let f = fetch_rs_mut(f_sh);
    let loc = unsafe { &mut *loc_p.cast::<CSiftF2Loc>() };
    let mut tids = ptr::null();
    unsafe { sift_r3_gbuf_tids(loc.gb, &mut tids) }?;
    let tid = unsafe { *tids.add(usize::from(loc.row)) };
    *so = -1;
    let mut sio = CSiftF2PgIo {
        a: 4,
        ..Default::default()
    };
    d2_op(7, &mut sio)?;
    ft_snap(f, sio.p1)?;
    let cur_cx = unsafe { sift_r3_mcxt_current() };
    if !locked {
        if try_store_delta_point(f, rel, store, loc, sl, cur_cx)? {
            *so = 1;
        } else {
            crate::leaf::check_interrupts()?;
            let v = unsafe { sift_vis_f2_manifest_now(rel) };
            let mut now: CSiftF2Loc = FromZeros::new_zeroed();
            let found = crate::leaf::locate_cached_read_res(rel, store, tid, &mut now)?;
            if found {
                now.gb = hold_gbuf_try(now.gb)?;
                unsafe { sift_f2_gbuf_unhold(loc.gb) };
                *loc = now;
            } else if entry_current_inner(
                rel,
                ptr::from_ref(&loc.entry).cast(),
                v,
                ptr::null_mut(),
            )? {
                *so = 0;
            }
        }
    } else {
        let mut lio = CSiftF2PgIo {
            p0: rel.cast(),
            a: 0,
            ..Default::default()
        };
        d2_op(19, &mut lio)?;
        let inner = (|| -> Result<c_int, SiftError> {
            let mut now: CSiftF2Loc = FromZeros::new_zeroed();
            let found = crate::leaf::locate_cached_read_res(rel, store, tid, &mut now)?;
            if !found {
                return Ok(0);
            }
            now.gb = hold_gbuf_try(now.gb)?;
            unsafe { sift_f2_gbuf_unhold(loc.gb) };
            *loc = now;
            Ok(if try_store_delta_point(f, rel, store, loc, sl, cur_cx)? {
                1
            } else {
                -1
            })
        })();
        let _ = d2_op(
            19,
            &mut CSiftF2PgIo {
                p0: rel.cast(),
                p1: lio.p1,
                a: 1,
                ..Default::default()
            },
        );
        *so = inner?;
    }
    Ok(())
}
