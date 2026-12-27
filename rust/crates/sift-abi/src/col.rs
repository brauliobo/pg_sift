//! Column schema and predicate codes (`src/col/col.h`).

pub const DICT_PARSE_THRESHOLD: u32 = 32;
pub const SIFT_COL_MAX_WIDE_SCALE: u8 = 38;

pub const SIFT_COLK_SCALAR: u8 = 1;
pub const SIFT_COLK_GROUP: u8 = 2;

pub const SIFT_COLS_INT: u8 = 1;
pub const SIFT_COLS_F4: u8 = 2;
pub const SIFT_COLS_F8: u8 = 3;
pub const SIFT_COLS_STR: u8 = 4;
pub const SIFT_COLS_VAR: u8 = 5;

pub const SIFT_COLT_OTHER: u8 = 0;
pub const SIFT_COLT_BOOL: u8 = 1;
pub const SIFT_COLT_INT2: u8 = 2;
pub const SIFT_COLT_INT4: u8 = 3;
pub const SIFT_COLT_INT8: u8 = 4;
pub const SIFT_COLT_FLOAT4: u8 = 5;
pub const SIFT_COLT_FLOAT8: u8 = 6;
pub const SIFT_COLT_NUMERIC: u8 = 7;
pub const SIFT_COLT_TEXT: u8 = 8;
pub const SIFT_COLT_BYTEA: u8 = 9;
pub const SIFT_COLT_DATE: u8 = 10;
pub const SIFT_COLT_TIMESTAMP: u8 = 11;
pub const SIFT_COLT_TIMESTAMPTZ: u8 = 12;
pub const SIFT_COLT_UUID: u8 = 13;
pub const SIFT_COLT_JSONB: u8 = 14;
pub const SIFT_COLT_MONEY: u8 = 15;
pub const SIFT_COLT_INTERVAL: u8 = 16;
pub const SIFT_COLT_TIME: u8 = 17;
pub const SIFT_COLT_ENUM: u8 = 18;
pub const SIFT_COLT_VARLENA: u8 = 19;
pub const SIFT_COLT_MACADDR: u8 = 20;
pub const SIFT_COLT_MACADDR8: u8 = 21;
pub const SIFT_COLT_TIMETZ: u8 = 22;

pub const SIFT_COLD_LOSSY: u16 = 0x0001;
pub const SIFT_COLD_ASTEXT: u16 = 0x0002;
pub const SIFT_COLD_SHAPE: u16 = 0x0004;
pub const SIFT_COLD_NOIMAGE: u16 = 0x0008;
pub const SIFT_COLD_NET: u16 = 0x0010;
pub const SIFT_COLD_FOUND: u16 = 0x0020;
pub const SIFT_COLD_SCOPE: u16 = 0x0040;
pub const SIFT_COLD_CODED: u16 = 0x0080;
pub const SIFT_COLD_DERIVED: u16 = SIFT_COLD_FOUND | SIFT_COLD_SCOPE;

pub const SIFT_COLTAG_UNKNOWN: u8 = 0;
pub const SIFT_COLTAG_STRING: u8 = 1;
pub const SIFT_COLTAG_NUMBER: u8 = 2;
pub const SIFT_COLTAG_BOOLEAN: u8 = 3;
pub const SIFT_COLTAG_OBJECT: u8 = 4;
pub const SIFT_COLTAG_ARRAY: u8 = 5;
pub const SIFT_COLTAG_NONE: u8 = 6;
pub const SIFT_COLTAG_JNULL: u8 = 7;
pub const SIFT_COLTAG_UNSURE: u8 = 8;
pub const SIFT_COLTAG_ROOTKEY: u8 = 9;
pub const SIFT_COLTAG_OVF_MAX: u8 = SIFT_COLTAG_NONE;
pub const SIFT_COLTAG_MAX: u8 = 7;
pub const SIFT_COLTAG_WIDE_BLOB: u8 = 0xFE;

pub const SIFT_COL_CMP_EQ: u32 = 1;
pub const SIFT_COL_CMP_NE: u32 = 2;
pub const SIFT_COL_CMP_LT: u32 = 3;
pub const SIFT_COL_CMP_LE: u32 = 4;
pub const SIFT_COL_CMP_GT: u32 = 5;
pub const SIFT_COL_CMP_GE: u32 = 6;
pub const SIFT_COL_CMP_IN: u32 = 7;
pub const SIFT_COL_CMP_NOTIN: u32 = 8;
pub const SIFT_COL_CMP_ISNULL: u32 = 9;
pub const SIFT_COL_CMP_NOTNULL: u32 = 10;
pub const SIFT_COL_CMP_PREFIX: u32 = 11;
pub const SIFT_COL_CMP_CONTAINS: u32 = 12;
pub const SIFT_COL_CMP_NOTCONTAINS: u32 = 13;
pub const SIFT_COL_CMP_SUFFIX: u32 = 14;
pub const SIFT_COL_CMP_ICONTAINS: u32 = 15;
pub const SIFT_COL_CMP_SHAPE: u32 = 16;
pub const SIFT_COL_CMP_KEY_EXISTS: u32 = 17;
pub const SIFT_COL_CMP_JSON_TYPE: u32 = 18;
pub const SIFT_COL_CMP_IPREFIX: u32 = 19;
pub const SIFT_COL_CMP_IEQ: u32 = 20;
pub const SIFT_COL_CMP_IIN: u32 = 21;
pub const SIFT_COL_CMP_ARR_OVERLAP: u32 = 22;
pub const SIFT_COL_CMP_ARR_CONTAINS: u32 = 23;
