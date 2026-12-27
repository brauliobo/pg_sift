//! Behavioral and PostgreSQL parity tests for `sift-agg-vexpr` 3VL VM,
//! `FailTracker` raising-order precedence, checked arithmetic, and calendar kernels.

use sift_agg_vexpr::{
    ExtractOutput, TS_NEG_INF, TS_POS_INF, USECS_PER_DAY, USECS_PER_HOUR, VecOpCode, VexprCtx,
    VexprErrKind, VexprIn, VexprNode, VexprOut, VopFlags, VxField, VxUnit, ZoneOff, ZonePiece,
    compile_vexpr, vcal_date_to_ts, vcal_date_trunc, vcal_extract_date, vcal_extract_ts,
};
use sift_host::SiftError;
use sift_vec::{BitMask2048, ColData, ColVec, OwnedColData, PredOp, Validity, VecTag};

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
