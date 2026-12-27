//! Live C-ABI cutover for OSA `mode()` and parallel OSA ship (`src/agg/osa/{mode,ship}.h`).

use crate::plan::node::ca::{self, Request};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write, sift_host_log,
};
use crate::guard::host_try;
use crate::hooks::sift_cache_cx_bytes;
use crate::hooks::{
    osa_mode_canonical_f8, osa_mode_count_run, osa_mode_countable, osa_mode_drop_inner,
    osa_mode_finish_run, osa_mode_new_inner, osa_mode_spill_run, osa_ship_drop_inner,
    osa_ship_new_inner, osa_ship_note_pair_inner, osa_ship_pos_get_inner, osa_ship_pos_set_inner,
    osa_ship_take_hdr_inner,
};
use sift_pg_agg_abi::acc::{CAggAcc, CSiftHugeBytes};
use sift_pg_agg_abi::externs::{sift_cpg_mcxt_switch as sift_r3_mcxt_switch, sift_r3_mcxt_delete};

use crate::plan::node::{
    FLOAT8OID, OwnedSlot, own_in_cx, owned_drop, pg_alloc_cx, pg_free, pg_mcxt_create, rs_out,
    rs_void,
};
use crate::plan::spill::ht_pg::buffile_tell;

const F_MODE: u32 = 3984;
const OSA_RECORD_BYTES: usize = 64 * 1024;

/* ---- 7. OSA mode & ship (agg/osa/{mode,ship}.h) ---- */

#[derive(Debug)]
pub struct RsAggMode {
    cx: *mut c_void,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    order: *mut c_void,
    tbl: *mut c_void,
    own: *mut OwnedSlot,
}

unsafe extern "C" fn drop_osa_mode_cb(p: *mut c_void) {
    unsafe { osa_mode_drop_inner(p) };
}

unsafe extern "C" fn drop_osa_ship_cb(p: *mut c_void) {
    unsafe { osa_ship_drop_inner(p) };
}

struct ModeCbCtx {
    m: *mut RsAggMode,
    agen: *mut c_void,
    ga: *mut c_void,
    accs: *mut *mut CAggAcc,
}

#[inline]
fn mode_canonical(m: &RsAggMode, v: usize) -> usize {
    if m.typid != FLOAT8OID {
        return v;
    }
    osa_mode_canonical_f8(v as u64) as usize
}

unsafe extern "C" fn mode_cb(
    arg: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: i64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            // SAFETY: `arg` points to stack `ModeCbCtx`.
            let ctx = &*arg.cast::<ModeCbCtx>();
            let m = &*ctx.m;
            let mut res = 0u64;
            match op {
                1 => {
                    let mut ca = ca::ImageHash::default();
                    ca.oid1 = a as u32;
                    ca.value0 = mode_canonical(m, b as usize) as u64;
                    ca.flag0 = m.typbyval;
                    ca.index0 = i32::from(m.typlen);
                    ca.execute()?;
                    res = ca.value0;
                }
                2 => {
                    let mut ca = ca::ImageEq::default();
                    ca.value0 = mode_canonical(m, a as usize) as u64;
                    ca.value1 = mode_canonical(m, b as usize) as u64;
                    ca.flag0 = m.typbyval;
                    ca.index0 = i32::from(m.typlen);
                    ca.execute()?;
                    res = ca.value0;
                }
                3 => {
                    let old = sift_r3_mcxt_switch(m.cx.cast::<HostMemCtx>());
                    let mut ca = ca::DatumStorage::default();
                    ca.oid0 = 0;
                    ca.value0 = a;
                    ca.flag0 = m.typbyval;
                    ca.index0 = i32::from(m.typlen);
                    let r = ca.execute();
                    sift_r3_mcxt_switch(old);
                    r?;
                    res = ca.value0;
                }
                4 => {
                    res = sift_cache_cx_bytes(m.cx.cast::<HostMemCtx>()) as u64;
                }
                5 => {
                    let mut ca = ca::Compare::default();
                    ca.arg0 = m.order;
                    ca.value0 = a;
                    ca.value1 = b;
                    ca.execute()?;
                    res = i64::from(ca.index0) as u64;
                }
                6 => {
                    sift_pg_base::pg::check_interrupts()?;
                }
                7 => {
                    let mut ca = ca::Weighted::default();
                    ca.arg0 = ctx.ga;
                    ca.oid1 = a as u32;
                    ca.value0 = b;
                    ca.flag0 = false;
                    ca.number0 = c;
                    ca.execute()?;
                }
                8 => {
                    let acc = *ctx.accs.add(a as usize);
                    let mut ca = ca::Keep::default();
                    ca.arg0 = ctx.agen;
                    ca.arg1 = ctx.ga;
                    ca.arg2 = acc.cast();
                    ca.value0 = b;
                    ca.execute()?;
                }
                _ => {}
            }
            *out = res;
            Ok(())
        })
    }
}

