use crate::consts::{
    SIFT_WIN_NO_LIMIT, SWIN_AVG, SWIN_COUNT, SWIN_COUNT_STAR, SWIN_DENSE_RANK, SWIN_FIRST_VALUE, SWIN_LAG, SWIN_LEAD,
    SWIN_MAX, SWIN_MIN, SWIN_RANK, SWIN_ROW_NUMBER, SWIN_SUM,
};
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use crate::test::pg::{
    SrfOut, TestResult, fc_arg, fc_bool, fc_i32, fc_i64, fc_string, form_tuple, init_srf, make_text_array, pg_cur_mcxt,
    pg_datum_fmt, pg_raise, pg_work_mem_kb, read_bool_arr, read_f64_arr, read_i64_arr, read_text_arr, srf_put,
};
use crate::win::stream_abi::{CSiftWinBatch, CSiftWinFuncSpec, CSiftWinStats, CSiftWinVal, CSiftWindowSpec};
use crate::win::stream_step::{sift_rs_window_create, sift_rs_window_step, sift_window_free};
use core::ffi::c_void;
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_F64, SVEC_I32, SVEC_I64};
use sift_pg_base::pg::{McxtOps, McxtRef};
use std::sync::Mutex;
#[derive(Copy, Clone, Default)]
struct LastWinStats {
    rows_in: u64,
    rows_looked: u64,
    rows_out: u64,
    skips: u64,
    max_pending: u64,
    granules_read: i64,
    granules_total: i64,
}
static LAST_WIN_STATS: Mutex<LastWinStats> = Mutex::new(LastWinStats {
    rows_in: 0,
    rows_looked: 0,
    rows_out: 0,
    skips: 0,
    max_pending: 0,
    granules_read: 0,
    granules_total: 0,
});
struct WinSrcState {
    error: Option<sift_host::SiftError>,
    n: usize,
    pos: usize,
    batch: usize,
    granule: usize,
    part: Vec<i64>,
    ord: Vec<i64>,
    arg: Vec<i64>,
    argf: Vec<f64>,
    pn: Vec<bool>,
    on: Vec<bool>,
    an: Vec<bool>,
    afn: Vec<bool>,
    act: Option<Vec<bool>>,
    keys_i32: bool,
    use_arg: Vec<(bool, bool)>,
    pk_min: Vec<i64>,
    pk_max: Vec<i64>,
    pk_has_null: Vec<bool>,
    granules_read: i64,
    p32: Vec<i32>,
    o32: Vec<i32>,
    p64: Vec<i64>,
    o64: Vec<i64>,
    a64: Vec<i64>,
    f64v: Vec<f64>,
    pvalid: [u64; SIFT_VEC_WORDS],
    ovalid: [u64; SIFT_VEC_WORDS],
    avalid: [u64; SIFT_VEC_WORDS],
    afvalid: [u64; SIFT_VEC_WORDS],
    tag: [u64; SIFT_VEC_LEN],
    mask: [u64; SIFT_VEC_WORDS],
    pv: CSiftVec,
    ov: CSiftVec,
    av: CSiftVec,
    afv: CSiftVec,
}
unsafe extern "C" fn wsrc_next_cb(p: *mut c_void, out: *mut CSiftWinBatch) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
        unsafe {
            let s = &mut *p.cast::<WinSrcState>();
            let len = if s.granule != 0 { s.granule } else { s.batch };
            if s.pos >= s.n {
                return false;
            }
            let n = len.min(s.n - s.pos);
            s.pvalid.fill(0);
            s.ovalid.fill(0);
            s.avalid.fill(0);
            s.afvalid.fill(0);
            s.mask.fill(0);
            for i in 0..n {
                let r = s.pos + i;
                s.p32[i] = s.part[r] as i32;
                s.o32[i] = s.ord[r] as i32;
                s.p64[i] = if s.keys_i32 { s.p32[i] as i64 } else { s.part[r] };
                s.o64[i] = if s.keys_i32 { s.o32[i] as i64 } else { s.ord[r] };
                s.a64[i] = s.arg[r];
                s.f64v[i] = s.argf[r];
                if !s.pn[r] {
                    s.pvalid[i >> 6] |= 1u64 << (i & 63);
                }
                if !s.on[r] {
                    s.ovalid[i >> 6] |= 1u64 << (i & 63);
                }
                if !s.an[r] {
                    s.avalid[i >> 6] |= 1u64 << (i & 63);
                }
                if !s.afn[r] {
                    s.afvalid[i >> 6] |= 1u64 << (i & 63);
                }
                let active = s.act.as_ref().map_or(true, |a| a[r]);
                if active {
                    s.mask[i >> 6] |= 1u64 << (i & 63);
                }
                s.tag[i] = r as u64;
            }
            let p_data = if s.keys_i32 { s.p32.as_mut_ptr().cast() } else { s.p64.as_mut_ptr().cast() };
            let o_data = if s.keys_i32 { s.o32.as_mut_ptr().cast() } else { s.o64.as_mut_ptr().cast() };
            for (dst, data, valid) in [
                (&mut s.pv, p_data, s.pvalid.as_mut_ptr()),
                (&mut s.ov, o_data, s.ovalid.as_mut_ptr()),
                (&mut s.av, s.a64.as_mut_ptr().cast(), s.avalid.as_mut_ptr()),
                (&mut s.afv, s.f64v.as_mut_ptr().cast(), s.afvalid.as_mut_ptr()),
            ] {
                *dst = match CSiftVec::from_parts(CSiftVecParts { len: n as u16, data, valid, ..dst.parts() }) {
                    Ok(v) => v,
                    Err(e) => {
                        s.error = Some(e);
                        return false;
                    }
                };
            }
            let b = &mut *out;
            b.n = n as u16;
            *b.part = &s.pv;
            *b.ord = &s.ov;
            for (slot, &(u0, u1)) in
                sift_pg_base::guard::opt_slice_mut(b.arg, s.use_arg.len()).iter_mut().zip(&s.use_arg)
            {
                *slot = if u0 {
                    &s.av
                } else if u1 {
                    &s.afv
                } else {
                    ptr::null()
                };
            }
            b.tag = s.tag.as_ptr();
            b.mask = s.mask.as_ptr();
            s.pos += n;
            if s.granule != 0 {
                s.granules_read += 1;
            }
            true
        }
    })
}
unsafe extern "C" fn wsrc_skip_cb(p: *mut c_void, part_key: *const i64, part_nulls: *const bool) {
    sift_pg_base::ffi_catch_or!((), {
        unsafe {
            let s = &mut *p.cast::<WinSrcState>();
            if s.granule == 0 || *part_nulls {
                return;
            }
            let pk = *part_key;
            while s.pos < s.n {
                let g = s.pos / s.granule;
                if s.pk_has_null[g] || s.pk_min[g] != pk || s.pk_max[g] != pk {
                    break;
                }
                s.pos = s.n.min((g + 1) * s.granule);
            }
        }
    })
}
struct WinEmitCtx {
    rsi: SrfOut,
    funcs: Vec<CSiftWinFuncSpec>,
    failed: bool,
}
pub fn fmt_scaled_i128(raw: i128, scale: usize) -> String {
    if scale == 0 {
        return raw.to_string();
    }
    let neg = raw < 0;
    let digits = raw.unsigned_abs().to_string();
    let total = digits.len().max(scale + 1);
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    for at in 0..total {
        if at == total - scale {
            out.push('.');
        }
        if at < total - digits.len() {
            out.push('0');
        } else {
            out.push(digits.as_bytes()[at - (total - digits.len())] as char);
        }
    }
    out
}
fn fmt_win_val(f: &CSiftWinFuncSpec, v: CSiftWinVal) -> TestResult<String> {
    let is_f64 = f.arg_type == SVEC_F64
        && matches!(f.kind, SWIN_SUM | SWIN_AVG | SWIN_MIN | SWIN_MAX | SWIN_LAG | SWIN_LEAD | SWIN_FIRST_VALUE);
    let is_num128 = f.arg_type == SVEC_I64 && matches!(f.kind, SWIN_SUM | SWIN_AVG);
    if is_f64 {
        pg_datum_fmt(3, 0, v.as_f64(), 0)
    } else if is_num128 {
        if f.kind == SWIN_AVG {
            let raw = (((v.raw[1] as i32) as i64 as i128) << 64) | (v.raw[0] as u128 as i128);
            Ok(fmt_scaled_i128(raw, ((v.raw[1] >> 32) as i32).max(0) as usize))
        } else {
            let raw = ((v.raw[1] as i64 as i128) << 64) | (v.raw[0] as u128 as i128);
            Ok(raw.to_string())
        }
    } else {
        Ok(v.as_i64().to_string())
    }
}
unsafe extern "C" fn win_sink_cb(arg: *mut c_void, row_ptr: *const u8) {
    sift_pg_base::ffi_catch_or!((), {
        unsafe {
            let ctx = &mut *arg.cast::<WinEmitCtx>();
            if ctx.failed {
                return;
            }
            let nf = ctx.funcs.len();
            let res_off = 16;
            let null_off = res_off + nf * core::mem::size_of::<CSiftWinVal>();
            let row = sift_pg_base::guard::opt_slice(row_ptr, null_off + nf);
            let tag = u64::from_ne_bytes(row[0..8].try_into().unwrap());
            let part_idx = u64::from_ne_bytes(row[8..16].try_into().unwrap());
            let res = sift_pg_base::guard::opt_slice(row[res_off..].as_ptr().cast::<CSiftWinVal>(), nf);
            let mut strs: Vec<Option<String>> = Vec::with_capacity(nf);
            for (f, &isnull) in row[null_off..null_off + nf].iter().enumerate() {
                if isnull != 0 {
                    strs.push(None);
                } else {
                    match fmt_win_val(&ctx.funcs[f], res[f]) {
                        Ok(s) => strs.push(Some(s)),
                        Err(_) => {
                            ctx.failed = true;
                            return;
                        }
                    }
                }
            }
            let Ok(arr_d) = make_text_array(&strs) else {
                ctx.failed = true;
                return;
            };
            if srf_put(ctx.rsi, &[tag, part_idx, arr_d], &[false, false, false]).is_err() {
                ctx.failed = true;
            }
        }
    })
}
fn parse_win_func(text: &str) -> TestResult<(CSiftWinFuncSpec, bool, bool)> {
    let toks: Vec<&str> = text.split(':').take(6).collect();
    let mut f = CSiftWinFuncSpec { arg_type: SVEC_I64, offset: 1, range_frame: true, ..Default::default() };
    f.kind = match toks.first().copied().unwrap_or("") {
        "row_number" => SWIN_ROW_NUMBER,
        "rank" => SWIN_RANK,
        "dense_rank" => SWIN_DENSE_RANK,
        "lag" => SWIN_LAG,
        "lead" => SWIN_LEAD,
        "first_value" => SWIN_FIRST_VALUE,
        "count" => SWIN_COUNT,
        "sum" => SWIN_SUM,
        "avg" => SWIN_AVG,
        "min" => SWIN_MIN,
        "max" => SWIN_MAX,
        other => return Err(pg_raise(0, &format!("unknown function \"{other}\""))),
    };
    let (mut use_arg, mut use_argf, mut rows, mut nnum) = (false, false, false, 0);
    for &tk in toks.iter().skip(1) {
        if tk == "*" {
            f.kind = SWIN_COUNT_STAR;
        } else if tk == "arg" {
            use_arg = true;
        } else if tk == "argf" {
            use_argf = true;
            f.arg_type = SVEC_F64;
        } else if tk == "rows" {
            rows = true;
        } else if nnum == 0 {
            nnum += 1;
            f.offset = tk.parse::<u32>().unwrap_or(1);
        } else {
            nnum += 1;
            f.has_default = true;
            if f.arg_type == SVEC_F64 {
                f.default_val = CSiftWinVal::from_f64(tk.parse::<f64>().unwrap_or(0.0));
            } else {
                f.default_val = CSiftWinVal::from_i64(tk.parse::<i64>().unwrap_or(0));
            }
        }
    }
    f.range_frame = !rows;
    Ok((f, use_arg, use_argf))
}
pub fn run_window(fcinfo: &sift_abi::HostCallInfo) -> TestResult<(u64, bool)> {
    unsafe {
        let rsi = init_srf(fcinfo)?;
        let (part, pn) = read_i64_arr(fcinfo, 0)?;
        let (ord, on) = read_i64_arr(fcinfo, 1)?;
        let (arg, an) = read_i64_arr(fcinfo, 2)?;
        let (argf, afn) = read_f64_arr(fcinfo, 3)?;
        let (ftexts, _) = read_text_arr(fcinfo, 4)?;
        let (_, b_null, _) = fc_arg(fcinfo, 5)?;
        let batch = if b_null { SIFT_VEC_LEN } else { (fc_i32(fcinfo, 5)? as usize).min(SIFT_VEC_LEN).max(1) };
        let (_, m_null, _) = fc_arg(fcinfo, 6)?;
        let mode_s = if m_null { "window".to_owned() } else { fc_string(fcinfo, 6)? };
        let (_, tk_null, _) = fc_arg(fcinfo, 7)?;
        let topk_k = if tk_null { 0 } else { fc_i64(fcinfo, 7)? };
        let (_, off_null, _) = fc_arg(fcinfo, 8)?;
        let offset = if off_null { 0u64 } else { fc_i64(fcinfo, 8)?.max(0) as u64 };
        let (_, lim_null, _) = fc_arg(fcinfo, 9)?;
        let limit = if lim_null { SIFT_WIN_NO_LIMIT } else { fc_i64(fcinfo, 9)?.max(0) as u64 };
        let (_, act_null, _) = fc_arg(fcinfo, 10)?;
        let act = if act_null { None } else { Some(read_bool_arr(fcinfo, 10)?.0) };
        let (_, k32_null, _) = fc_arg(fcinfo, 11)?;
        let keys_i32 = !k32_null && fc_bool(fcinfo, 11)?;
        let (_, gr_null, _) = fc_arg(fcinfo, 12)?;
        let granule = if gr_null { 0 } else { (fc_i32(fcinfo, 12)?.max(0) as usize).min(SIFT_VEC_LEN) };
        let np = part.len();
        let mut funcs = Vec::with_capacity(ftexts.len());
        let mut use_arg = Vec::with_capacity(ftexts.len());
        for ft in &ftexts {
            let (f, u0, u1) = parse_win_func(ft)?;
            funcs.push(f);
            use_arg.push((u0, u1));
        }
        let (mut pk_min, mut pk_max, mut pk_has_null) = (Vec::new(), Vec::new(), Vec::new());
        let granules_total = if granule != 0 {
            let ng = np.div_ceil(granule);
            for g in 0..ng {
                let mut mn = i64::MAX;
                let mut mx = i64::MIN;
                let mut hn = false;
                for r in (g * granule)..np.min((g + 1) * granule) {
                    hn |= pn[r];
                    mn = mn.min(part[r]);
                    mx = mx.max(part[r]);
                }
                pk_min.push(mn);
                pk_max.push(mx);
                pk_has_null.push(hn);
            }
            ng as i64
        } else {
            0
        };
        let make_vec = CSiftVec::empty_typed;
        let mut src = Box::new(WinSrcState {
            error: None,
            n: np,
            pos: 0,
            batch,
            granule,
            part,
            ord,
            arg,
            argf,
            pn,
            on,
            an,
            afn,
            act,
            keys_i32,
            use_arg,
            pk_min,
            pk_max,
            pk_has_null,
            granules_read: 0,
            p32: vec![0; SIFT_VEC_LEN + 16],
            o32: vec![0; SIFT_VEC_LEN + 16],
            p64: vec![0; SIFT_VEC_LEN + 16],
            o64: vec![0; SIFT_VEC_LEN + 16],
            a64: vec![0; SIFT_VEC_LEN + 16],
            f64v: vec![0.0; SIFT_VEC_LEN + 16],
            pvalid: [0; SIFT_VEC_WORDS],
            ovalid: [0; SIFT_VEC_WORDS],
            avalid: [0; SIFT_VEC_WORDS],
            afvalid: [0; SIFT_VEC_WORDS],
            tag: [0; SIFT_VEC_LEN],
            mask: [0; SIFT_VEC_WORDS],
            pv: make_vec(if keys_i32 { SVEC_I32 } else { SVEC_I64 }),
            ov: make_vec(if keys_i32 { SVEC_I32 } else { SVEC_I64 }),
            av: make_vec(SVEC_I64),
            afv: make_vec(SVEC_F64),
        });
        let mut spec = CSiftWindowSpec::default();
        spec.mode = match mode_s.as_str() {
            "first" => 1,
            "last" => 2,
            _ => 0,
        };
        spec.n_part = 1;
        spec.n_ord = 1;
        spec.n_funcs = funcs.len() as i32;
        spec.funcs = funcs.as_mut_ptr();
        if topk_k > 0 {
            spec.topk.active = true;
            spec.topk.func = 0;
            spec.topk.k = topk_k;
        }
        spec.offset = offset;
        spec.limit = limit;
        let mut emit_ctx = Box::new(WinEmitCtx { rsi, funcs, failed: false });
        let cx = pg_cur_mcxt()?;
        let (datum, is_null, _) = fc_arg(fcinfo, 0)?;
        if !is_null {
            use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
            let parent = McxtRef::from_raw(cx);
            let child = PgMemCtx::small(parent, c"window datum copy test")?;
            parent.switch(|| -> TestResult<()> {
                crate::leaf::sift_r3_datum_copy_in(child.mcxt(), datum, false, -1)?;
                if pg_cur_mcxt()? != cx {
                    return Err(sift_host::SiftError::invariant("window datum copy changed the caller memory context"));
                }
                Ok(())
            })?;
        }
        let max_bytes = (pg_work_mem_kb()?.max(64) as u64) * 1024;
        let mut w = sift_rs_window_create(
            McxtRef::from_raw(cx),
            &spec,
            max_bytes,
            Some(wsrc_next_cb),
            Some(wsrc_skip_cb),
            sift_pg_base::pg::borrow::PgRef::from_raw(&raw mut *src),
            Some(win_sink_cb),
            sift_pg_base::pg::borrow::PgRef::from_raw(&raw mut *emit_ctx),
        )?;
        loop {
            match sift_rs_window_step(&mut w) {
                Ok(more) => {
                    if !more || emit_ctx.failed {
                        break;
                    }
                }
                Err(e) => {
                    sift_window_free(w);
                    return Err(e);
                }
            }
        }
        let ws: CSiftWinStats = w.st;
        sift_window_free(w);
        if let Some(e) = src.error.take() {
            return Err(e);
        }
        if let Ok(mut guard) = LAST_WIN_STATS.lock() {
            *guard = LastWinStats {
                rows_in: ws.rows_in,
                rows_looked: ws.rows_looked,
                rows_out: ws.rows_out,
                skips: ws.skips,
                max_pending: ws.max_pending,
                granules_read: src.granules_read,
                granules_total,
            };
        }
        Ok((0, false))
    }
}
pub fn run_window_stats(fcinfo: &sift_abi::HostCallInfo) -> TestResult<(u64, bool)> {
    let st = LAST_WIN_STATS.lock().map(|g| *g).unwrap_or_default();
    let vals = [
        st.rows_in,
        st.rows_looked,
        st.rows_out,
        st.skips,
        st.max_pending,
        st.granules_read as u64,
        st.granules_total as u64,
    ];
    let nulls = [false; 7];
    Ok((form_tuple(fcinfo, &vals, &nulls)?, false))
}
