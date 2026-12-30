/// PostgreSQL `Interval` representation (months, days, microseconds).
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub struct Interval16 {
    pub months: i32,
    pub days: i32,
    pub time_us: i64,
}
