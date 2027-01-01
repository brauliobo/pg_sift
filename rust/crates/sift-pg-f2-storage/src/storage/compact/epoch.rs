use crate::f2::storage::abi::SiftZone;
use crate::f2::storage::abi::structs::{CSiftCompactCut, CSiftF2Rel, CSiftPartDesc, CSiftPartSpec, CSiftRowBuf};
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::l0::rowbuf::api::{sift_rowbuf_copy_row, sift_rowbuf_new};
use crate::f2::storage::part::prune::sift_f2_rel_cut;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::format::SIFT_ZONE_NONE;
use sift_f2_compact::epoch::{self, CompactCut, EpochKind, PartTimes, epoch_of_time, parse_epoch_spec};
use sift_f2_l0::rows::Rows;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, write_opt};
use sift_pg_table::rows::rows_of;
use std::rc::Rc;

pub(crate) fn compact_cut(c: &CSiftCompactCut) -> CompactCut {
    CompactCut {
        slot: c.slot as usize,
        at: c.at,
        tier: c.tier,
        epoch_kind: EpochKind::from_code(c.epoch_kind as u32),
        epoch_mult: c.epoch_mult,
        time_unit: c.time_unit,
    }
}

/// # Safety
/// `spec` is null or a C string, and the outputs are null or writable.
pub unsafe extern "C" fn sift_epoch_parse(spec: *const c_char, kind: *mut u32, mult: *mut u32) -> *const c_char {
    unsafe {
        write_opt(kind, 0);
        write_opt(mult, 1);
        if spec.is_null() {
            return ptr::null();
        }
        let Ok(s) = CStr::from_ptr(spec).to_str() else {
            return c"time_slice must be 'off' or '[N] day|week|month|quarter|year'".as_ptr();
        };
        match parse_epoch_spec(s) {
            Ok((k, m)) => {
                write_opt(kind, k as u32);
                write_opt(mult, m);
                ptr::null()
            }
            Err(err) => {
                let msg = err.to_string();
                if msg.contains("between 1 and 10000") {
                    c"time_slice multiplier must be between 1 and 10000".as_ptr()
                } else if msg.contains("at least 1") {
                    c"time_slice multiplier must be at least 1".as_ptr()
                } else {
                    c"time_slice must be 'off' or '[N] day|week|month|quarter|year'".as_ptr()
                }
            }
        }
    }
}

/// The time column of the cut as an index into the columns, when the table has one.
fn time_column(cut: &CSiftCompactCut, spec: &CSiftPartSpec) -> Option<usize> {
    let number = *spec.time_cols.get(usize::try_from(cut.slot).ok()?)?;
    usize::try_from(i32::from(number) - 1).ok()
}

/// Whether the cut puts rows of the table into different parts.
pub fn cut_splits(cut: &CSiftCompactCut, spec: &CSiftPartSpec) -> bool {
    time_column(cut, spec).is_some() && (cut.epoch_kind != 0 || cut.at != i64::MIN)
}

/// The epochs of the rows of a buffer.
#[derive(Copy, Clone, Debug)]
pub struct RowEpochs<'a> {
    cut: CompactCut,
    times: Option<(&'a [bool], &'a [i64])>,
}

impl<'a> RowEpochs<'a> {
    /// # Safety
    /// The columns of `rows` hold its rows and do not change during `'a`.
    pub unsafe fn new(cut: &CSiftCompactCut, spec: &CSiftPartSpec, rows: &'a CSiftRowBuf) -> Self {
        let n = rows.n.max(0) as usize;
        let times = time_column(cut, spec).filter(|_| !rows.isnull.is_null() && !rows.i.is_null());
        // SAFETY: a time column is an integer column, and the caller vouches for the rows.
        let times = times.map(|c| unsafe { (opt_slice(*rows.isnull.add(c), n), opt_slice(*rows.i.add(c), n)) });
        Self { cut: compact_cut(cut), times }
    }

    pub fn of(&self, row: usize) -> i64 {
        self.times.map_or(0, |(nulls, times)| epoch_of_time(&self.cut, (!nulls[row]).then(|| times[row])))
    }
}

