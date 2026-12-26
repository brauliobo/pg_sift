//! Rust orchestration for tombstone log vacuum, journal horizon, update supersede probing,
//! rowkey column validation, and dead-key scanning (replacing C loops in `f1_pg_hooks_{b,rk}.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;
use sift_maint::tomb_ops::SIFT_TOMB_CAP;

use crate::r3_f1_bm_ffi::abi::{SIFT_SCOPE_JOURNALS, SiftConnStampC};
use crate::r3_f1_bm_ffi::conn::{SIFT_TOMB_KEY_WITNESS, SIFT_TOMB_KEYADD, SIFT_TOMB_KEYCHG};
use crate::r3_f1_bm_ffi::pg_req_a::SiftF1APgReq;
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, ERRCODE_INVALID_PARAM, ERRCODE_UNDEFINED_COLUMN, NO_LOCK, call3,
    call3_infallible, cstr_of, dir_read_snap, list_free, list_len, list_member_oid, list_nth_oid,
    mcxt_create, mcxt_delete, mcxt_reset, opt_str, pg_error, pg_notice, rel_meta_info, test_flag,
    xid_is_current, xid_op,
};
use crate::r3_f1_bm_ffi::root::am::stmt_cid_impl;
use crate::r3_f1_bm_ffi::root::rowkey::{
    dead_share_begin_impl, dead_share_finish_impl, dead_share_get_impl, dead_share_push_impl,
    dead_share_reset_impl, row_key_attno_impl, row_key_notnull_impl, row_key_unique_impl,
};
use crate::r3_f1_bm_ffi::root::supersede::{SupPrepC, is_speculative_impl, tomb_hold_impl};
use crate::r3_f1_bm_ffi::root::tomblog::{
    SiftTombChanC, col_log_create_impl, col_log_impl, drop_keep_entry_impl,
    fold_stamp_horizon_impl, should_freeze_chan_impl, xid_precedes,
};
use crate::r3_f1_bm_ffi::track::{INVALID_OID, SIFT_TOMB_UPDATE, SiftTombC, tid_to_key};
use sift_maint::tomb_ops::{SIFT_TOMB_DVEC, SIFT_TOMB_DVEC_BODY};

use crate::r3_f1_bm_ffi::f1_engine::BT_EQUAL as BTEQUAL_STRAT;
use crate::r3_f1_ws_ffi::abi::SK_SEARCHARRAY;

pub(super) struct VacDropCtx {
    pub frozen: u32,
    pub aged: u32,
    pub settle: *mut c_void,
    pub changed: u64,
}

pub(super) unsafe fn drop_keep_cb_rs(rs_ctx: *mut c_void, t: *mut c_void, removed: bool) -> bool {
    // SAFETY: `rs_ctx` is `*mut VacDropCtx`, `t` is `*mut SiftTombC`.
    let d = unsafe { &mut *(rs_ctx.cast::<VacDropCtx>()) };
    // SAFETY: delegates to pure Rust decision logic.
    unsafe { drop_keep_entry_impl(t.cast(), d.frozen, d.aged, removed, &mut d.changed) }
}

pub(super) unsafe fn drop_dv_cb_rs(
    rs_ctx: *mut c_void,
    slots: *mut c_void,
    n: u32,
) -> Result<bool, SiftError> {
    // SAFETY: `rs_ctx` is `*mut VacDropCtx`.
    let d = unsafe { &mut *(rs_ctx.cast::<VacDropCtx>()) };
    let mut r = SiftF1APgReq::sub(8)
        .i(2, 2)
        .p(0, d.settle)
        .p(1, slots)
        .u(0, n);
    // SAFETY: calls `sift_col_dv_settled`.
    unsafe { call3(17, &mut r)? };
    if r.b[0] {
        d.changed += 1;
    }
    Ok(!r.b[0])
}

