use crate::f2::scope::unnest::core::{
    SiftRsXtestAddConjArgs, sift_rs_unnest_active_elem_range, sift_rs_xtest_add_conj,
    sift_rs_xtest_drop, sift_rs_xtest_eval_item, sift_rs_xtest_eval_pair, sift_rs_xtest_finalize,
    sift_rs_xtest_item_begin, sift_rs_xtest_item_commit, sift_rs_xtest_nactive, sift_rs_xtest_new,
    sift_rs_xtest_plan,
};
use sift_f2_agg::unnest::exec::XTestExecPlan;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::path_recheck;
use crate::f2::scope::unnest::run::{elem_vecs, unnest_materialize_dict_inner};
use crate::host::sift_f2_pull_stats;
use crate::shared::{CSiftAggStreamIn, CSiftF2ElemStream, CSiftF2ExtBatch, CSiftVec};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE};
use sift_abi::agg::{SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
unsafe fn unpack_elem_var_const(
    q: *const c_void,
) -> Option<(u32, CUNodeInfo, CUNodeInfo, CUNodeInfo, *const c_void)> {
    unsafe {
        let mut ni = CUNodeInfo::default();
        u_pg_node_unpack(q, false, &mut ni);
        if ni.kind != UN_NODE_OPEXPR || ni.i1 != 2 {
            return None;
        }
        let v_node = sift_r3_pg_list_nth(ni.p1.cast(), 0);
        let (c_node, mut vi, mut ci) = (ni.p2, CUNodeInfo::default(), CUNodeInfo::default());
        u_pg_node_unpack(v_node, false, &mut vi);
        u_pg_node_unpack(c_node, false, &mut ci);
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
const F_INT2GT: u32 = 146;
const F_INT4GT: u32 = 147;
const F_INT2LE: u32 = 148;
const F_INT4LE: u32 = 149;
const F_INT2GE: u32 = 151;
const F_INT4GE: u32 = 150;
const F_TEXTNE: u32 = 157;
use crate::abi::consts::F_INT8EQ;
const F_INT8NE: u32 = 468;
const INT8_LT_OID: u32 = 469;
const F_INT8GT: u32 = 470;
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
unsafe fn parse_elem_cmp(q: *const c_void, st: &CUnStream, allow_kind: bool) -> Option<ParsedConj> {
    unsafe {
        let (fid, ni, vi, ci, c_node) = unpack_elem_var_const(q)?;
        let (col, el) = (vi.i2 - UN_VATT_ELEM, &*st.el);
        if col < 0 || col >= el.ncols || (!allow_kind && el.col_kind[col as usize]) {
            return None;
        }
        if fid == F_TEXTEQ || fid == F_TEXTNE {
            if vi.oid != UN_OID_TEXT
                || ci.oid != UN_OID_TEXT
                || !sift_text_bytes_equal(ni.i2 as u32)
                || st.etype[col as usize] != SVEC_STRVIEW
            {
                return None;
            }
            let (mut sp, mut slen) = (ptr::null(), 0u32);
            let (mut m, mut d, mut t, mut fin) = (0, 0, 0, false);
            u_pg_const_extract(
                c_node, 0, &mut sp, &mut slen, &mut m, &mut d, &mut t, &mut fin,
            );
            return Some(ParsedConj {
                vcol: col,
                kcol: -1,
                op: if fid == F_TEXTEQ {
                    SCMP_EQ as u32
                } else {
                    SCMP_NE as u32
                },
                is_text: true,
                sv: sp,
                slen,
                ival: 0,
            });
        }
        let op = map_int_cmp_op(fid)?;
        if st.etype[col as usize] == SVEC_I64 && vi.oid == ci.oid {
            let ival = match ci.oid {
                UN_OID_BOOL => i64::from(ci.val != 0),
                UN_OID_INT2 => i64::from(ci.val as i16),
                UN_OID_INT4 => i64::from(ci.val as i32),
                _ => ci.val as i64,
            };
            return Some(ParsedConj {
                vcol: col,
                kcol: -1,
                op,
                is_text: false,
                sv: ptr::null(),
                slen: 0,
                ival,
            });
        }
        None
    }
}
unsafe fn parse_jnull_kind(q: *const c_void, st: &CUnStream) -> Option<c_int> {
    unsafe {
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
}
unsafe fn parse_conjunct(q: *const c_void, st: &CUnStream) -> Option<ParsedConj> {
    unsafe {
        if let Some(cj) = parse_elem_cmp(q, st, true) {
            return Some(cj);
        }
        let mut ni = CUNodeInfo::default();
        u_pg_node_unpack(q, false, &mut ni);
        if ni.kind == UN_NODE_BOOLEXPR && ni.i1 == UN_BOOL_OR && ni.i2 == 2 {
            let (a, b) = (
                sift_r3_pg_list_nth(ni.p1.cast(), 0),
                sift_r3_pg_list_nth(ni.p1.cast(), 1),
            );
            if let Some(mut cj) = parse_elem_cmp(a, st, false) {
                if cj.op == SCMP_NE as u32 {
                    if let Some(kc) = parse_jnull_kind(b, st) {
                        cj.kcol = kc;
                        return Some(cj);
                    }
                }
            }
            if let Some(mut cj) = parse_elem_cmp(b, st, false) {
                if cj.op == SCMP_NE as u32 {
                    if let Some(kc) = parse_jnull_kind(a, st) {
                        cj.kcol = kc;
                        return Some(cj);
                    }
                }
            }
        }
        None
    }
}
pub(crate) fn xtest_open_inner(u: &mut CUnRun) {
    unsafe {
        let x = &*u.x;
        if u.ntests == 0 || x.test_quals.is_null() {
            return;
        }
        let nt = u.ntests as usize;
        let rs = sift_rs_xtest_new(u.ntests);
        let mut xt = Box::new(UnXTestState {
            rs,
            ntests: nt,
            stream: [0; UN_XTESTS],
            dict_grans: 0,
            str_grans: 0,
        });
        let mut promoted = [[false; UN_XELEM_COLS]; UN_XSTREAMS];
        let tq_len = sift_r3_pg_list_len(x.test_quals.cast()).min(u.ntests);
        for k in 0..(tq_len as usize) {
            let tq = sift_r3_pg_list_nth(x.test_quals.cast(), k as i32);
            let (parts, ors) = (
                sift_r3_pg_list_nth(tq.cast(), 0),
                sift_r3_pg_list_nth(tq.cast(), 2),
            );
            let spec_xt = &x.test[k];
            let s_idx = spec_xt.stream as usize;
            xt.stream[k] = s_idx;
            let nparts = sift_r3_pg_list_len(parts.cast());
            let mut ok = spec_xt.dim < 0
                && spec_xt.ncmps == 0
                && ors.is_null()
                && !parts.is_null()
                && nparts > 0
                && nparts <= 8;
            if ok {
                sift_rs_xtest_item_begin(xt.rs.cast(), k as i32, spec_xt.stream, nparts);
                for p in 0..nparts {
                    let quals = sift_r3_pg_list_nth(parts.cast(), p);
                    let nq = sift_r3_pg_list_len(quals.cast());
                    if nq == 0 {
                        ok = false;
                        break;
                    }
                    for qi in 0..nq {
                        let q = sift_r3_pg_list_nth(quals.cast(), qi);
                        let Some(cj) = parse_conjunct(q, &u.st[s_idx]) else {
                            ok = false;
                            break;
                        };
                        sift_rs_xtest_add_conj(SiftRsXtestAddConjArgs {
                            ptr: xt.rs.cast(),
                            k: k as i32,
                            part_idx: p,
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
            sift_rs_xtest_item_commit(xt.rs.cast(), k as i32, ok);
            let el_image = (*u.st[s_idx].el).image;
            if ok && !u.table && (spec_xt.stream > 0 || x.row_tests) && el_image == 0 {
                for p in 0..nparts {
                    let quals = sift_r3_pg_list_nth(parts.cast(), p);
                    let nq = sift_r3_pg_list_len(quals.cast());
                    for qi in 0..nq {
                        let q = sift_r3_pg_list_nth(quals.cast(), qi);
                        if let Some(cj) = parse_conjunct(q, &u.st[s_idx]) {
                            let vc = cj.vcol as usize;
                            if cj.is_text && !promoted[s_idx][vc] {
                                promoted[s_idx][vc] = true;
                                let st = &mut u.st[s_idx];
                                let col_leaf = (*st.el).col_leaf[vc];
                                for pc in 0..(st.nchild.max(0) as usize) {
                                    if st.child_slot[pc] == cj.vcol
                                        && st.ctype[pc] == SVEC_STRVIEW
                                        && col_leaf >= 0
                                    {
                                        st.ctype[pc] = SVEC_DICT32;
                                        (*u.ps.group.add(s_idx)).child[pc].vec_type = SVEC_DICT32;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if sift_rs_xtest_nactive(xt.rs.cast()) == 0 {
            drop(xt);
            return;
        }
        sift_rs_xtest_finalize(xt.rs.cast());
        u.xtest = Box::into_raw(xt).cast();
    }
}
pub(crate) fn xtest_close_inner(u: &mut CUnRun) {
    if !u.xtest.is_null() {
        let xt = unsafe { Box::from_raw(u.xtest.cast::<UnXTestState>()) };
        u.xtest = ptr::null_mut();
        let nact = unsafe { sift_rs_xtest_nactive(xt.rs.cast()) };
        let msg = format!(
            "sift agg xtest: active={}/{} dict_grans={} str_grans={}",
            nact, xt.ntests, xt.dict_grans, xt.str_grans
        );
        unsafe { crate::c::sift_host_log(sift_abi::SIFT_LOG_DEBUG1, msg.as_ptr(), msg.len()) };
        drop(xt);
    }
}
pub(crate) fn xtest_eval_inner(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    in_arr: &[CSiftAggStreamIn; UN_XSTREAMS],
) -> u32 {
    unsafe {
        if u.xtest.is_null() {
            return 0;
        }
        let xt = &mut *u.xtest.cast::<UnXTestState>();
        if !u.pull.is_null() {
            let ps = &*sift_f2_pull_stats(u.pull).cast::<CUnPullStats>();
            xt.dict_grans = ps.child_dict_granules;
            xt.str_grans = ps.child_str_granules;
        }
        let words = (b.n as usize).div_ceil(64);
        let mut handled = 0u32;
        for k in 0..xt.ntests {
            match sift_rs_xtest_plan(xt.rs.cast(), k as i32) {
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
                    let yes_ptr = u.yes.as_mut_ptr();
                    let known_ptr = u.known.as_mut_ptr();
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
                        (*yes_ptr.add(k)).as_mut_ptr(),
                        (*known_ptr.add(k)).as_mut_ptr(),
                        (*yes_ptr.add(k2)).as_mut_ptr(),
                        (*known_ptr.add(k2)).as_mut_ptr(),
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
}
pub(crate) unsafe fn xtest_materialize_rem(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    ev: &mut [[CSiftVec; UN_XELEM_COLS]; UN_XSTREAMS],
    rem: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let x = &*u.x;
        for s in 0..(u.nst.max(0) as usize) {
            let mut need = false;
            for k in 0..(u.ntests.max(0) as usize) {
                if ((rem >> k) & 1) != 0 && x.test[k].stream == s as i32 {
                    need = true;
                }
            }
            if !need {
                continue;
            }
            let es = &*b.elem.cast::<CSiftF2ElemStream>().add(s);
            let (mut lo, mut hi) = (0u32, 0u32);
            let has = sift_rs_unnest_active_elem_range(
                u.held.as_ptr(),
                es.doc_valid,
                es.layout.offsets,
                u32::from(b.n),
                &mut lo,
                &mut hi,
            );
            if !has {
                continue;
            }
            let nchild = u.st[s].nchild.max(0) as usize;
            for pc in 0..nchild {
                let c = u.st[s].child_slot[pc] as usize;
                if ev[s][c].r#type == SVEC_DICT32 {
                    crate::try_status!(crate::status_of(
                        err,
                        unnest_materialize_dict_inner(
                            u,
                            s as i32,
                            c as i32,
                            es,
                            lo,
                            hi,
                            &mut ev[s][c]
                        )
                    ));
                }
            }
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn decide_tests(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let words = (b.n as usize).div_ceil(64);
        MemoryContextReset(u.bcx);
        u.held.fill(0);
        u.failed.fill(0);
        let es0 = &*b.elem.cast::<CSiftF2ElemStream>();
        let mut any_held = 0u64;
        for w in 0..words {
            u.held[w] = u.bs.mask[w] & !*es0.poison.add(w);
            any_held |= u.held[w];
        }
        let nt = u.ntests.max(0) as usize;
        if any_held != 0 {
            let mut ev: [[CSiftVec; UN_XELEM_COLS]; UN_XSTREAMS] = FromZeros::new_zeroed();
            let mut in_arr: [CSiftAggStreamIn; UN_XSTREAMS] = FromZeros::new_zeroed();
            for s in 0..(u.nst.max(0) as usize) {
                let es = &*b.elem.cast::<CSiftF2ElemStream>().add(s);
                crate::try_status!(elem_vecs(u, s, es, &mut ev[s], err));
                in_arr[s] = CSiftAggStreamIn {
                    lay: &es.layout,
                    doc_valid: es.doc_valid,
                    ev: ev[s].as_ptr(),
                };
            }
            path_recheck(u, b);
            let handled = xtest_eval_inner(u, b, &in_arr);
            let rem = ((1u32 << nt) - 1) & !handled;
            if rem != 0 {
                crate::try_status!(xtest_materialize_rem(u, b, &mut ev, rem, err));
                crate::try_status!(crate::status_of(
                    err,
                    u_pg_row_tests_eval(u, in_arr.as_ptr(), rem)
                ));
            }
            let x = &*u.x;
            for k in 0..nt {
                let xt = &x.test[k];
                if u.doc_slot[k] >= 0 {
                    let doc = &*b.col.add(u.doc_slot[k] as usize);
                    for w in 0..words {
                        let dv = if doc.all_valid {
                            !0u64
                        } else {
                            *doc.valid.add(w)
                        };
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
                for w in 0..words {
                    let kv = if nullable { u.known[k][w] } else { !0u64 };
                    let vm = u.held[w] & kv;
                    *fv_ptr.add(w) = vm;
                    let mut bits = vm;
                    let yw = u.yes[k][w];
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        *fd.add(w * 64 + bit) = ((yw >> bit) & 1) as i64;
                    }
                }
                let mut fv = CSiftVec::default();
                fv.data = fd.cast();
                fv.valid = fv_ptr;
                fv.len = b.n;
                fv.dense = true;
                fv.r#type = SVEC_I64;
                u.flagv[k] = fv;
            }
        }
        SiftStatus::Ok
    })
}
