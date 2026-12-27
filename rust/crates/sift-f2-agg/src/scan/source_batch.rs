//! Batch materialization, zone exclusion and row order of the Format 2 aggregate source
//! (`src/col/f2/agg/bridge.c`).

use core::cmp::Ordering;

use sift_abi::float::f8_order;

/// Sets bit `k` of a row bitmap when `v`; bits are never cleared.
#[inline]
pub fn set_bit(words: &mut [u64], k: usize, v: bool) {
    words[k >> 6] |= u64::from(v) << (k & 63);
}

#[inline]
pub(crate) fn get_bit(words: &[u64], k: usize) -> bool {
    (words[k >> 6] >> (k & 63)) & 1 != 0
}

/// Marks rows `k0 ..` of `valid` for every row of `isnull` that holds a value.
pub fn fill_valid(valid: &mut [u64], k0: usize, isnull: &[bool]) {
    for (j, &null) in isnull.iter().enumerate() {
        set_bit(valid, k0 + j, !null);
    }
}

/// Writes `cast(j)` to `dst[j]` for each row with a value, the default for a NULL.
/// `cast` is not called for a NULL, so its source need not hold anything there.
pub fn fill_values<D: Default>(dst: &mut [D], isnull: &[bool], cast: impl Fn(usize) -> D) {
    for (j, (out, &null)) in dst.iter_mut().zip(isnull).enumerate() {
        *out = if null { D::default() } else { cast(j) };
    }
}

/// A numeric read as a scaled integer met a number outside its typmod.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnscaledNumber;

/// Marks in `nan` the NULL rows of a numeric column whose leaf tag says they hold a NaN;
/// returns whether any row does.
pub fn mark_numeric_nans(
    nan: &mut [u64],
    k0: usize,
    isnull: &[bool],
    tags: &[u8],
    number_tag: u8,
    unsure_tag: u8,
) -> Result<bool, UnscaledNumber> {
    let mut any = false;
    for (j, (&null, &tag)) in isnull.iter().zip(tags).enumerate() {
        if !null {
            continue;
        }
        if tag == number_tag {
            return Err(UnscaledNumber);
        }
        if tag == unsure_tag {
            set_bit(nan, k0 + j, true);
            any = true;
        }
    }
    Ok(any)
}

/// The least and greatest value of a granule's leaf and its NULL count.
#[derive(Clone, Copy, Debug)]
pub struct IntZone {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub unbounded: bool,
}

/// Whether no row of a granule of `nrows` rows can lie in `lo ..= hi`.
pub fn zone_excludes(zone: IntZone, lo: Option<i64>, hi: Option<i64>, nrows: u32) -> bool {
    !zone.unbounded
        && (lo.is_some_and(|lo| zone.max < lo)
            || hi.is_some_and(|hi| zone.min > hi)
            || zone.nnull >= nrows)
}

/// Widens `range` to the values of the rows `valid` marks.
pub fn cover_valid(values: &[i64], valid: &[u64], range: &mut Option<(i64, i64)>) {
    for (k, &v) in values.iter().enumerate() {
        if get_bit(valid, k) {
            let (lo, hi) = range.unwrap_or((v, v));
            *range = Some((lo.min(v), hi.max(v)));
        }
    }
}

/// One sort key cell of a row of a merged run.
#[derive(Clone, Copy, Debug)]
pub enum SortCell<'a> {
    Null,
    Int(i64),
    Float(f64),
    Bytes(&'a [u8]),
}

/// The order of the keys of a part: NULLs last, `float8` as PostgreSQL, strings by bytes.
pub fn cmp_sort_cells(a: SortCell<'_>, b: SortCell<'_>) -> Ordering {
    match (a, b) {
        (SortCell::Null, SortCell::Null) => Ordering::Equal,
        (SortCell::Null, _) => Ordering::Greater,
        (_, SortCell::Null) => Ordering::Less,
        (SortCell::Int(a), SortCell::Int(b)) => a.cmp(&b),
        (SortCell::Float(a), SortCell::Float(b)) => f8_order(a, b),
        (SortCell::Bytes(a), SortCell::Bytes(b)) => a.cmp(b),
        _ => unreachable!("the cells of one key leaf have one kind"),
    }
}

/// One test a bound of the quals puts on its leaf.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoundTest {
    IsNull,
    AtLeast(i64),
    AtMost(i64),
}

/// The tests of one bound, in the order the zone tests keep them.
pub fn bound_tests(
    isnull: bool,
    lo: Option<i64>,
    hi: Option<i64>,
) -> impl Iterator<Item = BoundTest> {
    [
        isnull.then_some(BoundTest::IsNull),
        lo.map(BoundTest::AtLeast),
        hi.map(BoundTest::AtMost),
    ]
    .into_iter()
    .flatten()
}
