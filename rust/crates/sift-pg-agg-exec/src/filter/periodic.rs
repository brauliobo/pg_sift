use core::ffi::c_int;
use sift_host::SiftError;
const PERIODIC_MAX_WINDOWS: i64 = 256;
const PERIODIC_SHARE: f64 = 8.0;
use sift_abi::pg::{USECS_PER_DAY, USECS_PER_HOUR};
pub use sift_agg_exec::filter_periodic_wire_types::{CSiftAggBound, CSiftAggRange};
use sift_pg_base::abi::consts::{END_TIMESTAMP, MIN_TIMESTAMP, USECS_PER_MINUTE};
/// C-ABI mirror of `SiftAggRangeSet` in `src/agg/vexpr.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRangeSet {
    pub nranges: c_int,
    pub range: *mut CSiftAggRange,
    pub periodic: bool,
}
const _: () = {
    assert!(core::mem::size_of::<CSiftAggBound>() == 32);
    assert!(core::mem::size_of::<CSiftAggRange>() == 264);
    assert!(core::mem::size_of::<CSiftAggRangeSet>() == 24);
};
pub fn sift_rs_periodic_span_ok(win: c_int, min: i64, max: i64) -> bool {
    const SHORTEST: [i64; 6] =
        [0, 365 * USECS_PER_DAY, 28 * USECS_PER_DAY, 23 * USECS_PER_HOUR, USECS_PER_HOUR / 2, USECS_PER_MINUTE];
    if min < MIN_TIMESTAMP + 400 * USECS_PER_DAY || max > END_TIMESTAMP - 400 * USECS_PER_DAY {
        return false;
    }
    let nwin = if win == 0 {
        1
    } else if (1..=5).contains(&win) {
        (max - min) / SHORTEST[win as usize] + 1
    } else {
        return false;
    };
    nwin <= PERIODIC_MAX_WINDOWS
}
fn range(slot: i32, lo: Option<i64>, hi: Option<i64>) -> CSiftAggRange {
    let mut bound = [CSiftAggBound::default(); 8];
    bound[0] = CSiftAggBound {
        slot,
        has_lo: lo.is_some(),
        lo: lo.unwrap_or_default(),
        has_hi: hi.is_some(),
        hi: hi.unwrap_or_default(),
        isnull: false,
    };
    CSiftAggRange { nbounds: 1, bound }
}
fn bisect(
    compare: &impl Fn(i64) -> Result<i32, SiftError>,
    mut a: i64,
    mut b: i64,
    above: bool,
) -> Result<i64, SiftError> {
    let thresh = if above { 0 } else { -1 };
    while b - a > 1 {
        let m = a + (b - a) / 2;
        if compare(m)? > thresh {
            b = m;
        } else {
            a = m;
        }
    }
    Ok(b)
}
fn window_range(
    compare: &impl Fn(i64) -> Result<i32, SiftError>,
    slot: c_int,
    ws: i64,
    we: i64,
    min: i64,
    max: i64,
    out: &mut Vec<CSiftAggRange>,
    covered: &mut f64,
) -> Result<(), SiftError> {
    let (mut lo, mut hi) = (ws, we);
    let c_ws = compare(ws)?;
    let c_we = compare(we)?;
    if c_ws > 0 || c_we < 0 {
        return Ok(());
    }
    if c_ws < 0 {
        lo = bisect(compare, ws, we, false)?;
    }
    if compare(lo)? != 0 {
        return Ok(());
    }
    if c_we > 0 {
        hi = bisect(compare, lo, we, true)? - 1;
    }
    lo = lo.max(min);
    hi = hi.min(max);
    if lo > hi {
        return Ok(());
    }
    out.push(range(slot, Some(lo), Some(hi)));
    *covered += (hi as f64) - (lo as f64) + 1.0;
    Ok(())
}
pub fn sift_rs_periodic_windows_ranges(
    compare: impl Fn(i64) -> Result<i32, SiftError>,
    step: impl Fn(i64, bool) -> Result<i64, SiftError>,
    mut reset: impl FnMut() -> Result<(), SiftError>,
    win: c_int,
    slot: c_int,
    min: i64,
    max: i64,
    cuts: &[i64],
) -> Result<(bool, Vec<CSiftAggRange>), SiftError> {
    let mut out = Vec::new();
    let mut ws = if win == 0 { min } else { step(min, false)? };
    let (mut ci, mut nwin, mut covered, mut ok) = (0usize, 0i64, 0.0f64, true);
    while ok && ws <= max {
        let mut next = if win == 0 { max + 1 } else { step(ws, true)? };
        ci += cuts[ci..].partition_point(|&c| c <= ws);
        if ci < cuts.len() && cuts[ci] < next {
            next = cuts[ci];
        }
        nwin += 1;
        ok = nwin <= PERIODIC_MAX_WINDOWS;
        if ok {
            window_range(&compare, slot, ws, next - 1, min, max, &mut out, &mut covered)?;
        }
        ws = next;
        reset()?;
    }
    let kept = ok && covered * PERIODIC_SHARE <= (max as f64) - (min as f64) + 1.0;
    if kept {
        out.push(range(slot, None, Some(min - 1)));
        out.push(range(slot, Some(max + 1), None));
    }
    Ok((kept, out))
}
