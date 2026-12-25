//! Arithmetic, cast, comparison, membership, calendar, string, and JSONB
//! instruction handlers for [`crate::vm::VexprCtx`].

use sift_vec::{BitMask2048, PredOp, VecTag, f8_cmp};

use crate::arith::{
    arith_f32, arith_f64, arith_i16, arith_i32, arith_i64, arith_i128, pow10_i64, pow10_i128,
};
use crate::cal::{
    ExtractOutput, VxField, VxUnit, vcal_date_to_ts, vcal_date_trunc, vcal_extract_date,
    vcal_extract_ts,
};
use crate::fail::{FailTracker, VexprErrKind};
use crate::ir::{StrUnaryOp, VecImm, VecOp, VecOpCode, VopFlags};
use crate::jsonb_slice::JsonbSlice;
use crate::str_ops::{pg_substr, str_lower, str_upper};
use crate::vm::{RegBuf, RegSlot, VMask, VexprCtx, empty_reg_buf};

pub(crate) fn op_arith(
    ctx: &mut VexprCtx,
    op: &VecOp,
    act: &BitMask2048,
    n: u16,
    nw: usize,
    fail: &mut FailTracker,
) {
    let unary = matches!(op.op, VecOpCode::Neg | VecOpCode::Abs);
    let const_b = op.flags.contains(VopFlags::CONST_B);
    let ra = ctx.regs[usize::from(op.a)].clone();
    let rb = if unary || const_b {
        None
    } else {
        Some(ctx.regs[usize::from(op.b)].clone())
    };

    let mut valid = BitMask2048::ZERO;
    let mut nan = BitMask2048::ZERO;
    let mut has_nan = false;
    let mut chk = BitMask2048::ZERO;

    for w in 0..nw {
        let va = ra.valid.words[w];
        let vb = rb.as_ref().map_or(u64::MAX, |r| r.valid.words[w]);
        let res_v = va & vb;
        valid.words[w] = res_v;
        chk.words[w] = act.words[w] & res_v;

        if ra.has_nan || rb.as_ref().is_some_and(|r| r.has_nan) {
            let na = ra.nan.words[w];
            let nb = rb.as_ref().map_or(0, |r| r.nan.words[w]);
            let ka = va | na;
            let kb = rb
                .as_ref()
                .map_or(u64::MAX, |r| r.valid.words[w] | r.nan.words[w]);
            let rn = (na | nb) & ka & kb;
            nan.words[w] = rn;
            has_nan |= rn != 0;
        }
    }
    valid.mask_tail(n);
    nan.mask_tail(n);
    chk.mask_tail(n);

    if has_nan {
        for r in act.iter_ones(n) {
            if nan.get(usize::from(r)) {
                fail.record(u32::from(r), VexprErrKind::NumericNanUnsupported);
                break;
            }
        }
    }

    let len = usize::from(n);
    let buf = dispatch_arith_buf(op, &ra.buf, rb.as_ref().map(|r| &r.buf), &chk, n, len, fail);

    ctx.regs[usize::from(op.dst)] = RegSlot {
        ty: op.ty,
        scale: op.scale,
        valid,
        nan,
        has_nan,
        buf,
    };
}