unsafe fn journal_horizon_rs(
    index: *mut c_void,
    keys_cover: bool,
    lineage: u64,
    frozen: u32,
) -> Result<u32, SiftError> {
    let next_xid = unsafe { xid_op(3)? };
    let fb = next_xid.wrapping_sub(1u32 << 30);
    if !keys_cover || lineage == 0 {
        return Ok(fb);
    }
    let meta = unsafe { rel_meta_info(index)? };
    let mut r_uc = SiftF1APgReq::sub(5).u(0, meta.oid);
    // SAFETY: queries `sift_scope_users` and `sift_conn_children`.
    unsafe { call3(17, &mut r_uc)? };
    let users = r_uc.p[1];
    let children = r_uc.p[2];
    if users.is_null() {
        unsafe { list_free(children) };
        return Ok(fb);
    }
    let nch = unsafe { list_len(children) };
    let mut all_in = true;
    for i in 0..nch {
        let c = unsafe { list_nth_oid(children, i) };
        if !unsafe { list_member_oid(users, c) } {
            all_in = false;
            break;
        }
    }
    unsafe { list_free(children) };
    if !all_in {
        unsafe { list_free(users) };
        return Ok(fb);
    }
    let mut min_xmin = 0u32;
    let mut found = false;
    let nu = unsafe { list_len(users) };
    let mut ok_all = true;
    for i in 0..nu {
        let uoid = unsafe { list_nth_oid(users, i) };
        let mut r_op = SiftF1APgReq::sub(3).u(0, uoid).i(2, ACCESS_SHARE_LOCK);
        if let Err(e) = unsafe { call3(8, &mut r_op) } {
            unsafe { list_free(users) };
            return Err(e);
        }
        let u = r_op.p[0];
        let mut ok = true;
        let u_res = (|| -> Result<(), SiftError> {
            let mut r_sp = SiftF1APgReq::sub(6).p(0, u).i(2, 0);
            unsafe { call3(17, &mut r_sp)? };
            if !r_sp.b[0] {
                ok = false;
                return Ok(());
            }
            let nscopes = r_sp.i32s[3];
            let kind = r_sp.i32s[5];
            let mut st = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
            if kind == 0 {
                let mut r_am = SiftF1APgReq::sub(6)
                    .p(0, u)
                    .p(1, st.as_mut_ptr().cast())
                    .i(2, 0)
                    .b(1, true);
                unsafe { call3(17, &mut r_am)? };
                ok = r_am.b[2]
                    && unsafe {
                        fold_stamp_horizon_impl(
                            st.as_ptr(),
                            r_am.i32s[4],
                            lineage,
                            &mut min_xmin,
                            &mut found,
                        )
                    };
            } else if kind == 1 {
                let (dir, _, _, _, _, _, _, _, meta_p) =
                    unsafe { dir_read_snap(u, 0, false, false)? };
                for s in 0..nscopes {
                    if !ok {
                        break;
                    }
                    let mut r_fl = SiftF1APgReq::sub(6)
                        .p(0, u)
                        .p(1, st.as_mut_ptr().cast())
                        .p(2, meta_p.cast_mut())
                        .i(2, s)
                        .b(2, true);
                    unsafe { call3(17, &mut r_fl)? };
                    ok = unsafe {
                        fold_stamp_horizon_impl(
                            st.as_ptr(),
                            r_fl.i32s[4],
                            lineage,
                            &mut min_xmin,
                            &mut found,
                        )
                    };
                }
                unsafe { crate::r3_aex_ffi::sift_dir_free(dir) };
            } else if kind == 2 {
                for s in 0..nscopes {
                    if !ok {
                        break;
                    }
                    st = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
                    let mut r_f2 = SiftF1APgReq::sub(6)
                        .p(0, u)
                        .p(1, st.as_mut_ptr().cast())
                        .i(2, s)
                        .b(1, true);
                    unsafe { call3(17, &mut r_f2)? };
                    ok = r_f2.b[2]
                        && unsafe {
                            fold_stamp_horizon_impl(
                                st.as_ptr(),
                                r_f2.i32s[4],
                                lineage,
                                &mut min_xmin,
                                &mut found,
                            )
                        };
                }
            }
            Ok(())
        })();
        let mut r_cl = SiftF1APgReq::sub(6).p(0, u).i(2, ACCESS_SHARE_LOCK);
        unsafe { call3_infallible(8, &mut r_cl) };
        if let Err(e) = u_res {
            unsafe { list_free(users) };
            return Err(e);
        }
        if !ok {
            ok_all = false;
            break;
        }
    }
    unsafe { list_free(users) };
    if !ok_all || !found {
        return Ok(fb);
    }
    Ok(if xid_precedes(frozen, min_xmin) {
        frozen
    } else {
        min_xmin
    })
}

