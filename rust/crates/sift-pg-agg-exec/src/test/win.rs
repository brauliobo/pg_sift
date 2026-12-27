//! Rust-backed SQL test harnesses for `sift._test_window*` and `sift._test_vexpr*`
//! (`#[cfg(feature = "testing")]`), replacing `agg_exec_tests_b.c`.

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use std::sync::Mutex;

use sift_abi::SiftErrBuf;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_F64, SVEC_I32, SVEC_I64};

use crate::shared::exec_abi_vec::CSiftVec;
use crate::win::stream_abi::{
    CSiftWinBatch, CSiftWinFuncSpec, CSiftWinStats, CSiftWinVal, CSiftWindowSpec,
};
use crate::win::stream_step::{
    sift_rs_window_create, sift_rs_window_step, sift_window_free, sift_window_stats,
};

use crate::test::pg::TestResult;
use crate::test::pg::fc_arg;
use crate::test::pg::fc_bool;
use crate::test::pg::fc_i32;
use crate::test::pg::fc_i64;
use crate::test::pg::fc_string;
use crate::test::pg::form_tuple;
use crate::test::pg::init_srf;
use crate::test::pg::make_text_array;
use crate::test::pg::pg_cur_mcxt;
use crate::test::pg::pg_datum_fmt;
use crate::test::pg::pg_raise;
use crate::test::pg::pg_work_mem_kb;
use crate::test::pg::read_bool_arr;
use crate::test::pg::read_f64_arr;
use crate::test::pg::read_i64_arr;
use crate::test::pg::read_text_arr;
use crate::test::pg::srf_put;

use crate::consts::SIFT_WIN_NO_LIMIT;

use crate::consts::SWIN_AVG;
use crate::consts::SWIN_COUNT;
use crate::consts::SWIN_COUNT_STAR;
use crate::consts::SWIN_DENSE_RANK;
use crate::consts::SWIN_FIRST_VALUE;
use crate::consts::SWIN_LAG;
use crate::consts::SWIN_LEAD;
use crate::consts::SWIN_MAX;
use crate::consts::SWIN_MIN;
use crate::consts::SWIN_RANK;
use crate::consts::SWIN_ROW_NUMBER;
use crate::consts::SWIN_SUM;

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

// ---- 1. Window SQL test harness ----

struct WinSrcState {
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
    // SAFETY: `p` points to our pinned `WinSrcState`, `out` is a writable `CSiftWinBatch`.
    let s = unsafe { &mut *p.cast::<WinSrcState>() };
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
        s.p64[i] = if s.keys_i32 {
            s.p32[i] as i64
        } else {
            s.part[r]
        };
        s.o64[i] = if s.keys_i32 {
            s.o32[i] as i64
        } else {
            s.ord[r]
        };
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
    s.pv.len = n as u16;
    s.ov.len = n as u16;
    s.av.len = n as u16;
    s.afv.len = n as u16;
    s.pv.data = if s.keys_i32 {
        s.p32.as_mut_ptr().cast()
    } else {
        s.p64.as_mut_ptr().cast()
    };
    s.ov.data = if s.keys_i32 {
        s.o32.as_mut_ptr().cast()
    } else {
        s.o64.as_mut_ptr().cast()
    };
    s.av.data = s.a64.as_mut_ptr().cast();
    s.afv.data = s.f64v.as_mut_ptr().cast();
    s.pv.valid = s.pvalid.as_mut_ptr();
    s.ov.valid = s.ovalid.as_mut_ptr();
    s.av.valid = s.avalid.as_mut_ptr();
    s.afv.valid = s.afvalid.as_mut_ptr();
    // SAFETY: `out` is a valid writable `CSiftWinBatch`; `part`/`ord`/`arg` point to arrays owned by `sift_rs_window_step`.
    let b = unsafe { &mut *out };
    b.n = n as u16;
    unsafe {
        *b.part = &s.pv;
        *b.ord = &s.ov;
        for (f, &(u0, u1)) in s.use_arg.iter().enumerate() {
            *b.arg.add(f) = if u0 {
                &s.av
            } else if u1 {
                &s.afv
            } else {
                ptr::null()
            };
        }
    }
    b.tag = s.tag.as_ptr();
    b.mask = s.mask.as_ptr();
    s.pos += n;
    if s.granule != 0 {
        s.granules_read += 1;
    }
    true
}

