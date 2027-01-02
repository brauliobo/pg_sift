//! One source of the ordered entries of a column: a segment, or the rows that no segment orders.
use super::mem::{ColGOrdMemC, Str};
use crate::abi::src::SiftColSourceC;
use crate::scan::{ColCursor, SiftCGOrdCutsC, cseg_gorder_compact, cseg_gorder_ngroups, cseg_gorder_slot};
use crate::seg::gorder::{core, core_exports, exports, scan, sub};
use crate::seg::segment::Segment;
use crate::seg::{SiftCGOrdBufC, seg_checked, seg_corrupt};
use ::core::ffi::c_int;
use sift_host::SiftError;
/// The order of one source. The bytes it returns live as long as the scan.
pub(crate) enum OrdSource<'a> {
    Seg { seg: Segment<'a>, slot: c_int, cur: &'a ColCursor, pin: i64 },
    Mem(&'a ::core::cell::RefCell<ColGOrdMemC>),
}
/// The slot of the order of `col` in a segment of `src`.
pub(super) fn slot_of(src: &SiftColSourceC, seg: Segment<'_>, col: c_int) -> Result<c_int, SiftError> {
    if src.galeaf1 > 0 {
        return cseg_gorder_slot(seg, src.galeaf1 - 1, true);
    }
    if src.gpin_leaf >= 0 { cseg_gorder_slot(seg, col, true) } else { Ok(col) }
}
impl<'a> OrdSource<'a> {
    pub(crate) fn of(src: &'a SiftColSourceC, i: c_int, col: c_int) -> Result<Self, SiftError> {
        let (j, v) = (i % src.gper, (i / src.gper) as usize);
        if j < src.cursors.len() as c_int {
            let cur = &src.cursors[j as usize];
            let seg = cur.segment();
            return Ok(Self::Seg { seg, slot: slot_of(src, seg, col)?, cur, pin: src.gpin_vals[v] });
        }
        let orders = if src.gfsrc && j == src.cursors.len() as c_int { &src.gfmem } else { &src.gmem };
        orders[v].as_deref().map(Self::Mem).ok_or_else(|| SiftError::invariant("missing scan order"))
    }
    /// The string of the key `key` of a text order.
    pub(crate) fn string(&self, key: i64) -> Result<&'a [u8], SiftError> {
        match self {
            &Self::Seg { seg, slot, .. } => seg_checked(seg, |seg| {
                let leaf = sub::gord_leaf(seg, slot)?
                    .ok_or_else(|| seg_corrupt(format!("The global order of leaf {slot} has no strings.")))?;
                let mut leaf = leaf.borrow_mut();
                let bytes = sub::leaf_str(seg, &mut leaf, slot, key as u32)?;
                // SAFETY: the open segment retains its string dictionary for the scan.
                Ok({ Str::from_dictionary(bytes).for_scan() })
            }),
            Self::Mem(order) => {
                let order = order.borrow();
                let text = order.text.as_ref().ok_or_else(|| SiftError::invariant("a string of a number order"))?;
                Ok({ text.strs[key as usize].for_scan() })
            }
        }
    }
    /// The values before the string `s`, or up to it when `after`.
    pub(crate) fn str_rank(&mut self, s: &[u8], after: bool) -> Result<u32, SiftError> {
        match self {
            &mut Self::Seg { seg, slot, .. } => seg_checked(seg, |seg| exports::gorder_strrank(seg, slot, s, after)),
            Self::Mem(order) => order.borrow_mut().str_rank(s, after),
        }
    }
    /// The cuts of a source that has the ends of its order only.
    pub(crate) fn cuts(&self) -> Option<SiftCGOrdCutsC> {
        match self {
            Self::Seg { cur, .. } if cur.gends => Some(cur.gcuts),
            _ => None,
        }
    }
    pub(crate) fn compact(&self) -> bool {
        matches!(self, &Self::Seg { seg, slot, .. } if cseg_gorder_compact(seg, slot))
    }
    /// The entries and the values of the source, or `None` when its segment has no order.
    pub(crate) fn info(&self) -> Result<Option<(u32, u32)>, SiftError> {
        match self {
            &Self::Seg { seg, slot, cur, .. } => {
                if cur.gfree {
                    return Ok(Some((0, 0)));
                }
                seg_checked(seg, |seg| match cur.gends {
                    true => Ok(core_exports::gorder_ends(seg, slot)?.map(|(entries, values, ..)| (entries, values))),
                    false => core_exports::gorder_info(seg, slot),
                })
            }
            Self::Mem(order) => {
                let order = order.borrow();
                Ok(Some((order.n, order.nvals)))
            }
        }
    }
    /// The window of values and the window of NULLs of the pinned group.
    pub(crate) fn range(&self) -> Result<(u32, u32, u32, u32), SiftError> {
        match self {
            Self::Seg { cur, .. } if cur.gends => Ok(cur.gwin.into()),
            &Self::Seg { seg, slot, pin, .. } => seg_checked(seg, |seg| core::gorder_range(seg, slot, pin)),
            Self::Mem(order) => {
                let order = order.borrow();
                Ok((0, order.nvals, order.nvals, order.n))
            }
        }
    }
    /// The groups of a segment that lists its rows group after group.
    pub(crate) fn groups(&self) -> Option<u32> {
        match self {
            &Self::Seg { seg, slot, .. } => Some(cseg_gorder_ngroups(seg, slot)),
            Self::Mem(_) => None,
        }
    }
    /// The value and the two windows of the `gi`-th group.
    pub(crate) fn group_at(&self, gi: u32) -> Result<(i64, u32, u32, u32, u32), SiftError> {
        match self {
            &Self::Seg { seg, slot, .. } => seg_checked(seg, |seg| core::gorder_group_at(seg, slot, gi)),
            Self::Mem(_) => Err(SiftError::invariant("buffered rows have no groups to list")),
        }
    }
    /// The first position in `vs..ve` at `key`, or after it.
    pub(crate) fn seek(
        &mut self,
        vs: u32,
        ve: u32,
        key: i64,
        after: bool,
        keep: Option<&mut SiftCGOrdBufC>,
    ) -> Result<u32, SiftError> {
        match self {
            &mut Self::Seg { seg, slot, .. } => {
                seg_checked(seg, |seg| scan::gorder_seek(seg, slot, vs..ve, key, after, keep))
            }
            Self::Mem(order) if order.borrow().text.is_some() => {
                let order = order.borrow();
                Ok(((key as u64).min(u64::from(order.nvals)) as u32).min(ve).max(vs))
            }
            Self::Mem(order) => Ok(order.borrow_mut().rank(key, after)?.min(ve).max(vs)),
        }
    }
    /// Bounds on how many entries of `vs..ve` come before `v` in the direction of the scan: at least the first and at
    /// most the second. `None` when the source cannot say.
    pub(crate) fn before(
        &mut self,
        vs: u32,
        ve: u32,
        v: i64,
        desc: bool,
        memo: &mut SiftCGOrdBufC,
    ) -> Result<Option<(u32, u32)>, SiftError> {
        match self {
            &mut Self::Seg { seg, slot, .. } => {
                seg_checked(seg, |seg| scan::gorder_before(seg, slot, vs..ve, v, desc, memo))
            }
            Self::Mem(order) => {
                let lo = order.borrow_mut().rank(v, desc)?.min(ve).max(vs);
                Ok(Some((0, if desc { ve - lo } else { lo - vs })))
            }
        }
    }
    /// Decodes the entries at `p` into `buf`, `w` of them at most when the source can stop there.
    pub(crate) fn head(&mut self, p: u32, w: u32, buf: &mut SiftCGOrdBufC) -> Result<(), SiftError> {
        match self {
            &mut Self::Seg { seg, slot, .. } => {
                buf.stored = true;
                seg_checked(seg, |seg| core_exports::gorder_fill(seg, slot, p, w, buf))
            }
            Self::Mem(order) => {
                buf.stored = false;
                order.borrow_mut().head(p, w, buf)
            }
        }
    }
}
