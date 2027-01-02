use crate::f2::scope::unnest::core::{
    SiftRsXtestAddConjArgs, sift_rs_xtest_add_conj, sift_rs_xtest_drop, sift_rs_xtest_eval_item,
    sift_rs_xtest_eval_pair, sift_rs_xtest_finalize, sift_rs_xtest_item_begin, sift_rs_xtest_item_commit,
    sift_rs_xtest_nactive, sift_rs_xtest_new, sift_rs_xtest_plan,
};
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::path_recheck;
use crate::f2::scope::unnest::run::{elem_vecs, unnest_materialize_dict_inner};
use crate::shared::{CSiftAggStreamIn, CSiftF2ElemStream, CSiftF2ExtBatch, CSiftVec, CSiftVecParts};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE};
use sift_abi::agg::{SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use sift_abi::{PgList, PgNode};
use sift_f2_agg::unnest::exec::XTestEngine;
use sift_f2_agg::unnest::exec::XTestExecPlan;
use sift_f2_agg::unnest::exec::active_elem_range;
use sift_host::SiftError;
use sift_pg_agg_exec::vexpr::host::equal_by_bytes;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{F_INT2GT, F_INT4GT, F_INT8GT};
fn unpack_elem_var_const(q: Option<&PgNode>) -> Option<(u32, CUNodeInfo, CUNodeInfo, CUNodeInfo, *const c_void)> {
    unsafe {
        let mut ni = CUNodeInfo::default();
        u_pg_node_unpack(q, false, &mut ni);
        if ni.kind != UN_NODE_OPEXPR || ni.i1 != 2 {
            return None;
        }
        let v_node = sift_r3_pg_list_nth(ni.p1.cast::<PgList>().as_ref(), 0).as_ptr();
        let (c_node, mut vi, mut ci) = (ni.p2, CUNodeInfo::default(), CUNodeInfo::default());
        u_pg_node_unpack(v_node.cast::<PgNode>().as_ref(), false, &mut vi);
        u_pg_node_unpack(c_node.cast::<PgNode>().as_ref(), false, &mut ci);
        if vi.kind != UN_NODE_VAR || vi.i1 != UN_INDEX_VAR || ci.kind != UN_NODE_CONST || ci.b1 {
            return None;
        }
        Some((u_pg_get_opcode(ni.oid), ni, vi, ci, c_node))
    }
}
const F_BOOLEQ: u32 = 60;
use crate::abi::consts::{F_INT2EQ, F_INT4EQ};
const INT2_LT_OID: u32 = 64;
const INT4_LT_OID: u32 = 66;
use crate::abi::consts::F_TEXTEQ;
const F_BOOLNE: u32 = 84;
const F_INT2NE: u32 = 145;
const F_INT4NE: u32 = 144;
const F_INT2LE: u32 = 148;
const F_INT4LE: u32 = 149;
const F_INT2GE: u32 = 151;
const F_INT4GE: u32 = 150;
use crate::abi::consts::F_INT8EQ;
use sift_host::pg_consts_shared::F_TEXTNE;
const F_INT8NE: u32 = 468;
const INT8_LT_OID: u32 = 469;
const F_INT8LE: u32 = 471;
const F_INT8GE: u32 = 472;
use sift_pg_agg_plan::plan::abi::unnest::SIFT_ELEM_KIND_JNULL;
pub(crate) struct UnXTestState {
    pub rs: *mut c_void,
    pub ntests: usize,
    pub stream: [usize; UN_XTESTS],
    pub dict_grans: i64,
    pub str_grans: i64,
}
impl Drop for UnXTestState {
    fn drop(&mut self) {
        if !self.rs.is_null() {
            unsafe { sift_rs_xtest_drop(self.rs.cast()) };
            self.rs = ptr::null_mut();
        }
    }
}
struct ParsedConj {
    vcol: c_int,
    kcol: c_int,
    op: u32,
    is_text: bool,
    sv: *const c_char,
    slen: u32,
    ival: i64,
}
fn map_int_cmp_op(fid: u32) -> Option<u32> {
    match fid {
        F_INT2EQ | F_INT4EQ | F_INT8EQ | F_BOOLEQ => Some(SCMP_EQ as u32),
        F_INT2NE | F_INT4NE | F_INT8NE | F_BOOLNE => Some(SCMP_NE as u32),
        INT2_LT_OID | INT4_LT_OID | INT8_LT_OID => Some(SCMP_LT as u32),
        F_INT2LE | F_INT4LE | F_INT8LE => Some(SCMP_LE as u32),
        F_INT2GT | F_INT4GT | F_INT8GT => Some(SCMP_GT as u32),
        F_INT2GE | F_INT4GE | F_INT8GE => Some(SCMP_GE as u32),
        _ => None,
    }
}
crate::scope::leaf::pg_safe_fns! {
fn parse_elem_cmp(q: Option<&PgNode>, st: &CUnStream, allow_kind: bool) -> Result<Option<ParsedConj>, SiftError> {
            let Some((fid, ni, vi, ci, c_node)) = unpack_elem_var_const(q) else {
            return Ok(None);
        };
        let (col, el) = (vi.i2 - UN_VATT_ELEM, &*st.el);
        if col < 0 || col >= el.ncols || (!allow_kind && el.col_kind[col as usize]) {
            return Ok(None);
        }
        if fid == F_TEXTEQ || fid == F_TEXTNE {
            if vi.oid != UN_OID_TEXT
                || ci.oid != UN_OID_TEXT
                || !equal_by_bytes(ni.i2 as u32)?
                || st.etype[col as usize] != SVEC_STRVIEW
            {
                return Ok(None);
            }
            let (mut sp, mut slen) = (ptr::null(), 0u32);
            let (mut m, mut d, mut t, mut fin) = (0, 0, 0, false);
            u_pg_const_extract(
                c_node.cast::<PgNode>().as_ref(),
                0,
                &mut sp,
                &mut slen,
                &mut m,
                &mut d,
                &mut t,
                &mut fin,
            );
            return Ok(Some(ParsedConj {
                vcol: col,
                kcol: -1,
                op: if fid == F_TEXTEQ { SCMP_EQ as u32 } else { SCMP_NE as u32 },
                is_text: true,
                sv: sp,
                slen,
                ival: 0,
            }));
        }
        let Some(op) = map_int_cmp_op(fid) else {
            return Ok(None);
        };
        if st.etype[col as usize] == SVEC_I64 && vi.oid == ci.oid {
            let ival = match ci.oid {
                UN_OID_BOOL => i64::from(ci.val != 0),
                UN_OID_INT2 => i64::from(ci.val as i16),
                UN_OID_INT4 => i64::from(ci.val as i32),
                _ => ci.val as i64,
            };
            return Ok(Some(ParsedConj { vcol: col, kcol: -1, op, is_text: false, sv: ptr::null(), slen: 0, ival }));
        }
        Ok(None)

}
fn parse_jnull_kind(q: Option<&PgNode>, st: &CUnStream) -> Option<c_int> {
            let (fid, _ni, vi, ci, _c_node) = unpack_elem_var_const(q)?;
        if fid != F_INT8EQ || ci.oid != UN_OID_INT8 {
            return None;
        }
        let (col, el) = (vi.i2 - UN_VATT_ELEM, &*st.el);
        if col < 0
            || col >= el.ncols
            || !el.col_kind[col as usize]
            || st.etype[col as usize] != SVEC_I64
            || (ci.val as i64) != SIFT_ELEM_KIND_JNULL
        {
            return None;
        }
        Some(col)

}
fn parse_conjunct(q: Option<&PgNode>, st: &CUnStream) -> Result<Option<ParsedConj>, SiftError> {
            if let Some(cj) = parse_elem_cmp(q, st, true)? {
            return Ok(Some(cj));
        }
        let mut ni = CUNodeInfo::default();
        u_pg_node_unpack(q, false, &mut ni);
        if ni.kind == UN_NODE_BOOLEXPR && ni.i1 == UN_BOOL_OR && ni.i2 == 2 {
            let (a, b) = (
                sift_r3_pg_list_nth(ni.p1.cast::<PgList>().as_ref(), 0).as_ptr(),
                sift_r3_pg_list_nth(ni.p1.cast::<PgList>().as_ref(), 1).as_ptr(),
            );
            let (a_ref, b_ref) = (a.cast::<PgNode>().as_ref(), b.cast::<PgNode>().as_ref());
            if let Some(mut cj) = parse_elem_cmp(a_ref, st, false)? {
                if cj.op == SCMP_NE as u32 {
                    if let Some(kc) = parse_jnull_kind(b_ref, st) {
                        cj.kcol = kc;
                        return Ok(Some(cj));
                    }
                }
            }
            if let Some(mut cj) = parse_elem_cmp(b_ref, st, false)? {
                if cj.op == SCMP_NE as u32 {
                    if let Some(kc) = parse_jnull_kind(a_ref, st) {
                        cj.kcol = kc;
                        return Ok(Some(cj));
                    }
                }
            }
        }
        Ok(None)

}
pub(crate) fn xtest_open_inner(u: &mut CUnRun) -> Result<(), SiftError> {
            let x = &*u.x;
        if u.ntests == 0 || x.test_quals.is_null() {
            return Ok(());
        }
        let nt = u.ntests as usize;
        let rs = sift_rs_xtest_new(u.ntests);
        let mut xt = Box::new(UnXTestState { rs, ntests: nt, stream: [0; UN_XTESTS], dict_grans: 0, str_grans: 0 });
        let mut promoted = [[false; UN_XELEM_COLS]; UN_XSTREAMS];
        for (k, tq) in list_iter_ptr::<c_void>(x.test_quals.cast()).take(u.ntests.max(0) as usize).enumerate() {
            let (parts, ors) = (
                sift_r3_pg_list_nth(tq.cast::<PgList>().as_ref(), 0).as_ptr(),
                sift_r3_pg_list_nth(tq.cast::<PgList>().as_ref(), 2).as_ptr(),
            );
            let spec_xt = &x.test[k];
            let s_idx = spec_xt.stream as usize;
            xt.stream[k] = s_idx;
            let nparts = sift_r3_pg_list_len(parts.cast::<PgList>().as_ref());
            let mut ok =
                spec_xt.dim < 0 && spec_xt.ncmps == 0 && ors.is_null() && !parts.is_null() && nparts > 0 && nparts <= 8;
            if ok {
                sift_rs_xtest_item_begin(xt.rs.cast::<XTestEngine>().as_mut(), k as i32, spec_xt.stream, nparts);
                for (p, quals) in list_iter_ptr::<c_void>(parts.cast()).enumerate() {
                    let q_it = list_iter_ptr::<c_void>(quals.cast());
                    if q_it.len() == 0 {
                        ok = false;
                        break;
                    }
                    for q in q_it {
                        let Some(cj) = parse_conjunct(q.cast::<PgNode>().as_ref(), &u.st[s_idx])? else {
                            ok = false;
                            break;
                        };
                        sift_rs_xtest_add_conj(SiftRsXtestAddConjArgs {
                            ptr: xt.rs.cast(),
                            k: k as i32,
                            part_idx: p as i32,
                            vcol: cj.vcol,
                            kcol: cj.kcol,
                            op: cj.op,
                            is_text: cj.is_text,
                            str_val: cj.sv.cast::<u8>(),
                            str_len: cj.slen,
                            i64_val: cj.ival,
                        });
                    }
                    if !ok {
                        break;
                    }
                }
            }
            sift_rs_xtest_item_commit(xt.rs.cast::<XTestEngine>().as_mut(), k as i32, ok);
            let el_image = (*u.st[s_idx].el).image;
            if ok && !u.table && (spec_xt.stream > 0 || x.row_tests) && el_image == 0 {
                for quals in list_iter_ptr::<c_void>(parts.cast()) {
                    for q in list_iter_ptr::<c_void>(quals.cast()) {
                        if let Some(cj) = parse_conjunct(q.cast::<PgNode>().as_ref(), &u.st[s_idx])? {
                            let vc = cj.vcol as usize;
                            if cj.is_text && !promoted[s_idx][vc] {
                                promoted[s_idx][vc] = true;
                                let st = &mut u.st[s_idx];
                                let col_leaf = (*st.el).col_leaf[vc];
                                for pc in 0..(st.nchild.max(0) as usize) {
                                    if st.child_slot[pc] == cj.vcol && st.ctype[pc] == SVEC_STRVIEW && col_leaf >= 0 {
                                        st.ctype[pc] = SVEC_DICT32;
                                        sift_pg_base::guard::opt_slice_mut(u.ps.group, u.nst.max(0) as usize)[s_idx]
                                            .child[pc]
                                            .vec_type = SVEC_DICT32;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if sift_rs_xtest_nactive(xt.rs.cast::<XTestEngine>().as_ref()) == 0 {
            drop(xt);
            return Ok(());
        }
        sift_rs_xtest_finalize(xt.rs.cast::<XTestEngine>().as_mut());
        u.xtest = Box::into_raw(xt).cast();
        Ok(())

}
pub(crate) fn xtest_close_inner(u: &mut CUnRun) {
            if let Some(xt) = sift_pg_base::guard::take_raw_box(u.xtest.cast::<UnXTestState>()) {
            u.xtest = ptr::null_mut();
            let nact = sift_rs_xtest_nactive(xt.rs.cast::<XTestEngine>().as_ref());
            let msg = format!(
                "sift agg xtest: active={}/{} dict_grans={} str_grans={}",
                nact, xt.ntests, xt.dict_grans, xt.str_grans
            );
            crate::c::sift_host_log(sift_abi::SIFT_LOG_DEBUG1, msg.as_ptr(), msg.len());
            drop(xt);
        }

}
pub(crate) fn xtest_eval_inner(u: &mut CUnRun, b: &CSiftF2ExtBatch, in_arr: &[CSiftAggStreamIn; UN_XSTREAMS]) -> u32 {
            if u.xtest.is_null() {
            return 0;
        }
        let xt = &mut *u.xtest.cast::<UnXTestState>();
        if !u.pull.is_null() {
            let ps = u.source_stats();
            xt.dict_grans = ps.child_dict_granules;
            xt.str_grans = ps.child_str_granules;
        }
        let words = (b.n as usize).div_ceil(64);
        let mut handled = 0u32;
        for k in 0..xt.ntests {
            match sift_rs_xtest_plan(xt.rs.cast::<XTestEngine>().as_ref(), k as i32) {
                XTestExecPlan::PairedWith(_) => continue,
                XTestExecPlan::CopyFrom(prev) => {
                    if ((handled >> prev) & 1) != 0 {
                        for w in 0..words {
                            u.yes[k][w] = u.yes[prev][w];
                            u.known[k][w] = u.known[prev][w];
                        }
                        handled |= 1u32 << k;
                    }
                    continue;
                }
                XTestExecPlan::EvalPair(k2) => {
                    let st = &in_arr[xt.stream[k]];
                    let offs = (*st.lay).offsets;
                    let (y1, y2) = (u.yes[k].as_mut_ptr(), u.yes[k2].as_mut_ptr());
                    let (k1, k2p) = (u.known[k].as_mut_ptr(), u.known[k2].as_mut_ptr());
                    let ok = sift_rs_xtest_eval_pair(
                        xt.rs.cast(),
                        k as i32,
                        k2 as i32,
                        st.ev,
                        UN_XELEM_COLS as i32,
                        offs,
                        u32::from(b.n),
                        u.held.as_ptr(),
                        st.doc_valid,
                        y1,
                        k1,
                        y2,
                        k2p,
                        &raw mut (*u.stats).xtest_elems_tested,
                    );
                    if ok {
                        handled |= (1u32 << k) | (1u32 << k2);
                    }
                    continue;
                }
                XTestExecPlan::EvalSolo => {}
            }
            let st = &in_arr[xt.stream[k]];
            let offs = (*st.lay).offsets;
            let ok = sift_rs_xtest_eval_item(
                xt.rs.cast(),
                k as i32,
                st.ev,
                UN_XELEM_COLS as i32,
                offs,
                u32::from(b.n),
                u.held.as_ptr(),
                st.doc_valid,
                u.yes[k].as_mut_ptr(),
                u.known[k].as_mut_ptr(),
                &raw mut (*u.stats).xtest_elems_tested,
            );
            if ok {
                handled |= 1u32 << k;
            }
        }
        handled

}
pub(crate) fn xtest_materialize_rem(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    ev: &mut [[CSiftVec; UN_XELEM_COLS]; UN_XSTREAMS],
    rem: u32,
) -> Result<(), SiftError> {
            let x = &*u.x;
        let elems = opt_slice(b.elem.cast::<CSiftF2ElemStream>(), u.nst.max(0) as usize);
        for (s, es) in elems.iter().enumerate() {
            let mut need = false;
            for k in 0..(u.ntests.max(0) as usize) {
                if ((rem >> k) & 1) != 0 && x.test[k].stream == s as i32 {
                    need = true;
                }
            }
            if !need {
                continue;
            }
            if es.layout.offsets.is_null() {
                continue;
            }
            let n = usize::from(b.n);
            let doc_valid = (!es.doc_valid.is_null()).then(|| opt_slice(es.doc_valid, n.div_ceil(64)));
            let Some((lo, hi)) = active_elem_range(&u.held, doc_valid, opt_slice(es.layout.offsets, n + 1), n) else {
                continue;
            };
            let nchild = u.st[s].nchild.max(0) as usize;
            for pc in 0..nchild {
                let c = u.st[s].child_slot[pc] as usize;
                if ev[s][c].ty() == SVEC_DICT32 {
                    unnest_materialize_dict_inner(u, s as i32, c as i32, es, lo, hi, &mut ev[s][c])?;
                }
            }
        }
        Ok(())

}
pub(crate) fn decide_tests(u: &mut CUnRun, b: &CSiftF2ExtBatch) -> Result<(), SiftError> {
            let words = (b.n as usize).div_ceil(64);
        MemoryContextReset(u.bcx);
        u.held.fill(0);
        u.failed.fill(0);
        let elems = opt_slice(b.elem.cast::<CSiftF2ElemStream>(), u.nst.max(1) as usize);
        let poison = opt_slice(elems[0].poison, words);
        let mut any_held = 0u64;
        for w in 0..words {
            u.held[w] = u.bs.mask[w] & !poison[w];
            any_held |= u.held[w];
        }
        let nt = u.ntests.max(0) as usize;
        if any_held != 0 {
            let mut ev: [[CSiftVec; UN_XELEM_COLS]; UN_XSTREAMS] = FromZeros::new_zeroed();
            let mut in_arr: [CSiftAggStreamIn; UN_XSTREAMS] = FromZeros::new_zeroed();
            for (s, es) in elems[..(u.nst.max(0) as usize)].iter().enumerate() {
                elem_vecs(u, s, es, &mut ev[s])?;
                in_arr[s] = CSiftAggStreamIn { lay: &es.layout, doc_valid: es.doc_valid, ev: ev[s].as_ptr() };
            }
            path_recheck(u, b);
            let handled = xtest_eval_inner(u, b, &in_arr);
            let rem = ((1u32 << nt) - 1) & !handled;
            if rem != 0 {
                xtest_materialize_rem(u, b, &mut ev, rem)?;
                u_pg_row_tests_eval(u, &in_arr, rem)?;
            }
            let x = &*u.x;
            let bcols = u.batch_cols(b);
            for k in 0..nt {
                let xt = &x.test[k];
                if u.doc_slot[k] >= 0 {
                    let doc = &bcols[u.doc_slot[k] as usize];
                    let dv_sl = opt_slice(doc.valid_mut_ptr(), words);
                    for w in 0..words {
                        let dv = if doc.all_valid { !0u64 } else { dv_sl[w] };
                        u.known[k][w] = u.held[w] & dv;
                    }
                }
                for w in 0..words {
                    let pass = if xt.need == 0 {
                        !0u64
                    } else if xt.need == 1 {
                        u.yes[k][w]
                    } else if xt.nullable {
                        u.known[k][w] & !u.yes[k][w]
                    } else {
                        !u.yes[k][w]
                    };
                    u.failed[w] |= u.held[w] & !pass;
                }
            }
        }
        let x = &*u.x;
        for k in 0..nt {
            if u.flag_used[k] {
                let nullable = x.test[k].nullable;
                let fd = u.flag_data[k];
                let fv_ptr = u.flag_valid[k];
                let fd_sl = sift_pg_base::guard::opt_slice_mut(fd, usize::from(b.n));
                let fv_sl = sift_pg_base::guard::opt_slice_mut(fv_ptr, words);
                for w in 0..words {
                    let kv = if nullable { u.known[k][w] } else { !0u64 };
                    let vm = u.held[w] & kv;
                    fv_sl[w] = vm;
                    let mut bits = vm;
                    let yw = u.yes[k][w];
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        fd_sl[w * 64 + bit] = ((yw >> bit) & 1) as i64;
                    }
                }
                u.flagv[k] = CSiftVec::from_parts(CSiftVecParts {
                    r#type: SVEC_I64,
                    data: fd.cast(),
                    valid: fv_ptr,
                    len: b.n,
                    dense: true,
                    ..Default::default()
                })?;
            }
        }
        Ok(())

}
}
