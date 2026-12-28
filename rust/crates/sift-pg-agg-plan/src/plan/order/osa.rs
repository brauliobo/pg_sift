use crate::c::{sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_log};
use crate::hooks::{
    osa_mode_canonical_f8, osa_mode_count_run, osa_mode_countable, osa_mode_drop_inner,
    osa_mode_finish_run, osa_mode_new_inner, osa_mode_spill_run, osa_ship_drop_inner,
    osa_ship_new_inner, osa_ship_note_pair_inner, osa_ship_pos_get_inner, osa_ship_pos_set_inner,
    osa_ship_take_hdr_inner, sift_cache_cx_bytes,
};
use crate::plan::node::ca;
use crate::plan::node::ca::Request;
use crate::plan::node::{
    FLOAT8OID, OwnedSlot, own_in_cx, owned_drop, pg_alloc_cx, pg_free, pg_mcxt_create, rs_out,
    rs_void,
};
use crate::plan::spill::ht::buffile_tell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::{CAggAcc, CSiftHugeBytes};
use sift_pg_agg_abi::externs::{sift_cpg_mcxt_switch as sift_r3_mcxt_switch, sift_r3_mcxt_delete};
use sift_pg_base::guard::opt_slice;
use sift_pg_core::sys::crt::osa_order::{
    OSA_MODE_CMP, OSA_MODE_COPY, OSA_MODE_EQ, OSA_MODE_HASH, OSA_MODE_INTR, OSA_MODE_KEEP,
    OSA_MODE_MEM, OSA_MODE_SPILL,
};
const F_MODE: u32 = 3984;
const OSA_RECORD_BYTES: usize = 64 * 1024;
/* ---- 7. OSA mode & ship (agg/osa/{mode,ship}.h) ---- */
#[derive(Debug)]
pub struct RsAggMode {
    cx: *mut HostMemCtx,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    order: *mut sift_abi::PgNode,
    tbl: *mut sift_abi::PgNode,
    own: *mut OwnedSlot,
}
unsafe extern "C" fn drop_osa_mode_cb(p: *mut c_void) {
    unsafe { osa_mode_drop_inner(p.cast()) };
}
unsafe extern "C" fn drop_osa_ship_cb(p: *mut c_void) {
    unsafe { osa_ship_drop_inner(p.cast()) };
}
struct ModeCbCtx {
    m: *mut RsAggMode,
    agen: *mut sift_abi::PgNode,
    ga: *mut sift_abi::PgNode,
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
            let ctx = &*arg.cast::<ModeCbCtx>();
            let (m, mut res) = (&*ctx.m, 0u64);
            match op {
                OSA_MODE_HASH => {
                    let mut ca = ca::ImageHash::default();
                    ca.oid1 = a as u32;
                    ca.value0 = mode_canonical(m, b as usize) as u64;
                    ca.flag0 = m.typbyval;
                    ca.index0 = i32::from(m.typlen);
                    ca.execute()?;
                    res = ca.value0;
                }
                OSA_MODE_EQ => {
                    let mut ca = ca::ImageEq::default();
                    ca.value0 = mode_canonical(m, a as usize) as u64;
                    ca.value1 = mode_canonical(m, b as usize) as u64;
                    ca.flag0 = m.typbyval;
                    ca.index0 = i32::from(m.typlen);
                    ca.execute()?;
                    res = ca.value0;
                }
                OSA_MODE_COPY => {
                    let old = sift_r3_mcxt_switch(m.cx);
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
                OSA_MODE_MEM => {
                    res = sift_cache_cx_bytes(m.cx) as u64;
                }
                OSA_MODE_CMP => {
                    let mut ca = ca::Compare::default();
                    ca.arg0 = m.order;
                    ca.value0 = a;
                    ca.value1 = b;
                    ca.execute()?;
                    res = i64::from(ca.index0) as u64;
                }
                OSA_MODE_INTR => {
                    sift_pg_base::pg::check_interrupts()?;
                }
                OSA_MODE_SPILL => {
                    let mut ca = ca::Weighted::default();
                    ca.arg0 = ctx.ga;
                    ca.oid1 = a as u32;
                    ca.value0 = b;
                    ca.flag0 = false;
                    ca.number0 = c;
                    ca.execute()?;
                }
                OSA_MODE_KEEP => {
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
fn ga_mode_info(ga: *mut sift_abi::handles::AggGenAgg) -> Result<ca::GenInfo, SiftError> {
    let a = ca::GenInfo {
        oid0: 8,
        index0: 1,
        arg0: ga.cast(),
        ..Default::default()
    }
    .run()?;
    Ok(a)
}
pub unsafe extern "C" fn agg_mode_new(
    ga: *mut sift_abi::handles::AggGenAgg,
    cx: *mut HostMemCtx,
    mem_kb: c_int,
) -> *mut RsAggMode {
    rs_out(|| {
        let info = ga_mode_info(ga)?;
        if info.oid1 != F_MODE || info.index1 != 1 || !info.flag0 {
            return Ok(ptr::null_mut());
        }
        let (typid, collid, sortop) = (info.oid2, info.oid3, info.oid4);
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
        ss.arg0 = cx.cast();
        ss.oid1 = collid;
        ss.oid2 = sortop;
        ss.execute()?;
        let tbl = osa_mode_new_inner(mem_kb);
        let own = own_in_cx(mcx, tbl.cast(), drop_osa_mode_cb)?;
        unsafe {
            *m = RsAggMode {
                cx: mcx,
                typid,
                typlen: tc.index0 as i16,
                typbyval: tc.flag2,
                order: ss.arg1,
                tbl: tbl.cast(),
                own,
            };
        }
        Ok(m)
    })
}
fn mode_free_res(m: *mut RsAggMode) {
    unsafe {
        if m.is_null() {
            return;
        }
        let (own, cx) = ((*m).own, (*m).cx);
        owned_drop(own);
        sift_r3_mcxt_delete(cx);
        pg_free(m.cast());
    }
}
pub unsafe extern "C" fn agg_mode_free(m: *mut RsAggMode) {
    mode_free_res(m);
}
fn mode_context(ga: *mut sift_abi::PgNode) -> Result<ModeCbCtx, SiftError> {
    Ok(ModeCbCtx {
        m: ga_mode_info(ga.cast())?.arg1.cast(),
        agen: ptr::null_mut(),
        ga,
        accs: ptr::null_mut(),
    })
}
fn mode_spill_res(ga: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe {
        let mut ctx = mode_context(ga)?;
        let m = ctx.m;
        let tbl = (*m).tbl;
        (osa_mode_spill_run(tbl.cast(), (&raw mut ctx).cast(), mode_cb))?;
        mode_free_res(m);
        let mut clr = ca::GenInfo::default();
        clr.oid0 = 8;
        clr.index0 = 2;
        clr.arg0 = ga;
        clr.arg1 = ptr::null_mut();
        clr.execute()
    }
}
fn mode_take_count_res(
    ga: *mut sift_abi::PgNode,
    sid: u32,
    value: usize,
    count: i64,
) -> Result<bool, SiftError> {
    unsafe {
        let mut ctx = mode_context(ga)?;
        let m = ctx.m;
        let (tbl, mut kept) = ((*m).tbl, false);
        (osa_mode_count_run(
            tbl.cast(),
            (&raw mut ctx).cast(),
            mode_cb,
            sid,
            value as u64,
            count,
            &mut kept,
        ))?;
        if kept {
            return Ok(true);
        }
        let msg = b"sift: mode() moved to a tuplesort";
        sift_host_log(0, msg.as_ptr(), msg.len());
        mode_spill_res(ga)?;
        Ok(false)
    }
}
pub unsafe extern "C" fn agg_mode_take(
    ga: *mut sift_abi::handles::AggGenAgg,
    sid: u32,
    value: usize,
) -> bool {
    rs_out(|| mode_take_count_res(ga.cast(), sid, value, 1))
}
pub unsafe extern "C" fn agg_mode_finish(
    agen: *mut sift_abi::handles::AggGen,
    ga: *mut sift_abi::handles::AggGenAgg,
    accs: *mut *mut CAggAcc,
    nsid: u32,
) {
    rs_void(|| {
        let info = ga_mode_info(ga)?;
        let m = info.arg1.cast::<RsAggMode>();
        let mut ctx = ModeCbCtx {
            m,
            agen: agen.cast(),
            ga: ga.cast(),
            accs,
        };
        let tbl = unsafe { (*m).tbl };
        unsafe { osa_mode_finish_run(tbl.cast(), (&raw mut ctx).cast(), mode_cb, nsid) }
    });
}
/* ---- OSA ship ---- */
struct RsOsaHeld {
    cx: *mut HostMemCtx,
    pairs: *mut HostBufFile,
    typlen: i16,
    typbyval: bool,
    rs: *mut sift_abi::PgNode,
    own: *mut OwnedSlot,
}
pub unsafe extern "C" fn sift_agg_osa_shippable(a: *const sift_abi::handles::Aggref) -> bool {
    rs_out(|| {
        let ca = ca::Eval {
            index0: 4,
            arg0: a.cast_mut().cast(),
            ..Default::default()
        }
        .run()?;
        Ok(ca.flag0)
    })
}
pub unsafe extern "C" fn sift_ca_osa_hold_pair(
    arg: *mut c_void,
    sid: u32,
    value: usize,
    count: i64,
) {
    unsafe {
        rs_void(|| {
            let h = &mut *arg.cast::<RsOsaHeld>();
            let mut need_tell = false;
            osa_ship_note_pair_inner(h.rs.cast(), sid, &mut need_tell);
            if need_tell {
                let mut f = 0i32;
                let mut o = 0i64;
                buffile_tell(h.pairs, &mut f, &mut o);
                osa_ship_pos_set_inner(h.rs.cast(), sid, f, o, 0, false);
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
                sift_pg_base::c::buffile_write(h.pairs, (&raw const count).cast::<u8>(), 8)?;
                sift_pg_base::c::buffile_write(h.pairs, (&raw const len).cast::<u8>(), 4)?;
                sift_pg_base::c::buffile_write(h.pairs, buf, len as usize)
            })();
            pg_free(buf.cast());
            write_res
        });
    }
}
pub unsafe extern "C" fn agg_osa_hold(
    agen: *mut sift_abi::handles::AggGen,
    ga: *mut sift_abi::handles::AggGenAgg,
) {
    unsafe {
        rs_void(|| {
            let info = ga_mode_info(ga.cast())?;
            let nsid = info.oid5;
            if nsid == 0 {
                return Ok(());
            }
            let ginfo = ca::GenInfo {
                oid0: 8,
                arg0: agen.cast(),
                flag1: true,
                ..Default::default()
            }
            .run()?;
            let cx = pg_mcxt_create(0, ginfo.arg1.cast(), c"sift agg ordered-set inputs held")?;
            let old = sift_r3_mcxt_switch(cx);
            let res: Result<(), SiftError> = (|| {
                let h = pg_alloc_cx(cx, size_of::<RsOsaHeld>(), align_of::<RsOsaHeld>(), true)?
                    .cast::<RsOsaHeld>();
                let pairs = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_host_buffile_create_temp(false, output, eb)
                })?;
                let rs = osa_ship_new_inner(nsid);
                let own = own_in_cx(cx, rs.cast(), drop_osa_ship_cb)?;
                let tc = ca::Type {
                    oid0: info.oid2,
                    ..Default::default()
                }
                .run()?;
                *h = RsOsaHeld {
                    cx,
                    pairs,
                    typlen: tc.index0 as i16,
                    typbyval: tc.flag2,
                    rs: rs.cast(),
                    own,
                };
                crate::plan::node::snapshot::hold_pairs(ga.cast(), h.cast())?;
                if !info.arg1.is_null() {
                    mode_spill_res(ga.cast())?;
                }
                let mut ea = ca::Each::default();
                ea.arg0 = ga.cast();
                ea.arg1 = h.cast();
                ea.execute()
            })();
            sift_r3_mcxt_switch(old);
            res
        });
    }
}
pub unsafe extern "C" fn agg_osa_put(
    ga: *mut sift_abi::handles::AggGenAgg,
    sid: u32,
    out: *mut CAggAcc,
    buf: *mut CSiftHugeBytes,
) -> bool {
    rs_out(|| {
        let info = ga_mode_info(ga)?;
        let (h, header) = unsafe { (&mut *info.arg2.cast::<RsOsaHeld>(), (*buf).len) };
        let mut file = 0i32;
        let mut off = 0i64;
        let mut left = 0u64;
        if !unsafe { osa_ship_pos_get_inner(h.rs.cast(), sid, &mut file, &mut off, &mut left) } {
            unsafe { (*out).v1 = 0 };
            return Ok(false);
        }
        unsafe { sift_pg_base::c::buffile_seek(h.pairs, file, off, 0) }?;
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
            unsafe {
                sift_pg_base::c::buffile_read_exact(h.pairs, (&raw mut count).cast::<u8>(), 8)
            }?;
            unsafe {
                sift_pg_base::c::buffile_read_exact(h.pairs, (&raw mut len).cast::<u8>(), 4)
            }?;
            for (ptr_v, sz) in [
                ((&raw const count).cast::<u8>(), 8u32),
                ((&raw const len).cast(), 4u32),
            ] {
                crate::plan::node::hbytes_put(buf.cast(), ptr_v.cast(), sz)?;
            }
            let mut ra = ca::GroupUpdate::default();
            ra.oid0 = 15;
            ra.index0 = 3;
            ra.arg0 = buf.cast();
            ra.value0 = u64::from(len);
            ra.execute()?;
            unsafe {
                sift_pg_base::c::buffile_read_exact(h.pairs, ra.arg2.cast::<u8>(), len as usize)
            }?;
            unsafe { (*buf).len += len as usize };
            npairs += 1;
            left -= 1;
            if left == 0 || (unsafe { (*buf).len } - header) >= OSA_RECORD_BYTES {
                break;
            }
        }
        let mut no = 0i64;
        unsafe {
            buffile_tell(h.pairs, &mut file, &mut no);
            osa_ship_pos_set_inner(h.rs.cast(), sid, file, no, left, true);
        }
        let dst = unsafe { (*buf).buf.add(header) };
        unsafe {
            ptr::copy_nonoverlapping((&raw const npairs).cast::<u8>(), dst, 4);
            (*out).v1 = 1;
        }
        Ok(left > 0)
    })
}
pub unsafe extern "C" fn agg_osa_take(
    agen: *mut sift_abi::handles::AggGen,
    ga: *mut sift_abi::handles::AggGenAgg,
    dst: *mut CAggAcc,
    mut tail: *const c_char,
) -> *const c_char {
    unsafe {
        rs_out(|| {
            let info = ga_mode_info(ga)?;
            let ginfo = ca::GenInfo {
                oid0: 8,
                arg0: agen.cast(),
                flag1: true,
                ..Default::default()
            }
            .run()?;
            let (tmp_ec, tmp_ptm) = (ginfo.arg2, ginfo.arg3);
            let mut v1 = ((*dst).v1) as u64;
            let (mut nsid, mut sid) = (info.oid5, 0u32);
            let npairs = osa_ship_take_hdr_inner(
                opt_slice(tail.cast::<u8>(), 4),
                &mut v1,
                &mut nsid,
                &mut sid,
            );
            (*dst).v1 = v1 as i64;
            let mut sn = ca::GenInfo::default();
            sn.oid0 = 8;
            sn.index0 = 4;
            sn.arg0 = ga.cast();
            sn.oid5 = nsid;
            sn.execute()?;
            tail = tail.add(4);
            for _ in 0..npairs {
                sift_pg_base::pg::check_interrupts()?;
                let old = sift_r3_mcxt_switch(tmp_ptm.cast::<HostMemCtx>());
                let step: Result<(), SiftError> = (|| {
                    let (mut count, mut len) = (0i64, 0u32);
                    ptr::copy_nonoverlapping(tail.cast::<u8>(), (&raw mut count).cast::<u8>(), 8);
                    ptr::copy_nonoverlapping(
                        tail.cast::<u8>().add(8),
                        (&raw mut len).cast::<u8>(),
                        4,
                    );
                    let ra = ca::Serialize {
                        oid0: 1,
                        arg0: tail.add(12).cast_mut().cast(),
                        ..Default::default()
                    }
                    .run()?;
                    let value = ra.value0 as usize;
                    (*dst).aux += count;
                    let cur_mode = ga_mode_info(ga)?.arg1;
                    let taken = if !cur_mode.is_null() {
                        mode_take_count_res(ga.cast(), sid, value, count)?
                    } else {
                        false
                    };
                    if !taken {
                        let mut pa = ca::Weighted::default();
                        pa.arg0 = ga.cast();
                        pa.oid1 = sid;
                        pa.value0 = value as u64;
                        pa.flag0 = false;
                        pa.number0 = count;
                        pa.execute()?;
                    }
                    tail = tail.add(12 + (len as usize));
                    Ok(())
                })();
                sift_r3_mcxt_switch(old);
                crate::plan::node::reset_expr(tmp_ec)?;
                step?;
            }
            Ok(tail)
        })
    }
}
pub unsafe extern "C" fn agg_osa_release(ga: *mut sift_abi::handles::AggGenAgg) {
    unsafe {
        rs_void(|| {
            let info = ga_mode_info(ga.cast())?;
            if info.arg2.is_null() {
                return Ok(());
            }
            let h = &*info.arg2.cast::<RsOsaHeld>();
            let (own, pairs, cx) = (h.own, h.pairs, h.cx);
            owned_drop(own);
            sift_host_buffile_close(pairs);
            sift_r3_mcxt_delete(cx);
            let mut sh = ca::GenInfo::default();
            sh.oid0 = 8;
            sh.index0 = 3;
            sh.arg0 = ga.cast();
            sh.arg1 = ptr::null_mut();
            sh.execute()
        });
    }
}
