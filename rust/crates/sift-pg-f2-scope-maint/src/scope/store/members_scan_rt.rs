use super::caches::CSiftScopeSpan;
use super::ent_rt::decode_sel;
use super::mem_replace::{sift_rs_f2b_mem_bytes, sift_rs_f2b_mem_hold, sift_rs_f2b_mem_release};
use super::pg_leaf::{sift_host_current_mcxt, sift_pg_mcxt_create};
use super::slot_abi::{SiftScopeRowsFullC, sift_pg_w5a_part_overlaps, slot_part_open};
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
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) member_mask_probe_rust(
    p_ptr: &CScopeParts,
    part: &mut sift_pg_col::host::types::CSiftPart,
    leaf: i32,
    local: u32,
    members: &[i64],
    keep: &mut [bool],
) -> Result<(), sift_host::SiftError> => {
        let p = p_ptr;
        let (sc, store) = (p.cfg(), p.f2_store());
        let def = { (*store.schema).cols.add(sc.member_leaf as usize) };
        let mem = sc.mem;
        let cx = sift_host_current_mcxt().cast::<u8>();
        let mut batch = ptr::null_mut();
        crate::call_host_ptr(|err| {
            sift_pg_mcxt_create(
                sift_pg_base::pg::context(cx.cast()),
                c"sift scope filter batch".as_ptr(),
                false,
                &mut batch,
                err,
            )
        })?;
        let rs = { sift_rs_f2b_mem_hold(&mut *mem.cast()) };
        if rs.is_err() {
            {
                sift_pg_base::pg::mcxt::pg_mcxt_delete((batch).cast())
            };
            return rs;
        }
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        for batch_members in members.chunks(SIFT_SCOPE_MEMBERS_BATCH) {
            if status.is_err() {
                break;
            }
            let chunk = batch_members.len();
            let _batch_mcxt = { sift_pg_base::pg::PgMcxtGuard::switch(batch) };
            let mut values = [CColVal { v: 0, len: 0, ..FromZeros::new_zeroed() }; SIFT_SCOPE_MEMBERS_BATCH];
            for i in 0..chunk {
                let mut ptr_s = ptr::null();
                let mut slen = 0u32;
                status = sift_rs_f2b_mem_bytes(&mut *mem.cast(), batch_members[i], &mut slen, &mut ptr_s);
                if status.is_err() {
                    break;
                }
                values[i].v = ptr_s as usize as u64;
                values[i].len = slen;
            }
            if status.is_ok() {
                let (mut sk, mut q, mut skip_all) = (ptr::null_mut(), ptr::null_mut(), false);
                status = {
                    sift_pg_mc_skip_open(
                        p.relation(),
                        &mut *part,
                        &*def,
                        true,
                        leaf,
                        &values[..chunk],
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
                            status = {
                                sift_pg_mc_skip_probe(
                                    p.relation(),
                                    &mut *part,
                                    &mut *sk,
                                    &mut *q,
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
            {
                sift_pg_base::pg::mcxt::pg_mcxt_reset((batch).cast())
            };
        }
        let rel_r = sift_rs_f2b_mem_release(&mut *mem.cast());
        {
            sift_pg_base::pg::mcxt::pg_mcxt_delete((batch).cast())
        };
        status.and(rel_r)
    };
}
fn members_cubes_scan_inner(
    p: &CScopeParts,
    members_s: &[i64],
    span: CSiftScopeSpan,
    ws: Option<&[bool]>,
    out: &mut [SiftScopeCubeAccC],
) -> Result<(), sift_host::SiftError> {
    let ws = ws.map_or(ptr::null(), <[bool]>::as_ptr);
    unsafe {
        let (sc, store) = (p.cfg(), p.f2_store());
        let mem = sc.mem;
        let out_cx = sift_host_current_mcxt().cast::<u8>();
        if !mem.is_null() {
            sift_rs_f2b_mem_hold(&mut *mem.cast())?;
        }
        let mut vals = [CColVal { v: 0, len: 0, ..FromZeros::new_zeroed() }; SIFT_SCOPE_MEMBERS_BATCH];
        let n = members_s.len() as u32;
        for i in 0..members_s.len() {
            sift_scube_init(&mut out[i], sc.shape);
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
            let tcs = p.store().spec.time_cols;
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
            p.relation(),
            &*p.store_ptr().cast(),
            sc.member_leaf,
            &vals[..n as usize],
            &mut f_buf,
            &mut *keys_buf.as_mut_ptr().cast(),
            &mut plan_buf,
            &mut kp_ok,
        )?;
        if kp_ok {
            let def = (*store.schema).cols.add(sc.member_leaf as usize);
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
                    if s.map.get().is_none() {
                        used_spans = true;
                        ns = sift_pg_mc_gran_spans(
                            p.relation(),
                            &mut *part,
                            &f_buf,
                            &keys_buf,
                            &plan_buf,
                            &mut sp_buf,
                            &mut items,
                        )?;
                    }
                    if ns > 0 {
                        let (mut sk, mut q, mut skip_all) = (ptr::null_mut(), ptr::null_mut(), false);
                        sift_pg_mc_skip_open(
                            p.relation(),
                            &mut *part,
                            &*def,
                            !mem.is_null(),
                            lf,
                            &vals[..n as usize],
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
                                            &*def,
                                            lf,
                                            &vals[..n as usize],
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
                                            p.relation(),
                                            &mut *part,
                                            &mut *sk,
                                            &mut *q,
                                            g,
                                            &mut pruned,
                                        )?;
                                        if pruned {
                                            continue;
                                        }
                                    }
                                    let gn = sift_f2s_granule_excl(p, s, g);
                                    let gcx = p.granule_cx()?;
                                    let _g_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
                                    let mut r: SiftScopeRowsFullC = FromZeros::new_zeroed();
                                    decode_sel(p, s, g, None, SIFT_F2S_NEED_MEMBER, 0, &mut r);
                                    let rows = r.n as usize;
                                    let (sm, rw, ow) = match_granule_member_batch(
                                        members_s,
                                        opt_slice(r.member, rows),
                                        opt_slice(r.member_null, rows),
                                        opt_some_slice(sift_pg_base::guard::some_slice(r.excluded, rows)),
                                        gn,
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
                                                &mut out[usize::from(owner)],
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
                        sift_pg_mc_spans_release(&mut sp_buf);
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
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_members_cubes(
    p: &CScopeParts,
    members: &[i64],
    span: CSiftScopeSpan,
    out: &mut [SiftScopeCubeAccC],
    has: &mut [bool],
) => {
        crate::pg_result(p.relation().as_ptr(), || {
            for ((batch, cubes), flags) in members
                .chunks(SIFT_SCOPE_MEMBERS_BATCH)
                .zip(out.chunks_mut(SIFT_SCOPE_MEMBERS_BATCH))
                .zip(has.chunks_mut(SIFT_SCOPE_MEMBERS_BATCH))
            {
                let mut handled = false;
                let mut ws = Vec::new();
                let has_ws =
                    super::maps_rt::members_cubes_try_em_or_route(p, batch, span, cubes, flags, &mut handled, &mut ws)?;
                if !handled {
                    let ws_ptr = if has_ws { ws.as_ptr() } else { ptr::null() };
                    let ws_s = (!ws_ptr.is_null()).then(|| opt_slice(ws_ptr, p.n.get().max(0) as usize));
                    members_cubes_scan_inner(p, batch, span, ws_s, cubes)?;
                    for (dst, flag) in cubes.iter_mut().zip(flags) {
                        *flag = dst.row_count > 0;
                        if !*flag {
                            sift_scube_free(dst);
                        }
                    }
                }
            }
            Ok(())
        })
    };
}