fn dispatch_arith_buf(
    op: &VecOp,
    ra: &RegBuf,
    rb: Option<&RegBuf>,
    chk: &BitMask2048,
    n: u16,
    len: usize,
    fail: &mut FailTracker,
) -> RegBuf {
    match (op.ty, ra) {
        (VecTag::I32, RegBuf::I32(xa)) => {
            let mut out = vec![0i32; len];
            let xb = rb.and_then(|r| match r {
                RegBuf::I32(v) => Some(v.as_slice()),
                _ => None,
            });
            let imm = if let VecImm::I64(v) = op.imm {
                v as i32
            } else {
                0
            };
            let f = if op.flags.contains(VopFlags::INT2) {
                arith_i16
            } else {
                arith_i32
            };
            f(op.op, xa, xb, imm, chk, n, &mut out, fail);
            RegBuf::I32(out)
        }
        (VecTag::I64 | VecTag::Num64, RegBuf::I64(xa)) => {
            let mut out = vec![0i64; len];
            let xb = rb.and_then(|r| match r {
                RegBuf::I64(v) => Some(v.as_slice()),
                _ => None,
            });
            let imm = if let VecImm::I64(v) = op.imm { v } else { 0 };
            arith_i64(op.op, xa, xb, imm, chk, n, &mut out, fail);
            RegBuf::I64(out)
        }
        (VecTag::Num128, RegBuf::I128(xa)) => {
            let mut out = vec![0i128; len];
            let xb = rb.and_then(|r| match r {
                RegBuf::I128(v) => Some(v.as_slice()),
                _ => None,
            });
            let imm = match op.imm {
                VecImm::I128(v) => v,
                VecImm::I64(v) => i128::from(v),
                _ => 0,
            };
            arith_i128(op.op, xa, xb, imm, chk, n, &mut out, fail);
            RegBuf::I128(out)
        }
        (VecTag::F64, RegBuf::F64(xa)) => {
            let mut out = vec![0.0f64; len];
            let xb = match rb {
                Some(RegBuf::F64(v)) => Some(v.as_slice()),
                _ => None,
            };
            let imm = match op.imm {
                VecImm::F64(v) => v,
                _ => 0.0,
            };
            if op.flags.contains(VopFlags::FLOAT4) {
                arith_f32(op.op, xa, xb, imm, chk, n, &mut out, fail);
            } else {
                arith_f64(op.op, xa, xb, imm, chk, n, &mut out, fail);
            }
            RegBuf::F64(out)
        }
        _ => empty_reg_buf(op.ty, len),
    }
}

fn rescale_slice<T: Copy + Default>(
    src: &[T],
    mul: Option<T>,
    chk: &BitMask2048,
    n: u16,
    fail: &mut FailTracker,
    checked_mul: impl Fn(T, T) -> Option<T>,
) -> Vec<T> {
    let mut out = vec![T::default(); usize::from(n)];
    for r in chk.iter_ones(n) {
        let i = usize::from(r);
        match mul.and_then(|m| checked_mul(src[i], m)) {
            Some(res) => out[i] = res,
            None => fail.record(u32::from(r), VexprErrKind::Int8OutOfRange),
        }
    }
    out
}

pub(crate) fn op_rescale(
    ctx: &mut VexprCtx,
    dst: usize,
    a: usize,
    op: &VecOp,
    act: &BitMask2048,
    n: u16,
    fail: &mut FailTracker,
) {
    let src = ctx.regs[a].clone();
    let shift = op.aux.max(0) as u32;
    let mut chk = *act;
    chk.bitand_assign(&src.valid, n);
    let buf = match &src.buf {
        RegBuf::I64(v) => RegBuf::I64(rescale_slice(
            v,
            pow10_i64(shift),
            &chk,
            n,
            fail,
            i64::checked_mul,
        )),
        RegBuf::I128(v) => RegBuf::I128(rescale_slice(
            v,
            pow10_i128(shift),
            &chk,
            n,
            fail,
            i128::checked_mul,
        )),
        other => other.clone(),
    };
    ctx.regs[dst] = RegSlot {
        ty: op.ty,
        scale: op.scale,
        valid: src.valid,
        nan: src.nan,
        has_nan: src.has_nan,
        buf,
    };
}

