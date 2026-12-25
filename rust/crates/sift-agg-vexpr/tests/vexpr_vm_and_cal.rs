//! Behavioral and PostgreSQL parity tests for `sift-agg-vexpr` 3VL VM,
//! `FailTracker` raising-order precedence, checked arithmetic, and calendar kernels.

use sift_agg_vexpr::{
    DATE_NEG_INF, DATE_POS_INF, ExtractOutput, PG_EPOCH_UNIX_S, PG_EPOCH_UNIX_US, StrUnaryOp,
    TS_NEG_INF, TS_POS_INF, USECS_PER_DAY, USECS_PER_HOUR, USECS_PER_MINUTE, USECS_PER_SECOND,
    VecOpCode, VexprCtx, VexprErrKind, VexprIn, VexprNode, VexprOut, VopFlags, VxField, VxUnit,
    ZoneOff, ZonePiece, civil_from_days, compile_vexpr, days_from_civil, vcal_date_to_ts,
    vcal_date_trunc, vcal_extract_date, vcal_extract_ts,
};
use sift_host::SiftError;
use sift_vec::{BitMask2048, ColData, ColVec, OwnedColData, PredOp, Validity, VecTag};

fn col_i32(vals: &[i32]) -> ColVec<'_> {
    ColVec::all_valid(ColData::I32(vals), vals.len() as u16)
}

fn col_i64(vals: &[i64]) -> ColVec<'_> {
    ColVec::all_valid(ColData::I64(vals), vals.len() as u16)
}

fn col_f64(vals: &[f64]) -> ColVec<'_> {
    ColVec::all_valid(ColData::F64(vals), vals.len() as u16)
}

fn make_ts(y: i32, m: i32, d: i32, h: i64, min: i64, sec: i64) -> i64 {
    i64::from(days_from_civil(y, m, d)) * USECS_PER_DAY
        + h * USECS_PER_HOUR
        + min * USECS_PER_MINUTE
        + sec * USECS_PER_SECOND
}

#[test]
fn three_valued_logic_short_circuit_prevents_div0() -> Result<(), SiftError> {
    // Row 0: x = 0 -> (x != 0) is FALSE -> right side (10 / x = 5) MUST short-circuit (no div0).
    // Row 1: x = 2 -> (x != 0) is TRUE -> 10 / 2 = 5 -> TRUE.
    // Row 2: x = NULL -> top-level WHERE drops UNKNOWN -> right side skipped (no error).
    // Row 3: x = 5 -> (x != 0) is TRUE -> 10 / 5 = 2 != 5 -> FALSE.
    let xs = [0i64, 2, 0, 5];
    let mut valid = BitMask2048::all_set(4);
    valid.clear(2);
    let cols = [ColVec::new(
        ColData::I64(&xs),
        Validity::Bitmap(&valid.words),
        4,
    )];

    let x_col = VexprNode::Col {
        col_idx: 0,
        ty: VecTag::I64,
        scale: 0,
        flags: VopFlags::NONE,
    };
    let lhs = VexprNode::Cmp {
        op: PredOp::Ne,
        lhs: Box::new(x_col.clone()),
        rhs: Box::new(VexprNode::ConstI64(0)),
        distinct: false,
    };
    let div = VexprNode::Binary {
        op: VecOpCode::Div,
        lhs: Box::new(VexprNode::ConstI64(10)),
        rhs: Box::new(x_col),
        ty: VecTag::I64,
        scale: 0,
        flags: VopFlags::NONE,
    };
    let rhs = VexprNode::Cmp {
        op: PredOp::Eq,
        lhs: Box::new(div),
        rhs: Box::new(VexprNode::ConstI64(5)),
        distinct: false,
    };
    let ast = VexprNode::And {
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
        top_level: true,
    };

    let prog = compile_vexpr(&ast)?;
    let mut ctx = VexprCtx::new();
    let mut active = BitMask2048::all_set(4);
    let surviving = ctx
        .filter(&prog, &VexprIn::cols_only(&cols), &mut active, 4, None)
        .map_err(|e| e.to_sift_error())?;

    assert_eq!(surviving, 1);
    assert!(!active.get(0));
    assert!(active.get(1));
    assert!(!active.get(2));
    assert!(!active.get(3));
    Ok(())
}

