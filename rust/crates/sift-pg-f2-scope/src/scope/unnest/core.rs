use crate::shared::{CSiftStrView, CSiftVec};
use core::ffi::c_void;
use core::slice;
use sift_abi::agg::SVEC_DICT32;
use sift_f2_agg::two_scope::compute_bin_mask;
use sift_f2_agg::unnest::exec::{
    SCMP_EQ, SCMP_NE, XTestConj, XTestEngine, XTestExecPlan, XTestPart, active_elem_range,
    coalesce_active_spans_based, complement_chunk_bits, find_map_dict_code, or_jnull_chunk,
    two_stream_date_bounds, two_stream_trunc_unit_supported, unnest_any_parents_based,
    unnest_any_parents_pair_based,
};
pub use sift_pg_agg_plan::plan::abi::unnest::CSiftTwoBinPred as SiftTwoBinPredC;
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub unsafe fn sift_f2_unnest_bin_mask(
    cut: *const f64,
    bp: *const SiftTwoBinPredC,
    keep: u8,
    mask_out: *mut u8,
) -> bool {
    unsafe {
        if cut.is_null() || bp.is_null() || mask_out.is_null() {
            return false;
        }
        let c = [*cut, *cut.add(1)];
        let pred = &*bp;
        let nc = pred.nclauses.clamp(0, 4) as usize;
        let Some(m) = compute_bin_mask(c, &pred.op[..nc], &pred.val[..nc], pred.is_or, keep) else {
            return false;
        };
        *mask_out = m;
        true
    }
}
pub fn sift_rs_two_stream_date_bounds(
    month_day_min: i64,
    month_day_max: i64,
    iv_month: i32,
    iv_day: i32,
    iv_time: i64,
    lo_out: &mut i64,
    hi_out: &mut i64,
) {
    let (lo, hi) = two_stream_date_bounds(month_day_min, month_day_max, iv_month, iv_day, iv_time);
    *lo_out = lo;
    *hi_out = hi;
}
pub fn sift_rs_two_stream_trunc_unit_ok(name: &[u8], len: usize) -> bool {
    if name.is_empty() || len == 0 {
        return false;
    }
    two_stream_trunc_unit_supported(name)
}
pub unsafe fn sift_rs_unnest_find_map_dict(
    codes: *const u32,
    valid: *const u64,
    lo: u32,
    hi: u32,
    target: u32,
    at_out: &mut u32,
) -> bool {
    if codes.is_null() || valid.is_null() || lo > hi {
        return false;
    }
    if lo == hi {
        *at_out = u32::MAX;
        return true;
    }
    let hi_u = hi as usize;
    let (ok, at) = unsafe {
        find_map_dict_code(
            slice::from_raw_parts(codes, hi_u),
            slice::from_raw_parts(valid, hi_u.div_ceil(64)),
            lo as usize,
            hi_u,
            target,
        )
    };
    *at_out = at;
    ok
}
pub unsafe fn sift_rs_unnest_active_elem_range(
    held: *const u64,
    doc_valid: *const u64,
    offsets: *const u32,
    n_parents: u32,
    lo_out: &mut u32,
    hi_out: &mut u32,
) -> bool {
    unsafe {
        if held.is_null() || offsets.is_null() || n_parents == 0 {
            return false;
        }
        let np = n_parents as usize;
        let pw = np.div_ceil(64);
        let h = slice::from_raw_parts(held, pw);
        let dv = if doc_valid.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(doc_valid, pw))
        };
        let offs = slice::from_raw_parts(offsets, np + 1);
        let Some((lo, hi)) = active_elem_range(h, dv, offs, np) else {
            return false;
        };
        *lo_out = lo;
        *hi_out = hi;
        true
    }
}
pub fn sift_rs_xtest_new(ntests: i32) -> *mut c_void {
    Box::into_raw(Box::new(XTestEngine::new(ntests.max(0) as usize))).cast()
}
pub unsafe fn sift_rs_xtest_drop(ptr: *mut XTestEngine) {
    if !ptr.is_null() {
        drop(unsafe { Box::from_raw(ptr) });
    }
}
pub unsafe fn sift_rs_xtest_item_begin(ptr: *mut XTestEngine, k: i32, stream: i32, nparts: i32) {
    if ptr.is_null() || k < 0 || stream < 0 || nparts <= 0 {
        return;
    }
    let eng = unsafe { &mut *ptr };
    let ku = k as usize;
    if ku >= eng.items.len() {
        return;
    }
    eng.items[ku].stream = stream as usize;
    eng.items[ku].parts = (0..(nparts as usize))
        .map(|_| XTestPart { conj: Vec::new() })
        .collect();
}
#[derive(Debug)]
pub struct SiftRsXtestAddConjArgs {
    pub ptr: *mut XTestEngine,
    pub k: i32,
    pub part_idx: i32,
    pub vcol: i32,
    pub kcol: i32,
    pub op: u32,
    pub is_text: bool,
    pub str_val: *const u8,
    pub str_len: u32,
    pub i64_val: i64,
}
pub unsafe fn sift_rs_xtest_add_conj(
    SiftRsXtestAddConjArgs {
        ptr,
        k,
        part_idx,
        vcol,
        kcol,
        op,
        is_text,
        str_val,
        str_len,
        i64_val,
    }: SiftRsXtestAddConjArgs,
) {
    unsafe {
        if ptr.is_null() || k < 0 || part_idx < 0 || vcol < 0 {
            return;
        }
        let eng = &mut *ptr;
        let (ku, pu) = (k as usize, part_idx as usize);
        if ku >= eng.items.len() || pu >= eng.items[ku].parts.len() {
            return;
        }
        let sv = if is_text && !str_val.is_null() && str_len > 0 {
            (slice::from_raw_parts(str_val, str_len as usize)).to_vec()
        } else {
            Vec::new()
        };
        eng.items[ku].parts[pu].conj.push(XTestConj {
            vcol: vcol as usize,
            kcol: (kcol >= 0).then_some(kcol as usize),
            op,
            is_text,
            str_val: sv,
            i64_val,
            dict_gen: 0,
            nmatch: 0,
            match_code: 0,
            lut: Vec::new(),
        });
    }
}
pub unsafe fn sift_rs_xtest_item_commit(ptr: *mut XTestEngine, k: i32, active: bool) {
    if ptr.is_null() || k < 0 {
        return;
    }
    let eng = unsafe { &mut *ptr };
    let ku = k as usize;
    if ku >= eng.items.len() {
        return;
    }
    if active && !eng.items[ku].active {
        eng.items[ku].active = true;
        eng.nactive += 1;
    } else if !active {
        eng.items[ku].active = false;
        eng.items[ku].parts.clear();
    }
}
pub unsafe fn sift_rs_xtest_nactive(ptr: *const XTestEngine) -> i32 {
    if ptr.is_null() {
        return 0;
    }
    unsafe { (*ptr).nactive as i32 }
}
pub unsafe fn sift_rs_xtest_finalize(ptr: *mut XTestEngine) {
    if !ptr.is_null() {
        unsafe { (*ptr).finalize_plans() };
    }
}
pub unsafe fn sift_rs_xtest_plan(ptr: *const XTestEngine, k: i32) -> XTestExecPlan {
    if ptr.is_null() || k < 0 {
        return XTestExecPlan::EvalSolo;
    }
    let eng = unsafe { &*ptr };
    eng.items
        .get(k as usize)
        .map_or(XTestExecPlan::EvalSolo, |it| it.plan)
}
fn prepare_conj_dict(cj: &mut XTestConj, evs: &[CSiftVec]) {
    unsafe {
        let vvec = &evs[cj.vcol];
        if cj.is_text && vvec.r#type == SVEC_DICT32 && !vvec.dict.is_null() {
            let d = &*vvec.dict.cast::<CSiftGranuleDict>();
            if d.n == 0 {
                cj.prepare_dict(0, &[0], &[], d.gcx_gen);
            } else if !d.off.is_null() {
                let d_offs = slice::from_raw_parts(d.off, d.n as usize + 1);
                let blen = d_offs[d.n as usize] as usize;
                let d_bytes = if !d.bytes.is_null() && blen > 0 {
                    slice::from_raw_parts(d.bytes.cast::<u8>(), blen)
                } else {
                    &[]
                };
                cj.prepare_dict(d.n, d_offs, d_bytes, d.gcx_gen);
            }
        }
    }
}
fn eval_conj_base_ffi<'a>(
    cj: &XTestConj,
    ev: &'a [CSiftVec],
    abs_at: usize,
    cnt: usize,
    bits: &mut [u64; VEC_WORDS],
) -> Option<&'a [u64]> {
    unsafe {
        let nwords = cnt.div_ceil(64);
        let vvec = &ev[cj.vcol];
        let vvalid = if vvec.all_valid || vvec.valid.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(vvec.valid.add(abs_at / 64), nwords))
        };
        let dict = if cj.is_text && vvec.r#type == SVEC_DICT32 && !vvec.dict.is_null() {
            Some(&*vvec.dict.cast::<CSiftGranuleDict>())
        } else {
            None
        };
        if let Some(d) = dict {
            let codes = slice::from_raw_parts(vvec.data.cast::<u32>().add(abs_at), cnt);
            cj.eval_dict_chunk(codes, d.n, vvalid, &mut bits[..nwords]);
        } else if cj.is_text {
            let svs = slice::from_raw_parts(vvec.data.cast::<CSiftStrView>().add(abs_at), cnt);
            let target = cj.str_val.as_slice();
            let want_eq = cj.op == (SCMP_EQ as u32);
            for w in 0..nwords {
                let base = w * 64;
                let lim = (cnt - base).min(64);
                let vw = vvalid.map_or(!0u64, |vv| vv[w]);
                let mut word = 0u64;
                for b in 0..lim {
                    if ((vw >> b) & 1) == 0 {
                        continue;
                    }
                    let bytes = svs[base + b].as_bytes();
                    let eq = bytes == target;
                    if eq == want_eq {
                        word |= 1u64 << b;
                    }
                }
                bits[w] = word;
            }
            let _ = SCMP_NE;
        } else {
            let vals = slice::from_raw_parts(vvec.data.cast::<i64>().add(abs_at), cnt);
            cj.eval_i64_chunk(vals, vvalid, &mut bits[..nwords]);
        }
        vvalid
    }
}
fn apply_kcol_jnull(
    kcol: Option<usize>,
    ev: &[CSiftVec],
    abs_at: usize,
    cnt: usize,
    bits: &mut [u64; VEC_WORDS],
) {
    let Some(kcol) = kcol else {
        return;
    };
    unsafe {
        let nwords = cnt.div_ceil(64);
        let kvec = &ev[kcol];
        let kinds = slice::from_raw_parts(kvec.data.cast::<i64>().add(abs_at), cnt);
        let kvalid = if kvec.all_valid || kvec.valid.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(kvec.valid.add(abs_at / 64), nwords))
        };
        or_jnull_chunk(kinds, kvalid, &mut bits[..nwords]);
    }
}
fn eval_conj_chunk_ffi(
    cj: &XTestConj,
    ev: &[CSiftVec],
    abs_at: usize,
    cnt: usize,
    bits: &mut [u64; VEC_WORDS],
) {
    eval_conj_base_ffi(cj, ev, abs_at, cnt, bits);
    apply_kcol_jnull(cj.kcol, ev, abs_at, cnt, bits);
}
fn xtest_unpack_inputs<'a>(
    ev: *const CSiftVec,
    nev: i32,
    offsets_in: *const u32,
    np: usize,
    held: *const u64,
    doc_valid: *const u64,
) -> (&'a [CSiftVec], &'a [u32], &'a [u64], Option<&'a [u64]>) {
    unsafe {
        let pwords = np.div_ceil(64);
        let evs = slice::from_raw_parts(ev, nev as usize);
        let offs = slice::from_raw_parts(offsets_in, np + 1);
        let held_sl = slice::from_raw_parts(held, VEC_WORDS);
        let dv_sl = if doc_valid.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(doc_valid, pwords))
        };
        (evs, offs, held_sl, dv_sl)
    }
}
pub unsafe fn sift_rs_xtest_eval_item(
    ptr: *mut XTestEngine,
    k: i32,
    ev: *const CSiftVec,
    nev: i32,
    offsets_in: *const u32,
    n_parents: u32,
    held: *const u64,
    doc_valid: *const u64,
    yes_out: *mut u64,
    known_out: *mut u64,
    elems_tested_out: *mut u64,
) -> bool {
    unsafe {
        if ptr.is_null()
            || k < 0
            || ev.is_null()
            || nev <= 0
            || offsets_in.is_null()
            || held.is_null()
            || yes_out.is_null()
            || known_out.is_null()
        {
            return false;
        }
        let eng = &mut *ptr;
        let ku = k as usize;
        if ku >= eng.items.len() || !eng.items[ku].active {
            return false;
        }
        let np = n_parents as usize;
        let pwords = np.div_ceil(64);
        let (evs, offs_in, held_sl, dv_sl) =
            xtest_unpack_inputs(ev, nev, offsets_in, np, held, doc_valid);
        let yes = &mut *yes_out.cast::<[u64; VEC_WORDS]>();
        let known = &mut *known_out.cast::<[u64; VEC_WORDS]>();
        let base = offs_in[0] & !63u32;
        let hi_total = offs_in[np] - base;
        eng.reserve_keep((hi_total as usize).max(1));
        let nparts = eng.items[ku].parts.len();
        let mut prior = [0u64; VEC_WORDS];
        let mut scratch = [0u64; VEC_WORDS];
        let mut tested = 0u64;
        for p in 0..nparts {
            let mut always_false = false;
            for cj in &mut eng.items[ku].parts[p].conj {
                prepare_conj_dict(cj, evs);
                let vvec = &evs[cj.vcol];
                if cj.is_text
                    && vvec.r#type == SVEC_DICT32
                    && !vvec.dict.is_null()
                    && cj.op == (SCMP_EQ as u32)
                    && cj.nmatch == 0
                {
                    always_false = true;
                    break;
                }
            }
            if always_false {
                yes.fill(0);
                if p == 0 {
                    for w in 0..pwords {
                        known[w] = held_sl[w] & dv_sl.map_or(!0u64, |dv| dv[w]);
                    }
                    for slot in known.iter_mut().skip(pwords) {
                        *slot = 0;
                    }
                }
                break;
            }
            let pmask: &[u64] = if p == 0 { held_sl } else { &prior };
            coalesce_active_spans_based(offs_in, base, np, hi_total, pmask, dv_sl, &mut eng.spans);
            let pt = &eng.items[ku].parts[p];
            for &(span_lo, span_hi) in &eng.spans {
                let (mut at, shi) = (span_lo as usize, span_hi as usize);
                while at < shi {
                    let cnt = VEC_LEN.min(shi - at);
                    let nwords = cnt.div_ceil(64);
                    let abs_at = (base as usize) + at;
                    tested += cnt as u64;
                    let mut acc = [0u64; VEC_WORDS];
                    eval_conj_chunk_ffi(&pt.conj[0], evs, abs_at, cnt, &mut acc);
                    for cj in pt.conj.iter().skip(1) {
                        if acc[..nwords].iter().all(|&w| w == 0) {
                            break;
                        }
                        let mut cbits = [0u64; VEC_WORDS];
                        eval_conj_chunk_ffi(cj, evs, abs_at, cnt, &mut cbits);
                        for w in 0..nwords {
                            acc[w] &= cbits[w];
                        }
                    }
                    eng.keep[(at / 64)..(at / 64 + nwords)].copy_from_slice(&acc[..nwords]);
                    at += VEC_LEN;
                }
            }
            unnest_any_parents_based(
                offs_in,
                base,
                np,
                &eng.keep,
                pmask,
                dv_sl,
                yes,
                if p == 0 { known } else { &mut scratch },
            );
            if p + 1 < nparts {
                prior = *yes;
            }
        }
        if !elems_tested_out.is_null() {
            *elems_tested_out = (*elems_tested_out).wrapping_add(tested);
        }
        true
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_xtest_eval_pair(
    ptr: *mut XTestEngine,
    k1: i32,
    k2: i32,
    ev: *const CSiftVec,
    nev: i32,
    offsets_in: *const u32,
    n_parents: u32,
    held: *const u64,
    doc_valid: *const u64,
    yes1_out: *mut u64,
    known1_out: *mut u64,
    yes2_out: *mut u64,
    known2_out: *mut u64,
    elems_tested_out: *mut u64,
) -> bool {
    unsafe {
        if ptr.is_null()
            || k1 < 0
            || k2 < 0
            || ev.is_null()
            || nev <= 0
            || offsets_in.is_null()
            || held.is_null()
            || yes1_out.is_null()
            || known1_out.is_null()
            || yes2_out.is_null()
            || known2_out.is_null()
        {
            return false;
        }
        let eng = &mut *ptr;
        let (ku1, ku2) = (k1 as usize, k2 as usize);
        if ku1 >= eng.items.len()
            || ku2 >= eng.items.len()
            || !eng.items[ku1].active
            || !eng.items[ku2].active
        {
            return false;
        }
        let np = n_parents as usize;
        let (evs, offs_in, held_sl, dv_sl) =
            xtest_unpack_inputs(ev, nev, offsets_in, np, held, doc_valid);
        let yes1 = &mut *yes1_out.cast::<[u64; VEC_WORDS]>();
        let known1 = &mut *known1_out.cast::<[u64; VEC_WORDS]>();
        let yes2 = &mut *yes2_out.cast::<[u64; VEC_WORDS]>();
        let known2 = &mut *known2_out.cast::<[u64; VEC_WORDS]>();
        let base = offs_in[0] & !63u32;
        let hi_total = offs_in[np] - base;
        let elem_cap = (hi_total as usize).max(1);
        eng.reserve_keep(elem_cap);
        eng.reserve_keep2(elem_cap);
        prepare_conj_dict(&mut eng.items[ku1].parts[0].conj[0], evs);
        coalesce_active_spans_based(offs_in, base, np, hi_total, held_sl, dv_sl, &mut eng.spans);
        let cj1 = &eng.items[ku1].parts[0].conj[0];
        let kcol2 = eng.items[ku2].parts[0].conj[0].kcol;
        let mut tested = 0u64;
        for &(span_lo, span_hi) in &eng.spans {
            let (mut at, shi) = (span_lo as usize, span_hi as usize);
            while at < shi {
                let cnt = VEC_LEN.min(shi - at);
                let nwords = cnt.div_ceil(64);
                let abs_at = (base as usize) + at;
                tested += cnt as u64;
                let mut acc1 = [0u64; VEC_WORDS];
                let mut acc2 = [0u64; VEC_WORDS];
                let vvalid = eval_conj_base_ffi(cj1, evs, abs_at, cnt, &mut acc1);
                complement_chunk_bits(&acc1, cnt, vvalid, &mut acc2);
                apply_kcol_jnull(cj1.kcol, evs, abs_at, cnt, &mut acc1);
                apply_kcol_jnull(kcol2, evs, abs_at, cnt, &mut acc2);
                let dst = at / 64;
                eng.keep[dst..(dst + nwords)].copy_from_slice(&acc1[..nwords]);
                eng.keep2[dst..(dst + nwords)].copy_from_slice(&acc2[..nwords]);
                at += VEC_LEN;
            }
        }
        unnest_any_parents_pair_based(
            offs_in,
            base,
            np,
            &eng.keep,
            &eng.keep2,
            held_sl,
            dv_sl,
            yes1,
            yes2,
            known1,
            known2,
        );
        if !elems_tested_out.is_null() {
            *elems_tested_out = (*elems_tested_out).wrapping_add(tested);
        }
        true
    }
}