pub(crate) unsafe fn tl_vacuum_exec_rs(
    index: *mut c_void,
    log: *mut c_void,
    cb: *const c_void,
    cb_state: *mut c_void,
    stats: *mut c_void,
) -> Result<(), SiftError> {
    let frozen = unsafe { xid_op(4)? };
    let mut r_l = SiftF1APgReq::sub(2).p(0, log);
    unsafe { call3(17, &mut r_l)? };
    let keys_cover = r_l.b[0];
    let lineage = r_l.u64s[0];
    let trim = r_l.u32s[0];
    let dvecs = r_l.u32s[2];
    let aged = unsafe { journal_horizon_rs(index, keys_cover, lineage, frozen)? };

    if keys_cover && lineage != 0 {
        let mut wbuf = [0u64; 32];
        let mut r_kb = SiftF1APgReq::sub(7)
            .i(2, 0)
            .p(0, wbuf.as_mut_ptr().cast())
            .p(1, log);
        unsafe { call3(17, &mut r_kb)? };
        let mut old = false;
        let scan_res = (|| -> Result<(), SiftError> {
            while !old {
                let mut r_kn = SiftF1APgReq::sub(7).i(2, 1).p(0, wbuf.as_mut_ptr().cast());
                unsafe { call3(17, &mut r_kn)? };
                if r_kn.p[1].is_null() {
                    break;
                }
                // SAFETY: `r_kn.p[1]` is `*const SiftTombC`.
                let rec = unsafe { &*(r_kn.p[1].cast::<SiftTombC>()) };
                if (rec.kind == u16::from(SIFT_TOMB_KEYCHG)
                    || rec.kind == u16::from(SIFT_TOMB_KEYADD))
                    && xid_precedes(rec.xid, aged)
                {
                    old = true;
                }
            }
            Ok(())
        })();
        let mut r_ke = SiftF1APgReq::sub(7).i(2, 2).p(0, wbuf.as_mut_ptr().cast());
        unsafe { call3_infallible(17, &mut r_ke) };
        scan_res?;
        if old {
            let new_trim = if trim < 3 || xid_precedes(trim, aged) {
                aged
            } else {
                trim
            };
            let mut r_sk = SiftF1APgReq::sub(3)
                .p(0, index)
                .p(1, log)
                .u(0, new_trim)
                .b(0, true);
            unsafe { call3(17, &mut r_sk)? };
        }
    }

    let mut r_df = SiftF1APgReq::sub(8)
        .i(2, 0)
        .p(0, index)
        .p(1, log)
        .p(2, stats)
        .u(0, frozen);
    unsafe { call3(17, &mut r_df)? };
    let settle = if dvecs > 0 {
        let mut r_sb = SiftF1APgReq::sub(8).i(2, 1).p(0, index);
        unsafe { call3(17, &mut r_sb)? };
        r_sb.p[3]
    } else {
        ptr::null_mut()
    };

    let mut d = VacDropCtx {
        frozen,
        aged,
        settle,
        changed: 0,
    };

    let body_res = (|| -> Result<(), SiftError> {
        let mut ebuf = [0u64; 32];
        let mut r_eb = SiftF1APgReq::sub(7)
            .i(2, 3)
            .p(0, ebuf.as_mut_ptr().cast())
            .p(1, log);
        unsafe { call3(17, &mut r_eb)? };
        let each_res = (|| -> Result<(), SiftError> {
            while d.changed == 0 {
                let mut r_en = SiftF1APgReq::sub(7).i(2, 4).p(0, ebuf.as_mut_ptr().cast());
                unsafe { call3(17, &mut r_en)? };
                if r_en.p[1].is_null() {
                    break;
                }
                let arr = unsafe {
                    crate::guard::opt_slice(r_en.p[1].cast::<SiftTombC>(), r_en.u32s[0] as usize)
                };
                for item in arr {
                    if d.changed != 0 {
                        break;
                    }
                    let mut t = *item;
                    let removed = if !cb.is_null()
                        && t.kind != u16::from(SIFT_TOMB_DVEC)
                        && t.kind != u16::from(SIFT_TOMB_DVEC_BODY)
                        && t.kind != u16::from(SIFT_TOMB_KEYCHG)
                        && t.kind != u16::from(SIFT_TOMB_KEYADD)
                    {
                        let mut r_cb = SiftF1APgReq::sub(8)
                            .i(2, 6)
                            .p(0, cb.cast_mut())
                            .p(1, cb_state)
                            .u64v(0, t.key);
                        unsafe { call3(17, &mut r_cb)? };
                        r_cb.b[0]
                    } else {
                        false
                    };
                    let _ = unsafe {
                        drop_keep_entry_impl(&mut t, d.frozen, d.aged, removed, &mut d.changed)
                    };
                }
            }
            Ok(())
        })();
        let mut r_ee = SiftF1APgReq::sub(7).i(2, 5).p(0, ebuf.as_mut_ptr().cast());
        unsafe { call3_infallible(17, &mut r_ee) };
        each_res?;

        if d.changed == 0 && dvecs > 0 {
            let mut wbuf = [0u64; 32];
            let mut rbuf = [SiftTombC::default(); SIFT_TOMB_CAP];
            let mut r_wb = SiftF1APgReq::sub(7)
                .i(2, 6)
                .p(0, wbuf.as_mut_ptr().cast())
                .p(1, log);
            unsafe { call3(17, &mut r_wb)? };
            let walk_res = (|| -> Result<(), SiftError> {
                while d.changed == 0 {
                    let mut r_wn = SiftF1APgReq::sub(7)
                        .i(2, 7)
                        .p(0, wbuf.as_mut_ptr().cast())
                        .p(1, rbuf.as_mut_ptr().cast());
                    unsafe { call3(17, &mut r_wn)? };
                    if r_wn.p[2].is_null() {
                        break;
                    }
                    if r_wn.u32s[0] > 1 {
                        let _ =
                            unsafe { drop_dv_cb_rs((&raw mut d).cast(), r_wn.p[2], r_wn.u32s[0])? };
                    }
                }
                Ok(())
            })();
            let mut r_we = SiftF1APgReq::sub(7).i(2, 8).p(0, wbuf.as_mut_ptr().cast());
            unsafe { call3_infallible(17, &mut r_we) };
            walk_res?;
        }

        if d.changed != 0 {
            let mut r_rw = SiftF1APgReq::sub(7)
                .i(2, 9)
                .p(0, index)
                .p(1, log)
                .p(2, cb.cast_mut())
                .p(3, cb_state)
                .p(4, (&raw mut d).cast());
            unsafe { call3(17, &mut r_rw)? };
        }
        Ok(())
    })();

    if !settle.is_null() {
        let mut r_se = SiftF1APgReq::sub(8).i(2, 3).p(0, settle);
        unsafe { call3_infallible(17, &mut r_se) };
    }
    body_res?;

    let mut r_l2 = SiftF1APgReq::sub(2).p(0, log);
    unsafe { call3(17, &mut r_l2)? };
    let chan = SiftTombChanC {
        flags: r_l2.u32s[4],
        base_xid: r_l2.u32s[3],
        witness: [0, 0],
    };
    if should_freeze_chan_impl(&chan, frozen) {
        let mut r_sc = SiftF1APgReq::sub(3).p(0, index).p(1, log);
        unsafe { call3(17, &mut r_sc)? };
    }
    Ok(())
}