unsafe extern "C" fn wsrc_skip_cb(p: *mut c_void, part_key: *const i64, part_nulls: *const bool) {
    // SAFETY: `p` points to `WinSrcState`, `part_key` and `part_nulls` have at least 1 entry.
    let s = unsafe { &mut *p.cast::<WinSrcState>() };
    if s.granule == 0 || unsafe { *part_nulls } {
        return;
    }
    let pk = unsafe { *part_key };
    while s.pos < s.n {
        let g = s.pos / s.granule;
        if s.pk_has_null[g] || s.pk_min[g] != pk || s.pk_max[g] != pk {
            break;
        }
        s.pos = s.n.min((g + 1) * s.granule);
    }
}

struct WinEmitCtx {
    rsi: *mut c_void,
    funcs: Vec<CSiftWinFuncSpec>,
    err: *mut SiftErrBuf,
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

fn fmt_win_val(f: &CSiftWinFuncSpec, v: CSiftWinVal, err: *mut SiftErrBuf) -> TestResult<String> {
    let is_f64 = f.arg_type == SVEC_F64
        && matches!(
            f.kind,
            SWIN_SUM | SWIN_AVG | SWIN_MIN | SWIN_MAX | SWIN_LAG | SWIN_LEAD | SWIN_FIRST_VALUE
        );
    let is_num128 = f.arg_type == SVEC_I64 && matches!(f.kind, SWIN_SUM | SWIN_AVG);
    if is_f64 {
        pg_datum_fmt(3, 0, v.as_f64(), 0, err)
    } else if is_num128 {
        if f.kind == SWIN_AVG {
            let raw = (((v.raw[1] as i32) as i64 as i128) << 64) | (v.raw[0] as u128 as i128);
            Ok(fmt_scaled_i128(
                raw,
                ((v.raw[1] >> 32) as i32).max(0) as usize,
            ))
        } else {
            let raw = ((v.raw[1] as i64 as i128) << 64) | (v.raw[0] as u128 as i128);
            Ok(raw.to_string())
        }
    } else {
        Ok(v.as_i64().to_string())
    }
}

unsafe extern "C" fn win_sink_cb(arg: *mut c_void, row_ptr: *const u8) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ctx = &mut *arg.cast::<WinEmitCtx>();
        if ctx.failed {
            return;
        }
        let nf = ctx.funcs.len();
        let (tag, part_idx, res_base, null_base) = {
            let base = row_ptr;
            let tag = ptr::read(base.cast::<u64>());
            let part_idx = ptr::read(base.add(8).cast::<u64>());
            let res_base = base.add(16).cast::<CSiftWinVal>();
            let null_base = res_base.add(nf).cast::<bool>();
            (tag, part_idx, res_base, null_base)
        };
        let mut strs: Vec<Option<String>> = Vec::with_capacity(nf);
        for (f, &isnull) in sift_pg_base::guard::opt_slice(null_base, nf)
            .iter()
            .enumerate()
        {
            if isnull {
                strs.push(None);
            } else {
                let v = *res_base.add(f);
                match fmt_win_val(&ctx.funcs[f], v, ctx.err) {
                    Ok(s) => strs.push(Some(s)),
                    Err(_) => {
                        ctx.failed = true;
                        return;
                    }
                }
            }
        }
        let Ok(arr_d) = make_text_array(&strs, ctx.err) else {
            ctx.failed = true;
            return;
        };
        if srf_put(
            ctx.rsi,
            &[tag, part_idx, arr_d],
            &[false, false, false],
            ctx.err,
        )
        .is_err()
        {
            ctx.failed = true;
        }
    }
}

fn parse_win_func(text: &str, err: *mut SiftErrBuf) -> TestResult<(CSiftWinFuncSpec, bool, bool)> {
    let toks: Vec<&str> = text.split(':').take(6).collect();
    // SAFETY: zeroed `CSiftWinFuncSpec` is valid.
    let mut f: CSiftWinFuncSpec = unsafe { MaybeUninit::zeroed().assume_init() };
    f.arg_type = SVEC_I64;
    f.offset = 1;
    f.range_frame = true;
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
        other => return Err(pg_raise(0, &format!("unknown function \"{other}\""), err)),
    };
    let mut use_arg = false;
    let mut use_argf = false;
    let mut rows = false;
    let mut nnum = 0;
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

