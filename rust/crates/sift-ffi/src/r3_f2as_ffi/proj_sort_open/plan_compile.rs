//! SortSpec packing/unpacking, qual compilation, and index-only scan compilation
//! for `proj/sort_plan.c` Rust cutover.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::pg::BOOLOID;

use super::plan::{
    CPgSortShape, CSortSpec, SAGG_P_MAX, SCAN_KEY_SIZE, SIFT_PROJ_NAME_LEN, SORT_RESIDUAL_MAX_ROWS,
    SORT_RESIDUAL_SEL_MIN, SortPlanCtx, build_sort_query, sift_pg_ps_key_init,
    sift_pg_ps_pack_ints, sift_pg_ps_plan_op, store_fields,
};
use crate::agg_exec_f2_ffi::f2_proj::{CSiftProjPred, CSiftProjSpec, sift_agg_proj_pick_sort};
use crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CPgNodeView;
use crate::f2e_f2agg_ffi::preagg_core_ffi::host::{
    has_err, pg_alloc_cur, pg_bms_free, pg_bms_next, pg_list_append_ptr, pg_list_len, pg_list_nth,
    pg_list_nth_int, sift_host_current_mcxt, sift_pg_pp_call_c, sift_pg_pp_expr_leaf,
    sift_pg_pp_list_bms, sift_pg_pp_node_view,
};
use crate::r3_f2as_ffi::proj_ctx_key::sift_r3_rs_proj_pred_of_key;
use crate::r3_f2as_ffi::proj_sort_ios::{SORT_IOS_MAX, sift_agg_sort_ios_type};
use sift_f2_agg::scan::scan_plan::sort_plan_residual_read_rows;

const SK_ISNULL: c_int = 0x0001;
const SK_SEARCHARRAY: c_int = 0x0020;
const SK_SEARCHNULL: c_int = 0x0040;
const SK_SEARCHNOTNULL: c_int = 0x0080;
const BT_EQUAL_STRATEGY: c_int = 3;
const BOOLEAN_EQUAL_OPERATOR: u32 = 91;
const PARAM_EXTERN: c_int = 0;
const FIRST_LOW_INVALID_HEAP_ATT: c_int = -7;

#[inline]
pub(super) unsafe fn rel_descr(rel: *mut c_void, err: *mut SiftErrBuf) -> *const c_void {
    let mut td: *const c_void = ptr::null();
    // SAFETY: guarded `RelationGetDescr`.
    unsafe {
        sift_pg_pp_call_c(
            55,
            rel,
            ptr::addr_of_mut!(td).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            0,
            err,
        );
    }
    td
}

pub(super) unsafe fn pack_sort_spec(
    s: &CSortSpec,
    keys: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut ints =
        Vec::with_capacity(5 + (s.norder as usize) * 7 + 1 + (s.iosc.n as usize) * 2 + 1);
    ints.push(c_int::from(s.table));
    ints.push(s.indexoid as c_int);
    ints.push(c_int::from(s.residual));
    ints.push(s.norder);
    ints.push(c_int::from(s.ios));
    for i in 0..(s.norder.max(0) as usize) {
        ints.push(s.order_att[i]);
        ints.push(c_int::from(s.heap_att[i]));
        ints.push(s.sortop[i] as c_int);
        ints.push(s.collid[i] as c_int);
        ints.push(c_int::from(s.desc[i]));
        ints.push(c_int::from(s.nulls_first[i]));
        ints.push(c_int::from(s.notnull[i]));
    }
    ints.push(s.iosc.n);
    for i in 0..(s.iosc.n.max(0) as usize) {
        ints.push(c_int::from(s.iosc.att[i]));
        ints.push(c_int::from(s.iosc.leaf[i]));
    }
    ints.push(s.derivedoid as c_int);
    // SAFETY: guarded PG List construction.
    unsafe {
        sift_pg_ps_pack_ints(
            ints.as_ptr(),
            ints.len() as c_int,
            keys,
            s.proj.as_ptr(),
            s.limit_expr,
            s.offset_expr,
            err,
        )
    }
}

