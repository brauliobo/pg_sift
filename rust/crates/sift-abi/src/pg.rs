//! PostgreSQL server constants mirrored by the engine crates.

pub const ARRAY_SUBLINK: u32 = 6;
pub const BITOID: u32 = 1560;
pub const MONEY_OID: u32 = 790;
pub const NOT_EXPR: i64 = 2;
pub const DEBUG1: i32 = 14;
pub const RECORDARRAYOID: u32 = 2287;
pub const SEEK_CUR: i32 = 1;
pub const SK_SEARCHNOTNULL: u32 = 0x0080;
pub const ENUM_TYPE_CODE: u64 = b'e' as u64;
pub const USECS_PER_HOUR: i64 = 3_600 * USECS_PER_SEC;
pub const VARBITOID: u32 = 1562;
pub const WJB_BEGIN_OBJECT: i32 = 6;
pub const WJB_END_OBJECT: i32 = 7;
pub const WJB_VALUE: i32 = 2;

pub const BLCKSZ: usize = crate::SIFT_RS_BLCKSZ;
pub const NAMEDATALEN: usize = 64;
pub const VARHDRSZ: i32 = 4;
pub const PG_MAX_ALLOC_SIZE: usize = 0x3fff_ffff;

pub const INVALID_BLOCK_NUMBER: u32 = u32::MAX;
pub const INVALID_BUFFER: i32 = 0;
pub const INVALID_OFFSET_NUMBER: u16 = 0;
pub const INVALID_OID: u32 = 0;
pub const FIRST_NORMAL_OID: u32 = 16384;

pub const INVALID_XID: u32 = 0;
pub const FROZEN_XID: u32 = 2;
pub const FIRST_NORMAL_XID: u32 = 3;

pub const USECS_PER_SEC: i64 = 1_000_000;
pub const USECS_PER_DAY: i64 = 86_400 * USECS_PER_SEC;

pub const BTLESS_STRATEGY_NUMBER: i32 = 1;
pub const BTLESSEQUAL_STRATEGY_NUMBER: i32 = 2;
pub const BTEQUAL_STRATEGY_NUMBER: i32 = 3;
pub const BTGREATEREQUAL_STRATEGY_NUMBER: i32 = 4;
pub const BTGREATER_STRATEGY_NUMBER: i32 = 5;

pub const BOOLOID: u32 = 16;
pub const BYTEAOID: u32 = 17;
pub const CHAROID: u32 = 18;
pub const NAMEOID: u32 = 19;
pub const INT8OID: u32 = 20;
pub const INT2OID: u32 = 21;
pub const INT4OID: u32 = 23;
pub const TEXTOID: u32 = 25;
pub const OIDOID: u32 = 26;
pub const JSONOID: u32 = 114;
pub const FLOAT4OID: u32 = 700;
pub const FLOAT8OID: u32 = 701;
pub const BPCHAROID: u32 = 1042;
pub const VARCHAROID: u32 = 1043;
pub const DATEOID: u32 = 1082;
pub const TIMEOID: u32 = 1083;
pub const TIMESTAMPOID: u32 = 1114;
pub const TIMESTAMPTZOID: u32 = 1184;
pub const INTERVALOID: u32 = 1186;
pub const TIMETZOID: u32 = 1266;
pub const NUMERICOID: u32 = 1700;
pub const UUIDOID: u32 = 2950;
pub const JSONBOID: u32 = 3802;