fn ga_mode_info(ga: *mut c_void) -> Result<ca::GenInfo, SiftError> {
    let a = ca::GenInfo {
        oid0: 8,
        index0: 1,
        arg0: ga,
        ..Default::default()
    }
    .run()?;
    Ok(a)
}

pub unsafe extern "C" fn agg_mode_new(
    ga: *mut c_void,
    cx: *mut c_void,
    mem_kb: c_int,
) -> *mut RsAggMode {
    rs_out(|| {
        let info = ga_mode_info(ga)?;
        // info.oid1=aggfnoid, info.index1=nargs, info.flag0=arg0_varies, info.oid2=arg0_typid,
        // info.oid3=inputcollid, info.oid4=sortop
        if info.oid1 != F_MODE || info.index1 != 1 || !info.flag0 {
            return Ok(ptr::null_mut());
        }
        let typid = info.oid2;
        let collid = info.oid3;
        let sortop = info.oid4;
        let tc = ca::Type {
            oid0: typid,
            ..Default::default()
        }
        .run()?;
        let mut dc = ca::Column::default();
        dc.oid0 = 1;
        dc.oid3 = collid;
        dc.execute()?;
        if !osa_mode_countable(typid, collid, dc.flag2, sortop, tc.oid2, tc.oid3) {
            return Ok(ptr::null_mut());
        }
        let m = pg_alloc_cx(cx, size_of::<RsAggMode>(), align_of::<RsAggMode>(), true)?
            .cast::<RsAggMode>();
        let mcx = pg_mcxt_create(0, cx, c"sift agg mode")?;
        let mut ss = ca::SortSupport::default();
        ss.arg0 = cx;
        ss.oid1 = collid;
        ss.oid2 = sortop;
        ss.execute()?;
        let tbl = osa_mode_new_inner(mem_kb);
        let own = own_in_cx(mcx, tbl, drop_osa_mode_cb)?;
        unsafe {
            *m = RsAggMode {
                cx: mcx,
                typid,
                typlen: tc.index0 as i16,
                typbyval: tc.flag2,
                order: ss.arg1,
                tbl,
                own,
            };
        }
        Ok(m)
    })
}

fn mode_free_res(m: *mut RsAggMode) {
    if m.is_null() {
        return;
    }
    let (own, cx) = unsafe { ((*m).own, (*m).cx) };
    unsafe {
        owned_drop(own);
        sift_r3_mcxt_delete(cx.cast::<HostMemCtx>());
    }
    pg_free(m.cast());
}

pub unsafe extern "C" fn agg_mode_free(m: *mut RsAggMode) {
    mode_free_res(m);
}

fn mode_spill_res(ga: *mut c_void) -> Result<(), SiftError> {
    let info = ga_mode_info(ga)?;
    let m = info.arg1.cast::<RsAggMode>();
    let mut ctx = ModeCbCtx {
        m,
        agen: ptr::null_mut(),
        ga,
        accs: ptr::null_mut(),
    };
    let tbl = unsafe { (*m).tbl };
    unsafe { osa_mode_spill_run(tbl, (&raw mut ctx).cast(), mode_cb) }?;
    mode_free_res(m);
    let mut clr = ca::GenInfo::default();
    clr.oid0 = 8;
    clr.index0 = 2;
    clr.arg0 = ga;
    clr.arg1 = ptr::null_mut();
    clr.execute()
}