#[test]
fn three_valued_or_and_case_short_circuit_exact() -> Result<(), SiftError> {
    // CASE WHEN a = 0 THEN 999 ELSE 100 / a END: must NOT divide by zero on row 0 or row 2!
    let a = [0i64, 4, 0, 10];
    let cols = [col_i64(&a)];
    let col0 = VexprNode::Col {
        col_idx: 0,
        ty: VecTag::I64,
        scale: 0,
        flags: VopFlags::NONE,
    };
    let cond = VexprNode::Cmp {
        op: PredOp::Eq,
        lhs: Box::new(col0.clone()),
        rhs: Box::new(VexprNode::ConstI64(0)),
        distinct: false,
    };
    let else_div = VexprNode::Binary {
        op: VecOpCode::Div,
        lhs: Box::new(VexprNode::ConstI64(100)),
        rhs: Box::new(col0),
        ty: VecTag::I64,
        scale: 0,
        flags: VopFlags::NONE,
    };
    let ast = VexprNode::Case {
        whens: vec![(cond, VexprNode::ConstI64(999))],
        else_expr: Some(Box::new(else_div)),
        ty: VecTag::I64,
        scale: 0,
    };

    let prog = compile_vexpr(&ast)?;
    let mut ctx = VexprCtx::new();
    let out = ctx
        .eval(
            &prog,
            &VexprIn::cols_only(&cols),
            &BitMask2048::all_set(4),
            4,
            None,
        )
        .map_err(|e| e.to_sift_error())?;

    match out {
        VexprOut::Value(ov) => match ov.data {
            OwnedColData::I64(v) => assert_eq!(&*v, &[999, 25, 999, 10]),
            other => {
                return Err(SiftError::Invariant {
                    msg: format!("unexpected output {other:?}"),
                });
            }
        },
        _ => {
            return Err(SiftError::Invariant {
                msg: "expected value output".to_owned(),
            });
        }
    }
    Ok(())
}

#[test]
fn fail_tracker_exact_row_major_precedence() -> Result<(), SiftError> {
    // Expression: (a + b) + (100 / c)
    // Op 1 (a + b) runs BEFORE Op 2 (100 / c) in bytecode,
    // BUT row 1 triggers division_by_zero (22012) while row 3 triggers int4 overflow (22003).
    // PostgreSQL row-by-row evaluation MUST report row 1's division_by_zero!
    let a = [1i32, 2, 3, i32::MAX];
    let b = [1i32, 2, 3, 1];
    let c = [5i32, 0, 2, 1];
    let cols = [col_i32(&a), col_i32(&b), col_i32(&c)];

    let mk_col = |idx| VexprNode::Col {
        col_idx: idx,
        ty: VecTag::I32,
        scale: 0,
        flags: VopFlags::NONE,
    };
    let add_ab = VexprNode::Binary {
        op: VecOpCode::Add,
        lhs: Box::new(mk_col(0)),
        rhs: Box::new(mk_col(1)),
        ty: VecTag::I32,
        scale: 0,
        flags: VopFlags::NONE,
    };
    let div_c = VexprNode::Binary {
        op: VecOpCode::Div,
        lhs: Box::new(VexprNode::ConstI32(100)),
        rhs: Box::new(mk_col(2)),
        ty: VecTag::I32,
        scale: 0,
        flags: VopFlags::NONE,
    };
    let ast = VexprNode::Binary {
        op: VecOpCode::Add,
        lhs: Box::new(add_ab),
        rhs: Box::new(div_c),
        ty: VecTag::I32,
        scale: 0,
        flags: VopFlags::NONE,
    };

    let prog = compile_vexpr(&ast)?;
    let mut ctx = VexprCtx::new();
    let err = ctx
        .eval(
            &prog,
            &VexprIn::cols_only(&cols),
            &BitMask2048::all_set(4),
            4,
            None,
        )
        .err()
        .ok_or_else(|| SiftError::Invariant {
            msg: "expected batch error".to_owned(),
        })?;
    assert_eq!(err.row, 1);
    assert_eq!(err.kind, VexprErrKind::DivisionByZero);
    assert_eq!(err.sqlstate(), "22012");

    // Now flip: row 0 overflows int4, row 2 divides by zero -> row 0's int4 overflow wins!
    let a2 = [i32::MAX, 2, 3, 4];
    let b2 = [1i32, 2, 3, 4];
    let c2 = [1i32, 2, 0, 4];
    let cols2 = [col_i32(&a2), col_i32(&b2), col_i32(&c2)];
    let err2 = ctx
        .eval(
            &prog,
            &VexprIn::cols_only(&cols2),
            &BitMask2048::all_set(4),
            4,
            None,
        )
        .err()
        .ok_or_else(|| SiftError::Invariant {
            msg: "expected batch error".to_owned(),
        })?;
    assert_eq!(err2.row, 0);
    assert_eq!(err2.kind, VexprErrKind::Int4OutOfRange);
    assert_eq!(err2.sqlstate(), "22003");
    Ok(())
}