pub(super) unsafe fn unpack_sort_spec(l: *const c_void, _err: *mut SiftErrBuf) -> *mut CSortSpec {
    // SAFETY: reads `custom_private` 5-element PG List via `sift_pt_list_dispatch` + `strVal`.
    unsafe {
        let ints = pg_list_nth(l, 0);
        let s = pg_alloc_cur(size_of::<CSortSpec>(), true).cast::<CSortSpec>();
        let sr = &mut *s;
        let mut at = 0;
        let mut next_i = || {
            let v = pg_list_nth_int(ints, at);
            at += 1;
            v
        };
        sr.table = next_i() != 0;
        sr.indexoid = next_i() as u32;
        sr.residual = next_i() != 0;
        sr.norder = next_i();
        sr.ios = next_i() != 0;
        sr.key_list = pg_list_nth(l, 1);
        sr.limit_expr = pg_list_nth(l, 3);
        sr.offset_expr = pg_list_nth(l, 4);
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
        let pstr = sift_pg_pp_list_bms(8, pg_list_nth(l, 2), 0, 0, ptr::null_mut()) as usize
            as *const c_char;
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
    let mut v: CPgNodeView = unsafe { core::mem::zeroed() };
    // SAFETY: non-throwing node view.
    unsafe { sift_pg_pp_node_view(n, strip, &mut v) };
    v
}

#[inline]
unsafe fn ps_rel_var(relid: c_int, n: *const c_void) -> Option<(i16, u32)> {
    // SAFETY: non-throwing node view.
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
    // SAFETY: guarded PG RestrictInfo and operator inspection.
    unsafe {
        let mut clause: *mut c_void = ptr::null_mut();
        let clean = sift_pg_ps_plan_op(
            6,
            ri,
            ptr::addr_of_mut!(clause).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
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
            let mut ints = [att, BT_EQUAL_STRATEGY, typid as c_int, 0, nf, 0];
            sift_pg_ps_plan_op(
                9,
                ptr::null_mut(),
                ptr::null_mut(),
                ints.as_mut_ptr().cast(),
                ptr::from_mut(key_out).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            );
            if has_err(err) {
                return -1;
            }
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
        } else if cv.kind == 1 && pg_list_len(cv.args) == 2 {
            let mut l0 = pg_list_nth(cv.args, 0).cast_const();
            let mut r0 = pg_list_nth(cv.args, 1).cast_const();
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
                    ptr::null_mut(),
                    err,
                );
                if has_err(err) {
                    return -1;
                }
            }
            (op, cv.collid, l0, r0, 0, false)
        } else if cv.kind == 2 && cv.flag && pg_list_len(cv.args) == 2 {
            (
                cv.opno,
                cv.collid,
                pg_list_nth(cv.args, 0).cast_const(),
                pg_list_nth(cv.args, 1).cast_const(),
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
            let pok = sift_pg_ps_plan_op(
                7,
                r.cast_mut(),
                ptr::null_mut(),
                tmp.as_mut_ptr().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            );
            if has_err(err) {
                return -1;
            }
            if !pok {
                return 0;
            }
            r_typid = tmp[1] as u32;
        }
        let att = ctx.store_att(ha);
        if att <= 0 || *att_first.add(att as usize) < 0 {
            return 0;
        }
        let mut opinfo = [opno as c_int, 0, 0];
        let st_ok = sift_pg_ps_plan_op(
            8,
            ptr::null_mut(),
            ptr::null_mut(),
            opinfo.as_mut_ptr().cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
        if has_err(err) {
            return -1;
        }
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
                ptr::null_mut(),
                err,
            );
            if has_err(err) {
                return -1;
            }
        }
        let mut ints = [att, st, sub as c_int, collid as c_int, fl, func];
        sift_pg_ps_plan_op(
            9,
            ptr::null_mut(),
            r.cast_mut(),
            ints.as_mut_ptr().cast(),
            ptr::from_mut(key_out).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
        if has_err(err) {
            return -1;
        }
        *att_out = att;
        let _ = &mut opno;
        1
    }
}