pub(crate) fn op_cast(
    ctx: &mut VexprCtx,
    dst: usize,
    a: usize,
    op: &VecOp,
    act: &BitMask2048,
    n: u16,
    fail: &mut FailTracker,
) {
    let src = ctx.regs[a].clone();
    let len = usize::from(n);
    let mut chk = *act;
    chk.bitand_assign(&src.valid, n);

    let buf = match (&src.buf, op.ty_to) {
        (RegBuf::I32(v), VecTag::I64)
            if op.zone.is_some() || op.flags.contains(VopFlags::EXPLICIT_TZ) =>
        {
            let mut out = vec![0i64; len];
            if let Some(bad) = vcal_date_to_ts(v, n, op.zone.as_ref(), &chk, &mut out) {
                fail.record(bad, VexprErrKind::DateOutOfRange);
            }
            RegBuf::I64(out)
        }
        (RegBuf::I32(v), VecTag::I64 | VecTag::Num64) => {
            let mul = if op.ty_to == VecTag::Num64 && op.aux > 0 {
                pow10_i64(op.aux as u32).unwrap_or(1)
            } else {
                1
            };
            RegBuf::I64(v[..len].iter().map(|&x| i64::from(x) * mul).collect())
        }
        (RegBuf::I32(v), VecTag::F64) => {
            RegBuf::F64(v[..len].iter().map(|&x| f64::from(x)).collect())
        }
        (RegBuf::I64(v), VecTag::I32) => {
            let mut out = vec![0i32; len];
            for r in chk.iter_ones(n) {
                let i = usize::from(r);
                match i32::try_from(v[i]) {
                    Ok(x) => out[i] = x,
                    Err(_) => fail.record(u32::from(r), VexprErrKind::Int4OutOfRange),
                }
            }
            RegBuf::I32(out)
        }
        (RegBuf::I64(v), VecTag::F64) => {
            let div = if op.ty == VecTag::Num64 && op.scale > 0 {
                10f64.powi(i32::from(op.scale))
            } else {
                1.0
            };
            RegBuf::F64(v[..len].iter().map(|&x| (x as f64) / div).collect())
        }
        (RegBuf::I64(v), VecTag::Num128) => {
            let mul = if op.aux > 0 {
                pow10_i128(op.aux as u32).unwrap_or(1)
            } else {
                1
            };
            RegBuf::I128(v[..len].iter().map(|&x| i128::from(x) * mul).collect())
        }
        (RegBuf::I128(v), VecTag::F64) => {
            let div = if op.scale > 0 {
                10f64.powi(i32::from(op.scale))
            } else {
                1.0
            };
            RegBuf::F64(v[..len].iter().map(|&x| (x as f64) / div).collect())
        }
        (RegBuf::F64(v), VecTag::I64) => {
            let mut out = vec![0i64; len];
            for r in chk.iter_ones(n) {
                let i = usize::from(r);
                let rounded = v[i].round();
                if !rounded.is_finite()
                    || rounded < (i64::MIN as f64)
                    || rounded >= 9_223_372_036_854_775_808.0
                {
                    fail.record(u32::from(r), VexprErrKind::Int8OutOfRange);
                } else {
                    out[i] = rounded as i64;
                }
            }
            RegBuf::I64(out)
        }
        (other, _) => other.clone(),
    };

    ctx.regs[dst] = RegSlot {
        ty: op.ty_to,
        scale: if op.ty_to == VecTag::F64 { 0 } else { op.scale },
        valid: src.valid,
        nan: src.nan,
        has_nan: src.has_nan,
        buf,
    };
}

pub(crate) fn op_cmp(
    ctx: &mut VexprCtx,
    dst: usize,
    a: usize,
    b: usize,
    op: &VecOp,
    act: &BitMask2048,
    n: u16,
) {
    let ra = &ctx.regs[a];
    let rb = &ctx.regs[b];
    let distinct = op.flags.contains(VopFlags::DISTINCT);
    let cmp_op = pred_op_from_aux(op.aux);
    let mut t = BitMask2048::ZERO;
    let mut k = BitMask2048::ZERO;

    for r in act.iter_ones(n) {
        let i = usize::from(r);
        let a_null = !ra.valid.get(i) && !ra.nan.get(i);
        let b_null = !rb.valid.get(i) && !rb.nan.get(i);
        if a_null || b_null {
            if distinct {
                k.set(i);
                if a_null != b_null {
                    t.set(i);
                }
            }
            continue;
        }
        k.set(i);
        let ord = if ra.nan.get(i) || rb.nan.get(i) {
            i32::from(ra.nan.get(i)) - i32::from(rb.nan.get(i))
        } else {
            cmp_reg_row(&ra.buf, &rb.buf, i)
        };
        if (distinct && ord != 0) || (!distinct && cmp_op.holds(ord)) {
            t.set(i);
        }
    }
    ctx.masks[dst] = VMask {
        true_bits: t,
        known_bits: k,
    };
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn op_mask_cmp(
    ctx: &mut VexprCtx,
    dst: usize,
    a: usize,
    b: usize,
    op: &VecOp,
    act: &BitMask2048,
    n: u16,
    nw: usize,
) {
    let ma = ctx.masks[a];
    let mb = ctx.masks[b];
    let distinct = op.flags.contains(VopFlags::DISTINCT);
    let cmp_op = pred_op_from_aux(op.aux);
    let mut t = BitMask2048::ZERO;
    let mut k = BitMask2048::ZERO;
    for w in 0..nw {
        let mut bits = act.words[w];
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let row = w * 64 + bit;
            let ak = ma.known_bits.get(row);
            let bk = mb.known_bits.get(row);
            if !ak || !bk {
                if distinct {
                    k.set(row);
                    if ak != bk {
                        t.set(row);
                    }
                }
                continue;
            }
            k.set(row);
            let ord = i32::from(ma.true_bits.get(row)) - i32::from(mb.true_bits.get(row));
            if (distinct && ord != 0) || (!distinct && cmp_op.holds(ord)) {
                t.set(row);
            }
        }
    }
    t.mask_tail(n);
    k.mask_tail(n);
    ctx.masks[dst] = VMask {
        true_bits: t,
        known_bits: k,
    };
}