#[test]
fn checked_int2_float4_f64_and_min_mod_semantics() -> Result<(), SiftError> {
    let mut ctx = VexprCtx::new();

    // INT32_MIN % -1 == 0 in PostgreSQL (no overflow!), whereas INT32_MIN / -1 raises 22003.
    let vals = [i32::MIN, -7];
    let divs = [-1i32, 3];
    let cols = [col_i32(&vals), col_i32(&divs)];
    let mk = |i| VexprNode::Col {
        col_idx: i,
        ty: VecTag::I32,
        scale: 0,
        flags: VopFlags::NONE,
    };

    let mod_prog = compile_vexpr(&VexprNode::Binary {
        op: VecOpCode::Mod,
        lhs: Box::new(mk(0)),
        rhs: Box::new(mk(1)),
        ty: VecTag::I32,
        scale: 0,
        flags: VopFlags::NONE,
    })?;
    let mod_out = ctx
        .eval(
            &mod_prog,
            &VexprIn::cols_only(&cols),
            &BitMask2048::all_set(2),
            2,
            None,
        )
        .map_err(|e| e.to_sift_error())?;
    if let VexprOut::Value(ov) = mod_out
        && let OwnedColData::I32(v) = ov.data
    {
        assert_eq!(&*v, &[0, -1]);
    }

    let div_prog = compile_vexpr(&VexprNode::Binary {
        op: VecOpCode::Div,
        lhs: Box::new(mk(0)),
        rhs: Box::new(mk(1)),
        ty: VecTag::I32,
        scale: 0,
        flags: VopFlags::NONE,
    })?;
    let err = ctx
        .eval(
            &div_prog,
            &VexprIn::cols_only(&cols),
            &BitMask2048::all_set(2),
            2,
            None,
        )
        .err()
        .ok_or_else(|| SiftError::Invariant {
            msg: "expected INT32_MIN / -1 overflow".to_owned(),
        })?;
    assert_eq!(err.kind, VexprErrKind::Int4OutOfRange);

    // int2 overflow check via VOP_FLAG_INT2.
    let s1 = [30_000i32, 100];
    let s2 = [10_000i32, 50];
    let scols = [col_i32(&s1), col_i32(&s2)];
    let i2_prog = compile_vexpr(&VexprNode::Binary {
        op: VecOpCode::Add,
        lhs: Box::new(mk(0)),
        rhs: Box::new(mk(1)),
        ty: VecTag::I32,
        scale: 0,
        flags: VopFlags(VopFlags::INT2),
    })?;
    let i2_err = ctx
        .eval(
            &i2_prog,
            &VexprIn::cols_only(&scols),
            &BitMask2048::all_set(2),
            2,
            None,
        )
        .err()
        .ok_or_else(|| SiftError::Invariant {
            msg: "expected int2 overflow".to_owned(),
        })?;
    assert_eq!(i2_err.kind, VexprErrKind::Int2OutOfRange);
    assert_eq!(i2_err.sqlstate(), "22003");

    // float8 underflow check (1e-300 * 1e-300 -> 0.0 => FloatUnderflow 22003).
    let fa = [1e-300f64];
    let fb = [1e-300f64];
    let fcols = [col_f64(&fa), col_f64(&fb)];
    let f_prog = compile_vexpr(&VexprNode::Binary {
        op: VecOpCode::Mul,
        lhs: Box::new(VexprNode::Col {
            col_idx: 0,
            ty: VecTag::F64,
            scale: 0,
            flags: VopFlags::NONE,
        }),
        rhs: Box::new(VexprNode::Col {
            col_idx: 1,
            ty: VecTag::F64,
            scale: 0,
            flags: VopFlags::NONE,
        }),
        ty: VecTag::F64,
        scale: 0,
        flags: VopFlags::NONE,
    })?;
    let ferr = ctx
        .eval(
            &f_prog,
            &VexprIn::cols_only(&fcols),
            &BitMask2048::all_set(1),
            1,
            None,
        )
        .err()
        .ok_or_else(|| SiftError::Invariant {
            msg: "expected float8 underflow".to_owned(),
        })?;
    assert_eq!(ferr.kind, VexprErrKind::FloatUnderflow);
    assert_eq!(ferr.sqlstate(), "22003");
    Ok(())
}

