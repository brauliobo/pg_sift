use super::*;
use crate::hooks::pg_fields;
use sift_pg_core::sys::crt::host_cb as native_ast;
pub fn lazy_shared_bind(lz: u64, estate: u64, budget: u64) -> Result<(), SiftError> {
    unsafe {
        if estate == 0 {
            return Ok(());
        }
        let qcx = s1_exec_q(20, estate, 0, 0, 0, 18)?[0];
        if qcx == 0 {
            return Ok(());
        }
        let m1 = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 1)?;
        let lz_spec = m1[1] as usize as *const SiftRsLazySpecPrefix;
        let m8 = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 8)?;
        let npay = (m8[0] & 0xffff_ffff) as usize;
        let pay_att_p = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 5)?[0] as usize as *const i16;
        let lz_snap = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 10)?[1];
        let (key, mut ptrs, mut found) = (estate as usize, Vec::new(), false);
        LAZY_SHARED_REGS.with(|cell| {
            if let Some((_, list)) = cell.borrow().iter().find(|(k, _)| *k == key) {
                found = true;
                ptrs.extend(list.iter().rev().copied());
            }
        });
        if !found {
            let _ = s1_exec_6(
                22,
                [
                    qcx,
                    estate,
                    lazy_shared_reg_gone as *const () as usize as u64,
                    0,
                    0,
                    0,
                ],
                4,
                3,
            )?;
        }
        let mut lz_att = [0i16; STAR_MAX_PAY];
        let mut lz_cls = [0u8; STAR_MAX_PAY];
        lz_att[..npay].copy_from_slice(opt_slice(pay_att_p, npay));
        for p in 0..npay {
            lz_cls[p] = ((s1_exec_6(22, [lz, p as u64, 0, 0, 0, 0], 4, 7)?[0] >> 16) & 0xff) as u8;
        }
        let (mut chosen, mut hit, mut pay_mask) = (0u64, false, 0u32);
        let mut pay_map = [0i8; STAR_MAX_PAY];
        for cand in ptrs {
            let c = &mut *(cand as *mut CLazyShared);
            if (c.snapshot as usize as u64) != lz_snap || !lazy_spec_eq(&c.spec, lz_spec, true)? {
                continue;
            }
            let cur = c.npay as usize;
            if let Some(m) = lazy_shared_merge_pay(
                &c.pay_attnum[..cur],
                &c.pay_cls[..cur],
                &lz_att[..npay],
                &lz_cls[..npay],
            ) {
                c.pay_attnum[cur..(cur + m.nadd)].copy_from_slice(&m.add_att[..m.nadd]);
                c.pay_cls[cur..(cur + m.nadd)].copy_from_slice(&m.add_cls[..m.nadd]);
                c.npay = m.new_npay as c_int;
                pay_map[..npay].copy_from_slice(&m.pay_map[..npay]);
                pay_mask = m.pay_mask;
                hit = true;
                chosen = cand as u64;
                break;
            }
        }
        if chosen == 0 {
            let (mask, eff) = lazy_shared_init_meta(npay, budget);
            let old = s1_exec_q(1, qcx, 0, 0, 0, 7)?[0];
            let sh_u64 = s1_exec_q(1, qcx, size_of::<CLazyShared>() as u64, 0, 0, 1)?[0];
            let sh = &mut *(sh_u64 as usize as *mut CLazyShared);
            sh.cx = qcx as usize as *mut c_void;
            sh.snapshot = lz_snap as usize as *mut sift_abi::HostSnap;
            sh.spec = *lz_spec;
            sh.spec.qual_nodes =
                native_ast::copy(sh.spec.qual_nodes as *const _)? as usize as *mut c_void;
            sh.npay = npay as c_int;
            sh.pay_attnum[..npay].copy_from_slice(&lz_att[..npay]);
            sh.pay_cls[..npay].copy_from_slice(&lz_cls[..npay]);
            sh.cap = 64;
            sh.ht = s1_exec_q(
                1,
                qcx,
                (64 * size_of::<crate::plan::star::lazy_probe::CLazySharedEnt>()) as u64,
                0,
                0,
                1,
            )?[0] as usize as *mut c_void;
            sh.arena_cap = 1024;
            sh.arena = s1_exec_q(1, qcx, 1024, 0, 0, 0)?[0] as usize as *mut i8;
            sh.budget = eff;
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            for (p, slot) in pay_map.iter_mut().take(npay).enumerate() {
                *slot = p as i8;
            }
            pay_mask = mask;
            chosen = sh_u64;
            LAZY_SHARED_REGS.with(|cell| {
                let mut regs = cell.borrow_mut();
                if let Some((_, list)) = regs.iter_mut().find(|(k, _)| *k == key) {
                    list.push(chosen as usize);
                } else {
                    regs.push((key, vec![chosen as usize]));
                }
            });
        }
        opt_slice_mut(m8[2] as usize as *mut i8, npay).copy_from_slice(&pay_map[..npay]);
        let qn = (*lz_spec).qual_nodes as usize as u64;
        let qst = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 4, 4)?[3];
        let _ = s1_exec_6(
            22,
            [lz, qn, qst, chosen, u64::from(hit), u64::from(pay_mask)],
            3,
            7,
        )?;
        Ok(())
    }
}
#[inline]
pub fn lazy_new_mcxt(parent: u64, name: &core::ffi::CStr) -> Result<u64, SiftError> {
    Ok(s1_exec_q(1, parent, name.as_ptr() as usize as u64, 0, 0, 4)?[0])
}
#[inline]
pub fn lazy_trace_var_att(
    cur: u64,
    var_expr: u64,
    srel: u32,
) -> Result<Option<(u64, i16)>, SiftError> {
    let v = s1_exec_q(22, cur, var_expr, 0, 0, 8)?[0];
    if v == 0 {
        return Ok(None);
    }
    let vp = pg_fields::var_info(v as *const _);
    let (vno, vatt) = ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
    if vno != srel || vatt <= 0 {
        Ok(None)
    } else {
        Ok(Some((v, vatt)))
    }
}
pub fn star_lazy_try(
    ps: u64,
    x_u64: u64,
    d: i32,
    budget: u64,
    unfiltered_fact_rows: f64,
    fact: u64,
    cx: u64,
    dim_u64: u64,
) -> Result<bool, SiftError> {
    unsafe {
        if ps == 0 {
            return Ok(false);
        }
        let x = &*(x_u64 as usize as *const CSiftAggExt);
        let xd = &x.dim[d as usize];
        if xd.nkeys < 1 || (xd.nkeys as usize) > STAR_MAX_KEYS {
            return Ok(false);
        }
        let nk = xd.nkeys as usize;
        let lzcx = lazy_new_mcxt(cx, c"sift star lazy lookup")?;
        let old = s1_exec_q(1, lzcx, 0, 0, 0, 7)?[0];
        let lz = s1_exec_6(22, [0, lzcx, 0, 0, 0, 0], 3, 11)?[0];
        let m1 = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 1)?;
        let _ = s1_exec_6(22, [x_u64, budget, m1[3], 0, 0, 0], 13, i64::from(d))?;
        let mut kcls = [0u32; STAR_MAX_KEYS];
        let mut knat = [false; STAR_MAX_KEYS];
        for k in 0..nk {
            let ki = s1_exec_6(22, [lz, k as u64, 0, 0, 0, 0], 4, 7)?[0];
            kcls[k] = ki as u8 as u32;
            knat[k] = ((ki >> 8) & 1) != 0;
        }
        let sh = &*(m1[3] as usize as *const CSiftStarShape);
        let skip_unsafe = s1_exec_q(22, ps, u64::from(xd.probed), fact, 0, 7)?[0] != 0;
        if !lazy_try_eligible(
            xd.mode as u8,
            xd.null_safe,
            xd.nkeys,
            !x.on[d as usize].is_null(),
            xd.guard_dims,
            sh.date_to_ts_mask,
            sh.dim_date_to_ts_mask,
            &kcls[..nk],
            &knat[..nk],
            skip_unsafe,
        ) {
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            let _ = s1_exec_q(1, lzcx, 0, 0, 0, 3)?;
            return Ok(false);
        }
        let pcx = lazy_new_mcxt(lzcx, c"sift star lazy probe")?;
        let estate = s1_exec_q(20, ps, 0, 0, 0, 15)?[0];
        let _ = s1_exec_6(22, [lz, lzcx, cx, pcx, ps, budget], 4, 0)?;
        let _ = s1_exec_6(22, [lz, xd.npay as u64, 0, 0, 0, 0], 4, 6)?;
        let spec = &mut *(m1[1] as usize as *mut SiftRsLazySpecPrefix);
        spec.nkeys = xd.nkeys;
        for k in 0..nk {
            spec.key_cls[k] = kcls[k] as u8;
        }
        let pay_att_p = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 5)?[0] as usize as *mut i16;
        let (mut ok, mut heap) = (false, 0u64);
        if xd.probed {
            let (inner_v, outer_v, _) = s1_special_vars()?;
            let (inner16, outer16) = (inner_v & 0xffff, outer_v & 0xffff);
            let (pss, nodes) = collect_chain(ps, true)?;
            if let Some(ch) = classify_probed_chain(&nodes) {
                let join = pss[ch.join_idx];
                let limit_ps = pss[ch.limit_idx];
                let sort_ps = if ch.sort_idx >= 0 {
                    pss[ch.sort_idx as usize]
                } else {
                    0
                };
                let inner = pss[ch.scan_idx];
                let outer_j = s1_exec_q(22, join, 0, 0, 0, 0)?[1];
                let veto = outer_j != 0 && s1_exec_6(22, [outer_j, 0, 0, 0, 0, 0], 1, 1)?[0] != 0;
                if !veto {
                    let sc2 = s1_exec_6(22, [inner, 0, 0, 0, 0, 0], 1, 2)?;
                    let srel = sc2[0] as u32;
                    heap = sc2[2];
                    let sc3 = s1_exec_6(22, [inner, 0, 0, 0, 0, 0], 1, 3)?;
                    let pix = sc3[0];
                    spec.dir = sc3[3] as u32 as i32;
                    let (iqo, pq) =
                        if sc3[2] != 0 && s1_exec_q(22, inner, 0, 0, 0, 0)?[0] & 0xff == 2 {
                            let pq0 = s1_exec_6(20, [inner, 0, 0, 0, 0, 0], 1, 1)?[0];
                            (
                                s1_exec_q(22, sc3[1], sc3[2], 0, 0, 9)?[0],
                                s1_exec_q(22, pq0, sc3[2], 0, 0, 9)?[0],
                            )
                        } else {
                            (sc3[1], sc3[2])
                        };
                    let nest_params = s1_exec_6(22, [join, 0, 0, 0, 0, 0], 1, 2)?[1];
                    let nnp = pg_fields::length(nest_params as *const _) as i64;
                    let (mut quals, mut mk) = (0u64, 0u32);
                    for qi in 0..(pg_fields::length(iqo as *const _) as i64) {
                        let q = pg_fields::nth(iqo as *const _, qi);
                        let mut isk = false;
                        if pg_fields::tag(q as *const _) == TAG_OPEXPR {
                            let args = pg_fields::op_args(q as *const _);
                            if pg_fields::length(args as *const _) == 2 {
                                let opno = pg_fields::operator(q as *const _) as u32;
                                for side in 0..2 {
                                    if isk {
                                        break;
                                    }
                                    let v = pg_fields::strip(
                                        (pg_fields::nth(args as *const _, side)) as *const _,
                                    );
                                    let prm = pg_fields::strip(
                                        (pg_fields::nth(args as *const _, 1 - side)) as *const _,
                                    );
                                    if prm == 0
                                        || pg_fields::tag(prm as *const _) != TAG_PARAM
                                        || v == 0
                                        || pg_fields::tag(v as *const _) != TAG_VAR
                                    {
                                        continue;
                                    }
                                    let pp = native_ast::param(prm as *const _);
                                    if (pp & 0xff) != PARAM_EXEC {
                                        continue;
                                    }
                                    let pid = ((pp >> 8) & 0xffff) as i16 as i32;
                                    let vp = pg_fields::var_info(v as *const _);
                                    let (vno, vatt) =
                                        ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
                                    let vt = pg_fields::var_type(v as *const _) as u32;
                                    if vno != srel
                                        || vatt <= 0
                                        || opno
                                            != s1_exec_q(22, u64::from(vt), 0, 0, 0, 11)?[0] as u32
                                    {
                                        continue;
                                    }
                                    let mut nlp_att = -1i16;
                                    for ni in 0..nnp {
                                        let nli = s1_exec_6(
                                            22,
                                            [
                                                pg_fields::nth(nest_params as *const _, ni),
                                                0,
                                                0,
                                                0,
                                                0,
                                                0,
                                            ],
                                            1,
                                            7,
                                        )?;
                                        if nli[0] as i32 == pid {
                                            nlp_att = nli[1] as i16;
                                            break;
                                        }
                                    }
                                    if nlp_att < 0 {
                                        continue;
                                    }
                                    for k in 0..nk {
                                        let kv = trace_var(ps, join, xd.kcol[k])?;
                                        if kv != 0 {
                                            let kvp = pg_fields::var_info(kv as *const _);
                                            if (kvp & 0xffff) as u32 == outer16
                                                && ((kvp >> 16) & 0xffff) as i16 == nlp_att
                                            {
                                                spec.key_attnum[k] = vatt;
                                                spec.key_typid[k] =
                                                    native_ast::base_type(u32::from(vt))? as u32;
                                                spec.key_coll[k] =
                                                    pg_fields::var_collation(v as *const _) as u32;
                                                mk |= 1u32 << k;
                                                isk = true;
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if !isk {
                            quals = pg_list_op(3, [quals, q, 0, 0, 0, 0])?;
                        }
                    }
                    ok = mk == (1u32 << nk) - 1;
                    for k in 0..nk {
                        ok &= lazy_key_type_ok(spec.key_typid[k]);
                    }
                    let inner_j = s1_exec_q(22, join, 0, 0, 0, 0)?[2];
                    for p in 0..(xd.npay as usize) {
                        if !ok {
                            break;
                        }
                        let v0 = trace_var(ps, join, xd.pcol[p])?;
                        if v0 == 0
                            || (pg_fields::var_info(v0 as *const _) & 0xffff) as u32 != inner16
                        {
                            ok = false;
                            break;
                        }
                        let v1 = trace_var(
                            inner_j,
                            inner,
                            ((pg_fields::var_info(v0 as *const _) >> 16) & 0xffff) as i16,
                        )?;
                        if let Some((_, vatt)) = lazy_trace_var_att(inner, v1, srel)? {
                            *pay_att_p.add(p) = vatt;
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    quals =
                        pg_list_op(6, [quals, pg_list_op(7, [pq, 0, 0, 0, 0, 0])?, 0, 0, 0, 0])?;
                    if ok && sort_ps != 0 {
                        ok = extract_tb(lz, spec, sort_ps, inner, srel, 0)?;
                    }
                    if ok {
                        let scix = s1_exec_q(20, pix, 0, 0, 0, 10)?[0] as u32;
                        ok = pick_ix(
                            lz,
                            spec,
                            heap,
                            limit_ps,
                            inner,
                            srel,
                            scix,
                            pix,
                            true,
                            sort_ps != 0,
                            quals,
                        )?;
                    }
                }
            }
        } else {
            let (pss, nodes) = collect_chain(ps, false)?;
            if let Some(ch) = classify_unprobed_chain(&nodes, xd.first_row) {
                let ups = if ch.uniq_idx >= 0 {
                    pss[ch.uniq_idx as usize]
                } else {
                    0
                };
                let sps = if ch.sort_idx >= 0 {
                    pss[ch.sort_idx as usize]
                } else {
                    0
                };
                let cur = pss[ch.scan_idx];
                let sc2 = s1_exec_6(22, [cur, 0, 0, 0, 0, 0], 1, 2)?;
                let srel = sc2[0] as u32;
                heap = sc2[2];
                if heap != 0 {
                    let hsz = s1_exec_6(22, [heap, 0, 0, 0, 0, 0], 2, 5)?;
                    ok = lazy_heap_size_ok(f64::from_bits(hsz[1]), hsz[0] as u32);
                }
                for k in 0..nk {
                    if !ok {
                        break;
                    }
                    let traced = trace_var(ps, cur, xd.kcol[k])?;
                    let Some((v, vatt)) = lazy_trace_var_att(cur, traced, srel)? else {
                        ok = false;
                        break;
                    };
                    let bt =
                        native_ast::base_type((pg_fields::var_type(v as *const _)) as u32)? as u32;
                    if !lazy_key_type_ok(bt) {
                        ok = false;
                    } else {
                        spec.key_attnum[k] = vatt;
                        spec.key_typid[k] = bt;
                        spec.key_coll[k] = pg_fields::var_collation(v as *const _) as u32;
                    }
                }
                for p in 0..(xd.npay as usize) {
                    if !ok {
                        break;
                    }
                    let traced = trace_var(ps, cur, xd.pcol[p])?;
                    if let Some((_, vatt)) = lazy_trace_var_att(cur, traced, srel)? {
                        *pay_att_p.add(p) = vatt;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok && ups != 0 {
                    let ui = s1_exec_6(22, [ups, 0, 0, 0, 0, 0], 1, 6)?;
                    if ui[0] as i32 != xd.nkeys
                        || !cols_match(spec, ups, cur, srel, ui[1], xd.nkeys)?
                    {
                        ok = false;
                    }
                }
                if ok && sps != 0 {
                    let si = s1_exec_6(22, [sps, 0, 0, 0, 0, 0], 1, 4)?;
                    ok = (si[0] as i32) >= xd.nkeys
                        && cols_match(spec, sps, cur, srel, si[1], xd.nkeys)?
                        && extract_tb(lz, spec, sps, cur, srel, xd.nkeys)?;
                }
                if ok {
                    let cur_tag = s1_exec_q(22, cur, 0, 0, 0, 0)?[0] & 0xff;
                    let sc3 = s1_exec_6(22, [cur, 0, 0, 0, 0, 0], 1, 3)?;
                    let mut quals = pg_list_op(
                        7,
                        [s1_exec_6(20, [cur, 0, 0, 0, 0, 0], 1, 1)?[0], 0, 0, 0, 0, 0],
                    )?;
                    let mut scix = 0u32;
                    if cur_tag == 1 {
                        quals = pg_list_op(
                            6,
                            [quals, pg_list_op(7, [sc3[1], 0, 0, 0, 0, 0])?, 0, 0, 0, 0],
                        )?;
                        scix = s1_exec_q(20, sc3[0], 0, 0, 0, 10)?[0] as u32;
                    } else if cur_tag == 2 {
                        quals = s1_exec_q(22, quals, sc3[2], 0, 0, 9)?[0];
                        quals = pg_list_op(
                            6,
                            [
                                quals,
                                s1_exec_q(22, sc3[1], sc3[2], 0, 0, 9)?[0],
                                0,
                                0,
                                0,
                                0,
                            ],
                        )?;
                        scix = s1_exec_q(20, sc3[0], 0, 0, 0, 10)?[0] as u32;
                    } else if cur_tag == 4 {
                        quals = pg_list_op(
                            6,
                            [quals, pg_list_op(7, [sc3[1], 0, 0, 0, 0, 0])?, 0, 0, 0, 0],
                        )?;
                        if sc3[3] != 0 {
                            scix = s1_exec_q(20, sc3[3], 0, 0, 0, 10)?[0] as u32;
                        }
                    }
                    if ups != 0 && sps == 0 {
                        if sc3[0] == 0 {
                            ok = false;
                        } else {
                            spec.dir = sc3[3] as u32 as i32;
                            ok = pick_ix(
                                lz, spec, heap, 0, 0, srel, scix, sc3[0], false, false, quals,
                            )?;
                        }
                    } else {
                        ok = pick_ix(
                            lz,
                            spec,
                            heap,
                            0,
                            0,
                            srel,
                            scix,
                            0,
                            true,
                            spec.ntb > 0,
                            quals,
                        )?;
                    }
                }
            }
        }
        let reltuples = if heap != 0 {
            f64::from_bits(s1_exec_6(22, [heap, 0, 0, 0, 0, 0], 2, 5)?[1])
        } else {
            0.0
        };
        if !ok || !lazy_fact_ratio_ok(unfiltered_fact_rows, reltuples) {
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            let _ = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 3)?;
            return Ok(false);
        }
        let ix_rel = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 10)?[2];
        spec.heap_relid = s1_exec_q(20, heap, 0, 0, 0, 10)?[0] as u32;
        spec.index_relid = s1_exec_q(20, ix_rel, 0, 0, 0, 10)?[0] as u32;
        let idx_col_p = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 5)?[1] as usize as *const i16;
        let lc = (spec.nconst + spec.nkeys - 1) as usize;
        let indopt = *opt_slice(
            s1_exec_6(22, [ix_rel, 0, 0, 0, 0, 0], 2, 0)?[2] as usize as *const i16,
            lc + 1,
        )
        .get_unchecked(lc);
        let mut col_to_key = [0u8; STAR_MAX_KEYS];
        let (ok_r, lk) = lazy_col_to_key_and_range_ok(
            spec.dir,
            spec.nconst,
            spec.nkeys,
            opt_slice(idx_col_p, nk),
            &kcls[..nk],
            indopt,
            &mut col_to_key[..nk],
        );
        let c2k_p = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 8)?[1] as usize as *mut u8;
        opt_slice_mut(c2k_p, nk).copy_from_slice(&col_to_key[..nk]);
        if ok_r {
            let kt = spec.key_typid[lk];
            let ge = s1_exec_6(
                22,
                [ix_rel, lc as u64, u64::from(kt), BT_GE_STRATEGY, 0, 0],
                2,
                4,
            )?[0];
            let le = s1_exec_6(
                22,
                [ix_rel, lc as u64, u64::from(kt), BT_LE_STRATEGY, 0, 0],
                2,
                4,
            )?[0];
            if ge != 0 && le != 0 {
                let _ = s1_exec_6(22, [lz, ge, le, 0, 0, 0], 3, 9)?;
            }
        }
        lazy_shared_bind(lz, estate, budget)?;
        let sh_ptr = s1_exec_6(22, [lz, ps, cx, dim_u64, u64::from(xd.probed), 0], 3, 2)?[0];
        let _ = s1_exec_q(1, cx, 0, 0, 0, 7)?;
        {
            let dim = &mut *(dim_u64 as usize as *mut CSiftStarDim);
            sift_star_dim_init(dim, sh_ptr as usize as *const CSiftStarShape);
            dim.dense = false;
            dim.unique_keys = true;
            dim.finished = true;
            dim.lazy = lz as usize as *mut c_void;
        }
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        Ok(true)
    }
}
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_lazy_close(lz: *mut c_void) {
    if !lz.is_null() {
        unsafe {
            s1_pg_call((), || {
                let _ = s1_exec_6(22, [lz as usize as u64, 0, 0, 0, 0, 0], 3, 3)?;
                Ok(())
            })
        };
    }
}
#[cfg(feature = "host-pg")]
pub unsafe fn sift_star_lazy_same(a: *const c_void, b: *const c_void) -> bool {
    if a.is_null() || b.is_null() {
        return a == b;
    }
    unsafe {
        s1_pg_call(false, || {
            let sa = s1_exec_6(22, [a as usize as u64, 0, 0, 0, 0, 0], 3, 1)?[1] as usize
                as *const SiftRsLazySpecPrefix;
            let sb = s1_exec_6(22, [b as usize as u64, 0, 0, 0, 0, 0], 3, 1)?[1] as usize
                as *const SiftRsLazySpecPrefix;
            lazy_spec_eq(sa, sb, false)
        })
    }
}
#[cfg(feature = "host-pg")]
pub unsafe fn sift_star_lazy_same_pay(
    a: *const c_void,
    pa: c_int,
    b: *const c_void,
    pb: c_int,
) -> bool {
    if a.is_null() || b.is_null() {
        return false;
    }
    unsafe {
        s1_pg_call(false, || {
            let (au, bu) = (a as usize as u64, b as usize as u64);
            let na = (s1_exec_6(22, [au, 0, 0, 0, 0, 0], 3, 8)?[0] & 0xffff_ffff) as i32;
            let nb = (s1_exec_6(22, [bu, 0, 0, 0, 0, 0], 3, 8)?[0] & 0xffff_ffff) as i32;
            let aa = if pa >= 0 && pa < na {
                *(s1_exec_6(22, [au, 0, 0, 0, 0, 0], 3, 5)?[0] as usize as *const i16)
                    .add(pa as usize)
            } else {
                0
            };
            let ab = if pb >= 0 && pb < nb {
                *(s1_exec_6(22, [bu, 0, 0, 0, 0, 0], 3, 5)?[0] as usize as *const i16)
                    .add(pb as usize)
            } else {
                0
            };
            Ok(lazy_same_pay(na, pa, aa, nb, pb, ab))
        })
    }
}
