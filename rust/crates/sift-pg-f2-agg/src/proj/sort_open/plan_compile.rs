use super::plan::{
    CSortSpec, SAGG_P_MAX, SCAN_KEY_SIZE, SIFT_PROJ_NAME_LEN, SORT_RESIDUAL_MAX_ROWS,
    SORT_RESIDUAL_SEL_MIN, SiftPgPsPlanOpArgs, SortPlanCtx, build_sort_query, sift_pg_ps_key_init,
    sift_pg_ps_pack_ints, sift_pg_ps_plan_op, store_fields,
};
use crate::consts::{
    BT_EQUAL_STRATEGY, SK_ISNULL, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL,
};
use crate::preagg::core::abi::CPgNodeView;
use crate::preagg::core::host::{
    SiftPgPpCallCArgs, SiftPgPpExprLeafArgs, has_err, pg_alloc_cur, pg_bms_free, pg_bms_next,
    pg_list_append_ptr, pg_list_len, pg_list_nth, pg_list_nth_int, pg_string_value,
    sift_host_current_mcxt, sift_pg_pp_call_c, sift_pg_pp_expr_leaf, sift_pg_pp_node_view,
};
use crate::proj::ctx_key::sift_r3_rs_proj_pred_of_key;
use crate::proj::sort_ios::SORT_IOS_MAX;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BOOLOID;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_agg::scan::plan::sort_plan_residual_read_rows;
use sift_pg_agg_exec::f2_proj::{CSiftProjPred, CSiftProjSpec, sift_agg_proj_pick_sort};
use sift_pg_agg_plan::plan::abi::unnest::{BOOLEAN_EQUAL_OPERATOR, PARAM_EXTERN};
use sift_pg_agg_plan::plan::consts::FIRST_LOW_INVALID_HEAP_ATT;
use sift_pg_base::guard::opt_slice;
#[inline]
pub(super) unsafe fn rel_descr(rel: *mut HostRel, err: &mut SiftErrBuf) -> *const c_void {
    let mut td: *const c_void = ptr::null();
    unsafe {
        sift_pg_pp_call_c(
            55,
            rel.cast(),
            ptr::addr_of_mut!(td).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            SiftPgPpCallCArgs { u1: 0, err },
        );
    }
    td
}
pub(super) unsafe fn pack_sort_spec(
    s: &CSortSpec,
    keys: *mut c_void,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let mut ints =
        Vec::with_capacity(5 + (s.norder as usize) * 7 + 1 + (s.iosc.n as usize) * 2 + 1);
    ints.push(c_int::from(s.table));
    ints.push(s.indexoid as i32);
    ints.push(c_int::from(s.residual));
    ints.push(s.norder);
    ints.push(c_int::from(s.ios));
    for i in 0..(s.norder.max(0) as usize) {
        ints.push(s.order_att[i]);
        ints.push(c_int::from(s.heap_att[i]));
        ints.push(s.sortop[i] as i32);
        ints.push(s.collid[i] as i32);
        ints.push(c_int::from(s.desc[i]));
        ints.push(c_int::from(s.nulls_first[i]));
        ints.push(c_int::from(s.notnull[i]));
    }
    ints.push(s.iosc.n);
    for i in 0..(s.iosc.n.max(0) as usize) {
        ints.push(c_int::from(s.iosc.att[i]));
        ints.push(c_int::from(s.iosc.leaf[i]));
    }
    ints.push(s.derivedoid as i32);
    unsafe {
        sift_pg_ps_pack_ints(
            ints.as_ptr(),
            ints.len() as i32,
            keys,
            s.proj.as_ptr(),
            s.limit_expr.cast(),
            s.offset_expr.cast(),
            err,
        )
    }
}
pub(super) unsafe fn unpack_sort_spec(l: *const c_void, _err: &mut SiftErrBuf) -> *mut CSortSpec {
    unsafe {
        let ints = pg_list_nth(l.cast(), 0);
        let s = pg_alloc_cur(size_of::<CSortSpec>(), true).cast::<CSortSpec>();
        let sr = &mut *s;
        let mut at = 0;
        let mut next_i = || {
            let v = pg_list_nth_int(ints.cast(), at);
            at += 1;
            v
        };
        sr.table = next_i() != 0;
        sr.indexoid = next_i() as u32;
        sr.residual = next_i() != 0;
        sr.norder = next_i();
        sr.ios = next_i() != 0;
        sr.key_list = (pg_list_nth(l.cast(), 1)).cast();
        sr.limit_expr = (pg_list_nth(l.cast(), 3)).cast();
        sr.offset_expr = (pg_list_nth(l.cast(), 4)).cast();
        for i in 0..(sr.norder.max(0) as usize) {
            sr.order_att[i] = next_i();
            sr.heap_att[i] = next_i() as i16;
            sr.sortop[i] = next_i() as u32;
            sr.collid[i] = next_i() as u32;
            sr.desc[i] = next_i() != 0;
            sr.nulls_first[i] = next_i() != 0;
            sr.notnull[i] = next_i() != 0;
        }
        sr.iosc.n = next_i();
        for i in 0..(sr.iosc.n.max(0) as usize) {
            sr.iosc.att[i] = next_i() as i16;
            sr.iosc.leaf[i] = next_i() as i16;
        }
        sr.derivedoid = next_i() as u32;
        let pstr = pg_string_value((pg_list_nth(l.cast(), 2)).cast());
        if !pstr.is_null() {
            let bytes = CStr::from_ptr(pstr).to_bytes();
            let n = bytes.len().min(SIFT_PROJ_NAME_LEN - 1);
            for i in 0..n {
                sr.proj[i] = bytes[i] as c_char;
            }
            sr.proj[n] = 0;
        }
        s
    }
}
#[inline]
unsafe fn ps_node(n: *const c_void, strip: bool) -> CPgNodeView {
    unsafe {
        let mut v = CPgNodeView::default();
        sift_pg_pp_node_view(n, strip, &mut v);
        v
    }
}
#[inline]
unsafe fn ps_rel_var(relid: c_int, n: *const c_void) -> Option<(i16, u32)> {
    let v = unsafe { ps_node(n, true) };
    (v.kind == 5 && v.varno == relid && v.varlevelsup == 0 && v.subkind > 0)
        .then_some((v.subkind as i16, v.typid))
}
unsafe fn qual_key_of(
    ctx: &SortPlanCtx,
    ri: *mut c_void,
    att_first: *const c_int,
    key_out: &mut *mut c_void,
    att_out: &mut c_int,
    err: *mut SiftErrBuf,
) -> c_int {
    *key_out = ptr::null_mut();
    *att_out = 0;
    unsafe {
        let mut clause: *mut c_void = ptr::null_mut();
        let clean = sift_pg_ps_plan_op(SiftPgPsPlanOpArgs {
            op: 6,
            a0: ri,
            b0: ptr::addr_of_mut!(clause).cast(),
            c0: ptr::null_mut(),
            d0: ptr::null_mut(),
            f0: ptr::null_mut(),
            f1: ptr::null_mut(),
            err: &mut *err,
        });
        if has_err(err) || !clean {
            return -1;
        }
        let cv = ps_node(clause, false);
        if cv.kind == 3 {
            if cv.flag {
                return 0;
            }
            let Some((ha, typid)) = ps_rel_var(ctx.sh.relid, cv.inner) else {
                return 0;
            };
            let att = ctx.store_att(ha);
            if att <= 0 || *att_first.add(att as usize) < 0 {
                return 0;
            }
            let nf = SK_ISNULL
                | if cv.subkind == 0 {
                    SK_SEARCHNULL
                } else {
                    SK_SEARCHNOTNULL
                };
            let mut ints = [att, BT_EQUAL_STRATEGY, typid as i32, 0, nf, 0];
            sift_pg_ps_plan_op(SiftPgPsPlanOpArgs {
                op: 9,
                a0: ptr::null_mut(),
                b0: ptr::null_mut(),
                c0: ints.as_mut_ptr().cast(),
                d0: ptr::from_mut(key_out).cast(),
                f0: ptr::null_mut(),
                f1: ptr::null_mut(),
                err: &mut *err,
            });
            return_on_error!(err, -1);
            *att_out = att;
            return 1;
        }
        let (mut opno, collid, l, r, fl, synth_bool) = if cv.kind == 5 && cv.typid == BOOLOID {
            (
                BOOLEAN_EQUAL_OPERATOR,
                0u32,
                clause.cast_const(),
                ptr::null(),
                0,
                true,
            )
        } else if cv.kind == 1 && pg_list_len(cv.args.cast()) == 2 {
            let mut l0 = pg_list_nth(cv.args.cast(), 0).cast_const();
            let mut r0 = pg_list_nth(cv.args.cast(), 1).cast_const();
            let mut op = cv.opno;
            let lv = ps_node(l0, false);
            let rv = ps_node(r0, false);
            if lv.kind == 6 && rv.kind != 6 {
                core::mem::swap(&mut l0, &mut r0);
                sift_pg_pp_expr_leaf(
                    0,
                    op,
                    0,
                    0,
                    0,
                    ptr::addr_of_mut!(op).cast(),
                    SiftPgPpExprLeafArgs {
                        out1: ptr::null_mut(),
                        err,
                    },
                );
                return_on_error!(err, -1);
            }
            (op, cv.collid, l0, r0, 0, false)
        } else if cv.kind == 2 && cv.flag && pg_list_len(cv.args.cast()) == 2 {
            (
                cv.opno,
                cv.collid,
                pg_list_nth(cv.args.cast(), 0).cast_const(),
                pg_list_nth(cv.args.cast(), 1).cast_const(),
                SK_SEARCHARRAY,
                false,
            )
        } else {
            return 0;
        };
        if opno == 0 {
            return 0;
        }
        let (is_const, r_ok) = if synth_bool {
            (true, true)
        } else {
            let rv = ps_node(r, false);
            if rv.kind == 6 {
                (true, !rv.flag)
            } else if rv.kind == 7 && rv.subkind == PARAM_EXTERN {
                (false, true)
            } else {
                (false, false)
            }
        };
        if !r_ok {
            return 0;
        }
        let Some((ha, _)) = ps_rel_var(ctx.sh.relid, l) else {
            return 0;
        };
        let mut r_typid = BOOLOID;
        if !synth_bool {
            let mut tmp = [c_int::from(!is_const), 0];
            let pok = sift_pg_ps_plan_op(SiftPgPsPlanOpArgs {
                op: 7,
                a0: r.cast_mut(),
                b0: ptr::null_mut(),
                c0: tmp.as_mut_ptr().cast(),
                d0: ptr::null_mut(),
                f0: ptr::null_mut(),
                f1: ptr::null_mut(),
                err: &mut *err,
            });
            return_on_error!(err, -1);
            if !pok {
                return 0;
            }
            r_typid = tmp[1] as u32;
        }
        let att = ctx.store_att(ha);
        if att <= 0 || *att_first.add(att as usize) < 0 {
            return 0;
        }
        let mut opinfo = [opno as i32, 0, 0];
        let st_ok = sift_pg_ps_plan_op(SiftPgPsPlanOpArgs {
            op: 8,
            a0: ptr::null_mut(),
            b0: ptr::null_mut(),
            c0: opinfo.as_mut_ptr().cast(),
            d0: ptr::null_mut(),
            f0: ptr::null_mut(),
            f1: ptr::null_mut(),
            err: &mut *err,
        });
        return_on_error!(err, -1);
        let st = opinfo[1];
        let func = opinfo[2];
        if !st_ok || st == 0 || (fl != 0 && st != BT_EQUAL_STRATEGY) {
            return 0;
        }
        let mut sub = r_typid;
        if fl != 0 {
            sift_pg_pp_expr_leaf(
                4,
                r_typid,
                0,
                0,
                0,
                ptr::addr_of_mut!(sub).cast(),
                SiftPgPpExprLeafArgs {
                    out1: ptr::null_mut(),
                    err,
                },
            );
            return_on_error!(err, -1);
        }
        let mut ints = [att, st, sub as i32, collid as i32, fl, func];
        sift_pg_ps_plan_op(SiftPgPsPlanOpArgs {
            op: 9,
            a0: ptr::null_mut(),
            b0: r.cast_mut(),
            c0: ints.as_mut_ptr().cast(),
            d0: ptr::from_mut(key_out).cast(),
            f0: ptr::null_mut(),
            f1: ptr::null_mut(),
            err: &mut *err,
        });
        return_on_error!(err, -1);
        *att_out = att;
        let _ = &mut opno;
        1
    }
}
impl SortPlanCtx {
    pub(super) unsafe fn compile_quals(&mut self, err: *mut SiftErrBuf) -> bool {
        unsafe {
            let (_, att_first, _, _) = store_fields(self.store);
            let owner_td = rel_descr(self.owner.cast(), &mut *err);
            return_on_error!(err, false);
            let mut residual: *mut c_void = ptr::null_mut();
            let nri = pg_list_len(self.sh.baserestrictinfo.cast());
            for i in 0..nri {
                let ri = pg_list_nth(self.sh.baserestrictinfo.cast(), i);
                let mut k = ptr::null_mut();
                let mut att: c_int = 0;
                let rc = qual_key_of(self, ri, att_first, &mut k, &mut att, err);
                if has_err(err) || rc < 0 {
                    return false;
                }
                let mut accepted = false;
                if rc == 1 && !k.is_null() {
                    let lf = *att_first.add(att as usize) as usize;
                    if self.kept.is_empty() || self.kept[lf] {
                        let mut sk = [0u8; SCAN_KEY_SIZE];
                        sift_pg_ps_key_init(
                            k,
                            ptr::null_mut(),
                            sk.as_mut_ptr().cast(),
                            ptr::null_mut(),
                            &mut *err,
                        );
                        return_on_error!(err, false);
                        let mut pred = CSiftProjPred::default();
                        let mut ok_p = false;
                        sift_r3_rs_proj_pred_of_key(
                            self.store,
                            owner_td.cast_mut().cast(),
                            sk.as_ptr().cast(),
                            &mut pred,
                            sift_host_current_mcxt(),
                            &mut ok_p,
                            err,
                        );
                        return_on_error!(err, false);
                        if ok_p {
                            self.keys = pg_list_append_ptr(self.keys.cast(), k, &mut *err).cast();
                            return_on_error!(err, false);
                            accepted = true;
                        }
                    }
                }
                if !accepted {
                    let implied = sift_pg_ps_plan_op(SiftPgPsPlanOpArgs {
                        op: 0,
                        a0: self.derived,
                        b0: self.ix,
                        c0: ri,
                        d0: ptr::null_mut(),
                        f0: ptr::null_mut(),
                        f1: ptr::null_mut(),
                        err: &mut *err,
                    });
                    return_on_error!(err, false);
                    if !implied {
                        residual = pg_list_append_ptr(residual.cast(), ri, &mut *err).cast();
                        return_on_error!(err, false);
                    }
                }
            }
            if pg_list_len(self.keys.cast()) as usize > SAGG_P_MAX {
                return false;
            }
            self.spec.residual = !residual.is_null();
            let mut res_sel = 1.0f64;
            if self.spec.residual {
                sift_pg_ps_plan_op(SiftPgPsPlanOpArgs {
                    op: 1,
                    a0: self.root.cast(),
                    b0: residual,
                    c0: self.rel.cast(),
                    d0: ptr::null_mut(),
                    f0: &mut res_sel,
                    f1: ptr::null_mut(),
                    err: &mut *err,
                });
                return_on_error!(err, false);
            }
            let (rr, ok_rr) = sort_plan_residual_read_rows(
                self.spec.limit,
                self.sh.rows,
                self.spec.residual,
                res_sel,
                SORT_RESIDUAL_SEL_MIN,
                SORT_RESIDUAL_MAX_ROWS,
            );
            if !ok_rr {
                return false;
            }
            self.read_rows = rr;
            true
        }
    }
    pub(super) unsafe fn compile_ios(&mut self, err: *mut SiftErrBuf) -> bool {
        if self.spec.residual {
            return false;
        }
        unsafe {
            let mut need: *mut sift_abi::PgBitmapset = ptr::null_mut();
            let mut rid: u32 = 0;
            sift_pg_ps_plan_op(SiftPgPsPlanOpArgs {
                op: 2,
                a0: self.root.cast(),
                b0: self.rel.cast(),
                c0: ptr::addr_of_mut!(need).cast(),
                d0: ptr::addr_of_mut!(rid).cast(),
                f0: ptr::null_mut(),
                f1: ptr::null_mut(),
                err: &mut *err,
            });
            return_on_error!(err, false);
            let (_, att_first, _, schema) = store_fields(self.store);
            let cols = (*schema).cols;
            self.spec.iosc.n = 0;
            let mut att = -1;
            let mut ok = true;
            loop {
                att = pg_bms_next(need, att);
                if att < 0 {
                    break;
                }
                let ha = (att + FIRST_LOW_INVALID_HEAP_ATT) as i16;
                let sa = if ha > 0 { self.store_att(ha) } else { 0 };
                let leaf = if sa > 0 {
                    *att_first.add(sa as usize)
                } else {
                    -1
                };
                let mut typid = 0u32;
                if ha > 0 {
                    let mut ha_i = c_int::from(ha);
                    sift_pg_ps_plan_op(SiftPgPsPlanOpArgs {
                        op: 10,
                        a0: ptr::addr_of_mut!(rid).cast(),
                        b0: ptr::addr_of_mut!(typid).cast(),
                        c0: ptr::addr_of_mut!(ha_i).cast(),
                        d0: ptr::null_mut(),
                        f0: ptr::null_mut(),
                        f1: ptr::null_mut(),
                        err: &mut *err,
                    });
                    if has_err(err) {
                        ok = false;
                        break;
                    }
                }
                if leaf < 0
                    || self.spec.iosc.n as usize == SORT_IOS_MAX
                    || !sift_f2_agg::proj::sort_ios_type_ok(typid)
                    || !(*self.cols.col.add(leaf as usize)).usable
                {
                    ok = false;
                    break;
                }
                if !self.ix.is_null() {
                    let cd = &*cols.add(leaf as usize);
                    let value_lanes = if cd.lanes > 1 { cd.lanes - 1 } else { 1 };
                    if value_lanes != 1 {
                        ok = false;
                        break;
                    }
                }
                let k = self.spec.iosc.n as usize;
                self.spec.iosc.att[k] = ha;
                self.spec.iosc.leaf[k] = leaf as i16;
                self.spec.iosc.n += 1;
            }
            pg_bms_free(need);
            if !ok {
                return false;
            }
            (self.spec.norder + pg_list_len(self.keys.cast()) + self.spec.iosc.n)
                <= (self.sh.proj_max_cols as i32) * 2
        }
    }
    pub(super) unsafe fn pick_projection(&self, preds: *const CSiftProjPred) -> bool {
        unsafe {
            let q = build_sort_query(&self.spec, self.store, preds);
            if self.spec.ios {
                for i in 0..(self.spec.iosc.n.max(0) as usize) {
                    if !self.kept[self.spec.iosc.leaf[i] as usize] {
                        return false;
                    }
                }
            }
            let sp_ptr: *const CSiftProjSpec = &self.derived_spec;
            sift_agg_proj_pick_sort(opt_slice(&sp_ptr, 1), 1, &self.cols, &q) == 0
        }
    }
}