pub(crate) unsafe fn sup_prep_rs(
    index: *mut c_void,
    heap: *mut c_void,
    isnull: *const bool,
    new_blk: u32,
    new_off: u16,
    speculative_stmt: bool,
) -> Result<SupPrepC, SiftError> {
    let mut out = SupPrepC::default();
    if unsafe { test_flag(1) } {
        out.skip = true;
        return Ok(out);
    }
    let mut r_cr = SiftF1APgReq::sub(2).p(0, index);
    unsafe { call3(5, &mut r_cr)? };
    let attno = r_cr.i32s[2];
    let imeta = unsafe { rel_meta_info(index)? };
    // SAFETY: `attno` is 1-based within `indkey`.
    let hatt = unsafe { *imeta.indkey.add((attno - 1) as usize) };
    // SAFETY: `isnull` has at least `attno` entries.
    let is_null = unsafe { *isnull.add((attno - 1) as usize) };
    if is_null
        || !unsafe { row_key_notnull_impl(heap, hatt)? }
        || (speculative_stmt && unsafe { is_speculative_impl(heap, new_blk, new_off)? })
    {
        out.skip = true;
        return Ok(out);
    }
    let hmeta = unsafe { rel_meta_info(heap)? };
    let mut r_att = SiftF1APgReq::sub(i32::from(hatt)).p(0, heap);
    unsafe { call3(4, &mut r_att)? };
    out.is_heap_am = hmeta.is_heap_am;
    out.heap_oid = hmeta.oid;
    out.attno = attno;
    out.hatt = hatt;
    out.key_typid = r_att.u32s[0];
    out.xid = unsafe { xid_op(1)? };
    out.cid = stmt_cid_impl()?;
    out.uoid = if unsafe { test_flag(2) } {
        INVALID_OID
    } else {
        unsafe { row_key_unique_impl(heap, hatt)? }
    };
    Ok(out)
}