#[test]
fn gregorian_calendar_leap_bce_infinity_and_dst_zoneoff() {
    // Civil <-> days round-trip across leap years, non-leap century (1900), and BCE (0 = 1 BCE).
    for &(y, m, d) in &[
        (2000, 1, 1),
        (2000, 2, 29),
        (1900, 2, 28),
        (1900, 3, 1),
        (2024, 2, 29),
        (1970, 1, 1),
        (1, 1, 1),
        (0, 12, 31),
        (-44, 3, 15),
    ] {
        let days = days_from_civil(y, m, d);
        assert_eq!(civil_from_days(days), (y, m, d));
    }
    assert_eq!(days_from_civil(2000, 1, 1), 0);
    assert_eq!(
        days_from_civil(1900, 3, 1) - days_from_civil(1900, 2, 28),
        1
    );
    assert_eq!(
        days_from_civil(2000, 3, 1) - days_from_civil(2000, 2, 28),
        2
    );

    // EXTRACT on dates including BCE (astronomical year 0 -> PG year -1) and ±Infinity.
    let dates = [
        days_from_civil(2024, 2, 29), // Thursday (dow=4, isodow=4, doy=60)
        days_from_civil(2024, 3, 3),  // Sunday (dow=0, isodow=7)
        days_from_civil(0, 6, 15),    // 1 BCE -> PG year -1
        DATE_NEG_INF,
        DATE_POS_INF,
    ];
    let ExtractOutput::I64 {
        vals: years,
        null_special: y_sp,
    } = vcal_extract_date(&dates, 5, VxField::Year)
    else {
        panic!("expected i64 extract");
    };
    assert_eq!(years, vec![2024, 2024, -1, i64::MIN, i64::MAX]);
    assert!(y_sp.is_empty());

    let ExtractOutput::I64 {
        vals: months,
        null_special: m_sp,
    } = vcal_extract_date(&dates, 5, VxField::Month)
    else {
        panic!("expected i64 extract");
    };
    assert_eq!(months[0], 2);
    assert_eq!(months[2], 6);
    assert!(m_sp.get(3) && m_sp.get(4)); // ±Infinity yields NULL for Month!

    let ExtractOutput::I64 { vals: dows, .. } = vcal_extract_date(&dates, 5, VxField::Dow) else {
        panic!("expected i64 extract");
    };
    let ExtractOutput::I64 { vals: isodows, .. } = vcal_extract_date(&dates, 5, VxField::IsoDow)
    else {
        panic!("expected i64 extract");
    };
    assert_eq!(dows[0], 4);
    assert_eq!(dows[1], 0);
    assert_eq!(isodows[1], 7);

    // Date epoch check on 2000-01-01 == 946684800.
    let ExtractOutput::I64 { vals: ep, .. } = vcal_extract_date(&[0], 1, VxField::Epoch) else {
        panic!("expected i64 extract");
    };
    assert_eq!(ep[0], PG_EPOCH_UNIX_S);

    // Timestamp EXTRACT(EPOCH) returns 128-bit scale 6 microseconds + ±Infinity sentinels.
    let ts_in = [0i64, TS_NEG_INF, TS_POS_INF];
    let ExtractOutput::I128 { vals: ts_ep, .. } =
        vcal_extract_ts(&ts_in, 3, VxField::Epoch, None, &BitMask2048::all_set(3))
    else {
        panic!("expected i128 extract");
    };
    assert_eq!(
        ts_ep,
        vec![i128::from(PG_EPOCH_UNIX_US), i128::MIN, i128::MAX]
    );

    // Piecewise DST ZoneOff (simulated America/New_York spring-forward in March 2024):
    // Before 2024-03-10 07:00 UTC: EST = UTC-5
    // From   2024-03-10 07:00 UTC: EDT = UTC-4
    let dst_start_utc = make_ts(2024, 3, 10, 7, 0, 0);
    let ny = ZoneOff::from_pieces(vec![
        ZonePiece {
            from_us: i64::MIN,
            offset_us: -5 * USECS_PER_HOUR,
        },
        ZonePiece {
            from_us: dst_start_utc,
            offset_us: -4 * USECS_PER_HOUR,
        },
    ]);

    // Row 0: 2024-03-15 12:30 UTC (EDT, UTC-4 -> local 08:30 on Mar 15)
    // Truncating to Month in NY -> local 2024-03-01 00:00, which is in EST (UTC-5) => 2024-03-01 05:00 UTC!
    // Row 1: +Infinity stays +Infinity.
    let ts_dst = [make_ts(2024, 3, 15, 12, 30, 0), TS_POS_INF];
    let mut out = [0i64; 2];
    let bad = vcal_date_trunc(
        &ts_dst,
        2,
        VxUnit::Month,
        Some(&ny),
        &BitMask2048::all_set(2),
        &mut out,
    );
    assert!(bad.is_none());
    assert_eq!(out[0], make_ts(2024, 3, 1, 5, 0, 0));
    assert_eq!(out[1], TS_POS_INF);

    // Date -> timestamptz uses local_offset at midnight.
    let mut ts_from_d = [0i64; 2];
    let d_in = [days_from_civil(2024, 3, 1), days_from_civil(2024, 3, 15)];
    let bad_d = vcal_date_to_ts(
        &d_in,
        2,
        Some(&ny),
        &BitMask2048::all_set(2),
        &mut ts_from_d,
    );
    assert!(bad_d.is_none());
    assert_eq!(ts_from_d[0], make_ts(2024, 3, 1, 5, 0, 0)); // EST (-5h)
    assert_eq!(ts_from_d[1], make_ts(2024, 3, 15, 4, 0, 0)); // EDT (-4h)
}

