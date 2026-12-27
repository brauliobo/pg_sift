#![allow(unused_imports)]
use super::*;
use crate::plan::host::inlines::{new_node, read_fields};
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub fn op_range_win(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        0 => {
            ap.p = a.p;
            ap.d = a.d;
            a.d[0] = op_e(1, 0, ap)?.d[0];
        }
        1 => {
            ap.p = a.p;
            ap.u[2] = a.u[1];
            ap.i = a.i;
            let _ = op_e(1, 1, ap)?;
        }
        2 => {
            ap.p = a.p;
            ap.i = a.i;
            let _ = op_e(1, 2, ap)?;
        }
        3 => {
            ap.u[2] = a.u[1];
            ap.i = a.i;
            a.u[0] = op_e(1, 3, ap)?.u[0];
        }
        4 => {
            ap.p = a.p;
            a.p[0] = op_e(1, 4, ap)?.p[0];
        }
        5 => {
            let s = a.p[0];
            let mut ex = ptr::null_mut();
            if !a.p[2].is_null() {
                read_fields!(
                    s,
                    ntd = FD_SCOPESPEC_NTOPK_DIMS,
                    lc = FD_SCOPESPEC_LIST_CUBE,
                    nbb = FD_SCOPESPEC_NBIN_BANDS,
                    tde = FD_SCOPESPEC_TOPK_DIM_EXPRS,
                    msv = FD_SCOPESPEC_MAP_SLOT_VALS,
                    bbv = FD_SCOPESPEC_BIN_BAND_VALS,
                    lfv = FD_SCOPESPEC_LC_FILTER_VALS
                );
                let mut qs = ptr::null_mut();
                for k in 0..ntd as i64 {
                    let mut qa = SiftApArgs::default();
                    qa.p[0] = s;
                    qa.u[2] = 2;
                    qa.i[0] = k;
                    qs = pg_leaf::append(qs, op_e(1, 8, qa)?.p[0])?;
                }
                let items = if lc != 0 || (nbb as i64) > 0 {
                    pg_leaf::list5(a.p[2], qs, u2p(tde), u2p(msv), u2p(bbv))?
                } else {
                    pg_leaf::list4(a.p[2], qs, u2p(tde), u2p(msv))?
                };
                ex = if lc != 0 {
                    pg_leaf::append(items, u2p(lfv))?
                } else {
                    items
                };
            }
            let [mm, pl] = fd_batch(s, [FD_SCOPESPEC_MAP_MEAS, FD_SCOPESPEC_PERIOD_LABELS]);
            let dp = u2p(invoke::call!(sift_agg_scope_dim_pack, ptr_ptr, p2u(s))?);
            a.p[0] = pg_leaf::list5(a.p[1], u2p(mm), dp, u2p(pl), ex)?;
        }
        6 => {
            let pk = a.p[0];
            let sp = pg_leaf::alloc_zero(672)?;
            fd_set_batch(
                sp,
                [
                    (FD_SCOPESPEC_MAP_MEAS, list_ptr(pk, 1)),
                    (FD_SCOPESPEC_PERIOD_LABELS, list_ptr(pk, 3)),
                ],
            );
            let d = if list_length(pk) >= 3 {
                list_ptr(pk, 2)
            } else {
                0
            };
            invoke::call!(sift_agg_scope_dim_unpack, void_ptr_ptr, d, p2u(sp))?;
            a.p[0] = sp;
        }
        7 => {
            let [s, ex] = [a.p[0], a.p[1]];
            let n = list_length(ex);
            fd_set_batch(
                s,
                [
                    (FD_SCOPESPEC_TOPK_DIM_EXPRS, list_ptr(ex, 2)),
                    (
                        FD_SCOPESPEC_MAP_SLOT_VALS,
                        if n >= 4 { list_ptr(ex, 3) } else { 0 },
                    ),
                    (
                        FD_SCOPESPEC_BIN_BAND_VALS,
                        if n >= 5 { list_ptr(ex, 4) } else { 0 },
                    ),
                    (
                        FD_SCOPESPEC_LC_FILTER_VALS,
                        if n >= 6 { list_ptr(ex, 5) } else { 0 },
                    ),
                ],
            );
            a.i[0] = fd_get(s, FD_SCOPESPEC_NPERIODS) as i64;
        }
        8 => {
            ap.p = a.p;
            ap.u[2] = 0;
            a.p = op_e(1, 8, ap)?.p;
        }
        9 => {
            for k in 0..a.i[0] {
                let mut qa = SiftApArgs::default();
                qa.p[0] = a.p[0];
                qa.p[1] = u2p(list_ptr(a.p[1], k));
                qa.u[2] = 3;
                qa.i[0] = k;
                let _ = op_e(1, 8, qa)?;
            }
        }
        10 => {
            ap.p = a.p;
            ap.u[2] = 1;
            a.p = op_e(1, 8, ap)?.p;
        }
        11 => {
            let il = pg_leaf::relation_indexes(a.p[0])?;
            let mut ixs = ptr::null_mut();
            for i in 0..list_length(il) as i64 {
                let ix = crate::plan::host::client::list_oid(il, i);
                let am = pg_leaf::relation_am(ix)?;
                if am == a.u[1] || am == a.u[2] {
                    let sy = pg_leaf::lookup_index(ix, 0)?;
                    if sy.found != 0 && (sy.flags & 12) == 12 {
                        ixs = pg_leaf::append_oid(ixs, ix)?;
                    }
                }
            }
            a.p[0] = ixs;
        }
        12 => {
            let arg = [p2u(a.p[0])];
            a.u[0] = u64::from(
                invoke::call!(
                    sift_scope_run,
                    u64_u32_ptr_ptr_ptr_int_ptr,
                    60,
                    0,
                    p2u(pb_cb(10)),
                    p2u(arg.as_ptr().cast()),
                    1,
                    0
                )? != 0,
            );
        }
        13 => {
            ap.p[0] = a.p[0];
            a.u[0] = op_e(1, 5, ap)?.u[0];
        }
        14 => {
            ap.u[2] = a.u[1];
            let _ = op_e(1, 6, ap)?;
        }
        15 => {
            ap.p[0] = a.p[0];
            a.u[0] = op_e(1, 7, ap)?.u[0];
        }
        16 => {
            let ap = pg_leaf::range_dates(a.p[0])?;
            *a = SiftPbLeafArgs::default()
                .with_u(&[ap.valid])
                .with_d(&[ap.lo, ap.hi]);
        }
        17 => {
            let tc = pg_leaf::type_cache(a.u[2], 0x200)?;
            a.i[0] = if tc.btree_family != 0 {
                let om = pg_leaf::operator_strategy(a.u[1], tc.btree_family)?;
                om as i64
            } else {
                0
            };
        }
        18 => {
            let ho = pg_leaf::relation_open(a.u[1], 1, 0)?;
            let hp = ho;
            let ixs = u2p(invoke::call!(sift_scope_read_indexes, ptr_ptr, p2u(hp))?);
            let buf = pg_leaf::alloc(192 * 8)?;
            let mut cnt = 0i64;
            for i in 0..list_length(ixs) as i64 {
                let ir_a =
                    pg_leaf::relation_open(crate::plan::host::client::list_oid(ixs, i), 1, 1)?;
                if !ir_a.is_null() {
                    let _ = collect_legs_buf(ir_a, buf.cast(), &mut cnt)?;
                    pg_leaf::relation_close(ir_a, 1)?;
                }
            }
            pg_leaf::relation_close(hp, 1)?;
            *a = SiftPbLeafArgs::default().with_p(&[buf]).with_i(&[cnt]);
        }
        19 => {
            let [sa, te] = [a.p[0], a.p[1]];
            let [te_ex, rno] = fd_batch(te, [FD_TARGETENTRY_EXPR, FD_TARGETENTRY_RESNO]);
            let et = pg_leaf::expression_info(u2p(te_ex))?;
            let pm = new_node(
                8,
                [
                    (FD_PARAM_PARAMKIND, 2),
                    (FD_PARAM_PARAMID, rno),
                    (FD_PARAM_PARAMTYPE, et.ty),
                    (FD_PARAM_PARAMTYPMOD, et.typmod as u64),
                ],
            )?;
            fd_set_batch(
                pm,
                [
                    (FD_PARAM_PARAMCOLLID, et.collation),
                    (FD_PARAM_LOCATION, (-1i64) as u64),
                ],
            );
            read_fields!(
                sa,
                opno = FD_SCALARARRAYOPEXPR_OPNO,
                coll = FD_SCALARARRAYOPEXPR_INPUTCOLLID,
                sargs = FD_SCALARARRAYOPEXPR_ARGS
            );
            let oe = pg_leaf::make_op(opno, 16, 0, u2p(list_ptr(u2p(sargs), 0)), pm, 0, coll, 1)?;
            let inn = pg_leaf::make_or_copy(19, core::ptr::null_mut())?;
            let sub2 = fd_get(u2p(list_ptr(u2p(sargs), 1)), FD_SUBLINK_SUBSELECT);
            fd_set_batch(
                inn,
                [
                    (FD_SUBLINK_SUBLINKTYPE, 2),
                    (FD_SUBLINK_SUBSELECT, sub2),
                    (FD_SUBLINK_TESTEXPR, p2u(oe)),
                    (FD_SUBLINK_LOCATION, (-1i64) as u64),
                ],
            );
            a.p[0] = inn;
        }
        20 => {
            let [inn, lhs] = [a.p[0], a.p[1]];
            let [te, ss] = fd_batch(inn, [FD_SUBLINK_TESTEXPR, FD_SUBLINK_SUBSELECT]);
            read_fields!(
                u2p(te),
                opno = FD_OPEXPR_OPNO,
                fnid = FD_OPEXPR_OPFUNCID,
                coll = FD_OPEXPR_INPUTCOLLID
            );
            let ar = new_node(
                19,
                [
                    (FD_SUBLINK_SUBLINKTYPE, 6),
                    (FD_SUBLINK_SUBSELECT, ss),
                    (FD_SUBLINK_LOCATION, (-1i64) as u64),
                ],
            )?;
            let cp = pg_leaf::ast_copy(lhs)?;
            let sa = new_node(
                18,
                [
                    (FD_SCALARARRAYOPEXPR_OPNO, opno),
                    (FD_SCALARARRAYOPEXPR_OPFUNCID, fnid),
                    (FD_SCALARARRAYOPEXPR_USEOR, 1),
                    (FD_SCALARARRAYOPEXPR_INPUTCOLLID, coll),
                ],
            )?;
            fd_set_batch(
                sa,
                [
                    (FD_SCALARARRAYOPEXPR_ARGS, p2u(pg_leaf::list2(cp, ar)?)),
                    (FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64),
                ],
            );
            a.p[0] = sa;
        }
        21 => {
            let _ = op_e(1, 14, ap)?;
        }
        22 => {
            let (mut ln, mut bv) = (-1i64, 0i64);
            if a.u[2] != 0 {
                let ti = pg_leaf::type_layout(a.u[2] as u32)?;
                ln = ti.len;
                bv = ti.byval as i64;
            }
            let ap = pg_leaf::copy_datum(a.u[1], bv, ln)?;
            a.u[0] = ap;
        }
        23 => {
            // sift_int_key_datum
            a.u[0] = if a.u[1] == 21 {
                a.i[0] as i16 as u16 as u64
            } else if a.u[1] == 23 || a.u[1] == 1082 {
                a.i[0] as i32 as u32 as u64
            } else {
                a.i[0] as u64
            };
        }
        _ => {}
    }
    Ok(())
}