pub(crate) fn op_in(
    ctx: &mut VexprCtx,
    dst: usize,
    a: usize,
    op: &VecOp,
    act: &BitMask2048,
    n: u16,
) {
    let VecImm::InSet(set) = &op.imm else {
        ctx.masks[dst] = VMask::default();
        return;
    };
    let not_in = op.flags.contains(VopFlags::NOT_IN);
    let ra = &ctx.regs[a];
    let mut t = BitMask2048::ZERO;
    let mut k = BitMask2048::ZERO;

    for r in act.iter_ones(n) {
        let i = usize::from(r);
        if set.is_empty_array() {
            k.set(i);
            if not_in {
                t.set(i);
            }
            continue;
        }
        let is_nan = ra.nan.get(i);
        let is_valid = ra.valid.get(i);
        if !is_valid && !is_nan {
            continue;
        }
        let hit = if is_nan {
            set.has_nan()
        } else {
            match &ra.buf {
                RegBuf::I32(v) => set.contains_i32(v[i]),
                RegBuf::I64(v) => set.contains_i64(v[i]),
                RegBuf::F64(v) => set.contains_f64(v[i]),
                RegBuf::I128(v) => set.contains_i128(v[i]),
                RegBuf::Str(v) => set.contains_bytes(&v[i]),
                RegBuf::Empty => false,
            }
        };
        if hit {
            k.set(i);
            if !not_in {
                t.set(i);
            }
        } else if !set.has_null() {
            k.set(i);
            if not_in {
                t.set(i);
            }
        }
    }
    ctx.masks[dst] = VMask {
        true_bits: t,
        known_bits: k,
    };
}

pub(crate) fn op_date_trunc(
    ctx: &mut VexprCtx,
    dst: usize,
    a: usize,
    op: &VecOp,
    act: &BitMask2048,
    n: u16,
    fail: &mut FailTracker,
) {
    let src = ctx.regs[a].clone();
    let RegBuf::I64(vals) = &src.buf else {
        return;
    };
    let unit = vx_unit_from_aux(op.aux);
    let mut chk = *act;
    chk.bitand_assign(&src.valid, n);
    let mut out = vec![0i64; usize::from(n)];
    if let Some(bad) = vcal_date_trunc(vals, n, unit, op.zone.as_ref(), &chk, &mut out) {
        fail.record(bad, VexprErrKind::TimestampOutOfRange);
    }
    ctx.regs[dst] = RegSlot {
        ty: VecTag::I64,
        scale: 0,
        valid: src.valid,
        nan: BitMask2048::ZERO,
        has_nan: false,
        buf: RegBuf::I64(out),
    };
}

pub(crate) fn op_extract(
    ctx: &mut VexprCtx,
    dst: usize,
    a: usize,
    op: &VecOp,
    act: &BitMask2048,
    n: u16,
) {
    let src = ctx.regs[a].clone();
    let field = vx_field_from_aux(op.aux);
    let mut chk = *act;
    chk.bitand_assign(&src.valid, n);
    let extracted = match &src.buf {
        RegBuf::I32(dates) => vcal_extract_date(dates, n, field),
        RegBuf::I64(ts) => vcal_extract_ts(ts, n, field, op.zone.as_ref(), &chk),
        _ => return,
    };
    let mut valid = src.valid;
    let (buf, ty) = match extracted {
        ExtractOutput::I64 { vals, null_special } => {
            valid.andnot_assign(&null_special, n);
            (RegBuf::I64(vals), VecTag::Num64)
        }
        ExtractOutput::I128 { vals, null_special } => {
            valid.andnot_assign(&null_special, n);
            (RegBuf::I128(vals), VecTag::Num128)
        }
    };
    ctx.regs[dst] = RegSlot {
        ty,
        scale: op.scale,
        valid,
        nan: BitMask2048::ZERO,
        has_nan: false,
        buf,
    };
}