impl SortPlanCtx {
    pub(super) unsafe fn compile_quals(&mut self, err: *mut SiftErrBuf) -> bool {
        // SAFETY: guarded PG qual extraction.
        unsafe {
            let (_, att_first, _, _) = store_fields(self.store);
            let owner_td = rel_descr(self.owner, err);
            if has_err(err) {
                return false;
            }
            let mut residual: *mut c_void = ptr::null_mut();
            let nri = pg_list_len(self.sh.baserestrictinfo);
            for i in 0..nri {
                let ri = pg_list_nth(self.sh.baserestrictinfo, i);
                let mut k: *mut c_void = ptr::null_mut();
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
                            err,
                        );
                        if has_err(err) {
                            return false;
                        }
                        let mut pred: CSiftProjPred = core::mem::zeroed();
                        let mut ok_p = false;
                        sift_r3_rs_proj_pred_of_key(
                            self.store,
                            owner_td.cast_mut(),
                            sk.as_ptr().cast(),
                            &mut pred,
                            sift_host_current_mcxt().cast(),
                            &mut ok_p,
                            err,
                        );
                        if has_err(err) {
                            return false;
                        }
                        if ok_p {
                            self.keys = pg_list_append_ptr(self.keys, k, err);
                            if has_err(err) {
                                return false;
                            }
                            accepted = true;
                        }
                    }
                }
                if !accepted {
                    let implied = sift_pg_ps_plan_op(
                        0,
                        self.derived,
                        self.ix,
                        ri,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        err,
                    );
                    if has_err(err) {
                        return false;
                    }
                    if !implied {
                        residual = pg_list_append_ptr(residual, ri, err);
                        if has_err(err) {
                            return false;
                        }
                    }
                }
            }
            if pg_list_len(self.keys) as usize > SAGG_P_MAX {
                return false;
            }
            self.spec.residual = !residual.is_null();
            let mut res_sel = 1.0f64;
            if self.spec.residual {
                sift_pg_ps_plan_op(
                    1,
                    self.root,
                    residual,
                    self.rel,
                    ptr::null_mut(),
                    &mut res_sel,
                    ptr::null_mut(),
                    err,
                );
                if has_err(err) {
                    return false;
                }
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
        // SAFETY: guarded PG varattno extraction.
        unsafe {
            let mut need: *mut c_void = ptr::null_mut();
            let mut rid: u32 = 0;
            sift_pg_ps_plan_op(
                2,
                self.root,
                self.rel,
                ptr::addr_of_mut!(need).cast(),
                ptr::addr_of_mut!(rid).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            );
            if has_err(err) {
                return false;
            }
            let (_, att_first, _, schema) = store_fields(self.store);
            let cols = (*schema)
                .cols
                .cast::<crate::f2_part_l0_ffi::zone_verdict::SiftColDef>();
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
                    sift_pg_ps_plan_op(
                        10,
                        ptr::addr_of_mut!(rid).cast(),
                        ptr::addr_of_mut!(typid).cast(),
                        ptr::addr_of_mut!(ha_i).cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        err,
                    );
                    if has_err(err) {
                        ok = false;
                        break;
                    }
                }
                if leaf < 0
                    || self.spec.iosc.n as usize == SORT_IOS_MAX
                    || !sift_agg_sort_ios_type(typid)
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
            (self.spec.norder + pg_list_len(self.keys) + self.spec.iosc.n)
                <= (self.sh.proj_max_cols as c_int) * 2
        }
    }

    pub(super) unsafe fn pick_projection(&self, preds: *const CSiftProjPred) -> bool {
        // SAFETY: calls Rust `sift_agg_proj_pick_sort`.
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
            sift_agg_proj_pick_sort(&sp_ptr, 1, &self.cols, &q) == 0
        }
    }
}

pub(super) fn _keep_shape_import(_: &CPgSortShape) {}
