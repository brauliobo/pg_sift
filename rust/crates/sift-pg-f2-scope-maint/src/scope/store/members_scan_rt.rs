use super::caches::CSiftScopeSpan;
use super::ent_rt::sift_f2s_decode_cols;
use super::hooks_exec2::sift_rs_f2b_match_member_batch;
use super::mem_replace::{sift_rs_f2b_mem_bytes, sift_rs_f2b_mem_hold, sift_rs_f2b_mem_release};
use super::ops_api::{sift_f2s_mem_bytes, sift_f2s_mem_hold, sift_f2s_mem_release};
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::slot_abi::{
    CScopeRowsFull, CScopeSlotFull, reset_parts_gcx, sift_pg_w5a_part_overlaps,
    sift_pg_w5a_store_time_cols, slot_part_open,
};
use super::slot_meta_rt::{
    sift_f2s_granule_excl, sift_f2s_slot_gdir, sift_f2s_slot_phys, sift_f2s_slot_zone,
};
use super::structs::CScopeParts;
use crate::f2::cube::abi::SiftScopeCubeAccC;
use crate::f2::cube::cube::sift_scube_free;
use crate::f2::scope::common::{SIFT_F2S_NEED_ALL, SIFT_F2S_NEED_MEMBER, SIFT_SCOPE_MEMBERS_BATCH};
use crate::host::sift_f2_part_meets_time;
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull};
use crate::scope::store::over::core::span_has;
use crate::scope::store::over::exec::sift_rs_f2b_span_meets_scaled;
pub(crate) use crate::scope::store::pg::{
    sift_pg_mc_gran_spans, sift_pg_mc_key_plan, sift_pg_mc_skip_open, sift_pg_mc_skip_probe,
    sift_pg_mc_spans_release, sift_pg_mc_zone_verdict,
};
use crate::shared::CF2TimeWin;
use core::ffi::c_void;
use core::ptr;
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_ZONE_NONE};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::zero::FromZeros;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColVal {
    pub v: u64,
    pub len: u32,
    pub _pad12: [u8; 12],
    pub isnull: bool,
    pub _pad25: [u8; 23],
}
sift_pg_base::from_zeros!(CColVal);
const _: () = assert!(core::mem::size_of::<CColVal>() == 48);
const _: () = assert!(core::mem::size_of::<CColVal>() == 48);
use crate::f2::scope::store::ent_cb_rt::{sift_scube_add_row, sift_scube_init};
pub(crate) unsafe fn member_mask_probe_rust(
    p_ptr: &CScopeParts,
    part: *mut sift_pg_col::host::types::CSiftPart,
    leaf: i32,
    local: u32,
    ng: u32,
    members: *const i64,
    n: u32,
    keep: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let p = p_ptr;
        let (sc, store) = unsafe { (&*p.sc.cast::<CScopeCfgFull>(), &*p.store.cast::<CF2Store>()) };
        let def = unsafe { (*store.schema).cols.add(sc.member_leaf as usize) }.cast();
        let mem = sc.mem;
        let cx = sift_host_current_mcxt().cast::<u8>();
        let mut batch = ptr::null_mut();
        crate::try_status!(unsafe {
            sift_pg_mcxt_create(
                cx.cast(),
                c"sift scope filter batch".as_ptr(),
                false,
                &mut batch,
                err,
            )
        });
        let rs = crate::status_of(err, sift_rs_f2b_mem_hold(mem.cast()));
        if rs != SiftStatus::Ok {
            let mut eb2 = SiftErrBuf::default();
            let _ = unsafe { sift_host_pg_mcxt_delete(batch, &mut eb2) };
            return rs;
        }
        let mut status = SiftStatus::Ok;
        let mut at = 0usize;
        let total = n as usize;
        while at < total && status == SiftStatus::Ok {
            let chunk = (total - at).min(SIFT_SCOPE_MEMBERS_BATCH);
            let _ = unsafe { sift_pg_mcxt_switch(batch) };
            let mut values = [CColVal {
                v: 0,
                len: 0,
                ..FromZeros::new_zeroed()
            }; SIFT_SCOPE_MEMBERS_BATCH];
            for i in 0..chunk {
                let mut ptr_s = ptr::null();
                let mut slen = 0u32;
                status = unsafe {
                    crate::status_of(
                        err,
                        sift_rs_f2b_mem_bytes(
                            mem.cast(),
                            *members.add(at + i),
                            &mut slen,
                            &mut ptr_s,
                        ),
                    )
                };
                if status != SiftStatus::Ok {
                    break;
                }
                values[i].v = ptr_s as usize as u64;
                values[i].len = slen;
            }
            if status == SiftStatus::Ok {
                let (mut sk, mut q, mut skip_all) = (ptr::null_mut(), ptr::null_mut(), false);
                status = unsafe {
                    crate::status_of(
                        err,
                        sift_pg_mc_skip_open(
                            p.rel,
                            part,
                            def,
                            true,
                            leaf,
                            values.as_ptr(),
                            chunk as u32,
                            batch,
                            &mut sk,
                            &mut q,
                            &mut skip_all,
                        ),
                    )
                };
                if status == SiftStatus::Ok && !skip_all {
                    for g in 0..ng {
                        if unsafe { *keep.add(g as usize) } {
                            continue;
                        }
                        if q.is_null() {
                            unsafe { *keep.add(g as usize) = true };
                        } else {
                            let mut pruned = false;
                            status = unsafe {
                                crate::status_of(
                                    err,
                                    sift_pg_mc_skip_probe(
                                        p.rel,
                                        part,
                                        sk,
                                        q,
                                        local + g,
                                        &mut pruned,
                                    ),
                                )
                            };
                            if status != SiftStatus::Ok {
                                break;
                            }
                            if !pruned {
                                unsafe { *keep.add(g as usize) = true };
                            }
                        }
                    }
                }
            }
            let _ = unsafe { sift_pg_mcxt_switch(cx.cast()) };
            let mut eb_r = SiftErrBuf::default();
            let _ = unsafe {
                crate::scope::store::delta::rt::sift_host_pg_mcxt_reset(batch, &mut eb_r)
            };
            at += chunk;
        }
        let mut eb_rel = SiftErrBuf::default();
        let _ = crate::status_of(&mut eb_rel, sift_rs_f2b_mem_release(mem.cast()));
        let mut eb_del = SiftErrBuf::default();
        let _ = unsafe { sift_host_pg_mcxt_delete(batch, &mut eb_del) };
        status
    })
}
pub(crate) unsafe fn members_cubes_scan_rust(
    p_ptr: *mut CScopeParts,
    members: *const i64,
    n: u32,
    span: CSiftScopeSpan,
    ws: *const bool,
    out: *mut SiftScopeCubeAccC,
) {
    unsafe {
        let p = &*p_ptr;
        let (sc, store) = (&*p.sc.cast::<CScopeCfgFull>(), &*p.store.cast::<CF2Store>());
        let mem = sc.mem;
        let out_cx = sift_host_current_mcxt().cast::<u8>();
        if !mem.is_null() {
            sift_f2s_mem_hold(mem.cast());
        }
        let mut vals = [CColVal {
            v: 0,
            len: 0,
            ..FromZeros::new_zeroed()
        }; SIFT_SCOPE_MEMBERS_BATCH];
        for i in 0..(n as usize).min(SIFT_SCOPE_MEMBERS_BATCH) {
            sift_scube_init(out.add(i), sc.shape);
            if !mem.is_null() {
                let mut slen = 0u32;
                let s = sift_f2s_mem_bytes(mem.cast(), *members.add(i), &mut slen);
                vals[i].v = s as usize as u64;
                vals[i].len = slen;
            } else {
                vals[i].v = (*members.add(i)) as u64;
            }
        }
        let mut tm = CF2TimeWin {
            ruse: [false; 2],
            _pad: [0; 6],
            lo: [0; 2],
            hi: [0; 2],
        };
        if !span.all && sc.time_leaf >= 0 {
            let (mut tc0, mut tc1, mut _tc) = (0i32, 0i32, 0i32);
            sift_pg_w5a_store_time_cols(p.store.cast(), &mut tc0, &mut tc1, &mut _tc);
            let tcs = [tc0, tc1];
            for i in 0..2 {
                if tcs[i] - 1 == sc.time_leaf {
                    tm.ruse[i] = true;
                    tm.lo[i] = if span.lo == i64::MIN {
                        i64::MIN
                    } else {
                        span.lo / sc.time_unit
                    };
                    tm.hi[i] = if span.hi_open {
                        i64::MAX
                    } else {
                        span.hi / sc.time_unit
                    };
                }
            }
        }
        let mut f_buf = [0u64; 39];
        let mut keys_buf = [0u64; 227];
        let mut plan_buf = [0u64; 171];
        let mut kp_ok = false;
        let mut cx = ptr::null_mut();
        pg_rs_call(p.rel, |eb| {
            crate::try_status!(sift_pg_mcxt_create(
                out_cx.cast(),
                c"sift scope member part".as_ptr(),
                false,
                &mut cx,
                eb,
            ));
            crate::status_of(
                eb,
                sift_pg_mc_key_plan(
                    p.rel,
                    p.store.cast(),
                    sc.member_leaf,
                    vals.as_ptr(),
                    n,
                    f_buf.as_mut_ptr().cast(),
                    keys_buf.as_mut_ptr().cast(),
                    plan_buf.as_mut_ptr().cast(),
                    &mut kp_ok,
                ),
            )
        });
        if kp_ok {
            let def = (*store.schema).cols.add(sc.member_leaf as usize).cast();
            for i in 0..p.n.max(0) as usize {
                let s_ptr = p.s.add(i);
                let s = &*s_ptr.cast::<CScopeSlotFull>();
                if s.part_gen == 0
                    || (!ws.is_null() && !*ws.add(i))
                    || !sift_pg_w5a_part_overlaps(&s.d, keys_buf.as_ptr().cast())
                    || !sift_f2_part_meets_time((&raw const s.d).cast(), &tm)
                {
                    continue;
                }
                let old = sift_pg_mcxt_switch(cx);
                let lf = sift_f2s_slot_phys(p_ptr, s_ptr, sc.member_leaf);
                let part = slot_part_open(p_ptr, s_ptr);
                if lf >= 0 {
                    let mut sp_buf = [0u64; 17];
                    let local_span = [[s.phys_first, s.phys_first + s.ng]];
                    let (mut items, mut ns) = (local_span.as_ptr(), 1i32);
                    let mut used_spans = false;
                    if s.map.is_null() {
                        used_spans = true;
                        pg_rs_call(p.rel, |eb| {
                            crate::status_of(
                                eb,
                                sift_pg_mc_gran_spans(
                                    p.rel,
                                    part,
                                    f_buf.as_ptr().cast(),
                                    keys_buf.as_ptr().cast(),
                                    plan_buf.as_ptr().cast(),
                                    sp_buf.as_mut_ptr().cast(),
                                    &mut items,
                                    &mut ns,
                                ),
                            )
                        });
                    }
                    if ns > 0 {
                        let (mut sk, mut q, mut skip_all) =
                            (ptr::null_mut(), ptr::null_mut(), false);
                        pg_rs_call(p.rel, |eb| {
                            crate::status_of(
                                eb,
                                sift_pg_mc_skip_open(
                                    p.rel,
                                    part,
                                    def,
                                    !mem.is_null(),
                                    lf,
                                    vals.as_ptr(),
                                    n,
                                    out_cx.cast(),
                                    &mut sk,
                                    &mut q,
                                    &mut skip_all,
                                ),
                            )
                        });
                        if !skip_all {
                            let gdir = if mem.is_null() {
                                sift_f2s_slot_gdir(p_ptr, s_ptr)
                            } else {
                                ptr::null()
                            };
                            for &seg in opt_slice(items, ns as usize) {
                                let lo = seg[0].max(s.phys_first);
                                let hi = seg[1].min(s.phys_first + s.ng);
                                for g in lo..hi {
                                    if !span.all {
                                        let tz = sift_f2s_slot_zone(p_ptr, s_ptr, sc.time_leaf, g);
                                        if (tz.flags & SIFT_ZONE_NONE) != 0
                                            || !sift_rs_f2b_span_meets_scaled(
                                                span,
                                                tz.lo_bits as i64,
                                                tz.hi_bits as i64,
                                                sc.time_unit,
                                            )
                                        {
                                            continue;
                                        }
                                    }
                                    if mem.is_null() {
                                        let mz =
                                            sift_f2s_slot_zone(p_ptr, s_ptr, sc.member_leaf, g);
                                        let nrows = (*gdir.add(g as usize)).nrows;
                                        let mut is_none = false;
                                        pg_rs_call(p.rel, |eb| {
                                            crate::status_of(
                                                eb,
                                                sift_pg_mc_zone_verdict(
                                                    def,
                                                    lf,
                                                    vals.as_ptr(),
                                                    n,
                                                    &mz,
                                                    nrows,
                                                    out_cx.cast(),
                                                    &mut is_none,
                                                ),
                                            )
                                        });
                                        if is_none {
                                            continue;
                                        }
                                    }
                                    if !q.is_null() {
                                        let mut pruned = false;
                                        pg_rs_call(p.rel, |eb| {
                                            crate::status_of(
                                                eb,
                                                sift_pg_mc_skip_probe(
                                                    p.rel,
                                                    part,
                                                    sk,
                                                    q,
                                                    g,
                                                    &mut pruned,
                                                ),
                                            )
                                        });
                                        if pruned {
                                            continue;
                                        }
                                    }
                                    let mut gn = ptr::null();
                                    let ngn = sift_f2s_granule_excl(p_ptr, s_ptr, g, &mut gn);
                                    let mut gcx: *mut sift_abi::HostMemCtx = ptr::null_mut();
                                    pg_rs_call(p.rel, |eb| match reset_parts_gcx(p_ptr, eb) {
                                        Ok(c) => {
                                            gcx = c;
                                            SiftStatus::Ok
                                        }
                                        Err(st) => st,
                                    });
                                    let g_old = sift_pg_mcxt_switch(gcx);
                                    let mut r: CScopeRowsFull = FromZeros::new_zeroed();
                                    sift_f2s_decode_cols(
                                        p_ptr,
                                        s_ptr,
                                        g,
                                        ptr::null(),
                                        0,
                                        SIFT_F2S_NEED_MEMBER,
                                        &mut r,
                                    );
                                    let mut sm = vec![0i64; (r.n as usize).max(1)];
                                    let mut rw = [0u16; SIFT_GRANULE_ROWS];
                                    let mut ow = [0u16; SIFT_GRANULE_ROWS];
                                    let nr = sift_rs_f2b_match_member_batch(
                                        opt_slice(members, n as usize),
                                        opt_slice(r.member, r.n as usize),
                                        opt_slice(r.member_null, r.n as usize),
                                        r.excluded,
                                        r.n,
                                        opt_slice(gn, ngn as usize),
                                        sm.as_mut_ptr(),
                                        rw.as_mut_ptr(),
                                        ow.as_mut_ptr(),
                                    );
                                    let mut zeros = Vec::new();
                                    if nr > 0 {
                                        sift_f2s_decode_cols(
                                            p_ptr,
                                            s_ptr,
                                            g,
                                            rw.as_ptr(),
                                            nr,
                                            SIFT_F2S_NEED_ALL & !SIFT_F2S_NEED_MEMBER,
                                            &mut r,
                                        );
                                        zeros.resize(nr as usize, 0u8);
                                        r.member = sm.as_ptr();
                                        r.member_null = zeros.as_ptr();
                                    }
                                    let _ = sift_pg_mcxt_switch(out_cx.cast());
                                    for (ri, &owner) in ow[..nr as usize].iter().enumerate() {
                                        if span.all
                                            || span_has(
                                                &span,
                                                *r.time.add(ri),
                                                *r.time_null.add(ri) != 0,
                                            )
                                        {
                                            sift_scube_add_row(
                                                out.add(usize::from(owner)),
                                                &r,
                                                ri as u32,
                                                ptr::null(),
                                                sc.bin_cut.as_ptr(),
                                            );
                                        }
                                    }
                                    let _ = sift_pg_mcxt_switch(g_old);
                                }
                            }
                        }
                    }
                    if used_spans {
                        sift_pg_mc_spans_release(sp_buf.as_mut_ptr().cast());
                    }
                }
                let _ = sift_pg_mcxt_switch(old);
                pg_rs_call(p.rel, |eb| {
                    crate::scope::store::delta::rt::sift_host_pg_mcxt_reset(cx, eb)
                });
            }
        }
        pg_rs_call(p.rel, |eb| sift_host_pg_mcxt_delete(cx, eb));
        if !mem.is_null() {
            sift_f2s_mem_release(mem.cast());
        }
    }
}
pub(crate) unsafe extern "C" fn sift_f2s_members_cubes(
    arg: *mut crate::scope::store::structs::CScopeParts,
    members: *const i64,
    n: u32,
    span: CSiftScopeSpan,
    out_ptr: *mut c_void,
    has: *mut bool,
) {
    unsafe {
        let (p_ptr, total) = (arg, n as usize);
        let out = out_ptr.cast::<SiftScopeCubeAccC>();
        let mut first = 0usize;
        while first < total {
            let chunk = (total - first).min(SIFT_SCOPE_MEMBERS_BATCH);
            let mut handled = false;
            let mut ws_buf: Vec<bool> = Vec::new();
            let mut has_ws = false;
            {
                let rel = (*p_ptr).rel;
                pg_rs_call(rel, |eb| {
                    crate::status_of(
                        eb,
                        super::maps_rt::members_cubes_try_em_or_route(
                            arg,
                            members.add(first),
                            chunk as u32,
                            span,
                            out.add(first),
                            has.add(first),
                            &mut handled,
                            &mut ws_buf,
                            &mut has_ws,
                        ),
                    )
                });
            }
            if !handled {
                let ws_ptr = if has_ws { ws_buf.as_ptr() } else { ptr::null() };
                members_cubes_scan_rust(
                    p_ptr,
                    members.add(first),
                    chunk as u32,
                    span,
                    ws_ptr,
                    out.add(first),
                );
                for i in 0..chunk {
                    let dst = out.add(first + i);
                    let got = (*dst).row_count > 0;
                    *has.add(first + i) = got;
                    if !got {
                        sift_scube_free(dst);
                    }
                }
            }
            first += SIFT_SCOPE_MEMBERS_BATCH;
        }
    }
}
pub(crate) unsafe extern "C" fn sift_f2s_member_cube(
    arg: *mut crate::scope::store::structs::CScopeParts,
    member: i64,
    span: CSiftScopeSpan,
    out: *mut c_void,
) -> bool {
    let mut has = false;
    unsafe { sift_f2s_members_cubes(arg, &member, 1, span, out, &mut has) };
    has
}
