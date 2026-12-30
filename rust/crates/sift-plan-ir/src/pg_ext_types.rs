//! Pure-Rust C-ABI return structs for PostgreSQL catalog queries (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApExpressionInfo {
    pub ty: u64,
    pub collation: u64,
    pub input_collation: u64,
    pub typmod: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApTypeLayout {
    pub byval: u64,
    pub align: u64,
    pub collation: u64,
    pub len: i64,
    pub width: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApSortOperators {
    pub sort: u64,
    pub eq: u64,
    pub hashable: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApEqualityOperator {
    pub eq: u64,
    pub reverse: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApJoinSupport {
    pub flags: u64,
    pub lhs: u64,
    pub rhs: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApHashOperators {
    pub compatible: u64,
    pub lhs: u64,
    pub rhs: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApAttrType {
    pub ty: u64,
    pub collation: u64,
    pub typmod: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApConstraint {
    pub ok: u64,
    pub family: u64,
    pub collation: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApProcedure {
    pub found: u64,
    pub flags: u64,
    pub namespace: u64,
    pub json_builder: u64,
    pub series: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApAggregate {
    pub found: u64,
    pub transition: u64,
    pub internal: u64,
    pub cost: f64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApClass {
    pub found: u64,
    pub am: u64,
    pub tablespace: u64,
    pub pages: f64,
    pub tuples: f64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApIndex {
    pub found: u64,
    pub flags: u64,
    pub relation: u64,
    pub keys: i64,
    pub attributes: i64,
    pub first: i64,
    pub key: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApColumnStats {
    pub found: u64,
    pub nan: u64,
    pub distinct_count: f64,
    pub width: f64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApQualCost {
    pub startup: f64,
    pub per_tuple: f64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApPageCosts {
    pub random: f64,
    pub sequential: f64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApRestrictionStats {
    pub found: u64,
    pub has_stats: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApVariableRange {
    pub found: u64,
    pub default_estimate: u64,
    pub lo: i64,
    pub hi: i64,
    pub distinct_count: f64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApConstant {
    pub is_null: u64,
    pub ty: u64,
    pub value: u64,
    pub finite: u64,
    pub date_or_sign: u64,
    pub months_days: u64,
    pub time: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApInteger {
    pub exact: u64,
    pub integer: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApDouble {
    pub finite: u64,
    pub value: f64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApTimestampBounds {
    pub lo: u64,
    pub hi: u64,
    pub next: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApIntervalBounds {
    pub ok: u64,
    pub lo: i64,
    pub hi: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApNumericKey {
    pub key: u64,
    pub lo: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApRangeBounds {
    pub flags: u64,
    pub lo: u64,
    pub hi: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApRangeDates {
    pub valid: u64,
    pub lo: f64,
    pub hi: f64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApTransaction {
    pub subclass: u64,
    pub user_id: u64,
    pub finite: u64,
    pub timestamp: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApJsonSizes {
    pub value: u64,
    pub build: u64,
    pub item: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApPathNext {
    pub current: i64,
    pub found: u64,
    pub kind: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApPathArgs {
    pub lhs: i64,
    pub rhs: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApPathPrefix {
    pub contained: u64,
    pub prefix: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApSortCost {
    pub startup: f64,
    pub total: f64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApDisabled {
    pub more: u64,
    pub less: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApRecordValue {
    pub valid: u64,
    pub value: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApEvalValue {
    pub value: u64,
    pub is_null: u64,
    pub ty: u64,
}
