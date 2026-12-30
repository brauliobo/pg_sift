//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

pub const UNNEST_TAG_VAR: u16 = 1;

pub const UNNEST_TAG_CONST: u16 = 2;

pub const UNNEST_TAG_PARAM: u16 = 3;

pub const UNNEST_TAG_OPEXPR: u16 = 4;

pub const UNNEST_TAG_FUNCEXPR: u16 = 5;

pub const UNNEST_TAG_BOOLEXPR: u16 = 6;

pub const UNNEST_TAG_NULLTEST: u16 = 7;

pub const UNNEST_TAG_BOOLEANTEST: u16 = 8;

pub const UNNEST_TAG_CASEEXPR: u16 = 9;

pub const TAG_CASETESTEXPR: u16 = 11;

pub const UNNEST_TAG_SAOP: u16 = 12;

pub const UNNEST_TAG_DISTINCTEXPR: u16 = 13;

pub const TAG_RELABELTYPE: u16 = 14;

pub const UNNEST_TAG_COERCEVIAIO: u16 = 15;

pub const UNNEST_TAG_PHV: u16 = 16;

pub const UNNEST_TAG_SUBLINK: u16 = 17;

pub const UNNEST_TAG_SUBPLAN: u16 = 18;

pub const TAG_ALTSUBPLAN: u16 = 19;

pub const UNNEST_TAG_AGGREF: u16 = 20;

pub const UNNEST_TAG_WINDOWFUNC: u16 = 21;

pub const UNNEST_TAG_TARGETENTRY: u16 = 22;

pub const UNNEST_TAG_RESTRICTINFO: u16 = 23;

pub const UNNEST_TAG_QUERY: u16 = 24;

pub const UNNEST_TAG_FROMEXPR: u16 = 25;

pub const UNNEST_TAG_JOINEXPR: u16 = 26;

pub const UNNEST_TAG_RTE: u16 = 27;

pub const UNNEST_TAG_RTR: u16 = 29;

pub const UNNEST_TAG_LIST: u16 = 30;

pub const UNNEST_TAG_COALESCE: u16 = 32;

pub const UNNEST_TAG_MINMAX: u16 = 33;

pub const TAG_ROWCOMPARE: u16 = 34;

pub const TAG_JSONEXPR: u16 = 35;

pub const TAG_ARRAYEXPR: u16 = 36;

pub const TAG_SUBSCRIPTING: u16 = 37;