pub unsafe fn agg_mode_spill(ga: *mut c_void) {
    rs_void(|| mode_spill_res(ga));
}

fn mode_take_count_res(
    ga: *mut c_void,
    sid: u32,
    value: usize,
    count: i64,
) -> Result<bool, SiftError> {
    let info = ga_mode_info(ga)?;
    let m = info.arg1.cast::<RsAggMode>();
    let mut ctx = ModeCbCtx {
        m,
        agen: ptr::null_mut(),
        ga,
        accs: ptr::null_mut(),
    };
    let tbl = unsafe { (*m).tbl };
    let mut kept = false;
    unsafe {
        osa_mode_count_run(
            tbl,
            (&raw mut ctx).cast(),
            mode_cb,
            sid,
            value as u64,
            count,
            &mut kept,
        )
    }?;
    if kept {
        return Ok(true);
    }
    let msg = b"sift: mode() moved to a tuplesort";
    unsafe { sift_host_log(0, msg.as_ptr(), msg.len()) };
    mode_spill_res(ga)?;
    Ok(false)
}

pub unsafe fn agg_mode_take_count(ga: *mut c_void, sid: u32, value: usize, count: i64) -> bool {
    rs_out(|| mode_take_count_res(ga, sid, value, count))
}

pub unsafe extern "C" fn agg_mode_take(ga: *mut c_void, sid: u32, value: usize) -> bool {
    rs_out(|| mode_take_count_res(ga, sid, value, 1))
}

pub unsafe extern "C" fn agg_mode_finish(
    agen: *mut c_void,
    ga: *mut c_void,
    accs: *mut *mut CAggAcc,
    nsid: u32,
) {
    rs_void(|| {
        let info = ga_mode_info(ga)?;
        let m = info.arg1.cast::<RsAggMode>();
        let mut ctx = ModeCbCtx { m, agen, ga, accs };
        let tbl = unsafe { (*m).tbl };
        unsafe { osa_mode_finish_run(tbl, (&raw mut ctx).cast(), mode_cb, nsid) }
    });
}

/* ---- OSA ship ---- */

struct RsOsaHeld {
    cx: *mut c_void,
    pairs: *mut HostBufFile,
    typlen: i16,
    typbyval: bool,
    rs: *mut c_void,
    own: *mut OwnedSlot,
}

