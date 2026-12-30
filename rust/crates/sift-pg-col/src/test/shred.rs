use crate::host::f2_store::sift_rs_shred_spec_parse;
use crate::host::table::sift_cdict_str;
use crate::host::types::{CSiftShredColDef, CSiftShredSpec};
use crate::pg_prim::{
    sift_cpg_cstr_to_text, sift_cpg_mcxt_current, sift_cpg_palloc, sift_cpg_srf_init, sift_cpg_srf_put,
};
use crate::shred::abi::{
    CSiftShred, CSiftShredLimits, CSiftShredVal, SIFT_SHRED_ASTEXT, SIFT_SHRED_BOOL, SIFT_SHRED_FLOAT4,
    SIFT_SHRED_FLOAT8, SIFT_SHRED_MAP, SIFT_SHRED_NO_KEY, SIFT_SHRED_SKIP, SIFT_SHRED_TEXT, SIFT_SHRED_VALUE,
    is_textual,
};
use crate::shred::exports::{
    sift_rs_shred_begin, sift_rs_shred_create, sift_rs_shred_enter, sift_rs_shred_finish, sift_rs_shred_key,
    sift_shred_expand_parents, sift_shred_free, sift_shred_in_row, sift_shred_leave, sift_shred_pay,
};
use crate::shred::host::sift_shred_pay_jsonb;
use crate::shred::pg::{sift_rs_shred_jsonb, sift_rs_shred_value_rc};
use crate::shred::recheck::{sift_rs_shred_recheck_create, sift_shred_recheck_begin};
use core::cmp::Ordering;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::float::f8_order;
use sift_abi::{HostCallInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_sys::pg::{double_to_shortest_decimal_buf, float_to_shortest_decimal_buf};
const STATE_NAMES: [&str; 4] = ["absent", "null", "value", "overflow"];
use crate::common::{SRC_JSONCAST, SRC_TEXTIO};
unsafe extern "C" {
    fn sift_cpg_errdata_msg(edata: *const sift_abi::PgErrorData) -> *const c_char;
}
fn state_counts(states: &[u8]) -> [u32; 4] {
    let mut counts = [0; 4];
    states.iter().for_each(|&state| counts[usize::from(state & 3)] += 1);
    counts
}
fn value_bounds<T: Copy>(states: &[u8], vals: &[T], order: impl Fn(T, T) -> Ordering) -> Option<(T, T)> {
    let set = states.iter().zip(vals).filter(|&(&state, _)| state == SIFT_SHRED_VALUE).map(|(_, &val)| val);
    set.map(|val| (val, val)).reduce(|(lo, hi), (val, _)| {
        (if order(val, lo).is_lt() { val } else { lo }, if order(val, hi).is_gt() { val } else { hi })
    })
}
fn fmt_f64_pg(v: f64) -> String {
    unsafe {
        let mut buf = [0u8; 32];
        double_to_shortest_decimal_buf(v, buf.as_mut_ptr().cast());
        CStr::from_ptr(buf.as_ptr().cast()).to_string_lossy().into_owned()
    }
}
fn fmt_f32_pg(v: f32) -> String {
    unsafe {
        let mut buf = [0u8; 32];
        float_to_shortest_decimal_buf(v, buf.as_mut_ptr().cast());
        CStr::from_ptr(buf.as_ptr().cast()).to_string_lossy().into_owned()
    }
}
fn render_value(sh: &CSiftShred, cd: &CSiftShredColDef, v: &CSiftShredVal) -> String {
    unsafe {
        match cd.ty {
            SIFT_SHRED_BOOL => if v.i != 0 { "true" } else { "false" }.to_owned(),
            SIFT_SHRED_FLOAT4 => fmt_f32_pg(v.f as f32),
            SIFT_SHRED_FLOAT8 => fmt_f64_pg(v.f),
            SIFT_SHRED_TEXT | SIFT_SHRED_ASTEXT => {
                let s =
                    sift_pg_base::guard::opt_slice(sh.doc.text.cast::<u8>().add(v.s.off as usize), v.s.len as usize);
                String::from_utf8_lossy(s).into_owned()
            }
            _ => format!("{}", v.i),
        }
    }
}
fn text_datum(s: &str) -> Result<usize, SiftError> {
    sift_pg_base::guard::host_out(0usize, |output, eb| unsafe {
        sift_cpg_cstr_to_text(s.as_ptr().cast(), s.len() as c_int, output, eb)
    })
}
fn put_shred_row(
    rsi: *mut sift_pg_base::sys::pg::ReturnSetInfo,
    kind: &str,
    path: &str,
    pos: (i32, i32),
    key: Option<&str>,
    state: &str,
    val: Option<&str>,
) -> Result<(), SiftError> {
    let (parent, ord) = pos;
    let nulls = [false, false, parent < 0, ord < 0, key.is_none(), false, val.is_none()];
    let vals = [
        text_datum(kind)?,
        text_datum(path)?,
        (parent as isize) as usize,
        (ord as isize) as usize,
        match key {
            Some(k) => text_datum(k)?,
            None => 0,
        },
        text_datum(state)?,
        match val {
            Some(v) => text_datum(v)?,
            None => 0,
        },
    ];
    unsafe { host_result!(sift_cpg_srf_put(rsi.cast(), vals.as_ptr(), nulls.as_ptr())) }
}
fn parse_spec(spec_text: *const c_char) -> Result<*mut CSiftShredSpec, SiftError> {
    sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        sift_rs_shred_spec_parse(spec_text, false, output, eb)
    })
}
pub unsafe fn sift_rs_test_shred(
    fcinfo: &HostCallInfo,
    jb: *const c_void,
    spec_text: *const c_char,
    max_elems: u32,
    max_bytes: u32,
) -> Result<(), SiftError> {
    unsafe {
        let spec = parse_spec(spec_text)?;
        let lim = CSiftShredLimits { max_elems, max_bytes, max_keys: 0 };
        let mut sh = ptr::null_mut();
        sift_rs_shred_create(spec, &lim, false, &mut sh)?;
        let mut rsi = ptr::null_mut();
        let res = (|| -> Result<(), SiftError> {
            host_result!(sift_cpg_srf_init(fcinfo.as_ptr(), &mut rsi))?;
            sift_rs_shred_jsonb(sh, jb)?;
            let (sh_ref, sp_ref) = (&*sh, &*spec);
            for c in 0..(sp_ref.ncols as usize) {
                let (cd, gr, col) = {
                    let cd = &*sp_ref.cols.add(c);
                    let gr = &*sh_ref.doc.grp.add(cd.group as usize);
                    let col = &*sh_ref.doc.col.add(c);
                    (cd, gr, col)
                };
                let n = gr.n as usize;
                let mut parents = vec![0u32; n + 16];
                if cd.group != 0 {
                    sift_shred_expand_parents(&sh_ref.doc, cd.group, parents.as_mut_ptr());
                }
                let path = sift_pg_base::guard::cstr_or_empty(cd.name);
                let is_map = (*sp_ref.groups.add(cd.group as usize)).kind == SIFT_SHRED_MAP;
                for i in 0..n {
                    let key_s = if is_map && *gr.keyid.add(i) != SIFT_SHRED_NO_KEY {
                        let mut klen = 0u32;
                        let kptr = sift_cdict_str(sh_ref.dict, *gr.keyid.add(i), &mut klen);
                        let kb = sift_pg_base::guard::opt_slice(kptr.cast::<u8>(), klen as usize);
                        Some(String::from_utf8_lossy(kb).into_owned())
                    } else {
                        None
                    };
                    let st = *col.state.add(i);
                    let val_s =
                        if st == SIFT_SHRED_VALUE { Some(render_value(sh_ref, cd, &*col.val.add(i))) } else { None };
                    put_shred_row(
                        rsi.cast(),
                        "col",
                        path,
                        (if cd.group != 0 { parents[i] as i32 } else { -1 }, i as i32),
                        key_s.as_deref(),
                        STATE_NAMES[(st as usize).min(3)],
                        val_s.as_deref(),
                    )?;
                }
            }
            for g in 1..(sp_ref.ngroups as usize) {
                let (gr, gdef) = (&*sh_ref.doc.grp.add(g), &*sp_ref.groups.add(g));
                let gname = sift_pg_base::guard::cstr_or_empty(gdef.name);
                for p in 0..(gr.pn as usize) {
                    let lo = if p == 0 { 0 } else { *gr.end.add(p - 1) };
                    let (hi, lstate) = (*gr.end.add(p), *gr.lstate.add(p));
                    let cnt = format!("{}", hi - lo);
                    put_shred_row(
                        rsi.cast(),
                        "list",
                        gname,
                        (p as i32, lo as i32),
                        None,
                        STATE_NAMES[(lstate as usize).min(3)],
                        Some(&cnt),
                    )?;
                }
            }
            for c in 0..(sp_ref.ncols as usize) {
                let (ovf, cname) = {
                    let ovf = (*sh_ref.doc.col.add(c)).ovf;
                    let nm = sift_pg_base::guard::cstr_or_empty((*sp_ref.cols.add(c)).name);
                    (ovf, nm)
                };
                if ovf != 0 {
                    let r = format!("{ovf}");
                    put_shred_row(rsi.cast(), "ovf", cname, (-1, -1), None, "overflow", Some(&r))?;
                }
            }
            Ok(())
        })();
        sift_shred_free(sh);
        res
    }
}
pub unsafe fn sift_rs_test_shred_payloads(
    fcinfo: &HostCallInfo,
    jb: *const c_void,
    spec_text: *const c_char,
    attname: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        let spec = parse_spec(spec_text)?;
        let mut sh = ptr::null_mut();
        (sift_rs_shred_create(spec, ptr::null(), false, &mut sh))?;
        let res = (|| -> Result<(), SiftError> {
            let rsi = crate::pg_prim::init_srf(fcinfo.as_ptr())?;
            (*sh).pay_fn = Some(sift_shred_pay_jsonb);
            sift_rs_shred_begin(sh)?;
            let mut entered = false;
            (sift_rs_shred_enter(sh, false, &mut entered))?;
            sift_shred_in_row(&mut *sh);
            (*sh).ev = ptr::null();
            let att_len = sift_pg_base::cstr::cstr_bytes(attname).len() as c_int;
            let mut key_res = SIFT_SHRED_SKIP;
            (sift_rs_shred_key(sh, attname, att_len, &mut key_res))?;
            if key_res != SIFT_SHRED_SKIP {
                sift_rs_shred_value_rc(sh, jb, ptr::null_mut())?;
            }
            sift_shred_leave(sh);
            sift_rs_shred_finish(sh)?;
            let sh_ref = &*sh;
            for pay_rec in sift_pg_base::guard::opt_slice(sh_ref.doc.pay, sh_ref.doc.npay as usize) {
                let (mut plen, mut ptag) = (0u32, 0u8);
                let pay = sift_shred_pay(&sh_ref.doc, pay_rec.key, pay_rec.slot, &mut plen, &mut ptag);
                let copy = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_cpg_palloc(ptr::null_mut(), plen as usize, false, output, eb)
                })?;
                sift_pg_base::guard::copy_opt(pay.cast::<u8>(), copy.cast::<u8>(), plen as usize);
                let vals = [pay_rec.key as usize, pay_rec.slot as usize, copy as usize];
                let nulls = [false; 3];
                host_result!(sift_cpg_srf_put(rsi.cast(), vals.as_ptr(), nulls.as_ptr()))?;
            }
            Ok(())
        })();
        sift_shred_free(sh);
        res
    }
}
pub unsafe fn sift_rs_test_shred_recheck(
    fcinfo: &HostCallInfo,
    jb: *const c_void,
    spec_text: *const c_char,
    mode: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        let mode_s = sift_pg_base::guard::cstr_or_empty(mode);
        let mode_byte = match mode_s {
            "cast" => SRC_JSONCAST,
            "text" => SRC_TEXTIO,
            _ => {
                return Err(SiftError::invalid(format!("mode is cast or text, not \"{mode_s}\"")));
            }
        };
        let spec = parse_spec(spec_text)?;
        let mut sh = ptr::null_mut();
        sift_rs_shred_create(spec, ptr::null(), false, &mut sh)?;
        let res = (|| -> Result<(), SiftError> {
            let cur = sift_cpg_mcxt_current();
            let mut rc = ptr::null_mut();
            sift_rs_shred_recheck_create(cur, spec, &mut rc)?;
            let ncols = (*spec).ncols as usize;
            sift_pg_base::guard::opt_slice_mut((*rc).col.cast::<u8>(), ncols).fill(mode_byte);
            let rsi = crate::pg_prim::init_srf(fcinfo.as_ptr())?;
            sift_shred_recheck_begin(rc);
            sift_rs_shred_begin(sh)?;
            sift_rs_shred_value_rc(sh, jb, rc)?;
            sift_rs_shred_finish(sh)?;
            let (sh_ref, sp_ref, rc_ref) = (&*sh, &*spec, &*rc);
            let err_msg = if rc_ref.err.is_null() {
                None
            } else {
                let mp = sift_cpg_errdata_msg(rc_ref.err.cast());
                Some(sift_pg_base::guard::cstr_or_empty(mp).to_owned())
            };
            for c in 0..ncols {
                let (cd, col) = (&*sp_ref.cols.add(c), &*sh_ref.doc.col.add(c));
                let st = *col.state;
                let val_s = if st == SIFT_SHRED_VALUE { render_value(sh_ref, cd, &*col.val) } else { String::new() };
                let cname = sift_pg_base::guard::cstr_or_empty(cd.name);
                let nulls = [false, false, st != SIFT_SHRED_VALUE, err_msg.is_none()];
                let vals = [
                    text_datum(cname)?,
                    text_datum(STATE_NAMES[(st as usize).min(3)])?,
                    text_datum(&val_s)?,
                    match &err_msg {
                        Some(m) => text_datum(m)?,
                        None => 0,
                    },
                ];
                host_result!(sift_cpg_srf_put(rsi.cast(), vals.as_ptr(), nulls.as_ptr()))?;
            }
            Ok(())
        })();
        sift_shred_free(sh);
        res
    }
}
unsafe fn with_shred_srf<F>(fcinfo: &HostCallInfo, spec_text: *const c_char, f: F) -> Result<(), SiftError>
where
    F: FnOnce(*mut CSiftShredSpec, *mut CSiftShred, *mut c_void) -> Result<(), SiftError>,
{
    unsafe {
        let spec = parse_spec(spec_text)?;
        let mut sh = ptr::null_mut();
        (sift_rs_shred_create(spec, ptr::null(), false, &mut sh))?;
        let res = (|| -> Result<(), SiftError> {
            let rsi = crate::pg_prim::init_srf(fcinfo.as_ptr())?;
            f(spec, sh, rsi.cast())
        })();
        sift_shred_free(sh);
        res
    }
}
pub unsafe fn sift_rs_test_shred_summary(
    fcinfo: &HostCallInfo,
    jb: *const c_void,
    spec_text: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        with_shred_srf(fcinfo, spec_text, |spec, sh, rsi| {
            sift_rs_shred_jsonb(sh, jb)?;
            let (sh_ref, sp_ref) = (&*sh, &*spec);
            for c in 0..(sp_ref.ncols as usize) {
                let (cd, col, n) = {
                    let cd = &*sp_ref.cols.add(c);
                    let col = &*sh_ref.doc.col.add(c);
                    let n = (*sh_ref.doc.grp.add(cd.group as usize)).n;
                    (cd, col, n)
                };
                let states = sift_pg_base::guard::opt_slice(col.state, n as usize);
                let counts = state_counts(states);
                let lo_hi = if cd.ty == SIFT_SHRED_FLOAT4 || cd.ty == SIFT_SHRED_FLOAT8 {
                    let vals: *const f64 = col.val.cast();
                    let vals = sift_pg_base::guard::opt_slice(vals, n as usize);
                    value_bounds(states, vals, f8_order).map(|(lo, hi)| (fmt_f64_pg(lo), fmt_f64_pg(hi)))
                } else if is_textual(cd.ty) {
                    None
                } else {
                    let vals: *const i64 = col.val.cast();
                    let vals = sift_pg_base::guard::opt_slice(vals, n as usize);
                    value_bounds(states, vals, |a, b| a.cmp(&b)).map(|(lo, hi)| (lo.to_string(), hi.to_string()))
                };
                let cname = sift_pg_base::guard::cstr_or_empty(cd.name);
                let nulls = [false, false, false, false, false, lo_hi.is_none(), lo_hi.is_none()];
                let (d5, d6) = match &lo_hi {
                    Some((lo, hi)) => (text_datum(lo)?, text_datum(hi)?),
                    None => (0, 0),
                };
                let vals = [
                    text_datum(cname)?,
                    counts[0] as usize,
                    counts[1] as usize,
                    counts[2] as usize,
                    counts[3] as usize,
                    d5,
                    d6,
                ];
                host_result!(sift_cpg_srf_put(rsi.cast(), vals.as_ptr(), nulls.as_ptr()))?;
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_test_shred_count_vals(sh: &CSiftShred) -> i64 {
    unsafe {
        let spec = &*sh.spec;
        let mut total = 0i64;
        let ncols = spec.ncols as usize;
        let defs = sift_pg_base::guard::opt_slice(spec.cols, ncols);
        let cols = sift_pg_base::guard::opt_slice(sh.doc.col, ncols);
        for (def, col) in defs.iter().zip(cols) {
            let n = (*sh.doc.grp.add(def.group as usize)).n;
            let st = col.state;
            let counts = state_counts(sift_pg_base::guard::opt_slice(st, n as usize));
            total += i64::from(counts[SIFT_SHRED_VALUE as usize]);
        }
        total
    }
}
#[derive(Copy, Clone, Debug)]
pub struct DynJsonbProbe {
    pub key: *const c_char,
    pub key_len: u32,
    pub lo: i64,
    pub hi: i64,
    pub val: i64,
    pub str_ptr: *const c_char,
    pub str_len: u32,
}
#[derive(Copy, Clone, Debug)]
pub struct DynJsonbBatch {
    pub jbs: *const *const u8,
    pub jblens: *const usize,
    pub nulls: *const bool,
    pub nelems: c_int,
}
pub unsafe fn sift_rs_test_dyn_jsonb_roundtrip(
    rsi: *mut sift_pg_base::sys::pg::ReturnSetInfo,
    limits: (i32, i32),
    probe: DynJsonbProbe,
    batch: DynJsonbBatch,
    jsonb_eq_cb: unsafe extern "C" fn(orig: *const u8, got: *const u8, got_len: usize) -> bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (max_subcols, gran_rows) = limits;
    let DynJsonbProbe {
        key: probe_key,
        key_len: probe_key_len,
        lo: probe_lo,
        hi: probe_hi,
        val: probe_val,
        str_ptr: probe_str,
        str_len: probe_str_len,
    } = probe;
    let DynJsonbBatch { jbs, jblens, nulls, nelems } = batch;
    unsafe {
        use crate::host::f2_store::{
            sift_dyn_skip_may_match_i64, sift_dyn_skip_may_match_str, sift_dyn_zone_may_match_i64, sift_rs_cc_buf_free,
            sift_rs_dyn_builder_add_jsonb_bytes, sift_rs_dyn_builder_begin_row, sift_rs_dyn_builder_create,
            sift_rs_dyn_builder_drop, sift_rs_dyn_builder_end_row, sift_rs_dyn_builder_finish, sift_rs_dyn_deserialize,
            sift_rs_dyn_find_subcol, sift_rs_dyn_part_drop, sift_rs_dyn_part_stats, sift_rs_dyn_reconstruct_jsonb,
            sift_rs_dyn_serialize, sift_rs_dyn_subcol_zone,
        };
        use crate::host::types::CSiftDynConfig;
        {
            let _f = || {
                let cfg = CSiftDynConfig {
                    max_subcols: if max_subcols > 0 { max_subcols as u32 } else { 256 },
                    min_rows_promote: 2,
                    granule_rows: if gran_rows > 0 { gran_rows as u32 } else { 64 },
                    blob_threshold: 4096,
                    jsonb_att: 0,
                    granule_ends: ptr::null(),
                    ngranule_ends: 0,
                };
                let b = sift_rs_dyn_builder_create(&cfg);
                let ne = nelems.max(0) as usize;
                for i in 0..ne {
                    if *nulls.add(i) {
                        sift_rs_dyn_builder_begin_row(b);
                        sift_rs_dyn_builder_end_row(b);
                    } else {
                        let (jb, jl) = (*jbs.add(i), *jblens.add(i));
                        sift_rs_dyn_builder_add_jsonb_bytes(b, jb, jl)?;
                    }
                }
                let part = sift_rs_dyn_builder_finish(b);
                sift_rs_dyn_builder_drop(b);
                let (mut wire_p, mut wire_len, mut wire_cap) = (ptr::null_mut::<u8>(), 0usize, 0usize);
                sift_rs_dyn_serialize(part, false, &mut wire_p, &mut wire_len, &mut wire_cap);
                let wire_part = sift_rs_dyn_deserialize(wire_p, wire_len as u64);
                let st = sift_rs_dyn_part_stats(wire_part);
                let mut reconstructed_ok = true;
                for i in 0..ne {
                    if !reconstructed_ok || *nulls.add(i) {
                        continue;
                    }
                    let (mut found, mut gp, mut gl, mut gc) = (false, ptr::null_mut::<u8>(), 0usize, 0usize);
                    sift_rs_dyn_reconstruct_jsonb(wire_part, i as u32, &mut found, &mut gp, &mut gl, &mut gc)?;
                    if !found || gp.is_null() || !jsonb_eq_cb(*jbs.add(i), gp, gl) {
                        reconstructed_ok = false;
                    }
                    if !gp.is_null() {
                        sift_rs_cc_buf_free(gp, gl, gc);
                    }
                }
                let (mut zone_pruned, mut skip_pruned) = (0i32, 0i32);
                let subcol = sift_rs_dyn_find_subcol(wire_part, probe_key, probe_key_len);
                if subcol >= 0 {
                    for g in 0..st.ngranules {
                        let z = sift_rs_dyn_subcol_zone(wire_part, subcol, g);
                        if !sift_dyn_zone_may_match_i64(z, probe_lo, probe_hi) {
                            zone_pruned += 1;
                        }
                        if !sift_dyn_skip_may_match_i64(z, probe_val)
                            || (probe_str_len > 0 && !sift_dyn_skip_may_match_str(z, probe_str, probe_str_len))
                        {
                            skip_pruned += 1;
                        }
                    }
                }
                sift_rs_dyn_part_drop(wire_part);
                sift_rs_dyn_part_drop(part);
                if !wire_p.is_null() {
                    sift_rs_cc_buf_free(wire_p, wire_len, wire_cap);
                }
                let vals = [
                    st.n_distinct_keys as usize,
                    st.n_subcols as usize,
                    st.mixed_type_subcols as usize,
                    st.blob_values as usize,
                    st.raw_input_bytes as usize,
                    st.subcol_bytes as usize,
                    st.residual_bytes as usize,
                    wire_len,
                    usize::from(reconstructed_ok),
                    zone_pruned as u32 as usize,
                    skip_pruned as u32 as usize,
                ];
                let nls = [false; 11];
                host_result!(sift_cpg_srf_put(rsi.cast(), vals.as_ptr(), nls.as_ptr()))
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
