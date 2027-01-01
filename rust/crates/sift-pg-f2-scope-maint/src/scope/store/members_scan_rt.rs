use super::caches::CSiftScopeSpan;
use super::ent_rt::decode_sel;
use super::mem_replace::{sift_rs_f2b_mem_bytes, sift_rs_f2b_mem_hold, sift_rs_f2b_mem_release};
use super::pg_leaf::{sift_host_current_mcxt, sift_pg_mcxt_create};
use super::slot_abi::{SiftScopeRowsFullC, sift_pg_w5a_part_overlaps, sift_pg_w5a_store_time_cols, slot_part_open};
use super::slot_meta_rt::{sift_f2s_granule_excl, sift_f2s_slot_gdir, sift_f2s_slot_phys, sift_f2s_slot_zone};
use super::structs::CScopeParts;
use crate::f2::cube::abi::SiftScopeCubeAccC;
use crate::f2::cube::cube::sift_scube_free;
use crate::f2::scope::common::{SIFT_F2S_NEED_ALL, SIFT_F2S_NEED_MEMBER, SIFT_SCOPE_MEMBERS_BATCH};
use crate::host::sift_f2_part_meets_time;
use crate::scope::store::list::lineage::opt_some_slice;
use crate::scope::store::over::core::span_has;
use crate::scope::store::over::exec::sift_rs_f2b_span_meets_scaled;
pub(crate) use crate::scope::store::pg::{
    sift_pg_mc_gran_spans, sift_pg_mc_key_plan, sift_pg_mc_skip_open, sift_pg_mc_skip_probe, sift_pg_mc_spans_release,
    sift_pg_mc_zone_verdict,
};
use crate::shared::CF2TimeWin;
use core::ptr;
use sift_abi::format::SIFT_ZONE_NONE;
use sift_f2_scope_store::hooks_exec2::match_granule_member_batch;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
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
use crate::cube::api_io::{sift_scube_add_row, sift_scube_init};
pub(crate) unsafe fn member_mask_probe_rust(
    p_ptr: &CScopeParts,
    part: &mut sift_pg_col::host::types::CSiftPart,
    leaf: i32,
    local: u32,
    members: &[i64],
    keep: &mut [bool],
) -> Result<(), sift_host::SiftError> {
    let p = p_ptr;
    let (sc, store) = (p.cfg(), p.f2_store());
    let def = unsafe { (*store.schema).cols.add(sc.member_leaf as usize) }.cast();
    let mem = sc.mem;
    let cx = sift_host_current_mcxt().cast::<u8>();
    let mut batch = ptr::null_mut();
    crate::call_host_ptr(|err| unsafe {
        sift_pg_mcxt_create(
            sift_pg_base::pg::context(cx.cast()),
            c"sift scope filter batch".as_ptr(),
            false,
            &mut batch,
            err,
        )
    })?;
    let rs = unsafe { sift_rs_f2b_mem_hold(&mut *mem.cast()) };
    if rs.is_err() {
        unsafe { sift_pg_base::pg::mcxt::pg_mcxt_delete((batch).cast()) };
        return rs;
    }
    let mut status: Result<(), sift_host::SiftError> = Ok(());
    for batch_members in members.chunks(SIFT_SCOPE_MEMBERS_BATCH) {
        if status.is_err() {
            break;
        }
        let chunk = batch_members.len();
        let _batch_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(batch) };
        let mut values = [CColVal { v: 0, len: 0, ..FromZeros::new_zeroed() }; SIFT_SCOPE_MEMBERS_BATCH];
        for i in 0..chunk {
            let mut ptr_s = ptr::null();
            let mut slen = 0u32;
            status = unsafe { sift_rs_f2b_mem_bytes(&mut *mem.cast(), batch_members[i], &mut slen, &mut ptr_s) };
            if status.is_err() {
                break;
            }
            values[i].v = ptr_s as usize as u64;
            values[i].len = slen;
        }
        if status.is_ok() {
            let (mut sk, mut q, mut skip_all) = (ptr::null_mut(), ptr::null_mut(), false);
            status = unsafe {
                sift_pg_mc_skip_open(
                    p.rel.cast::<sift_abi::HostRel>().as_ref(),
                    part,
                    def,
                    true,
                    leaf,
                    values.as_ptr(),
                    chunk as u32,
                    sift_pg_base::pg::context(batch),
                    &mut sk,
                    &mut q,
                    &mut skip_all,
                )
            };
            if status.is_ok() && !skip_all {
                for (g, kept) in keep.iter_mut().enumerate() {
                    if *kept {
                        continue;
                    }
                    if q.is_null() {
                        *kept = true;
                    } else {
                        let mut pruned = false;
                        status = unsafe {
                            sift_pg_mc_skip_probe(
                                p.rel.cast::<sift_abi::HostRel>().as_ref(),
                                part,
                                sk,
                                q,
                                local + g as u32,
                                &mut pruned,
                            )
                        };
                        if status.is_err() {
                            break;
                        }
                        if !pruned {
                            *kept = true;
                        }
                    }
                }
            }
        }
        drop(_batch_mcxt);
        unsafe { sift_pg_base::pg::mcxt::pg_mcxt_reset((batch).cast()) };
    }
    let _ = unsafe { sift_rs_f2b_mem_release(&mut *mem.cast()) };
    unsafe { sift_pg_base::pg::mcxt::pg_mcxt_delete((batch).cast()) };
    status
}
unsafe fn members_cubes_scan_inner(
    p: &CScopeParts,
    members: *const i64,
    n: u32,
    span: CSiftScopeSpan,
    ws: *const bool,
    out: *mut SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (sc, store) = (p.cfg(), p.f2_store());
        let mem = sc.mem;
        let out_cx = sift_host_current_mcxt().cast::<u8>();
        if !mem.is_null() {
            sift_rs_f2b_mem_hold(&mut *mem.cast())?;
        }
        let mut vals = [CColVal { v: 0, len: 0, ..FromZeros::new_zeroed() }; SIFT_SCOPE_MEMBERS_BATCH];
        let members_s = sift_pg_base::guard::opt_slice(members, (n as usize).min(SIFT_SCOPE_MEMBERS_BATCH));
        for i in 0..(n as usize).min(SIFT_SCOPE_MEMBERS_BATCH) {
            sift_scube_init(out.add(i), sc.shape);
            if !mem.is_null() {
                let (mut slen, mut s) = (0u32, ptr::null());
                sift_rs_f2b_mem_bytes(&mut *mem.cast(), members_s[i], &mut slen, &mut s)?;
                vals[i].v = s as usize as u64;
                vals[i].len = slen;
            } else {
                vals[i].v = (members_s[i]) as u64;
            }
        }
        let mut tm = CF2TimeWin { ruse: [false; 2], _pad: [0; 6], lo: [0; 2], hi: [0; 2] };
        if !span.all && sc.time_leaf >= 0 {
            let (mut tc0, mut tc1, mut _tc) = (0i32, 0i32, 0i32);
            sift_pg_w5a_store_time_cols(p.store_ptr().cast(), &mut tc0, &mut tc1, &mut _tc);
            let tcs = [tc0, tc1];
            for i in 0..2 {
                if tcs[i] - 1 == sc.time_leaf {
                    tm.ruse[i] = true;
                    tm.lo[i] = if span.lo == i64::MIN { i64::MIN } else { span.lo / sc.time_unit };
                    tm.hi[i] = if span.hi_open { i64::MAX } else { span.hi / sc.time_unit };
                }
            }
        }
        let mut f_buf = [0u64; 39];
        let mut keys_buf = [0u64; 227];
        let mut plan_buf = [0u64; 171];
        let mut kp_ok = false;
        let mut cx = ptr::null_mut();
        sift_pg_base::guard::call_host(|eb| {
            sift_pg_mcxt_create(
                sift_pg_base::pg::context(out_cx.cast()),
                c"sift scope member part".as_ptr(),
                false,
                &mut cx,
                eb,
            )
        })?;
        sift_pg_mc_key_plan(
            sift_pg_base::pg::held(p.rel),
            p.store_ptr().cast(),
            sc.member_leaf,
            vals.as_ptr(),
            n,
            f_buf.as_mut_ptr().cast(),
            keys_buf.as_mut_ptr().cast(),
            plan_buf.as_mut_ptr().cast(),
            &mut kp_ok,
        )?;
        if kp_ok {
            let def = (*store.schema).cols.add(sc.member_leaf as usize).cast();
            for i in 0..p.n.get().max(0) as usize {
                let s = &p.slots()[i];
                if s.part_gen == 0
                    || (!ws.is_null() && !*ws.add(i))
                    || !sift_pg_w5a_part_overlaps(&s.d, keys_buf.as_ptr().cast())
                    || !sift_f2_part_meets_time((&raw const s.d).cast(), &tm)
                {
                    continue;
                }
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                let lf = sift_f2s_slot_phys(p, s, sc.member_leaf);
                let part = slot_part_open(p, s);
                if lf >= 0 {
                    let mut sp_buf = [0u64; 17];
                    let local_span = [[s.phys_first, s.phys_first + s.ng]];
                    let (mut items, mut ns) = (local_span.as_ptr(), 1i32);
                    let mut used_spans = false;
                    if s.map.get().is_null() {
                        used_spans = true;
                        ns = sift_pg_mc_gran_spans(
                            &*p.rel,
                            part,
                            f_buf.as_ptr().cast(),
                            keys_buf.as_ptr().cast(),
                            plan_buf.as_ptr().cast(),
                            sp_buf.as_mut_ptr().cast(),
                            &mut items,
                        )?;
                    }
                    if ns > 0 {
                        let (mut sk, mut q, mut skip_all) = (ptr::null_mut(), ptr::null_mut(), false);
                        sift_pg_mc_skip_open(
                            p.rel.cast::<sift_abi::HostRel>().as_ref(),
                            part,
                            def,
                            !mem.is_null(),
                            lf,
                            vals.as_ptr(),
                            n,
                            sift_pg_base::pg::context(out_cx.cast()),
                            &mut sk,
                            &mut q,
                            &mut skip_all,
                        )?;
                        if !skip_all {
                            let gdir = if mem.is_null() { sift_f2s_slot_gdir(p, s) } else { ptr::null() };
                            for &seg in opt_slice(items, ns.max(0) as usize) {
                                let lo = seg[0].max(s.phys_first);
                                let hi = seg[1].min(s.phys_first + s.ng);
                                for g in lo..hi {
                                    if !span.all {
                                        let tz = sift_f2s_slot_zone(p, s, sc.time_leaf, g);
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
                                        let mz = sift_f2s_slot_zone(p, s, sc.member_leaf, g);
                                        let nrows = (*gdir.add(g as usize)).nrows;
                                        let is_none = sift_pg_mc_zone_verdict(
                                            def,
                                            lf,
                                            vals.as_ptr(),
                                            n,
                                            &mz,
                                            nrows,
                                            sift_pg_base::pg::context(out_cx.cast()),
                                        )?;
                                        if is_none {
                                            continue;
                                        }
                                    }
                                    if !q.is_null() {
                                        let mut pruned = false;
                                        sift_pg_mc_skip_probe(
                                            p.rel.cast::<sift_abi::HostRel>().as_ref(),
                                            part,
                                            sk,
                                            q,
                                            g,
                                            &mut pruned,
                                        )?;
                                        if pruned {
                                            continue;
                                        }
                                    }
                                    let mut gn = ptr::null();
                                    let ngn = sift_f2s_granule_excl(p, s, g, &mut gn);
                                    let gcx = p.granule_cx()?;
                                    let _g_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
                                    let mut r: SiftScopeRowsFullC = FromZeros::new_zeroed();
                                    decode_sel(p, s, g, None, SIFT_F2S_NEED_MEMBER, 0, &mut r);
                                    let rows = r.n as usize;
                                    let (sm, rw, ow) = match_granule_member_batch(
                                        opt_slice(members, n as usize),
                                        opt_slice(r.member, rows),
                                        opt_slice(r.member_null, rows),
                                        opt_some_slice(sift_pg_base::guard::some_slice(r.excluded, rows)),
                                        opt_slice(gn, ngn as usize),
                                    );
                                    let nr = sm.len() as u32;
                                    let mut zeros = Vec::new();
                                    if nr > 0 {
                                        decode_sel(
                                            p,
                                            s,
                                            g,
                                            Some(&rw),
                                            SIFT_F2S_NEED_ALL & !SIFT_F2S_NEED_MEMBER,
                                            0,
                                            &mut r,
                                        );
                                        zeros.resize(nr as usize, 0u8);
                                        r.member = sm.as_ptr();
                                        r.member_null = zeros.as_ptr();
                                    }
                                    let _out_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(out_cx.cast());
                                    for (ri, &owner) in ow.iter().enumerate() {
                                        if span.all || span_has(&span, *r.time.add(ri), *r.time_null.add(ri) != 0) {
                                            sift_scube_add_row(
                                                &mut *(out.add(usize::from(owner))),
                                                &*ptr::from_ref(&r).cast(),
                                                ri as u32,
                                                &sc.bin_cut,
                                            );
                                        }
                                    }
                                    drop(_out_mcxt);
                                    drop(_g_mcxt);
                                }
                            }
                        }
                    }
                    if used_spans {
                        sift_pg_mc_spans_release(sp_buf.as_mut_ptr().cast());
                    }
                }
                drop(_mcxt);
                host_mcxt_reset(cx)?;
            }
        }
        host_mcxt_delete(cx)?;
        if !mem.is_null() {
            sift_rs_f2b_mem_release(&mut *mem.cast())?;
        }
        Ok(())
    }
}
unsafe fn members_cubes_inner(
    arg: &crate::scope::store::structs::CScopeParts,
    members: &[i64],
    n: u32,
    span: CSiftScopeSpan,
    out: *mut SiftScopeCubeAccC,
    has: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (p_ptr, total) = (arg, n as usize);
        for first in (0..total).step_by(SIFT_SCOPE_MEMBERS_BATCH) {
            let chunk = (total - first).min(SIFT_SCOPE_MEMBERS_BATCH);
            let mut handled = false;
            let mut ws_buf: Vec<bool> = Vec::new();
            let has_ws = super::maps_rt::members_cubes_try_em_or_route(
                arg,
                members.as_ptr().add(first),
                chunk as u32,
                span,
                &mut *out.add(first),
                has.add(first),
                &mut handled,
                &mut ws_buf,
            )?;
            if !handled {
                let ws_ptr = if has_ws { ws_buf.as_ptr() } else { ptr::null() };
                members_cubes_scan_inner(
                    p_ptr,
                    members.as_ptr().add(first),
                    chunk as u32,
                    span,
                    ws_ptr,
                    out.add(first),
                )?;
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
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2s_members_cubes(
    p: &crate::scope::store::structs::CScopeParts,
    members: &[i64],
    n: u32,
    span: CSiftScopeSpan,
    out: &mut SiftScopeCubeAccC,
    has: *mut bool,
) {
    unsafe { crate::pg_result(p.rel, || members_cubes_inner(p, members, n, span, out, has)) }
}