unsafe fn find_replaced_rs(
    fetch: *mut c_void,
    blk: u32,
    off: u16,
    slot: *mut c_void,
    new_blk: u32,
    new_off: u16,
    cur_xid: u32,
) -> Result<bool, SiftError> {
    let mut again = false;
    loop {
        let mut r_ft = SiftF1APgReq::sub(9)
            .p(0, fetch)
            .p(2, slot)
            .u(0, blk)
            .u(1, u32::from(off))
            .b(1, again)
            .b(2, true);
        unsafe { call3(20, &mut r_ft)? };
        if !r_ft.b[0] {
            return Ok(false);
        }
        again = r_ft.b[1];
        let mut r_hd = SiftF1APgReq::sub(11).p(0, slot);
        unsafe { call3(20, &mut r_hd)? };
        if r_hd.u32s[0] == new_blk && r_hd.u32s[1] == u32::from(new_off) && r_hd.u32s[2] == cur_xid
        {
            return Ok(true);
        }
        if !again {
            return Ok(false);
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn tomb_replaced_rs(
    index: *mut c_void,
    slot: *mut c_void,
    hatt: i16,
    coll: u32,
    eq_finfo: *mut c_void,
    key: u64,
    eblk: u32,
    eoff: u16,
    succ: u64,
) -> Result<bool, SiftError> {
    let mut r_ga = SiftF1APgReq::sub(10).p(0, slot).i(2, i32::from(hatt));
    unsafe { call3(20, &mut r_ga)? };
    if r_ga.b[0] {
        return Ok(false);
    }
    let mut r_eq = SiftF1APgReq::sub(1)
        .p(0, eq_finfo)
        .u(0, coll)
        .u64v(0, r_ga.u64s[0])
        .u64v(1, key)
        .b(1, true);
    unsafe { call3(20, &mut r_eq)? };
    if !r_eq.b[0] {
        return Ok(false);
    }
    let ent = SiftTombC {
        key: tid_to_key(eblk, eoff),
        xid: unsafe { xid_op(1)? },
        cid: stmt_cid_impl()?,
        succ,
        kind: SIFT_TOMB_UPDATE,
        flags: 0,
        seq: 0,
    };
    tomb_hold_impl(index, &ent)?;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sup_probe_rs(
    index: *mut c_void,
    heap: *mut c_void,
    uoid: u32,
    is_heap_am: bool,
    attno: c_int,
    hatt: i16,
    values: *const usize,
    new_blk: u32,
    new_off: u16,
    succ: u64,
) -> Result<(bool, u32, u16), SiftError> {
    // SAFETY: `values` holds `attno` Datums.
    let key = unsafe { *values.add((attno - 1) as usize) } as u64;
    let mut r_att = SiftF1APgReq::sub(i32::from(hatt)).p(0, heap);
    unsafe { call3(4, &mut r_att)? };
    let typid = r_att.u32s[0];
    let coll = r_att.u32s[1];
    let mut r_tc = SiftF1APgReq::sub(2).u(0, typid);
    unsafe { call3(20, &mut r_tc)? };
    let eq_finfo = r_tc.p[0];
    let eq_fn_oid = r_tc.u32s[1];

    let mut snap = ptr::null_mut();
    let mut reg_snap = false;
    if !(uoid != INVALID_OID && is_heap_am) {
        let cid = stmt_cid_impl()?;
        let mut r_sn = SiftF1APgReq::sub(3).u(0, cid).b(0, true);
        unsafe { call3(20, &mut r_sn)? };
        snap = r_sn.p[1];
        reg_snap = true;
    }

    let mut found = false;
    let mut old_blk = 0u32;
    let mut old_off = 0u16;

    let res = (|| -> Result<(), SiftError> {
        if uoid != INVALID_OID {
            let mut r_op = SiftF1APgReq::sub(3).u(0, uoid).i(2, ACCESS_SHARE_LOCK);
            unsafe { call3(8, &mut r_op)? };
            let uidx = r_op.p[0];
            let umeta = unsafe { rel_meta_info(uidx)? };
            let intype = umeta.opcintype0;
            // SAFETY: `opfamily` and `indcollation` are valid arrays on open index.
            let (opf0, coll0) = unsafe { (*umeta.opfamily, *umeta.indcollation) };
            let mut r_opc = SiftF1APgReq::sub(13)
                .u(0, opf0)
                .u(2, intype)
                .i(2, BTEQUAL_STRAT);
            unsafe { call3(2, &mut r_opc)? };
            let mut r_sl = SiftF1APgReq::sub(8).p(0, heap).b(1, true);
            unsafe { call3(20, &mut r_sl)? };
            let slot = r_sl.p[1];
            let mut r_bs = SiftF1APgReq::sub(4)
                .p(0, heap)
                .p(1, uidx)
                .p(2, snap)
                .i(2, 1);
            unsafe { call3(20, &mut r_bs)? };
            let scan = r_bs.p[3];
            let heapfetch = r_bs.p[4];
            let scan_res = (|| -> Result<(), SiftError> {
                let mut r_rs = SiftF1APgReq::sub(5)
                    .p(0, scan)
                    .i(2, 0)
                    .i(3, 1)
                    .u(0, INVALID_OID)
                    .u(1, coll0)
                    .u(2, r_opc.u32s[1])
                    .u64v(0, key);
                unsafe { call3(20, &mut r_rs)? };
                let cur_xid = unsafe { xid_op(1)? };
                loop {
                    let mut r_nt = SiftF1APgReq::sub(6).p(0, scan);
                    unsafe { call3(20, &mut r_nt)? };
                    if !r_nt.b[0] {
                        break;
                    }
                    let (eblk, eoff) = (r_nt.u32s[0], r_nt.u32s[1] as u16);
                    if eblk == new_blk && eoff == new_off {
                        continue;
                    }
                    let hit = if snap.is_null() {
                        unsafe {
                            find_replaced_rs(
                                heapfetch, eblk, eoff, slot, new_blk, new_off, cur_xid,
                            )?
                        }
                    } else {
                        let mut r_fh = SiftF1APgReq::sub(1).p(0, scan).p(1, slot).b(2, true);
                        unsafe { call3(20, &mut r_fh)? };
                        r_fh.b[0]
                    };
                    if hit
                        && unsafe {
                            tomb_replaced_rs(
                                index, slot, hatt, coll, eq_finfo, key, eblk, eoff, succ,
                            )?
                        }
                    {
                        found = true;
                        old_blk = eblk;
                        old_off = eoff;
                        break;
                    }
                }
                Ok(())
            })();
            let mut r_es = SiftF1APgReq::sub(7).p(0, scan);
            unsafe { call3_infallible(20, &mut r_es) };
            let mut r_ds = SiftF1APgReq::sub(7).p(0, slot).b(1, true);
            unsafe { call3_infallible(20, &mut r_ds) };
            let mut r_cl = SiftF1APgReq::sub(6).p(0, uidx).i(2, NO_LOCK);
            unsafe { call3_infallible(8, &mut r_cl) };
            scan_res?;
        } else {
            let mut r_bs = SiftF1APgReq::sub(4)
                .p(0, heap)
                .p(1, index)
                .p(2, snap)
                .i(2, 1);
            unsafe { call3(20, &mut r_bs)? };
            let scan = r_bs.p[3];
            let mut cands: Vec<(u32, u16)> = Vec::new();
            let sres = (|| -> Result<(), SiftError> {
                let mut r_rs = SiftF1APgReq::sub(5)
                    .p(0, scan)
                    .i(2, 0)
                    .i(3, attno)
                    .u(0, INVALID_OID)
                    .u(1, INVALID_OID)
                    .u(2, eq_fn_oid)
                    .u64v(0, key);
                unsafe { call3(20, &mut r_rs)? };
                loop {
                    let mut r_nt = SiftF1APgReq::sub(6).p(0, scan);
                    unsafe { call3(20, &mut r_nt)? };
                    if !r_nt.b[0] {
                        break;
                    }
                    cands.push((r_nt.u32s[0], r_nt.u32s[1] as u16));
                }
                Ok(())
            })();
            let mut r_es = SiftF1APgReq::sub(7).p(0, scan);
            unsafe { call3_infallible(20, &mut r_es) };
            sres?;
            if !cands.is_empty() {
                let mut r_sl = SiftF1APgReq::sub(8).p(0, heap).b(1, true);
                unsafe { call3(20, &mut r_sl)? };
                let slot = r_sl.p[1];
                let mut r_fb = SiftF1APgReq::sub(8).p(0, heap);
                unsafe { call3(20, &mut r_fb)? };
                let fetch = r_fb.p[1];
                let fres = (|| -> Result<(), SiftError> {
                    for (eblk, eoff) in cands {
                        if eblk == new_blk && eoff == new_off {
                            continue;
                        }
                        let mut r_ft = SiftF1APgReq::sub(9)
                            .p(0, fetch)
                            .p(1, snap)
                            .p(2, slot)
                            .u(0, eblk)
                            .u(1, u32::from(eoff));
                        unsafe { call3(20, &mut r_ft)? };
                        if r_ft.b[0]
                            && unsafe {
                                tomb_replaced_rs(
                                    index, slot, hatt, coll, eq_finfo, key, eblk, eoff, succ,
                                )?
                            }
                        {
                            found = true;
                            old_blk = eblk;
                            old_off = eoff;
                        }
                    }
                    Ok(())
                })();
                let mut r_fe = SiftF1APgReq::sub(7).p(0, fetch).b(0, true);
                unsafe { call3_infallible(20, &mut r_fe) };
                let mut r_ds = SiftF1APgReq::sub(7).p(0, slot).b(1, true);
                unsafe { call3_infallible(20, &mut r_ds) };
                fres?;
            }
        }
        Ok(())
    })();

    if reg_snap {
        let mut r_un = SiftF1APgReq::sub(3).p(0, snap).b(1, true);
        unsafe { call3_infallible(20, &mut r_un) };
    }
    res?;
    Ok((found, old_blk, old_off))
}

pub(crate) use super::a3_rk_ops::{
    DeadKeysReq, dead_keys_write_rs, ensure_cstr, rk_add_point_tid_rs, rk_check_column_rs,
};
