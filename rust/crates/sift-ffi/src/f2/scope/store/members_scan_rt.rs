//! Pure-Rust member-mask skip probing and member-batch cube scanning
//! (replaces `sift_pg_member_mask_probe` and `sift_pg_members_cubes_scan`
//! previously in `src/host_pg/f2_scope_pg_cfg_leaf.c`).

pub(crate) use super::pg_host::{
    sift_pg_mc_gran_spans, sift_pg_mc_key_plan, sift_pg_mc_skip_open, sift_pg_mc_skip_probe,
    sift_pg_mc_spans_release, sift_pg_mc_zone_verdict,
};
use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_ZONE_NONE};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::cube::abi::{SiftScopeCubeAccC, SiftScopeShapeC};
use crate::f2::cube::cube::sift_scube_free;
use crate::f2d_storage_ffi::prune_ffi::{CF2TimeWin, sift_f2_part_meets_time};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::caches::CSiftScopeSpan;
use super::cfg_structs::{CF2Store, CScopeCfgFull};
use super::ent_rt::sift_f2s_decode_cols;
use super::hooks_exec2::sift_rs_f2b_match_member_batch;
use super::mem_replace::{sift_rs_f2b_mem_bytes, sift_rs_f2b_mem_hold, sift_rs_f2b_mem_release};
use super::ops_api::{sift_f2s_mem_bytes, sift_f2s_mem_hold, sift_f2s_mem_release};
use super::over_core::span_has;
use super::over_exec::sift_rs_f2b_span_meets_scaled;
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::slot_meta_rt::{
    sift_f2s_granule_excl, sift_f2s_slot_gdir, sift_f2s_slot_phys, sift_f2s_slot_zone,
};
use super::structs::CScopeParts;
use super::w5a_structs::{
    CScopeRowsFull, CScopeSlotFull, reset_parts_gcx, sift_pg_w5a_part_overlaps,
    sift_pg_w5a_store_time_cols, slot_part_open,
};

use crate::f2::scope::common::SIFT_F2S_NEED_ALL;
use crate::f2::scope::common::SIFT_F2S_NEED_MEMBER;
use crate::f2::scope::common::SIFT_SCOPE_MEMBERS_BATCH;

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CColVal {
    pub v: u64,
    pub len: u32,
    pub _rest: [u32; 9],
}

const _: () = assert!(core::mem::size_of::<CColVal>() == 48);

#[allow(dead_code)]
#[inline]
unsafe fn sift_scube_init(a: *mut SiftScopeCubeAccC, shape: SiftScopeShapeC) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_scube_init(a, shape) }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_scube_add_row(
    a: *mut SiftScopeCubeAccC,
    r: *const CScopeRowsFull,
    i: u32,
    map: *const c_void,
    cuts: *const [f64; 2],
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_scube_add_row(a, r.cast(), i, map.cast(), cuts) }
}

