//! The parts that a staged build has written for each of its ranges, until they are committed.

use core::sync::atomic::{Ordering, fence};

use sift_alloc::{Budget, BudgetVec, Full};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_table::rows::rows_budget;

use crate::f2::storage::abi::base::{CPartDesc, CPendDelRec};
use crate::f2::storage::build::core::CBuildRangeOut;
use crate::f2::storage::build::core::staging::SharedArea;

/// What was written for a range: its parts, and the rows of them that the heap has deleted.
#[derive(Debug)]
pub struct RangeParts {
    parts: BudgetVec<CPartDesc>,
    ended: BudgetVec<CPendDelRec>,
}

#[derive(Debug)]
pub enum Outs {
    Own {
        ranges: Vec<RangeParts>,
        _budget: Budget,
    },
    /// In shared memory, where the leader finds what the workers wrote.
    Shared {
        area: SharedArea,
        ranges: *mut CBuildRangeOut,
    },
}

fn bytes_of<T: Copy>(items: &[T]) -> &[u8] {
    // SAFETY: the bytes of items that are only copied back into items of the same type.
    unsafe { opt_slice(items.as_ptr().cast(), size_of_val(items)) }
}

/// Appends `items` to the `count` items at `chunk`, which has room for `cap` bytes.
///
/// # Safety
/// `chunk` must be 0 or a chunk of `area` with that many items, and nobody else may use it.
fn append<T: Copy>(
    area: SharedArea,
    (chunk, cap): (&mut u64, &mut usize),
    count: usize,
    items: &[T],
) -> Result<(), SiftError> {
    let used = count * size_of::<T>();
    let need = used + size_of_val(items);
    // SAFETY: the caller promises it.
    {
        if need > *cap {
            let size = need.max(*cap * 2);
            let grown = area.reserve(size)?;
            if *chunk != 0 {
                area.bytes_mut(grown, used)?.copy_from_slice(area.bytes(*chunk, used)?);
                area.free(*chunk)?;
            }
            (*chunk, *cap) = (grown, size);
        }
        area.bytes_mut(*chunk, need)?[used..].copy_from_slice(bytes_of(items));
    }
    Ok(())
}

impl Outs {
    pub fn own(ranges: usize) -> Result<Self, Full> {
        let budget = rows_budget()?;
        let written = |_| Ok(RangeParts { parts: BudgetVec::new(&budget)?, ended: BudgetVec::new(&budget)? });
        Ok(Self::Own { ranges: (0..ranges).map(written).collect::<Result<_, Full>>()?, _budget: budget })
    }

    /// Notes that a part of `range` was written, and which rows of it are `ended`.
    pub fn record(&mut self, range: usize, desc: &CPartDesc, ended: &[CPendDelRec]) -> Result<(), SiftError> {
        let (area, out) = match self {
            Self::Own { ranges, .. } => {
                ranges[range].ended.extend_from_slice(ended)?;
                return Ok(ranges[range].parts.push(*desc)?);
            }
            // SAFETY: a range is merged by one worker, and the leader reads it once it has waited for that worker.
            Self::Shared { area, ranges } => {
                (*area, unsafe { &mut sift_pg_base::guard::opt_slice_mut(*ranges, range + 1)[range] })
            }
        };
        // SAFETY: as above.
        {
            if !ended.is_empty() {
                append(area, (&mut out.dels_ref, &mut out.dels_cap), out.ndels as usize, ended)?;
                out.ndels += ended.len() as i32;
            }
            match out.nparts {
                0 => out.desc = *desc,
                1 => append(area, (&mut out.parts_ref, &mut out.parts_cap), 0, &[out.desc, *desc])?,
                count => append(area, (&mut out.parts_ref, &mut out.parts_cap), count as usize, &[*desc])?,
            }
        }
        out.nparts += 1;
        fence(Ordering::Release);
        out.has_part = true;
        Ok(())
    }

    /// The parts of `range`.
    pub fn parts(&self, range: usize) -> Result<&[CPartDesc], SiftError> {
        match self {
            Self::Own { ranges, .. } => Ok(&ranges[range].parts),
            // SAFETY: the workers have ended, and `record` left the parts there.
            Self::Shared { area, ranges } => unsafe {
                let out = &opt_slice(*ranges, range + 1)[range];
                let count = out.nparts as usize;
                Ok(match count {
                    0 | 1 => &core::slice::from_ref(&out.desc)[..count],
                    _ => opt_slice(area.address(out.parts_ref)?.cast(), count),
                })
            },
        }
    }

    /// The rows of the parts of `range` that the heap has deleted but a snapshot may still see.
    pub fn ended(&self, range: usize) -> Result<&[CPendDelRec], SiftError> {
        match self {
            Self::Own { ranges, .. } => Ok(&ranges[range].ended),
            // SAFETY: as in `parts`.
            Self::Shared { area, ranges } => unsafe {
                let out = &opt_slice(*ranges, range + 1)[range];
                let (at, count) = (out.dels_ref, out.ndels as usize);
                if count == 0 {
                    return Ok(&[]);
                }
                Ok(opt_slice(area.address(at)?.cast(), count))
            },
        }
    }

    /// Frees what was noted about `range`.
    pub fn clear(&mut self, range: usize) -> Result<(), SiftError> {
        match self {
            Self::Own { ranges, .. } => {
                ranges[range].parts.release();
                ranges[range].ended.release();
            }
            // SAFETY: the workers have ended, and nothing borrows what `record` left there.
            Self::Shared { area, ranges } => unsafe {
                let out = core::mem::replace(
                    &mut sift_pg_base::guard::opt_slice_mut(*ranges, range + 1)[range],
                    CBuildRangeOut::new_zeroed(),
                );
                for chunk in [out.parts_ref, out.dels_ref] {
                    if chunk != 0 {
                        area.free(chunk)?;
                    }
                }
            },
        }
        Ok(())
    }
}
