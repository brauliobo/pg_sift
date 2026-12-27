//! Rust test harness replacing `src/col/shred/test.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::host_result;
use std::time::Instant;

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
use sift_abi::{HostCallInfo, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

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
    let mut buf = [0u8; 32];
    unsafe { double_to_shortest_decimal_buf(v, buf.as_mut_ptr().cast()) };
    unsafe { CStr::from_ptr(buf.as_ptr().cast()) }
        .to_string_lossy()
        .into_owned()
}

fn fmt_f32_pg(v: f32) -> String {
    let mut buf = [0u8; 32];
    unsafe { float_to_shortest_decimal_buf(v, buf.as_mut_ptr().cast()) };
    unsafe { CStr::from_ptr(buf.as_ptr().cast()) }
        .to_string_lossy()
        .into_owned()
}

fn render_value(sh: &CSiftShred, cd: &CSiftShredColDef, v: &CSiftShredVal) -> String {
    // SAFETY: union field selected by `cd.col_type`.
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
    // SAFETY: creates PG `text` datum from UTF-8 bytes.
    sift_pg_base::guard::host_out(0usize, |output, eb| unsafe {
        sift_cpg_cstr_to_text(s.as_ptr().cast(), s.len() as c_int, output, eb)
    })
}

fn put_shred_row(
    rsi: *mut c_void,
    kind: &str,
    path: &str,
    parent: i32,
    ord: i32,
    key: Option<&str>,
    state: &str,
    val: Option<&str>,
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
    // SAFETY: puts 7-column tuple into PG tuplestore.
    unsafe { host_result!(sift_cpg_srf_put(rsi, vals.as_ptr(), nulls.as_ptr())) }
}

fn parse_spec(spec_text: *const c_char) -> Result<*mut CSiftShredSpec, SiftError> {
    // SAFETY: parses shred spec text.
    sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        sift_rs_shred_spec_parse(spec_text, false, output, eb)
    })
}

