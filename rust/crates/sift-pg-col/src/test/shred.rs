use crate::host::f2_store::sift_rs_shred_spec_parse;
use crate::host::table::sift_cdict_str;
use crate::host::types::{CSiftShredColDef, CSiftShredSpec};
use crate::pg_prim::{
    sift_cpg_cstr_to_text, sift_cpg_mcxt_current, sift_cpg_palloc, sift_cpg_srf_init,
    sift_cpg_srf_put,
};
use crate::shred::abi::{
    CSiftShred, CSiftShredLimits, CSiftShredVal, SIFT_SHRED_ASTEXT, SIFT_SHRED_BOOL,
    SIFT_SHRED_FLOAT4, SIFT_SHRED_FLOAT8, SIFT_SHRED_MAP, SIFT_SHRED_NO_KEY, SIFT_SHRED_SKIP,
    SIFT_SHRED_TEXT, SIFT_SHRED_VALUE, is_textual,
};
use crate::shred::exports::{
    sift_rs_shred_begin, sift_rs_shred_create, sift_rs_shred_enter, sift_rs_shred_finish,
    sift_rs_shred_key, sift_shred_expand_parents, sift_shred_free, sift_shred_in_row,
    sift_shred_leave, sift_shred_pay,
};
use crate::shred::host::sift_shred_pay_jsonb;
use crate::shred::kern::sift_shred_init;
use crate::shred::pg::{sift_rs_shred_jsonb, sift_rs_shred_value_rc};
use crate::shred::recheck::{sift_rs_shred_recheck_create, sift_shred_recheck_begin};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostCallInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use std::time::Instant;
const STATE_NAMES: [&str; 4] = ["absent", "null", "value", "overflow"];
use crate::common::{SRC_JSONCAST, SRC_TEXTIO};
unsafe extern "C" {
    fn sift_cpg_shred_kern_run(
        which: c_int,
        state: *const u8,
        val: *const i64,
        end: *const u32,
        np: u32,
        n: u32,
        counts: *mut u32,
        nulls: *mut u64,
        ovf: *mut u64,
        parent: *mut u32,
        mn_i: *mut i64,
        mx_i: *mut i64,
        mn_f: *mut f64,
        mx_f: *mut f64,
    ) -> i64;
    fn sift_cpg_errdata_msg(edata: *const sift_abi::PgErrorData) -> *const c_char;
    fn float_to_shortest_decimal_buf(f: f32, result: *mut c_char) -> c_int;
    fn double_to_shortest_decimal_buf(f: f64, result: *mut c_char) -> c_int;
}
fn fmt_f64_pg(v: f64) -> String {
    unsafe {
        let mut buf = [0u8; 32];
        double_to_shortest_decimal_buf(v, buf.as_mut_ptr().cast());
        CStr::from_ptr(buf.as_ptr().cast())
            .to_string_lossy()
            .into_owned()
    }
}
fn fmt_f32_pg(v: f32) -> String {
    unsafe {
        let mut buf = [0u8; 32];
        float_to_shortest_decimal_buf(v, buf.as_mut_ptr().cast());
        CStr::from_ptr(buf.as_ptr().cast())
            .to_string_lossy()
            .into_owned()
    }
}
fn render_value(sh: &CSiftShred, cd: &CSiftShredColDef, v: &CSiftShredVal) -> String {
    unsafe {
        match cd.ty {
            SIFT_SHRED_BOOL => if v.i != 0 { "true" } else { "false" }.to_owned(),
            SIFT_SHRED_FLOAT4 => fmt_f32_pg(v.f as f32),
            SIFT_SHRED_FLOAT8 => fmt_f64_pg(v.f),
            SIFT_SHRED_TEXT | SIFT_SHRED_ASTEXT => {
                let s = core::slice::from_raw_parts(
                    sh.doc.text.cast::<u8>().add(v.s.off as usize),
                    v.s.len as usize,
                );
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
struct PutShredRowArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    rsi: *mut sift_abi::handles::ReturnSetInfo,
    kind: &'a0 str,
    path: &'a1 str,
    parent: i32,
    ord: i32,
    key: Option<&'a2 str>,
    state: &'a3 str,
    val: Option<&'a4 str>,
}
fn put_shred_row(
    PutShredRowArgs {
        rsi,
        kind,
        path,
        parent,
        ord,
        key,
        state,
        val,
    }: PutShredRowArgs<'_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    let nulls = [
        false,
        false,
        parent < 0,
        ord < 0,
        key.is_none(),
        false,
        val.is_none(),
    ];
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
pub unsafe extern "C" fn sift_rs_test_shred(
    fcinfo: *mut HostCallInfo,
    jb: *const c_void,
    spec_text: *const c_char,
    max_elems: u32,
    max_bytes: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let spec = parse_spec(spec_text)?;
                let lim = CSiftShredLimits {
                    max_elems,
                    max_bytes,
                    max_keys: 0,
                };
                let mut sh = ptr::null_mut();
                sift_rs_shred_create(spec, &lim, false, &mut sh)?;
                let mut rsi = ptr::null_mut();
                let res = (|| -> Result<(), SiftError> {
                    host_result!(sift_cpg_srf_init(fcinfo, &mut rsi))?;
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
                        let path = CStr::from_ptr(cd.name).to_str().unwrap_or("");
                        let is_map = (*sp_ref.groups.add(cd.group as usize)).kind == SIFT_SHRED_MAP;
                        for i in 0..n {
                            let key_s = if is_map && *gr.keyid.add(i) != SIFT_SHRED_NO_KEY {
                                let mut klen = 0u32;
                                let kptr = sift_cdict_str(sh_ref.dict, *gr.keyid.add(i), &mut klen);
                                let kb =
                                    core::slice::from_raw_parts(kptr.cast::<u8>(), klen as usize);
                                Some(String::from_utf8_lossy(kb).into_owned())
                            } else {
                                None
                            };
                            let st = *col.state.add(i);
                            let val_s = if st == SIFT_SHRED_VALUE {
                                Some(render_value(sh_ref, cd, &*col.val.add(i)))
                            } else {
                                None
                            };
                            put_shred_row(PutShredRowArgs {
                                rsi: rsi.cast(),
                                kind: "col",
                                path: path,
                                parent: if cd.group != 0 { parents[i] as i32 } else { -1 },
                                ord: i as i32,
                                key: key_s.as_deref(),
                                state: STATE_NAMES[(st as usize).min(3)],
                                val: val_s.as_deref(),
                            })?;
                        }
                    }
                    for g in 1..(sp_ref.ngroups as usize) {
                        let (gr, gdef) = (&*sh_ref.doc.grp.add(g), &*sp_ref.groups.add(g));
                        let gname = CStr::from_ptr(gdef.name).to_str().unwrap_or("");
                        for p in 0..(gr.pn as usize) {
                            let lo = if p == 0 { 0 } else { *gr.end.add(p - 1) };
                            let (hi, lstate) = (*gr.end.add(p), *gr.lstate.add(p));
                            let cnt = format!("{}", hi - lo);
                            put_shred_row(PutShredRowArgs {
                                rsi: rsi.cast(),
                                kind: "list",
                                path: gname,
                                parent: p as i32,
                                ord: lo as i32,
                                key: None,
                                state: STATE_NAMES[(lstate as usize).min(3)],
                                val: Some(&cnt),
                            })?;
                        }
                    }
                    for c in 0..(sp_ref.ncols as usize) {
                        let (ovf, cname) = {
                            let ovf = (*sh_ref.doc.col.add(c)).ovf;
                            let nm = CStr::from_ptr((*sp_ref.cols.add(c)).name)
                                .to_str()
                                .unwrap_or("");
                            (ovf, nm)
                        };
                        if ovf != 0 {
                            let r = format!("{ovf}");
                            put_shred_row(PutShredRowArgs {
                                rsi: rsi.cast(),
                                kind: "ovf",
                                path: cname,
                                parent: -1,
                                ord: -1,
                                key: None,
                                state: "overflow",
                                val: Some(&r),
                            })?;
                        }
                    }
                    Ok(())
                })();
                sift_shred_free(sh);
                res
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe extern "C" fn sift_rs_test_shred_payloads(
    fcinfo: *mut HostCallInfo,
    jb: *const c_void,
    spec_text: *const c_char,
    attname: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let spec = parse_spec(spec_text)?;
                let mut sh = ptr::null_mut();
                (sift_rs_shred_create(spec, ptr::null(), false, &mut sh))?;
                let res = (|| -> Result<(), SiftError> {
                    let rsi = crate::pg_prim::init_srf(fcinfo)?;
                    (*sh).pay_fn = Some(sift_shred_pay_jsonb);
                    sift_rs_shred_begin(sh)?;
                    let mut entered = false;
                    (sift_rs_shred_enter(sh, false, &mut entered))?;
                    sift_shred_in_row(&mut *sh);
                    (*sh).ev = ptr::null();
                    let att_len = CStr::from_ptr(attname).to_bytes().len() as c_int;
                    let mut key_res = SIFT_SHRED_SKIP;
                    (sift_rs_shred_key(sh, attname, att_len, &mut key_res))?;
                    if key_res != SIFT_SHRED_SKIP {
                        sift_rs_shred_value_rc(sh, jb, ptr::null_mut())?;
                    }
                    sift_shred_leave(sh);
                    sift_rs_shred_finish(sh)?;
                    let sh_ref = &*sh;
                    for pay_rec in
                        sift_pg_base::guard::opt_slice(sh_ref.doc.pay, sh_ref.doc.npay as usize)
                    {
                        let (mut plen, mut ptag) = (0u32, 0u8);
                        let pay = sift_shred_pay(
                            &sh_ref.doc,
                            pay_rec.key,
                            pay_rec.slot,
                            &mut plen,
                            &mut ptag,
                        );
                        let copy = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                            sift_cpg_palloc(ptr::null_mut(), plen as usize, false, output, eb)
                        })?;
                        ptr::copy_nonoverlapping(
                            pay.cast::<u8>(),
                            copy.cast::<u8>(),
                            plen as usize,
                        );
                        let vals = [pay_rec.key as usize, pay_rec.slot as usize, copy as usize];
                        let nulls = [false; 3];
                        host_result!(sift_cpg_srf_put(rsi.cast(), vals.as_ptr(), nulls.as_ptr()))?;
                    }
                    Ok(())
                })();
                sift_shred_free(sh);
                res
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe extern "C" fn sift_rs_test_shred_recheck(
    fcinfo: *mut HostCallInfo,
    jb: *const c_void,
    spec_text: *const c_char,
    mode: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let mode_s = CStr::from_ptr(mode).to_str().unwrap_or("");
                let mode_byte = match mode_s {
                    "cast" => SRC_JSONCAST,
                    "text" => SRC_TEXTIO,
                    _ => {
                        return Err(SiftError::invalid(format!(
                            "mode is cast or text, not \"{mode_s}\""
                        )));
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
                    ptr::write_bytes((*rc).col, mode_byte, ncols);
                    let rsi = crate::pg_prim::init_srf(fcinfo)?;
                    sift_shred_recheck_begin(rc);
                    sift_rs_shred_begin(sh)?;
                    sift_rs_shred_value_rc(sh, jb, rc)?;
                    sift_rs_shred_finish(sh)?;
                    let (sh_ref, sp_ref, rc_ref) = (&*sh, &*spec, &*rc);
                    let err_msg = if rc_ref.err.is_null() {
                        None
                    } else {
                        let mp = sift_cpg_errdata_msg(rc_ref.err.cast());
                        Some(CStr::from_ptr(mp).to_str().unwrap_or("").to_owned())
                    };
                    for c in 0..ncols {
                        let (cd, col) = (&*sp_ref.cols.add(c), &*sh_ref.doc.col.add(c));
                        let st = *col.state;
                        let val_s = if st == SIFT_SHRED_VALUE {
                            render_value(sh_ref, cd, &*col.val)
                        } else {
                            String::new()
                        };
                        let cname = CStr::from_ptr(cd.name).to_str().unwrap_or("");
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
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
unsafe fn with_shred_srf<F>(
    fcinfo: *mut HostCallInfo,
    spec_text: *const c_char,
    f: F,
) -> Result<(), SiftError>
where
    F: FnOnce(*mut CSiftShredSpec, *mut CSiftShred, *mut c_void) -> Result<(), SiftError>,
{
    unsafe {
        let spec = parse_spec(spec_text)?;
        let mut sh = ptr::null_mut();
        (sift_rs_shred_create(spec, ptr::null(), false, &mut sh))?;
        let res = (|| -> Result<(), SiftError> {
            let rsi = crate::pg_prim::init_srf(fcinfo)?;
            f(spec, sh, rsi.cast())
        })();
        sift_shred_free(sh);
        res
    }
}
pub unsafe extern "C" fn sift_rs_test_shred_summary(
    fcinfo: *mut HostCallInfo,
    jb: *const c_void,
    spec_text: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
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
                        let mut counts = [0u32; 4];
                        let (mut mn_i, mut mx_i, mut mn_f, mut mx_f) = (0i64, 0i64, 0.0f64, 0.0f64);
                        let mut run_k = |which: c_int| {
                            sift_cpg_shred_kern_run(
                                which,
                                col.state,
                                col.val.cast(),
                                ptr::null(),
                                0,
                                n,
                                counts.as_mut_ptr(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                &mut mn_i,
                                &mut mx_i,
                                &mut mn_f,
                                &mut mx_f,
                            )
                        };
                        run_k(0);
                        let mut lo_hi: Option<(String, String)> = None;
                        if cd.ty == SIFT_SHRED_FLOAT4 || cd.ty == SIFT_SHRED_FLOAT8 {
                            if run_k(3) != 0 {
                                lo_hi = Some((fmt_f64_pg(mn_f), fmt_f64_pg(mx_f)));
                            }
                        } else if !is_textual(cd.ty) && run_k(2) != 0 {
                            lo_hi = Some((format!("{mn_i}"), format!("{mx_i}")));
                        }
                        let cname = CStr::from_ptr(cd.name).to_str().unwrap_or("");
                        let nulls = [
                            false,
                            false,
                            false,
                            false,
                            false,
                            lo_hi.is_none(),
                            lo_hi.is_none(),
                        ];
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
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe extern "C" fn sift_rs_test_shred_kern_rate(
    name: *const c_char,
    n_in: c_int,
    iters: c_int,
    rate_out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                if n_in < 4 || iters < 0 {
                    return Err(SiftError::invalid(
                        "sift._test_shred_kern_rate: n must be at least 4 and iters at least 0",
                    ));
                }
                let kname = CStr::from_ptr(name).to_str().unwrap_or("");
                let which = match kname {
                    "state_counts" => 0,
                    "state_bits" => 1,
                    "minmax_i64" => 2,
                    "minmax_f64" => 3,
                    "expand_parents" => 4,
                    _ => {
                        return Err(SiftError::invalid(format!("unknown kernel \"{kname}\"")));
                    }
                };
                let n = n_in as usize;
                let np = n / 4;
                let mut state = vec![0u8; n + 64];
                let mut val = vec![0i64; n + 8];
                let mut end = vec![0u32; np + 1];
                let mut parent = vec![0u32; n + 16];
                let mut nulls = vec![0u64; n / 8 + 16];
                let mut ovf = vec![0u64; n / 8 + 16];
                let mut rng = 7u64;
                for i in 0..n {
                    rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    let r1 = (rng >> 32) as u32;
                    rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    let r2 = (rng >> 32) as u32;
                    state[i] = if r1 % 8 != 0 {
                        SIFT_SHRED_VALUE
                    } else {
                        (r2 % 4) as u8
                    };
                    val[i] = i64::from(r2);
                }
                for p in 0..np {
                    end[p] = ((p + 1) * 4) as u32;
                }
                sift_shred_init();
                let mut counts = [0u32; 4];
                let (mut mn_i, mut mx_i, mut mn_f, mut mx_f) = (0i64, 0i64, 0.0f64, 0.0f64);
                let mut sink = 0i64;
                let t0 = Instant::now();
                for _ in 0..iters {
                    sink = sink.wrapping_add(sift_cpg_shred_kern_run(
                        which,
                        state.as_ptr(),
                        val.as_ptr(),
                        end.as_ptr(),
                        np as u32,
                        n as u32,
                        counts.as_mut_ptr(),
                        nulls.as_mut_ptr(),
                        ovf.as_mut_ptr(),
                        parent.as_mut_ptr(),
                        &mut mn_i,
                        &mut mx_i,
                        &mut mn_f,
                        &mut mx_f,
                    ));
                }
                core::hint::black_box(sink);
                let secs = t0.elapsed().as_secs_f64().max(1e-9);
                *rate_out = (n as f64) * (iters as f64) / secs;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe fn sift_rs_test_shred_count_vals(sh: &CSiftShred) -> i64 {
    unsafe {
        let spec = &*sh.spec;
        let mut total = 0i64;
        let mut counts = [0u32; 4];
        let (mut mn_i, mut mx_i, mut mn_f, mut mx_f) = (0i64, 0i64, 0.0f64, 0.0f64);
        let ncols = spec.ncols as usize;
        let defs = sift_pg_base::guard::opt_slice(spec.cols, ncols);
        let cols = sift_pg_base::guard::opt_slice(sh.doc.col, ncols);
        for (def, col) in defs.iter().zip(cols) {
            let n = (*sh.doc.grp.add(def.group as usize)).n;
            let st = col.state;
            sift_cpg_shred_kern_run(
                0,
                st,
                ptr::null(),
                ptr::null(),
                0,
                n,
                counts.as_mut_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut mn_i,
                &mut mx_i,
                &mut mn_f,
                &mut mx_f,
            );
            total += i64::from(counts[SIFT_SHRED_VALUE as usize]);
        }
        total
    }
}
pub struct SiftRsTestDynJsonbRoundtripArgs<'a0> {
    pub rsi: *mut sift_abi::handles::ReturnSetInfo,
    pub max_subcols: i32,
    pub gran_rows: i32,
    pub probe_key: *const c_char,
    pub probe_key_len: u32,
    pub probe_lo: i64,
    pub probe_hi: i64,
    pub probe_val: i64,
    pub probe_str: *const c_char,
    pub probe_str_len: u32,
    pub jbs: *const *const u8,
    pub jblens: *const usize,
    pub nulls: *const bool,
    pub nelems: c_int,
    pub jsonb_eq_cb: unsafe extern "C" fn(orig: *const u8, got: *const u8, got_len: usize) -> bool,
    pub err: &'a0 mut SiftErrBuf,
}
impl core::fmt::Debug for SiftRsTestDynJsonbRoundtripArgs<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsTestDynJsonbRoundtripArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_test_dyn_jsonb_roundtrip(
    SiftRsTestDynJsonbRoundtripArgs {
        rsi,
        max_subcols,
        gran_rows,
        probe_key,
        probe_key_len,
        probe_lo,
        probe_hi,
        probe_val,
        probe_str,
        probe_str_len,
        jbs,
        jblens,
        nulls,
        nelems,
        jsonb_eq_cb,
        err,
    }: SiftRsTestDynJsonbRoundtripArgs<'_>,
) -> SiftStatus {
    unsafe {
        use crate::host::f2_store::{
            sift_dyn_skip_may_match_i64, sift_dyn_skip_may_match_str, sift_dyn_zone_may_match_i64,
            sift_rs_cc_buf_free, sift_rs_dyn_builder_add_jsonb_bytes,
            sift_rs_dyn_builder_begin_row, sift_rs_dyn_builder_create, sift_rs_dyn_builder_drop,
            sift_rs_dyn_builder_end_row, sift_rs_dyn_builder_finish, sift_rs_dyn_deserialize,
            sift_rs_dyn_find_subcol, sift_rs_dyn_part_drop, sift_rs_dyn_part_stats,
            sift_rs_dyn_reconstruct_jsonb, sift_rs_dyn_serialize, sift_rs_dyn_subcol_zone,
        };
        use crate::host::types::CSiftDynConfig;
        {
            let _f = || {
                let cfg = CSiftDynConfig {
                    max_subcols: if max_subcols > 0 {
                        max_subcols as u32
                    } else {
                        256
                    },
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
                let (mut wire_p, mut wire_len, mut wire_cap) =
                    (ptr::null_mut::<u8>(), 0usize, 0usize);
                sift_rs_dyn_serialize(part, false, &mut wire_p, &mut wire_len, &mut wire_cap);
                let wire_part = sift_rs_dyn_deserialize(wire_p, wire_len as u64);
                let st = sift_rs_dyn_part_stats(wire_part);
                let mut reconstructed_ok = true;
                for i in 0..ne {
                    if !reconstructed_ok || *nulls.add(i) {
                        continue;
                    }
                    let (mut found, mut gp, mut gl, mut gc) =
                        (false, ptr::null_mut::<u8>(), 0usize, 0usize);
                    sift_rs_dyn_reconstruct_jsonb(
                        wire_part, i as u32, &mut found, &mut gp, &mut gl, &mut gc,
                    )?;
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
                            || (probe_str_len > 0
                                && !sift_dyn_skip_may_match_str(z, probe_str, probe_str_len))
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