#[test]
fn vm_string_ops_and_negative_substr_error() -> Result<(), SiftError> {
    let owned = sift_vec::OwnedColVec::from_str_options(&[Some("Hello"), Some("Café")])?;
    let mut scratch = Vec::new();
    let cols = [owned.as_col_vec(&mut scratch)];

    let col0 = VexprNode::Col {
        col_idx: 0,
        ty: VecTag::Str,
        scale: 0,
        flags: VopFlags::NONE,
    };
    let upper_prog = compile_vexpr(&VexprNode::StrUnary {
        op: StrUnaryOp::Upper,
        expr: Box::new(col0.clone()),
    })?;
    let mut ctx = VexprCtx::new();
    let out = ctx
        .eval(
            &upper_prog,
            &VexprIn::cols_only(&cols),
            &BitMask2048::all_set(2),
            2,
            None,
        )
        .map_err(|e| e.to_sift_error())?;

    if let VexprOut::Value(ov) = out {
        let mut sc = Vec::new();
        let cv = ov.as_col_vec(&mut sc);
        let mut buf = [0u8; 12];
        assert_eq!(cv.str_at(0, &mut buf), Some(&b"HELLO"[..]));
        assert_eq!(cv.str_at(1, &mut buf), Some("CAFÉ".as_bytes()));
    }

    // Negative substr length raises SQLSTATE 22011.
    let neg_sub = compile_vexpr(&VexprNode::StrSubstr {
        text: Box::new(col0),
        start: Box::new(VexprNode::ConstI32(1)),
        count: Some(Box::new(VexprNode::ConstI32(-2))),
    })?;
    let err = ctx
        .eval(
            &neg_sub,
            &VexprIn::cols_only(&cols),
            &BitMask2048::all_set(2),
            2,
            None,
        )
        .err()
        .ok_or_else(|| SiftError::Invariant {
            msg: "expected negative substr error".to_owned(),
        })?;
    assert_eq!(err.kind, VexprErrKind::NegativeSubstrLen);
    assert_eq!(err.sqlstate(), "22011");
    Ok(())
}