pub fn run_window(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let rsi = init_srf(fcinfo, err)?;
        let (part, pn) = read_i64_arr(fcinfo, 0, err)?;
        let (ord, on) = read_i64_arr(fcinfo, 1, err)?;
        let (arg, an) = read_i64_arr(fcinfo, 2, err)?;
        let (argf, afn) = read_f64_arr(fcinfo, 3, err)?;
        let (ftexts, _) = read_text_arr(fcinfo, 4, err)?;
        let (_, b_null, _) = fc_arg(fcinfo, 5, err)?;
        let batch = if b_null {
            SIFT_VEC_LEN
        } else {
            (fc_i32(fcinfo, 5, err)? as usize).min(SIFT_VEC_LEN).max(1)
        };
        let (_, m_null, _) = fc_arg(fcinfo, 6, err)?;
        let mode_s = if m_null {
            "window".to_owned()
        } else {
            fc_string(fcinfo, 6, err)?
        };
        let (_, tk_null, _) = fc_arg(fcinfo, 7, err)?;
        let topk_k = if tk_null { 0 } else { fc_i64(fcinfo, 7, err)? };
        let (_, off_null, _) = fc_arg(fcinfo, 8, err)?;
        let offset = if off_null {
            0u64
        } else {
            fc_i64(fcinfo, 8, err)?.max(0) as u64
        };
        let (_, lim_null, _) = fc_arg(fcinfo, 9, err)?;
        let limit = if lim_null {
            SIFT_WIN_NO_LIMIT
        } else {
            fc_i64(fcinfo, 9, err)?.max(0) as u64
        };
        let (_, act_null, _) = fc_arg(fcinfo, 10, err)?;
        let act = if act_null {
            None
        } else {
            Some(read_bool_arr(fcinfo, 10, err)?.0)
        };
        let (_, k32_null, _) = fc_arg(fcinfo, 11, err)?;
        let keys_i32 = !k32_null && fc_bool(fcinfo, 11, err)?;
        let (_, gr_null, _) = fc_arg(fcinfo, 12, err)?;
        let granule = if gr_null {
            0
        } else {
            (fc_i32(fcinfo, 12, err)?.max(0) as usize).min(SIFT_VEC_LEN)
        };

        let np = part.len();
        let mut funcs = Vec::with_capacity(ftexts.len());
        let mut use_arg = Vec::with_capacity(ftexts.len());
        for ft in &ftexts {
            let (f, u0, u1) = parse_win_func(ft, err)?;
            funcs.push(f);
            use_arg.push((u0, u1));
        }
        let mut pk_min = Vec::new();
        let mut pk_max = Vec::new();
        let mut pk_has_null = Vec::new();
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
        let mut spec: CSiftWindowSpec = MaybeUninit::zeroed().assume_init();
        spec.mode = match mode_s.as_str() {
            "first" => 1,
            "last" => 2,
            _ => 0,
        };
        spec.n_part = 1;
        spec.n_ord = 1;
        spec.n_funcs = funcs.len() as c_int;
        spec.funcs = funcs.as_mut_ptr();
        if topk_k > 0 {
            spec.topk.active = true;
            spec.topk.func = 0;
            spec.topk.k = topk_k;
        }
        spec.offset = offset;
        spec.limit = limit;

        let mut emit_ctx = Box::new(WinEmitCtx {
            rsi,
            funcs,
            err,
            failed: false,
        });
        let cx = pg_cur_mcxt(err)?;
        let max_bytes = (pg_work_mem_kb(err)?.max(64) as u64) * 1024;
        let mut w_ptr = ptr::null_mut();
        let st = sift_rs_window_create(
            cx,
            &spec,
            max_bytes,
            Some(wsrc_next_cb),
            Some(wsrc_skip_cb),
            (&mut *src as *mut WinSrcState).cast(),
            Some(win_sink_cb),
            (&mut *emit_ctx as *mut WinEmitCtx).cast(),
            &mut w_ptr,
            err,
        );
        if !st.is_ok() {
            return Err(st);
        }
        loop {
            let mut more = false;
            let step_st = sift_rs_window_step(w_ptr, &mut more, err);
            if !step_st.is_ok() {
                sift_window_free(w_ptr);
                return Err(step_st);
            }
            if !more || emit_ctx.failed {
                break;
            }
        }
        let ws: CSiftWinStats = *sift_window_stats(w_ptr);
        sift_window_free(w_ptr);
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

pub fn run_window_stats(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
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
    Ok((form_tuple(fcinfo, &vals, &nulls, err)?, false))
}
