//! Flat integer buffer encoder/decoder for `SiftAggCol`, `SiftAggBin`, and `SiftAggExt`
//! replacing integer list packing boilerplate in `src/agg/spec_pack.c`.

pub use crate::shared::exec_vexpr_expr_str::CSiftAggCol;

pub use crate::abi::spec::CSiftAggBin;

const _: () = {
    assert!(core::mem::size_of::<CSiftAggCol>() == 44);
    assert!(core::mem::size_of::<CSiftAggBin>() == 32);
};
