//! Live C-ABI cutover for OSA `mode()` and parallel OSA ship (`src/agg/osa/{mode,ship}.h`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg1_exec_ffi::{CAggAcc, CSiftHugeBytes};
use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write, sift_host_check_interrupts, sift_host_log,
};
use crate::f2b_scope_ffi::scope_caches::sift_cache_cx_bytes;
use crate::guard::host_try;
use crate::r3_aex_ffi::{sift_r3_mcxt_delete, sift_r3_mcxt_switch};
use crate::r3_core_ffi::osa_order_ffi::{
    osa_mode_canonical_f8, osa_mode_count_run, osa_mode_countable, osa_mode_drop_inner,
    osa_mode_finish_run, osa_mode_new_inner, osa_mode_spill_run, osa_ship_drop_inner,
    osa_ship_new_inner, osa_ship_note_pair_inner, osa_ship_pos_get_inner, osa_ship_pos_set_inner,
    osa_ship_take_hdr_inner,
};

use crate::agg::plan::node::{
    CoreAArgs, FLOAT8OID, OwnedSlot, ca_op, own_in_cx, owned_drop, pg_alloc_cx, pg_free,
    pg_mcxt_create, rs_out, rs_void,
};
use crate::agg::plan::spill::ht_pg::r3_buffile_tell;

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
                    let mut ca = CoreAArgs::default();
                    ca.w[0] = 3;
                    ca.w[1] = a as u32;
                    ca.u[0] = mode_canonical(m, b as usize) as u64;
                    ca.b[0] = m.typbyval;
                    ca.s[0] = i32::from(m.typlen);
                    ca_op(3, &mut ca)?;
                    res = ca.u[0];
                }
                2 => {
                    let mut ca = CoreAArgs::default();
                    ca.w[0] = 4;
                    ca.u[0] = mode_canonical(m, a as usize) as u64;
                    ca.u[1] = mode_canonical(m, b as usize) as u64;
                    ca.b[0] = m.typbyval;
                    ca.s[0] = i32::from(m.typlen);
                    ca_op(3, &mut ca)?;
                    res = ca.u[0];
                }
                3 => {
                    let old = sift_r3_mcxt_switch(m.cx.cast::<HostMemCtx>());
                    let mut ca = CoreAArgs::default();
                    ca.w[0] = 0;
                    ca.u[0] = a;
                    ca.b[0] = m.typbyval;
                    ca.s[0] = i32::from(m.typlen);
                    let r = ca_op(3, &mut ca);
                    sift_r3_mcxt_switch(old);
                    r?;
                    res = ca.u[0];
                }
                4 => {
                    res = sift_cache_cx_bytes(m.cx.cast::<HostMemCtx>()) as u64;
                }
                5 => {
                    let mut ca = CoreAArgs::default();
                    ca.w[0] = 1;
                    ca.p[0] = m.order;
                    ca.u[0] = a;
                    ca.u[1] = b;
                    ca_op(9, &mut ca)?;
                    res = i64::from(ca.s[0]) as u64;
                }
                6 => {
                    host_try(|eb| sift_host_check_interrupts(eb))?;
                }
                7 => {
                    let mut ca = CoreAArgs::default();
                    ca.w[0] = 5;
                    ca.p[0] = ctx.ga;
                    ca.w[1] = a as u32;
                    ca.u[0] = b;
                    ca.b[0] = false;
                    ca.i[0] = c;
                    ca_op(31, &mut ca)?;
                }
                8 => {
                    let acc = *ctx.accs.add(a as usize);
                    let mut ca = CoreAArgs::default();
                    ca.w[0] = 6;
                    ca.p[0] = ctx.agen;
                    ca.p[1] = ctx.ga;
                    ca.p[2] = acc.cast();
                    ca.u[0] = b;
                    ca_op(31, &mut ca)?;
                }
                _ => {}
            }
            *out = res;
            Ok(())
        })
    }
}