/// The epoch of all rows of a granule, or `None` when they may be of several.
pub fn epoch_of_granule(cut: &CSiftCompactCut, zone: &SiftZone, nrows: u16) -> Option<i64> {
    let bounds = (zone.flags & SIFT_ZONE_NONE == 0).then_some((zone.min_bits as i64, zone.max_bits as i64));
    epoch::epoch_of_granule(&compact_cut(cut), bounds, zone.nnull, nrows)
}

/// The epoch of all rows of a part, or `None` when they may be of several.
pub fn epoch_of_part(part: &CSiftPartDesc, cut: &CSiftCompactCut, bounds_hold: bool) -> Option<i64> {
    let times = PartTimes { flags: part.flags, min: part.time_min, max: part.time_max };
    epoch::epoch_of_part(times, &compact_cut(cut), bounds_hold)
}

pub fn bounds_hold(cut: &CSiftCompactCut, dirty_time: u16) -> bool {
    epoch::bounds_hold(Some(&compact_cut(cut)), dirty_time)
}

/// The flag of a part with the rows of this epoch: hot, cold or none.
pub fn part_flag(cut: &CSiftCompactCut, epoch: i64) -> u32 {
    u32::from(epoch::part_flag(&compact_cut(cut), epoch))
}

/// Splits the rows of a relation by the period that their time column falls into.
#[derive(Copy, Clone, Debug)]
pub struct EpochCut {
    cut: CompactCut,
    col: usize,
}

impl EpochCut {
    /// The periods of a relation, or `None` when its parts are not split by time.
    pub fn of_relation(rel: &CSiftF2Rel) -> Option<Self> {
        // SAFETY: the relation is live, and both types mirror the same struct.
        let cut = unsafe {
            let cut = sift_f2_rel_cut(ptr::from_ref(rel).cast());
            ptr::from_ref(&cut).cast::<CSiftCompactCut>().read_unaligned()
        };
        let col = time_column(&cut, &rel.spec)?;
        (cut.epoch_kind != 0).then(|| Self { cut: compact_cut(&cut), col })
    }

    /// The column with the time.
    pub const fn col(&self) -> usize {
        self.col
    }

    /// The epoch of a row with this time.
    pub fn of(&self, time: Option<i64>) -> i64 {
        epoch_of_time(&self.cut, time)
    }

    pub fn of_row(&self, rows: &Rows, row: usize) -> i64 {
        self.of(rows.column(self.col).int(row))
    }

    pub fn part_flag(&self, epoch: i64) -> u32 {
        u32::from(epoch::part_flag(&self.cut, epoch))
    }

    /// The rows of each epoch, in the order in which the epochs appear.
    pub fn split(&self, rows: &Rows) -> Result<Vec<(i64, Rows)>, SiftError> {
        let mut split: Vec<(i64, Rows)> = Vec::new();
        for row in 0..rows.len() {
            let epoch = self.of_row(rows, row);
            let at = match split.iter().position(|&(of, _)| of == epoch) {
                Some(at) => at,
                None => {
                    split.push((epoch, rows_of(Rc::clone(rows.shared_layout()))?));
                    split.len() - 1
                }
            };
            split[at].1.copy_row(rows, row, rows.xmins()[row], rows.cmins()[row])?;
        }
        Ok(split)
    }
}

/// Makes a buffer with these rows of `src`. It refers to the strings of `src`.
///
/// # Safety
/// `src` and `spec` belong together, and `rows` are rows of `src`.
pub unsafe fn copy_rows(
    src: *const CSiftRowBuf,
    spec: *const CSiftPartSpec,
    rows: &[c_int],
) -> Result<*mut CSiftRowBuf, SiftError> {
    pg_try(move || unsafe {
        let dst = sift_rowbuf_new(spec.cast());
        let src_ref = &*src;
        for &r in rows {
            let (xmin, cmin) = (src_ref.xmins()[r as usize], src_ref.cmins()[r as usize]);
            sift_rowbuf_copy_row(&mut *dst, src_ref, r, xmin, cmin, 0);
        }
        dst
    })
}