pub unsafe extern "C" fn sift_agg_osa_shippable(a: *const c_void) -> bool {
    rs_out(|| {
        let ca = ca::Eval {
            index0: 4,
            arg0: a.cast_mut(),
            ..Default::default()
        }
        .run()?;
        Ok(ca.flag0)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_osa_hold_pair(
    arg: *mut c_void,
    sid: u32,
    value: usize,
    count: i64,
) {
    rs_void(|| {
        // SAFETY: `arg` points to `RsOsaHeld`.
        let h = unsafe { &mut *arg.cast::<RsOsaHeld>() };
        let mut need_tell = false;
        unsafe { osa_ship_note_pair_inner(h.rs, sid, &mut need_tell) };
        if need_tell {
            let mut f = 0i32;
            let mut o = 0i64;
            unsafe { buffile_tell(h.pairs, &mut f, &mut o) };
            unsafe { osa_ship_pos_set_inner(h.rs, sid, f, o, 0, false) };
        }
        let mut sa = ca::Serialize::default();
        sa.oid0 = 2;
        sa.value0 = value as u64;
        sa.flag0 = h.typbyval;
        sa.index0 = i32::from(h.typlen);
        sa.execute()?;
        let buf = sa.arg0.cast::<u8>();
        let len = sa.oid0;
        let write_res: Result<(), SiftError> = (|| {
            host_try(|eb| unsafe {
                sift_host_buffile_write(h.pairs, (&raw const count).cast::<u8>(), 8, eb)
            })?;
            host_try(|eb| unsafe {
                sift_host_buffile_write(h.pairs, (&raw const len).cast::<u8>(), 4, eb)
            })?;
            host_try(|eb| unsafe { sift_host_buffile_write(h.pairs, buf, len as usize, eb) })
        })();
        pg_free(buf.cast());
        write_res
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_osa_hold(agen: *mut c_void, ga: *mut c_void) {
    rs_void(|| {
        let info = ga_mode_info(ga)?;
        let nsid = info.oid5;
        if nsid == 0 {
            return Ok(());
        }
        let ginfo = ca::GenInfo {
            oid0: 8,
            arg0: agen,
            flag1: true,
            ..Default::default()
        }
        .run()?;
        let cx = pg_mcxt_create(0, ginfo.arg1, c"sift agg ordered-set inputs held")?;
        let old = unsafe { sift_r3_mcxt_switch(cx.cast::<HostMemCtx>()) };
        let res: Result<(), SiftError> = (|| {
            let h = pg_alloc_cx(cx, size_of::<RsOsaHeld>(), align_of::<RsOsaHeld>(), true)?
                .cast::<RsOsaHeld>();
            let pairs: *mut HostBufFile =
                sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
                    sift_host_buffile_create_temp(false, output, eb)
                })?;
            let rs = osa_ship_new_inner(nsid);
            let own = own_in_cx(cx, rs, drop_osa_ship_cb)?;
            let tc = ca::Type {
                oid0: info.oid2,
                ..Default::default()
            }
            .run()?;
            unsafe {
                *h = RsOsaHeld {
                    cx,
                    pairs,
                    typlen: tc.index0 as i16,
                    typbyval: tc.flag2,
                    rs,
                    own,
                };
            }
            crate::plan::node::snapshot::hold_pairs(ga, h.cast())?;
            if !info.arg1.is_null() {
                mode_spill_res(ga)?;
            }
            let mut ea = ca::Each::default();
            ea.arg0 = ga;
            ea.arg1 = h.cast();
            ea.execute()
        })();
        unsafe { sift_r3_mcxt_switch(old) };
        res
    });
}

pub unsafe extern "C" fn agg_osa_put(
    ga: *mut c_void,
    sid: u32,
    out: *mut CAggAcc,
    buf: *mut CSiftHugeBytes,
) -> bool {
    rs_out(|| {
        let info = ga_mode_info(ga)?;
        let h = unsafe { &mut *info.arg2.cast::<RsOsaHeld>() };
        let header = unsafe { (*buf).len };
        let mut file = 0i32;
        let mut off = 0i64;
        let mut left = 0u64;
        if !unsafe { osa_ship_pos_get_inner(h.rs, sid, &mut file, &mut off, &mut left) } {
            unsafe { (*out).v1 = 0 };
            return Ok(false);
        }
        host_try(|eb| unsafe { sift_host_buffile_seek(h.pairs, file, off, 0, eb) })?;
        let mut npairs = 0u32;
        let mut pa = ca::GroupUpdate::default();
        pa.oid0 = 15;
        pa.index0 = 2;
        pa.arg0 = buf.cast();
        pa.arg1 = (&raw const npairs).cast_mut().cast();
        pa.oid1 = 4;
        pa.execute()?;
        loop {
            sift_pg_base::pg::check_interrupts()?;
            let mut count = 0i64;
            let mut len = 0u32;
            host_try(|eb| unsafe {
                sift_host_buffile_read_exact(h.pairs, (&raw mut count).cast::<u8>(), 8, eb)
            })?;
            host_try(|eb| unsafe {
                sift_host_buffile_read_exact(h.pairs, (&raw mut len).cast::<u8>(), 4, eb)
            })?;
            for (ptr_v, sz) in [
                ((&raw const count).cast::<c_void>(), 8u32),
                ((&raw const len).cast::<c_void>(), 4u32),
            ] {
                crate::plan::node::hbytes_put(buf.cast(), ptr_v, sz)?;
            }
            let mut ra = ca::GroupUpdate::default();
            ra.oid0 = 15;
            ra.index0 = 3;
            ra.arg0 = buf.cast();
            ra.value0 = u64::from(len);
            ra.execute()?;
            host_try(|eb| unsafe {
                sift_host_buffile_read_exact(h.pairs, ra.arg2.cast::<u8>(), len as usize, eb)
            })?;
            unsafe { (*buf).len += len as usize };
            npairs += 1;
            left -= 1;
            if left == 0 || (unsafe { (*buf).len } - header) >= OSA_RECORD_BYTES {
                break;
            }
        }
        let mut no = 0i64;
        unsafe { buffile_tell(h.pairs, &mut file, &mut no) };
        unsafe { osa_ship_pos_set_inner(h.rs, sid, file, no, left, true) };
        let dst = unsafe { (*buf).buf.add(header) };
        unsafe { ptr::copy_nonoverlapping((&raw const npairs).cast::<u8>(), dst, 4) };
        unsafe { (*out).v1 = 1 };
        Ok(left > 0)
    })
}

pub unsafe extern "C" fn agg_osa_take(
    agen: *mut c_void,
    ga: *mut c_void,
    dst: *mut CAggAcc,
    mut tail: *const c_char,
) -> *const c_char {
    rs_out(|| {
        let info = ga_mode_info(ga)?;
        let ginfo = ca::GenInfo {
            oid0: 8,
            arg0: agen,
            flag1: true,
            ..Default::default()
        }
        .run()?;
        let tmp_ec = ginfo.arg2;
        let tmp_ptm = ginfo.arg3;

        let mut v1 = unsafe { (*dst).v1 } as u64;
        let mut nsid = info.oid5;
        let mut sid = 0u32;
        let npairs =
            unsafe { osa_ship_take_hdr_inner(tail.cast::<u8>(), &mut v1, &mut nsid, &mut sid) };
        unsafe { (*dst).v1 = v1 as i64 };
        let mut sn = ca::GenInfo::default();
        sn.oid0 = 8;
        sn.index0 = 4;
        sn.arg0 = ga;
        sn.oid5 = nsid;
        sn.execute()?;
        tail = unsafe { tail.add(4) };
        for _ in 0..npairs {
            sift_pg_base::pg::check_interrupts()?;
            let old = unsafe { sift_r3_mcxt_switch(tmp_ptm.cast::<HostMemCtx>()) };
            let step: Result<(), SiftError> = (|| {
                let mut count = 0i64;
                let mut len = 0u32;
                unsafe {
                    ptr::copy_nonoverlapping(tail.cast::<u8>(), (&raw mut count).cast::<u8>(), 8);
                    ptr::copy_nonoverlapping(
                        tail.cast::<u8>().add(8),
                        (&raw mut len).cast::<u8>(),
                        4,
                    );
                }
                let ra = ca::Serialize {
                    oid0: 1,
                    arg0: unsafe { tail.add(12) }.cast_mut().cast(),
                    ..Default::default()
                }
                .run()?;
                let value = ra.value0 as usize;
                unsafe { (*dst).aux += count };
                let cur_mode = ga_mode_info(ga)?.arg1;
                let taken = if !cur_mode.is_null() {
                    mode_take_count_res(ga, sid, value, count)?
                } else {
                    false
                };
                if !taken {
                    let mut pa = ca::Weighted::default();
                    pa.arg0 = ga;
                    pa.oid1 = sid;
                    pa.value0 = value as u64;
                    pa.flag0 = false;
                    pa.number0 = count;
                    pa.execute()?;
                }
                tail = unsafe { tail.add(12 + (len as usize)) };
                Ok(())
            })();
            unsafe { sift_r3_mcxt_switch(old) };
            crate::plan::node::reset_expr(tmp_ec)?;
            step?;
        }
        Ok(tail)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_osa_release(ga: *mut c_void) {
    rs_void(|| {
        let info = ga_mode_info(ga)?;
        if info.arg2.is_null() {
            return Ok(());
        }
        let h = unsafe { &*info.arg2.cast::<RsOsaHeld>() };
        let (own, pairs, cx) = (h.own, h.pairs, h.cx);
        unsafe {
            owned_drop(own);
            sift_host_buffile_close(pairs);
            sift_r3_mcxt_delete(cx.cast::<HostMemCtx>());
        }
        let mut sh = ca::GenInfo::default();
        sh.oid0 = 8;
        sh.index0 = 3;
        sh.arg0 = ga;
        sh.arg1 = ptr::null_mut();
        sh.execute()
    });
}