/// Pure-Rust `SIFT_HOST_TRY`-safe replacement for `sift_pg_member_mask_probe`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn member_mask_probe_rust(
    p_ptr: *mut c_void,
    part: *mut c_void,
    leaf: i32,
    local: u32,
    ng: u32,
    members: *const i64,
    n: u32,
    keep: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let store = unsafe { &*p.store.cast::<CF2Store>() };
    let def = unsafe { (*store.schema).cols.add(sc.member_leaf as usize) }.cast::<c_void>();
    let mem = sc.mem;
    let cx = unsafe { sift_host_current_mcxt() }.cast::<c_void>();
    let mut batch: *mut c_void = ptr::null_mut();
    let rs = unsafe {
        sift_pg_mcxt_create(
            cx,
            c"sift scope filter batch".as_ptr(),
            false,
            &mut batch,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let rs = unsafe { sift_rs_f2b_mem_hold(mem.cast(), err) };
    if rs != SiftStatus::Ok {
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { sift_host_pg_mcxt_delete(batch.cast(), &mut eb2) };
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
            _rest: [0; 9],
        }; SIFT_SCOPE_MEMBERS_BATCH];
        for i in 0..chunk {
            let mut ptr_s: *const c_char = ptr::null();
            let mut slen = 0u32;
            status = unsafe {
                sift_rs_f2b_mem_bytes(mem.cast(), *members.add(at + i), &mut slen, &mut ptr_s, err)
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
                    err,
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
                            sift_pg_mc_skip_probe(p.rel, part, sk, q, local + g, &mut pruned, err)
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
        let _ = unsafe { sift_pg_mcxt_switch(cx) };
        let mut eb_r = SiftErrBuf::zeroed();
        let _ = unsafe { super::delta_rt::sift_host_pg_mcxt_reset(batch.cast(), &mut eb_r) };
        at += chunk;
    }
    let mut eb_rel = SiftErrBuf::zeroed();
    let _ = unsafe { sift_rs_f2b_mem_release(mem.cast(), &mut eb_rel) };
    let mut eb_del = SiftErrBuf::zeroed();
    let _ = unsafe { sift_host_pg_mcxt_delete(batch.cast(), &mut eb_del) };
    status
}

/// Pure-Rust replacement for `sift_pg_members_cubes_scan` (runs at top level under `pg_rs_call`).
pub(crate) unsafe fn members_cubes_scan_rust(
    p_ptr: *mut CScopeParts,
    members: *const i64,
    n: u32,
    span: CSiftScopeSpan,
    ws: *const bool,
    out: *mut SiftScopeCubeAccC,
) {
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let store = unsafe { &*p.store.cast::<CF2Store>() };
    let mem = sc.mem;
    let out_cx = unsafe { sift_host_current_mcxt() }.cast::<c_void>();
    if !mem.is_null() {
        unsafe { sift_f2s_mem_hold(mem.cast()) };
    }
    let mut vals = [CColVal {
        v: 0,
        len: 0,
        _rest: [0; 9],
    }; SIFT_SCOPE_MEMBERS_BATCH];
    for i in 0..(n as usize).min(SIFT_SCOPE_MEMBERS_BATCH) {
        unsafe { sift_scube_init(out.add(i), sc.shape) };
        if !mem.is_null() {
            let mut slen = 0u32;
            let s = unsafe { sift_f2s_mem_bytes(mem.cast(), *members.add(i), &mut slen) };
            vals[i].v = s as usize as u64;
            vals[i].len = slen;
        } else {
            vals[i].v = unsafe { *members.add(i) } as u64;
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
        unsafe { sift_pg_w5a_store_time_cols(p.store.cast(), &mut tc0, &mut tc1, &mut _tc) };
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
    let mut cx: *mut c_void = ptr::null_mut();
    unsafe {
        pg_rs_call(p.rel, |eb| {
            let rs = sift_pg_mcxt_create(
                out_cx,
                c"sift scope member part".as_ptr(),
                false,
                &mut cx,
                eb,
            );
            if rs != SiftStatus::Ok {
                return rs;
            }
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
                eb,
            )
        });
    }
    if kp_ok {
        let def = unsafe { (*store.schema).cols.add(sc.member_leaf as usize) }.cast::<c_void>();
        for i in 0..p.n.max(0) as usize {
            let s_ptr = unsafe { p.s.add(i) };
            let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
            if s.part_gen == 0
                || (!ws.is_null() && !unsafe { *ws.add(i) })
                || !unsafe { sift_pg_w5a_part_overlaps(&s.d, keys_buf.as_ptr().cast()) }
                || !unsafe { sift_f2_part_meets_time((&raw const s.d).cast(), &tm) }
            {
                continue;
            }
            let old = unsafe { sift_pg_mcxt_switch(cx) };
            let lf = unsafe { sift_f2s_slot_phys(p_ptr, s_ptr, sc.member_leaf) };
            let part = unsafe { slot_part_open(p_ptr, s_ptr) };
            if lf >= 0 {
                let mut sp_buf = [0u64; 17];
                let local_span = [[s.phys_first, s.phys_first + s.ng]];
                let (mut items, mut ns) = (local_span.as_ptr(), 1i32);
                let mut used_spans = false;
                if s.map.is_null() {
                    used_spans = true;
                    unsafe {
                        pg_rs_call(p.rel, |eb| {
                            sift_pg_mc_gran_spans(
                                p.rel,
                                part,
                                f_buf.as_ptr().cast(),
                                keys_buf.as_ptr().cast(),
                                plan_buf.as_ptr().cast(),
                                sp_buf.as_mut_ptr().cast(),
                                &mut items,
                                &mut ns,
                                eb,
                            )
                        });
                    }
                }
                if ns > 0 {
                    let (mut sk, mut q, mut skip_all) = (ptr::null_mut(), ptr::null_mut(), false);
                    unsafe {
                        pg_rs_call(p.rel, |eb| {
                            sift_pg_mc_skip_open(
                                p.rel,
                                part,
                                def,
                                !mem.is_null(),
                                lf,
                                vals.as_ptr(),
                                n,
                                out_cx,
                                &mut sk,
                                &mut q,
                                &mut skip_all,
                                eb,
                            )
                        });
                    }
                    if !skip_all {
                        let gdir = if mem.is_null() {
                            unsafe { sift_f2s_slot_gdir(p_ptr, s_ptr) }
                        } else {
                            ptr::null()
                        };
                        for j in 0..ns as usize {
                            let seg = unsafe { *items.add(j) };
                            let lo = seg[0].max(s.phys_first);
                            let hi = seg[1].min(s.phys_first + s.ng);
                            for g in lo..hi {
                                if !span.all {
                                    let tz = unsafe {
                                        sift_f2s_slot_zone(p_ptr, s_ptr, sc.time_leaf, g)
                                    };
                                    if (tz.flags & SIFT_ZONE_NONE) != 0
                                        || !sift_rs_f2b_span_meets_scaled(
                                            span,
                                            tz.min,
                                            tz.max,
                                            sc.time_unit,
                                        )
                                    {
                                        continue;
                                    }
                                }
                                if mem.is_null() {
                                    let mz = unsafe {
                                        sift_f2s_slot_zone(p_ptr, s_ptr, sc.member_leaf, g)
                                    };
                                    let nrows = unsafe { (*gdir.add(g as usize)).nrows };
                                    let mut is_none = false;
                                    unsafe {
                                        pg_rs_call(p.rel, |eb| {
                                            sift_pg_mc_zone_verdict(
                                                def,
                                                lf,
                                                vals.as_ptr(),
                                                n,
                                                &mz,
                                                nrows,
                                                out_cx,
                                                &mut is_none,
                                                eb,
                                            )
                                        });
                                    }
                                    if is_none {
                                        continue;
                                    }
                                }
                                if !q.is_null() {
                                    let mut pruned = false;
                                    unsafe {
                                        pg_rs_call(p.rel, |eb| {
                                            sift_pg_mc_skip_probe(
                                                p.rel,
                                                part,
                                                sk,
                                                q,
                                                g,
                                                &mut pruned,
                                                eb,
                                            )
                                        })
                                    };
                                    if pruned {
                                        continue;
                                    }
                                }
                                let mut gn: *const u16 = ptr::null();
                                let ngn =
                                    unsafe { sift_f2s_granule_excl(p_ptr, s_ptr, g, &mut gn) };
                                let mut gcx: *mut c_void = ptr::null_mut();
                                unsafe {
                                    pg_rs_call(p.rel, |eb| match reset_parts_gcx(p_ptr, eb) {
                                        Ok(c) => {
                                            gcx = c;
                                            SiftStatus::Ok
                                        }
                                        Err(st) => st,
                                    });
                                }
                                let g_old = unsafe { sift_pg_mcxt_switch(gcx) };
                                let mut r: CScopeRowsFull = unsafe { core::mem::zeroed() };
                                unsafe {
                                    sift_f2s_decode_cols(
                                        p_ptr,
                                        s_ptr,
                                        g,
                                        ptr::null(),
                                        0,
                                        SIFT_F2S_NEED_MEMBER,
                                        &mut r,
                                    )
                                };
                                let mut sm = vec![0i64; (r.n as usize).max(1)];
                                let mut rw = [0u16; SIFT_GRANULE_ROWS];
                                let mut ow = [0u16; SIFT_GRANULE_ROWS];
                                let nr = unsafe {
                                    sift_rs_f2b_match_member_batch(
                                        members,
                                        n,
                                        r.member,
                                        r.member_null,
                                        r.excluded,
                                        r.n,
                                        gn,
                                        ngn,
                                        sm.as_mut_ptr(),
                                        rw.as_mut_ptr(),
                                        ow.as_mut_ptr(),
                                    )
                                };
                                let mut zeros = Vec::new();
                                if nr > 0 {
                                    unsafe {
                                        sift_f2s_decode_cols(
                                            p_ptr,
                                            s_ptr,
                                            g,
                                            rw.as_ptr(),
                                            nr,
                                            SIFT_F2S_NEED_ALL & !SIFT_F2S_NEED_MEMBER,
                                            &mut r,
                                        );
                                    }
                                    zeros.resize(nr as usize, 0u8);
                                    r.member = sm.as_ptr();
                                    r.member_null = zeros.as_ptr();
                                }
                                let _ = unsafe { sift_pg_mcxt_switch(out_cx) };
                                for ri in 0..nr as usize {
                                    let t = unsafe { *r.time.add(ri) };
                                    let tn = unsafe { *r.time_null.add(ri) };
                                    if span.all || span_has(&span, t, tn != 0) {
                                        unsafe {
                                            sift_scube_add_row(
                                                out.add(usize::from(ow[ri])),
                                                &r,
                                                ri as u32,
                                                ptr::null(),
                                                sc.bin_cut.as_ptr(),
                                            );
                                        }
                                    }
                                }
                                let _ = unsafe { sift_pg_mcxt_switch(g_old) };
                            }
                        }
                    }
                }
                if used_spans {
                    unsafe { sift_pg_mc_spans_release(sp_buf.as_mut_ptr().cast()) };
                }
            }
            let _ = unsafe { sift_pg_mcxt_switch(old) };
            unsafe {
                pg_rs_call(p.rel, |eb| {
                    super::delta_rt::sift_host_pg_mcxt_reset(cx.cast(), eb)
                })
            };
        }
    }
    unsafe { pg_rs_call(p.rel, |eb| sift_host_pg_mcxt_delete(cx.cast(), eb)) };
    if !mem.is_null() {
        unsafe { sift_f2s_mem_release(mem.cast()) };
    }
}

/// Direct C-ABI entrypoint `sift_f2s_members_cubes` (`src/col/f2/scope/ent_batch.c`).
pub(crate) unsafe extern "C" fn sift_f2s_members_cubes(
    arg: *mut c_void,
    members: *const i64,
    n: u32,
    span: CSiftScopeSpan,
    out_ptr: *mut c_void,
    has: *mut bool,
) {
    let p_ptr = arg.cast::<CScopeParts>();
    let total = n as usize;
    let out = out_ptr.cast::<SiftScopeCubeAccC>();
    let mut first = 0usize;
    while first < total {
        let chunk = (total - first).min(SIFT_SCOPE_MEMBERS_BATCH);
        let mut handled = false;
        let mut ws_buf: Vec<bool> = Vec::new();
        let mut has_ws = false;
        unsafe {
            let rel = (*p_ptr).rel;
            pg_rs_call(rel, |eb| {
                super::maps_rt::members_cubes_try_em_or_route(
                    arg,
                    members.add(first),
                    chunk as u32,
                    span,
                    out.add(first).cast(),
                    has.add(first),
                    &mut handled,
                    &mut ws_buf,
                    &mut has_ws,
                    eb,
                )
            });
        }
        if !handled {
            let ws_ptr = if has_ws { ws_buf.as_ptr() } else { ptr::null() };
            unsafe {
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
        }
        first += SIFT_SCOPE_MEMBERS_BATCH;
    }
}

/// Direct C-ABI entrypoint `sift_f2s_member_cube` (`src/col/f2/scope/ent_batch.c`).
pub(crate) unsafe extern "C" fn sift_f2s_member_cube(
    arg: *mut c_void,
    member: i64,
    span: CSiftScopeSpan,
    out: *mut c_void,
) -> bool {
    let mut has = false;
    unsafe { sift_f2s_members_cubes(arg, &member, 1, span, out, &mut has) };
    has
}