fn ga_mode_info(ga: *mut c_void) -> Result<CoreAArgs, SiftError> {
    let a = crate::agg::plan::node::ca_call(31, 8, 1, ga, ptr::null_mut())?;
    Ok(a)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_mode_new(
    ga: *mut c_void,
    cx: *mut c_void,
    mem_kb: c_int,
) -> *mut RsAggMode {
    rs_out(|| {
        let info = ga_mode_info(ga)?;
        // info.w[1]=aggfnoid, info.s[1]=nargs, info.b[0]=arg0_varies, info.w[2]=arg0_typid,
        // info.w[3]=inputcollid, info.w[4]=sortop
        if info.w[1] != F_MODE || info.s[1] != 1 || !info.b[0] {
            return Ok(ptr::null_mut());
        }
        let typid = info.w[2];
        let collid = info.w[3];
        let sortop = info.w[4];
        let tc = crate::agg::plan::node::ca_call(7, typid, 0, ptr::null_mut(), ptr::null_mut())?;
        let mut dc = CoreAArgs::default();
        dc.w[0] = 1;
        dc.w[3] = collid;
        ca_op(17, &mut dc)?;
        if !osa_mode_countable(typid, collid, dc.b[2], sortop, tc.w[2], tc.w[3]) {
            return Ok(ptr::null_mut());
        }
        let m = pg_alloc_cx(cx, size_of::<RsAggMode>(), align_of::<RsAggMode>(), true)?
            .cast::<RsAggMode>();
        let mcx = pg_mcxt_create(0, cx, c"sift agg mode")?;
        let mut ss = CoreAArgs::default();
        ss.w[0] = 0;
        ss.p[0] = cx;
        ss.w[1] = collid;
        ss.w[2] = sortop;
        ca_op(9, &mut ss)?;
        let tbl = osa_mode_new_inner(mem_kb);
        let own = own_in_cx(mcx, tbl, drop_osa_mode_cb)?;
        unsafe {
            *m = RsAggMode {
                cx: mcx,
                typid,
                typlen: tc.s[0] as i16,
                typbyval: tc.b[2],
                order: ss.p[1],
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_mode_free(m: *mut RsAggMode) {
    mode_free_res(m);
}

fn mode_spill_res(ga: *mut c_void) -> Result<(), SiftError> {
    let info = ga_mode_info(ga)?;
    let m = info.p[1].cast::<RsAggMode>();
    let mut ctx = ModeCbCtx {
        m,
        agen: ptr::null_mut(),
        ga,
        accs: ptr::null_mut(),
    };
    let tbl = unsafe { (*m).tbl };
    host_try(|eb| unsafe { osa_mode_spill_run(tbl, (&raw mut ctx).cast(), mode_cb, eb) })?;
    mode_free_res(m);
    let mut clr = CoreAArgs::default();
    clr.w[0] = 8;
    clr.s[0] = 2;
    clr.p[0] = ga;
    clr.p[1] = ptr::null_mut();
    ca_op(31, &mut clr)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_mode_spill(ga: *mut c_void) {
    rs_void(|| mode_spill_res(ga));
}

fn mode_take_count_res(
    ga: *mut c_void,
    sid: u32,
    value: usize,
    count: i64,
) -> Result<bool, SiftError> {
    let info = ga_mode_info(ga)?;
    let m = info.p[1].cast::<RsAggMode>();
    let mut ctx = ModeCbCtx {
        m,
        agen: ptr::null_mut(),
        ga,
        accs: ptr::null_mut(),
    };
    let tbl = unsafe { (*m).tbl };
    let mut kept = false;
    host_try(|eb| unsafe {
        osa_mode_count_run(
            tbl,
            (&raw mut ctx).cast(),
            mode_cb,
            sid,
            value as u64,
            count,
            &mut kept,
            eb,
        )
    })?;
    if kept {
        return Ok(true);
    }
    let msg = b"sift: mode() moved to a tuplesort";
    unsafe { sift_host_log(0, msg.as_ptr(), msg.len()) };
    mode_spill_res(ga)?;
    Ok(false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_mode_take_count(
    ga: *mut c_void,
    sid: u32,
    value: usize,
    count: i64,
) -> bool {
    rs_out(|| mode_take_count_res(ga, sid, value, count))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_mode_take(ga: *mut c_void, sid: u32, value: usize) -> bool {
    rs_out(|| mode_take_count_res(ga, sid, value, 1))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_mode_finish(
    agen: *mut c_void,
    ga: *mut c_void,
    accs: *mut *mut CAggAcc,
    nsid: u32,
) {
    rs_void(|| {
        let info = ga_mode_info(ga)?;
        let m = info.p[1].cast::<RsAggMode>();
        let mut ctx = ModeCbCtx { m, agen, ga, accs };
        let tbl = unsafe { (*m).tbl };
        host_try(|eb| unsafe { osa_mode_finish_run(tbl, (&raw mut ctx).cast(), mode_cb, nsid, eb) })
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_osa_shippable(a: *const c_void) -> bool {
    rs_out(|| {
        let ca = crate::agg::plan::node::ca_call(31, 4, 4, a.cast_mut(), ptr::null_mut())?;
        Ok(ca.b[0])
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
            unsafe { r3_buffile_tell(h.pairs, &mut f, &mut o) };
            unsafe { osa_ship_pos_set_inner(h.rs, sid, f, o, 0, false) };
        }
        let mut sa = CoreAArgs::default();
        sa.w[0] = 2;
        sa.u[0] = value as u64;
        sa.b[0] = h.typbyval;
        sa.s[0] = i32::from(h.typlen);
        ca_op(5, &mut sa)?;
        let buf = sa.p[0].cast::<u8>();
        let len = sa.w[0];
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
        let nsid = info.w[5];
        if nsid == 0 {
            return Ok(());
        }
        let ginfo =
            crate::agg::plan::node::ca_call_b(31, 8, 0, agen, ptr::null_mut(), false, true)?;
        let cx = pg_mcxt_create(0, ginfo.p[1], c"sift agg ordered-set inputs held")?;
        let old = unsafe { sift_r3_mcxt_switch(cx.cast::<HostMemCtx>()) };
        let res: Result<(), SiftError> = (|| {
            let h = pg_alloc_cx(cx, size_of::<RsOsaHeld>(), align_of::<RsOsaHeld>(), true)?
                .cast::<RsOsaHeld>();
            let mut pairs: *mut HostBufFile = ptr::null_mut();
            host_try(|eb| unsafe { sift_host_buffile_create_temp(false, &mut pairs, eb) })?;
            let rs = osa_ship_new_inner(nsid);
            let own = own_in_cx(cx, rs, drop_osa_ship_cb)?;
            let tc =
                crate::agg::plan::node::ca_call(7, info.w[2], 0, ptr::null_mut(), ptr::null_mut())?;
            unsafe {
                *h = RsOsaHeld {
                    cx,
                    pairs,
                    typlen: tc.s[0] as i16,
                    typbyval: tc.b[2],
                    rs,
                    own,
                };
            }
            let _ = crate::agg::plan::node::ca_call(31, 8, 3, ga, h.cast())?;
            if !info.p[1].is_null() {
                mode_spill_res(ga)?;
            }
            let mut ea = CoreAArgs::default();
            ea.w[0] = 7;
            ea.p[0] = ga;
            ea.p[1] = h.cast();
            ca_op(31, &mut ea)
        })();
        unsafe { sift_r3_mcxt_switch(old) };
        res
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_osa_put(
    ga: *mut c_void,
    sid: u32,
    out: *mut CAggAcc,
    buf: *mut CSiftHugeBytes,
) -> bool {
    rs_out(|| {
        let info = ga_mode_info(ga)?;
        let h = unsafe { &mut *info.p[2].cast::<RsOsaHeld>() };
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
        let mut pa = CoreAArgs::default();
        pa.w[0] = 15;
        pa.s[0] = 2;
        pa.p[0] = buf.cast();
        pa.p[1] = (&raw const npairs).cast_mut().cast();
        pa.w[1] = 4;
        ca_op(34, &mut pa)?;
        loop {
            host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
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
                crate::agg::plan::node::hbytes_put(buf.cast(), ptr_v, sz)?;
            }
            let mut ra = CoreAArgs::default();
            ra.w[0] = 15;
            ra.s[0] = 3;
            ra.p[0] = buf.cast();
            ra.u[0] = u64::from(len);
            ca_op(34, &mut ra)?;
            host_try(|eb| unsafe {
                sift_host_buffile_read_exact(h.pairs, ra.p[2].cast::<u8>(), len as usize, eb)
            })?;
            unsafe { (*buf).len += len as usize };
            npairs += 1;
            left -= 1;
            if left == 0 || (unsafe { (*buf).len } - header) >= OSA_RECORD_BYTES {
                break;
            }
        }
        let mut no = 0i64;
        unsafe { r3_buffile_tell(h.pairs, &mut file, &mut no) };
        unsafe { osa_ship_pos_set_inner(h.rs, sid, file, no, left, true) };
        let dst = unsafe { (*buf).buf.add(header) };
        unsafe { ptr::copy_nonoverlapping((&raw const npairs).cast::<u8>(), dst, 4) };
        unsafe { (*out).v1 = 1 };
        Ok(left > 0)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_osa_take(
    agen: *mut c_void,
    ga: *mut c_void,
    dst: *mut CAggAcc,
    mut tail: *const c_char,
) -> *const c_char {
    rs_out(|| {
        let info = ga_mode_info(ga)?;
        let ginfo =
            crate::agg::plan::node::ca_call_b(31, 8, 0, agen, ptr::null_mut(), false, true)?;
        let tmp_ec = ginfo.p[2];
        let tmp_ptm = ginfo.p[3];

        let mut v1 = unsafe { (*dst).v1 } as u64;
        let mut nsid = info.w[5];
        let mut sid = 0u32;
        let npairs =
            unsafe { osa_ship_take_hdr_inner(tail.cast::<u8>(), &mut v1, &mut nsid, &mut sid) };
        unsafe { (*dst).v1 = v1 as i64 };
        let mut sn = CoreAArgs::default();
        sn.w[0] = 8;
        sn.s[0] = 4;
        sn.p[0] = ga;
        sn.w[5] = nsid;
        ca_op(31, &mut sn)?;
        tail = unsafe { tail.add(4) };
        for _ in 0..npairs {
            host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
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
                let ra = crate::agg::plan::node::ca_call(
                    5,
                    1,
                    0,
                    unsafe { tail.add(12) }.cast_mut().cast(),
                    ptr::null_mut(),
                )?;
                let value = ra.u[0] as usize;
                unsafe { (*dst).aux += count };
                let cur_mode = ga_mode_info(ga)?.p[1];
                let taken = if !cur_mode.is_null() {
                    mode_take_count_res(ga, sid, value, count)?
                } else {
                    false
                };
                if !taken {
                    let mut pa = CoreAArgs::default();
                    pa.w[0] = 5;
                    pa.p[0] = ga;
                    pa.w[1] = sid;
                    pa.u[0] = value as u64;
                    pa.b[0] = false;
                    pa.i[0] = count;
                    ca_op(31, &mut pa)?;
                }
                tail = unsafe { tail.add(12 + (len as usize)) };
                Ok(())
            })();
            unsafe { sift_r3_mcxt_switch(old) };
            let _ = crate::agg::plan::node::ca_call(30, 6, 2, tmp_ec, ptr::null_mut())?;
            step?;
        }
        Ok(tail)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_osa_release(ga: *mut c_void) {
    rs_void(|| {
        let info = ga_mode_info(ga)?;
        if info.p[2].is_null() {
            return Ok(());
        }
        let h = unsafe { &*info.p[2].cast::<RsOsaHeld>() };
        let (own, pairs, cx) = (h.own, h.pairs, h.cx);
        unsafe {
            owned_drop(own);
            sift_host_buffile_close(pairs);
            sift_r3_mcxt_delete(cx.cast::<HostMemCtx>());
        }
        let mut sh = CoreAArgs::default();
        sh.w[0] = 8;
        sh.s[0] = 3;
        sh.p[0] = ga;
        sh.p[1] = ptr::null_mut();
        ca_op(31, &mut sh)
    });
}
