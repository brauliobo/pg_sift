#![allow(unused_imports)]
use super::*;
use crate::plan::host::inlines::{pack, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

pub fn op_qual_fuse(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        0 => {
            read_fields!(
                a.p[0],
                s0 = FD_SIFTAGGFUSEARM_SPEC,
                l0 = FD_SIFTAGGFUSEARM_LEAD_ATT,
                k0 = FD_SIFTAGGFUSEARM_KEY_SET_N
            );
            read_fields!(
                a.p[1],
                s1 = FD_SIFTAGGFUSEARM_SPEC,
                l1 = FD_SIFTAGGFUSEARM_LEAD_ATT,
                k1 = FD_SIFTAGGFUSEARM_KEY_SET_N
            );
            let [q0, e0] = fd_batch(u2p(s0), [FD_SIFTAGGSPEC_INDEXQUAL, FD_SIFTAGGSPEC_EXT]);
            let [q1, e1] = fd_batch(u2p(s1), [FD_SIFTAGGSPEC_INDEXQUAL, FD_SIFTAGGSPEC_EXT]);
            let p0 = u64::from(crate::plan::host::inlines::sift_agg_ext_piped(u2p(e0)));
            let p1 = u64::from(crate::plan::host::inlines::sift_agg_ext_piped(u2p(e1)));
            *a = SiftPbLeafArgs::default()
                .with_p(&[u2p(q0), u2p(q1)])
                .with_u(&[p0 | (p1 << 1)])
                .with_i(&[l0 as i64, l1 as i64, k0 as i64, k1 as i64]);
        }
        1 => {
            let [ar, rl, sp] = [a.p[0], a.p[1], a.p[2]];
            let tb = a.u[1] != 0;
            let relation_info = inspect::relation_info(rl);
            let rid = relation_info.oid;
            let ops = u2p(invoke::call!(
                sift_store_ops_for_oid,
                ptr_u32_bool,
                rid,
                u64::from(tb)
            )?);
            read_fields!(
                sp,
                np = FD_SIFTAGGSPEC_NPARTS,
                iq = FD_SIFTAGGSPEC_INDEXQUAL,
                jq = FD_SIFTAGGSPEC_JSONQUAL
            );
            let la = if np > 0 {
                0
            } else {
                let features = inspect::features(ops);
                if (features.order & (1 << 10)) != 0 {
                    let ins = [rid, u64::from(tb)];
                    let mut la_a = SiftApArgs::default();
                    la_a.u[0] = 7;
                    la_a.u[1] = 12;
                    la_a.p[0] = ops;
                    la_a.p[2] = ins.as_ptr().cast_mut().cast();
                    operations::scope_exec(&mut la_a)?;
                    la_a.u[0] as i64
                } else {
                    0
                }
            };
            let opf = if la > 0 {
                let relation_attr = inspect::relation_attr(rl, la);
                rel_opf(rl, tb, la, relation_attr.ty)?
            } else {
                0
            };
            fd_set_batch(
                ar,
                [
                    (FD_SIFTAGGFUSEARM_SPEC, p2u(sp)),
                    (FD_SIFTAGGFUSEARM_LEAD_ATT, la as u64),
                    (FD_SIFTAGGFUSEARM_QUALS, iq),
                    (FD_SIFTAGGFUSEARM_JSONQUAL, jq),
                ],
            );
            fd_set_batch(
                ar,
                [
                    (FD_SIFTAGGFUSEARM_MAY_UNION, p2u(pb_cb(11))),
                    (FD_SIFTAGGFUSEARM_KEY_SET_N, 0),
                ],
            );
            *a = SiftPbLeafArgs::default()
                .with_p(&[u2p(iq)])
                .with_u(&[opf])
                .with_i(&[la]);
        }
        2 => {
            ap.p = a.p;
            ap.i = a.i;
            let _ = op_e(1, 10, ap)?;
        }
        3 => {
            let ap = pg_leaf::timezone(a.p[0])?;
            a.p[0] = ap;
        }
        4 => {
            let ta = pg_leaf::text_cstring(fd_get(a.p[0], FD_CONST_CONSTVALUE))?;
            let tz = invoke::call!(sift_agg_resolve_tz, ptr_ptr, p2u(ta))?;
            a.u[0] = u64::from(tz != 0 && invoke::call!(zone_is_utc, bool_ptr, tz)? != 0);
        }
        5 => {
            fd_set(a.p[1], FD_SIFTAGGSTEP_US, a.i[0] as u64);
            let z = if a.i[0] > 0 && a.u[1] != 0 {
                ap.p[0] = a.p[0];
                p2u(op_e(0, 7, ap)?.p[0])
            } else {
                0
            };
            fd_set(a.p[1], FD_SIFTAGGSTEP_ZONE, z);
        }
        6 => {
            ap.p = a.p;
            let r = op_e(0, 0, ap)?;
            *a = SiftPbLeafArgs {
                p: r.p,
                u: r.u,
                i: r.i,
                d: r.d,
            };
        }
        7 => {
            pack!(ap, p = [a.p[0]], u[2] = [a.u[1], a.u[2]]);
            let _ = op_e(0, 8, ap)?;
        }
        8 => {
            ap.p = a.p;
            ap.u[2] = a.u[1];
            ap.u[3] = a.u[2];
            ap.u[4] = a.u[3];
            a.u[0] = op_e(0, 1, ap)?.u[0];
        }
        9 => {
            ap.p = a.p;
            pack!(ap, u[2] = [a.u[1], a.u[2], a.u[3]]);
            let _ = op_e(0, 2, ap)?;
        }
        10 => {
            pack!(ap, u[2] = [a.u[1]], d = [a.d[0]]);
            let _ = op_e(0, 3, ap)?;
        }
        11 => {
            let cx = pg_leaf::small_context(
                ptr::null_mut(),
                c"sift fuse gate check".as_ptr().cast_mut().cast(),
            )?;
            read_fields!(
                a.p[0],
                sk = FD_SIFTAGGFUSECOHORT_SAME_KEYS,
                na = FD_SIFTAGGFUSECOHORT_NARMS,
                uk = FD_SIFTAGGFUSECOHORT_UNION_KEYS_N
            );
            *a = SiftPbLeafArgs::default()
                .with_p(&[cx])
                .with_u(&[sk])
                .with_i(&[na as i64, uk as i64]);
        }
        12 => {
            let ar = u2p(arr_rw(
                fd_addr(a.p[0], FD_SIFTAGGFUSECOHORT_ARMS),
                8,
                a.i[0] as u64,
                false,
                0,
            ));
            let sp = u2p(fd_get(ar, FD_SIFTAGGFUSEARM_SPEC));
            let [iq, ext] = fd_batch(sp, [FD_SIFTAGGSPEC_INDEXQUAL, FD_SIFTAGGSPEC_EXT]);
            let pp = u64::from(crate::plan::host::inlines::sift_agg_ext_piped(u2p(ext)));
            *a = SiftPbLeafArgs::default()
                .with_p(&[sp, u2p(iq)])
                .with_u(&[pp]);
        }
        13 => {
            ap.p = a.p;
            a.u[0] = op_e(0, 4, ap)?.u[0];
        }
        14 => {
            let [sk, na] = fd_batch(
                a.p[0],
                [FD_SIFTAGGFUSECOHORT_SAME_KEYS, FD_SIFTAGGFUSECOHORT_NARMS],
            );
            *a = SiftPbLeafArgs::default().with_u(&[sk]).with_i(&[na as i64]);
        }
        15 => {
            let sp = if a.u[1] != 0 {
                // SiftAggScanArm array
                let arm = (p2u(a.p[1]) + (a.i[0] as u64) * 40) as usize as *mut c_void; // verify sizeof(SiftAggScanArm)!
                u2p(fd_get(arm, FD_SIFTAGGSCANARM_SPEC))
            } else {
                let ar = u2p(arr_rw(
                    fd_addr(a.p[0], FD_SIFTAGGFUSECOHORT_ARMS),
                    8,
                    a.i[0] as u64,
                    false,
                    0,
                ));
                u2p(fd_get(ar, FD_SIFTAGGFUSEARM_SPEC))
            };
            a.p[0] = u2p(fd_get(sp, FD_SIFTAGGSPEC_INDEXQUAL));
        }
        16 => {
            let [c, sr, base_q] = [a.p[0], a.p[1], a.p[2]];
            let ld = u2p(arr_rw(
                fd_addr(c, FD_SIFTAGGFUSECOHORT_ARMS),
                8,
                0,
                false,
                0,
            ));
            let un = fd_get(c, FD_SIFTAGGFUSECOHORT_UNION_KEYS_N) as usize;
            let la = fd_get(ld, FD_SIFTAGGFUSEARM_LEAD_ATT) as i64;
            a.p[0] = base_q;
            if un == 0 || la <= 0 {
                return Ok(());
            }
            let [s_ix, s_hp] = fd_batch(sr, [FD_SIFTAGGSCANSRC_INDEX, FD_SIFTAGGSCANSRC_HEAP]);
            let rl = u2p(if s_ix != 0 { s_ix } else { s_hp });
            let relation_attr = inspect::relation_attr(rl, la);
            let ty = relation_attr.ty;
            let spans = fd_addr(c, FD_SIFTAGGFUSECOHORT_UNION_KEYS_SPAN);
            let mut el = [0u64; 64];
            for i in 0..un.min(64) {
                let lo = arr_rw(spans, 8, (2 * i) as u64, false, 0) as i64;
                let hi = arr_rw(spans, 8, (2 * i + 1) as u64, false, 0) as i64;
                if hi - 1 != lo {
                    return Ok(());
                }
                el[i] = if matches!(ty, 20 | 1114 | 1184) {
                    lo as u64
                } else if ty == 21 {
                    lo as i16 as u16 as u64
                } else {
                    lo as i32 as u32 as u64
                };
            }
            let opf = rel_opf(rl, s_ix == 0, la, ty)?;
            let ono = if opf != 0 {
                let om = pg_leaf::family_member(opf, ty, ty, 3)?;
                om
            } else {
                0
            };
            if ono == 0 {
                return Ok(());
            }
            let ti = pg_leaf::type_layout(ty as u32)?;
            let ca = pg_leaf::construct_array(
                el.as_mut_ptr().cast(),
                core::ptr::null_mut(),
                ty,
                ti.byval | (ti.align << 8),
                un as i64,
                ti.len,
            )?;
            let mv = pg_leaf::make_var(
                sift_pg_sys::pg_layout().index_var as u32 as u64,
                la,
                ty,
                -1,
                0,
                0,
            )?;
            let aty = pg_leaf::type_array(ty as u32)?;
            let arr_c = pg_leaf::make_const(aty, -1, 0, -1, p2u(ca), 0, 0)?;
            let oa = pg_leaf::operator_info(ono)?;
            let sa = pg_leaf::make_or_copy(18, core::ptr::null_mut())?;
            fd_set_batch(
                sa,
                [
                    (FD_SCALARARRAYOPEXPR_OPNO, ono),
                    (FD_SCALARARRAYOPEXPR_OPFUNCID, oa.function),
                    (FD_SCALARARRAYOPEXPR_USEOR, 1),
                    (FD_SCALARARRAYOPEXPR_ARGS, p2u(pg_leaf::list2(mv, arr_c)?)),
                ],
            );
            fd_set(sa, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
            let cp = pg_leaf::copy_list(base_q)?;
            a.p[0] = pg_leaf::append(cp, sa)?;
        }
        17 => {
            ap.p = a.p;
            ap.u[2] = a.u[1];
            a.p[0] = op_e(0, 5, ap)?.p[0];
        }
        18 => {
            ap.p = a.p;
            ap.i = a.i;
            let _ = op_e(0, 6, ap)?;
        }
        _ => {}
    }
    Ok(())
}