/// Rust implementation of `sift_test_shred`.
///
/// # Safety
/// `fcinfo`, `jb`, `spec_text`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_test_shred(
    fcinfo: *mut HostCallInfo,
    jb: *const c_void,
    spec_text: *const c_char,
    max_elems: u32,
    max_bytes: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let spec = parse_spec(spec_text)?;
            let lim = CSiftShredLimits {
                max_elems,
                max_bytes,
                max_keys: 0,
            };
            let mut sh = ptr::null_mut();
            // SAFETY: creates shredder and initializes SRF.
            unsafe { sift_rs_shred_create(spec, &lim, false, &mut sh) }?;
            let mut rsi = ptr::null_mut();
            let res = (|| -> Result<(), SiftError> {
                // SAFETY: initializes PG SRF.
                unsafe { host_result!(sift_cpg_srf_init(fcinfo, &mut rsi)) }?;
                // SAFETY: shreds JSONB document.
                unsafe { sift_rs_shred_jsonb(sh, jb) }?;
                // SAFETY: walks shredded columns, lists, and overflow masks.
                let (sh_ref, sp_ref) = unsafe { (&*sh, &*spec) };
                for c in 0..(sp_ref.ncols as usize) {
                    // SAFETY: `c < ncols`, `cd.group < ngroups`.
                    let (cd, gr, col) = unsafe {
                        let cd = &*sp_ref.cols.add(c);
                        let gr = &*sh_ref.doc.grp.add(cd.group as usize);
                        let col = &*sh_ref.doc.col.add(c);
                        (cd, gr, col)
                    };
                    let n = gr.n as usize;
                    let mut parents = vec![0u32; n + 16];
                    if cd.group != 0 {
                        // SAFETY: expands parent ordinals for group `cd.group`.
                        unsafe {
                            sift_shred_expand_parents(&sh_ref.doc, cd.group, parents.as_mut_ptr())
                        };
                    }
                    // SAFETY: `cd.name` is valid NUL-terminated C string.
                    let path = unsafe { CStr::from_ptr(cd.name) }.to_str().unwrap_or("");
                    let is_map =
                        unsafe { (*sp_ref.groups.add(cd.group as usize)).kind } == SIFT_SHRED_MAP;
                    for i in 0..n {
                        let key_s = if is_map && unsafe { *gr.keyid.add(i) } != SIFT_SHRED_NO_KEY {
                            let mut klen = 0u32;
                            // SAFETY: looks up map key string in shredder dictionary.
                            let kptr =
                                unsafe { sift_cdict_str(sh_ref.dict, *gr.keyid.add(i), &mut klen) };
                            let kb = unsafe {
                                core::slice::from_raw_parts(kptr.cast::<u8>(), klen as usize)
                            };
                            Some(String::from_utf8_lossy(kb).into_owned())
                        } else {
                            None
                        };
                        // SAFETY: reads slot state and value.
                        let st = unsafe { *col.state.add(i) };
                        let val_s = if st == SIFT_SHRED_VALUE {
                            Some(render_value(sh_ref, cd, unsafe { &*col.val.add(i) }))
                        } else {
                            None
                        };
                        put_shred_row(
                            rsi,
                            "col",
                            path,
                            if cd.group != 0 { parents[i] as i32 } else { -1 },
                            i as i32,
                            key_s.as_deref(),
                            STATE_NAMES[(st as usize).min(3)],
                            val_s.as_deref(),
                        )?;
                    }
                }
                for g in 1..(sp_ref.ngroups as usize) {
                    // SAFETY: `g < ngroups`.
                    let (gr, gdef) = unsafe { (&*sh_ref.doc.grp.add(g), &*sp_ref.groups.add(g)) };
                    let gname = unsafe { CStr::from_ptr(gdef.name) }.to_str().unwrap_or("");
                    for p in 0..(gr.pn as usize) {
                        // SAFETY: reads list range from `gr.end`.
                        let lo = if p == 0 {
                            0
                        } else {
                            unsafe { *gr.end.add(p - 1) }
                        };
                        let (hi, lstate) = unsafe { (*gr.end.add(p), *gr.lstate.add(p)) };
                        let cnt = format!("{}", hi - lo);
                        put_shred_row(
                            rsi,
                            "list",
                            gname,
                            p as i32,
                            lo as i32,
                            None,
                            STATE_NAMES[(lstate as usize).min(3)],
                            Some(&cnt),
                        )?;
                    }
                }
                for c in 0..(sp_ref.ncols as usize) {
                    // SAFETY: reads overflow bitmask per column.
                    let (ovf, cname) = unsafe {
                        let ovf = (*sh_ref.doc.col.add(c)).ovf;
                        let nm = CStr::from_ptr((*sp_ref.cols.add(c)).name)
                            .to_str()
                            .unwrap_or("");
                        (ovf, nm)
                    };
                    if ovf != 0 {
                        let r = format!("{ovf}");
                        put_shred_row(rsi, "ovf", cname, -1, -1, None, "overflow", Some(&r))?;
                    }
                }
                Ok(())
            })();
            // SAFETY: frees shredder.
            unsafe { sift_shred_free(sh) };
            res
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Rust implementation of `sift_test_shred_payloads`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_test_shred_payloads(
    fcinfo: *mut HostCallInfo,
    jb: *const c_void,
    spec_text: *const c_char,
    attname: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let spec = parse_spec(spec_text)?;
            let mut sh = ptr::null_mut();
            // SAFETY: creates shredder.
            unsafe { sift_rs_shred_create(spec, ptr::null(), false, &mut sh) }?;
            let res = (|| -> Result<(), SiftError> {
                let rsi = unsafe { crate::pg_prim::init_srf(fcinfo) }?;
                unsafe { (*sh).pay_fn = Some(sift_shred_pay_jsonb) };
                unsafe { sift_rs_shred_begin(sh) }?;
                let mut entered = false;
                unsafe { sift_rs_shred_enter(sh, false, &mut entered) }?;
                unsafe {
                    sift_shred_in_row(sh);
                    (*sh).ev = ptr::null();
                }
                let att_len = unsafe { CStr::from_ptr(attname) }.to_bytes().len() as c_int;
                let mut key_res = SIFT_SHRED_SKIP;
                unsafe { sift_rs_shred_key(sh, attname, att_len, &mut key_res) }?;
                if key_res != SIFT_SHRED_SKIP {
                    unsafe { sift_rs_shred_value_rc(sh, jb, ptr::null_mut()) }?;
                }
                unsafe { sift_shred_leave(sh) };
                unsafe { sift_rs_shred_finish(sh) }?;
                let sh_ref = unsafe { &*sh };
                for pay_rec in unsafe {
                    sift_pg_base::guard::opt_slice(sh_ref.doc.pay, sh_ref.doc.npay as usize)
                } {
                    let mut plen = 0u32;
                    let mut ptag = 0u8;
                    let pay = unsafe {
                        sift_shred_pay(&sh_ref.doc, pay_rec.key, pay_rec.slot, &mut plen, &mut ptag)
                    };
                    let copy =
                        sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
                            sift_cpg_palloc(ptr::null_mut(), plen as usize, false, output, eb)
                        })?;
                    unsafe {
                        ptr::copy_nonoverlapping(pay.cast::<u8>(), copy.cast::<u8>(), plen as usize)
                    };
                    let vals = [pay_rec.key as usize, pay_rec.slot as usize, copy as usize];
                    let nulls = [false; 3];
                    unsafe { host_result!(sift_cpg_srf_put(rsi, vals.as_ptr(), nulls.as_ptr())) }?;
                }
                Ok(())
            })();
            // SAFETY: frees shredder.
            unsafe { sift_shred_free(sh) };
            res
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Rust implementation of `sift_test_shred_recheck`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_test_shred_recheck(
    fcinfo: *mut HostCallInfo,
    jb: *const c_void,
    spec_text: *const c_char,
    mode: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            // SAFETY: reads NUL-terminated mode string.
            let mode_s = unsafe { CStr::from_ptr(mode) }.to_str().unwrap_or("");
            let mode_byte = match mode_s {
                "cast" => SRC_JSONCAST,
                "text" => SRC_TEXTIO,
                _ => {
                    return Err(SiftError::InvalidParam {
                        msg: format!("mode is cast or text, not \"{mode_s}\""),
                    });
                }
            };
            let spec = parse_spec(spec_text)?;
            let mut sh = ptr::null_mut();
            // SAFETY: creates shredder and recheck handle.
            unsafe { sift_rs_shred_create(spec, ptr::null(), false, &mut sh) }?;
            let res = (|| -> Result<(), SiftError> {
                let cur = unsafe { sift_cpg_mcxt_current() };
                let mut rc = ptr::null_mut();
                unsafe { sift_rs_shred_recheck_create(cur, spec, &mut rc) }?;
                let ncols = unsafe { (*spec).ncols as usize };
                // SAFETY: sets mode byte for every column.
                unsafe { ptr::write_bytes((*rc).col, mode_byte, ncols) };
                let rsi = unsafe { crate::pg_prim::init_srf(fcinfo) }?;
                unsafe { sift_shred_recheck_begin(rc) };
                unsafe { sift_rs_shred_begin(sh) }?;
                unsafe { sift_rs_shred_value_rc(sh, jb, rc) }?;
                unsafe { sift_rs_shred_finish(sh) }?;
                let (sh_ref, sp_ref, rc_ref) = unsafe { (&*sh, &*spec, &*rc) };
                let err_msg = if rc_ref.err.is_null() {
                    None
                } else {
                    // SAFETY: extracts `ErrorData->message`.
                    let mp = unsafe { sift_cpg_errdata_msg(rc_ref.err.cast()) };
                    Some(
                        unsafe { CStr::from_ptr(mp) }
                            .to_str()
                            .unwrap_or("")
                            .to_owned(),
                    )
                };
                for c in 0..ncols {
                    // SAFETY: inspects column 0 slot.
                    let (cd, col) = unsafe { (&*sp_ref.cols.add(c), &*sh_ref.doc.col.add(c)) };
                    let st = unsafe { *col.state };
                    let val_s = if st == SIFT_SHRED_VALUE {
                        render_value(sh_ref, cd, unsafe { &*col.val })
                    } else {
                        String::new()
                    };
                    let cname = unsafe { CStr::from_ptr(cd.name) }.to_str().unwrap_or("");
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
                    unsafe { host_result!(sift_cpg_srf_put(rsi, vals.as_ptr(), nulls.as_ptr())) }?;
                }
                Ok(())
            })();
            // SAFETY: frees shredder.
            unsafe { sift_shred_free(sh) };
            res
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Parses `spec_text`, creates a shredder, initializes the SRF, runs `f`, and frees the shredder.
unsafe fn with_shred_srf<F>(
    fcinfo: *mut HostCallInfo,
    spec_text: *const c_char,
    f: F,
) -> Result<(), SiftError>
where
    F: FnOnce(*mut CSiftShredSpec, *mut CSiftShred, *mut c_void) -> Result<(), SiftError>,
{
    let spec = parse_spec(spec_text)?;
    let mut sh = ptr::null_mut();
    unsafe { sift_rs_shred_create(spec, ptr::null(), false, &mut sh) }?;
    let res = (|| -> Result<(), SiftError> {
        let rsi = unsafe { crate::pg_prim::init_srf(fcinfo) }?;
        f(spec, sh, rsi)
    })();
    // SAFETY: frees shredder.
    unsafe { sift_shred_free(sh) };
    res
}

/// Rust implementation of `sift_test_shred_summary`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_test_shred_summary(
    fcinfo: *mut HostCallInfo,
    jb: *const c_void,
    spec_text: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || unsafe {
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
                    host_result!(sift_cpg_srf_put(rsi, vals.as_ptr(), nulls.as_ptr()))?;
                }
                Ok(())
            })
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Rust implementation of `sift_test_shred_kern_rate`.
///
/// # Safety
/// `name`, `rate_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_test_shred_kern_rate(
    name: *const c_char,
    n_in: c_int,
    iters: c_int,
    rate_out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            if n_in < 4 || iters < 0 {
                return Err(SiftError::InvalidParam {
                    msg: "sift._test_shred_kern_rate: n must be at least 4 and iters at least 0"
                        .into(),
                });
            }
            // SAFETY: reads kernel name.
            let kname = unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("");
            let which = match kname {
                "state_counts" => 0,
                "state_bits" => 1,
                "minmax_i64" => 2,
                "minmax_f64" => 3,
                "expand_parents" => 4,
                _ => {
                    return Err(SiftError::InvalidParam {
                        msg: format!("unknown kernel \"{kname}\""),
                    });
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
                // SAFETY: invokes active SIMD kernel on aligned buffers.
                sink = sink.wrapping_add(unsafe {
                    sift_cpg_shred_kern_run(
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
                    )
                });
            }
            core::hint::black_box(sink);
            let secs = t0.elapsed().as_secs_f64().max(1e-9);
            // SAFETY: `rate_out` is writable.
            unsafe { *rate_out = (n as f64) * (iters as f64) / secs };
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Counts `SIFT_SHRED_VALUE` entries in a shredded document (`sift_test_shred_count`).
///
/// # Safety
/// `sh` must be a valid `CSiftShred` after `sift_rs_shred_jsonb`.
pub unsafe fn sift_rs_test_shred_count_vals(sh: *const CSiftShred) -> i64 {
    // SAFETY: `sh` and `sh.spec` are valid pointers.
    let (sh_ref, sp_ref) = unsafe { (&*sh, &*(*sh).spec) };
    let mut total = 0i64;
    let mut counts = [0u32; 4];
    let (mut mn_i, mut mx_i, mut mn_f, mut mx_f) = (0i64, 0i64, 0.0f64, 0.0f64);
    for c in 0..(sp_ref.ncols as usize) {
        // SAFETY: invokes active SIMD `state_counts` kernel for column `c`.
        unsafe {
            let grp = (*sp_ref.cols.add(c)).group as usize;
            let n = (*sh_ref.doc.grp.add(grp)).n;
            let st = (*sh_ref.doc.col.add(c)).state;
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
        }
        total += i64::from(counts[SIFT_SHRED_VALUE as usize]);
    }
    total
}

#[allow(dead_code)]
fn _unused_mcxt(_: *mut HostMemCtx) {}

/// Rust driver for `sift_test_dyn_jsonb_roundtrip` (`col_f1_test_pg.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_dyn_jsonb_roundtrip(
    rsi: *mut c_void,
    max_subcols: i32,
    gran_rows: i32,
    probe_key: *const c_char,
    probe_key_len: u32,
    probe_lo: i64,
    probe_hi: i64,
    probe_val: i64,
    probe_str: *const c_char,
    probe_str_len: u32,
    jbs: *const *const u8,
    jblens: *const usize,
    nulls: *const bool,
    nelems: c_int,
    jsonb_eq_cb: unsafe extern "C" fn(orig: *const u8, got: *const u8, got_len: usize) -> bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::host::f2_store::{
        sift_dyn_skip_may_match_i64, sift_dyn_skip_may_match_str, sift_dyn_zone_may_match_i64,
        sift_rs_cc_buf_free, sift_rs_dyn_builder_add_jsonb_bytes, sift_rs_dyn_builder_begin_row,
        sift_rs_dyn_builder_create, sift_rs_dyn_builder_drop, sift_rs_dyn_builder_end_row,
        sift_rs_dyn_builder_finish, sift_rs_dyn_deserialize, sift_rs_dyn_find_subcol,
        sift_rs_dyn_part_drop, sift_rs_dyn_part_stats, sift_rs_dyn_reconstruct_jsonb,
        sift_rs_dyn_serialize, sift_rs_dyn_subcol_zone,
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
            let b = unsafe { sift_rs_dyn_builder_create(&cfg) };
            let ne = nelems.max(0) as usize;
            for i in 0..ne {
                if unsafe { *nulls.add(i) } {
                    unsafe {
                        sift_rs_dyn_builder_begin_row(b);
                        sift_rs_dyn_builder_end_row(b);
                    }
                } else {
                    let (jb, jl) = unsafe { (*jbs.add(i), *jblens.add(i)) };
                    unsafe { sift_rs_dyn_builder_add_jsonb_bytes(b, jb, jl) }?;
                }
            }
            let part = unsafe { sift_rs_dyn_builder_finish(b) };
            unsafe { sift_rs_dyn_builder_drop(b) };
            let (mut wire_p, mut wire_len, mut wire_cap) = (ptr::null_mut::<u8>(), 0usize, 0usize);
            unsafe {
                sift_rs_dyn_serialize(part, false, &mut wire_p, &mut wire_len, &mut wire_cap)
            };
            let wire_part = unsafe { sift_rs_dyn_deserialize(wire_p, wire_len as u64) };
            let st = unsafe { sift_rs_dyn_part_stats(wire_part) };
            let mut reconstructed_ok = true;
            for i in 0..ne {
                if !reconstructed_ok || unsafe { *nulls.add(i) } {
                    continue;
                }
                let (mut found, mut gp, mut gl, mut gc) =
                    (false, ptr::null_mut::<u8>(), 0usize, 0usize);
                unsafe {
                    sift_rs_dyn_reconstruct_jsonb(
                        wire_part, i as u32, &mut found, &mut gp, &mut gl, &mut gc,
                    )
                }?;
                if !found || gp.is_null() || !unsafe { jsonb_eq_cb(*jbs.add(i), gp, gl) } {
                    reconstructed_ok = false;
                }
                if !gp.is_null() {
                    unsafe { sift_rs_cc_buf_free(gp, gl, gc) };
                }
            }
            let mut zone_pruned: i32 = 0;
            let mut skip_pruned: i32 = 0;
            let subcol = unsafe { sift_rs_dyn_find_subcol(wire_part, probe_key, probe_key_len) };
            if subcol >= 0 {
                for g in 0..st.ngranules {
                    let z = unsafe { sift_rs_dyn_subcol_zone(wire_part, subcol, g) };
                    if !unsafe { sift_dyn_zone_may_match_i64(z, probe_lo, probe_hi) } {
                        zone_pruned += 1;
                    }
                    if !unsafe { sift_dyn_skip_may_match_i64(z, probe_val) }
                        || (probe_str_len > 0
                            && !unsafe { sift_dyn_skip_may_match_str(z, probe_str, probe_str_len) })
                    {
                        skip_pruned += 1;
                    }
                }
            }
            unsafe {
                sift_rs_dyn_part_drop(wire_part);
                sift_rs_dyn_part_drop(part);
                if !wire_p.is_null() {
                    sift_rs_cc_buf_free(wire_p, wire_len, wire_cap);
                }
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
            unsafe { host_result!(sift_cpg_srf_put(rsi, vals.as_ptr(), nls.as_ptr())) }
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}