pub(crate) fn op_str_unary(
    ctx: &mut VexprCtx,
    dst: usize,
    a: usize,
    op: &VecOp,
    act: &BitMask2048,
    n: u16,
) {
    let src = ctx.regs[a].clone();
    let RegBuf::Str(rows) = &src.buf else {
        return;
    };
    let is_upper = op.aux == (StrUnaryOp::Upper as i32);
    let mut out = vec![Vec::new(); usize::from(n)];
    let mut tmp = Vec::new();
    for r in act.iter_ones(n) {
        let i = usize::from(r);
        if src.valid.get(i) {
            if is_upper {
                str_upper(&rows[i], &mut tmp);
            } else {
                str_lower(&rows[i], &mut tmp);
            }
            out[i] = tmp.clone();
        }
    }
    ctx.regs[dst] = RegSlot {
        ty: VecTag::Str,
        scale: 0,
        valid: src.valid,
        nan: BitMask2048::ZERO,
        has_nan: false,
        buf: RegBuf::Str(out),
    };
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn op_str_substr(
    ctx: &mut VexprCtx,
    dst: usize,
    a: usize,
    b: usize,
    c: usize,
    op: &VecOp,
    act: &BitMask2048,
    n: u16,
    fail: &mut FailTracker,
) {
    let ra = ctx.regs[a].clone();
    let rb = ctx.regs[b].clone();
    let rc = (op.aux != 0).then(|| ctx.regs[c].clone());
    let RegBuf::Str(texts) = &ra.buf else {
        return;
    };
    let mut out = vec![Vec::new(); usize::from(n)];
    let mut valid = BitMask2048::ZERO;

    for r in act.iter_ones(n) {
        let i = usize::from(r);
        if !ra.valid.get(i) || !rb.valid.get(i) {
            continue;
        }
        if let Some(ref cnt_reg) = rc
            && !cnt_reg.valid.get(i)
        {
            continue;
        }
        let start = reg_i32_at(&rb.buf, i);
        let count = rc.as_ref().map(|r| reg_i32_at(&r.buf, i));
        match pg_substr(&texts[i], start, count) {
            Ok(sub) => {
                out[i] = sub.to_vec();
                valid.set(i);
            }
            Err(err) => fail.record(u32::from(r), err),
        }
    }
    ctx.regs[dst] = RegSlot {
        ty: VecTag::Str,
        scale: 0,
        valid,
        nan: BitMask2048::ZERO,
        has_nan: false,
        buf: RegBuf::Str(out),
    };
}

pub(crate) fn op_str_concat(
    ctx: &mut VexprCtx,
    dst: usize,
    a: usize,
    b: usize,
    op: &VecOp,
    act: &BitMask2048,
    n: u16,
) {
    let ra = ctx.regs[a].clone();
    let rb = ctx.regs[b].clone();
    let strict = op.flags.contains(VopFlags::STRICT);
    let (RegBuf::Str(sa), RegBuf::Str(sb)) = (&ra.buf, &rb.buf) else {
        return;
    };
    let mut out = vec![Vec::new(); usize::from(n)];
    let mut valid = BitMask2048::ZERO;
    for r in act.iter_ones(n) {
        let i = usize::from(r);
        let va = ra.valid.get(i);
        let vb = rb.valid.get(i);
        if strict && (!va || !vb) {
            continue;
        }
        let mut buf = Vec::new();
        if va {
            buf.extend_from_slice(&sa[i]);
        }
        if vb {
            buf.extend_from_slice(&sb[i]);
        }
        out[i] = buf;
        valid.set(i);
    }
    ctx.regs[dst] = RegSlot {
        ty: VecTag::Str,
        scale: 0,
        valid,
        nan: BitMask2048::ZERO,
        has_nan: false,
        buf: RegBuf::Str(out),
    };
}

pub(crate) fn op_jsonb_text(
    ctx: &mut VexprCtx,
    dst: usize,
    a: usize,
    b: usize,
    act: &BitMask2048,
    n: u16,
    fail: &mut FailTracker,
) {
    let ra = ctx.regs[a].clone();
    let rb = ctx.regs[b].clone();
    let (RegBuf::Str(docs), RegBuf::Str(keys)) = (&ra.buf, &rb.buf) else {
        return;
    };
    let mut out = vec![Vec::new(); usize::from(n)];
    let mut valid = BitMask2048::ZERO;
    for r in act.iter_ones(n) {
        let i = usize::from(r);
        if !ra.valid.get(i) || !rb.valid.get(i) {
            continue;
        }
        match JsonbSlice::parse(&docs[i]).and_then(|jb| jb.extract_field_text(&keys[i])) {
            Ok(Some(cow)) => {
                out[i] = cow.into_owned();
                valid.set(i);
            }
            Ok(None) => {}
            Err(e) => fail.record(
                u32::from(r),
                VexprErrKind::InvalidParameterValue(e.to_string()),
            ),
        }
    }
    ctx.regs[dst] = RegSlot {
        ty: VecTag::Str,
        scale: 0,
        valid,
        nan: BitMask2048::ZERO,
        has_nan: false,
        buf: RegBuf::Str(out),
    };
}

pub(crate) fn op_str_match(
    ctx: &mut VexprCtx,
    dst: usize,
    a: usize,
    op: &VecOp,
    act: &BitMask2048,
    n: u16,
) {
    let VecImm::Like(pat) = &op.imm else {
        ctx.masks[dst] = VMask::default();
        return;
    };
    let negate = op.flags.contains(VopFlags::NEGATE);
    let ra = &ctx.regs[a];
    let RegBuf::Str(rows) = &ra.buf else {
        ctx.masks[dst] = VMask::default();
        return;
    };
    let mut t = BitMask2048::ZERO;
    let mut k = BitMask2048::ZERO;
    for r in act.iter_ones(n) {
        let i = usize::from(r);
        if !ra.valid.get(i) {
            continue;
        }
        k.set(i);
        let matched = match core::str::from_utf8(&rows[i]) {
            Ok(s) => pat.matches(s),
            Err(_) => matches!(pat.test_bytes(&rows[i]), sift_shred::LikeVerdict::Yes),
        };
        if matched != negate {
            t.set(i);
        }
    }
    ctx.masks[dst] = VMask {
        true_bits: t,
        known_bits: k,
    };
}

fn reg_i32_at(buf: &RegBuf, i: usize) -> i32 {
    match buf {
        RegBuf::I32(v) => v[i],
        RegBuf::I64(v) => v[i] as i32,
        RegBuf::I128(v) => v[i] as i32,
        _ => 0,
    }
}

fn cmp_reg_row(a: &RegBuf, b: &RegBuf, i: usize) -> i32 {
    match (a, b) {
        (RegBuf::I32(va), RegBuf::I32(vb)) => i32::from(va[i] > vb[i]) - i32::from(va[i] < vb[i]),
        (RegBuf::I64(va), RegBuf::I64(vb)) => i32::from(va[i] > vb[i]) - i32::from(va[i] < vb[i]),
        (RegBuf::I128(va), RegBuf::I128(vb)) => i32::from(va[i] > vb[i]) - i32::from(va[i] < vb[i]),
        (RegBuf::F64(va), RegBuf::F64(vb)) => f8_cmp(va[i], vb[i]),
        (RegBuf::Str(va), RegBuf::Str(vb)) => match va[i].cmp(&vb[i]) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Equal => 0,
            core::cmp::Ordering::Greater => 1,
        },
        _ => 0,
    }
}

fn pred_op_from_aux(aux: i32) -> PredOp {
    match aux {
        1 => PredOp::Ne,
        2 => PredOp::Lt,
        3 => PredOp::Le,
        4 => PredOp::Gt,
        5 => PredOp::Ge,
        _ => PredOp::Eq,
    }
}

fn vx_unit_from_aux(aux: i32) -> VxUnit {
    match aux {
        0 => VxUnit::Second,
        1 => VxUnit::Minute,
        2 => VxUnit::Hour,
        3 => VxUnit::Day,
        4 => VxUnit::Week,
        5 => VxUnit::Month,
        6 => VxUnit::Quarter,
        _ => VxUnit::Year,
    }
}

fn vx_field_from_aux(aux: i32) -> VxField {
    match aux {
        0 => VxField::Year,
        1 => VxField::Quarter,
        2 => VxField::Month,
        3 => VxField::Day,
        4 => VxField::Dow,
        5 => VxField::IsoDow,
        6 => VxField::Doy,
        7 => VxField::Hour,
        8 => VxField::Minute,
        _ => VxField::Epoch,
    }
}
