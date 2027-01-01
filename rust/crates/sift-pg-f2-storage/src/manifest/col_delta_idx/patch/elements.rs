use super::*;
use sift_pg_base::guard::opt_slice;
/// The elements of a row that a patch replaces: `old` values at `at` become `new` values at `to`.
#[derive(Clone, Copy)]
pub(super) struct SpanChange {
    row: usize,
    at: usize,
    old: usize,
    to: usize,
    new: usize,
}
impl SpanChange {
    pub(super) fn single(at: usize, old: usize, new: usize) -> Self {
        Self { row: 0, at, old, to: at, new }
    }
}
/// Where the elements of each row of a list or map column lie, and which rows get others.
pub(super) struct PatchedElements {
    starts: Vec<u32>,
    changes: Vec<SpanChange>,
    total: usize,
}
impl PatchedElements {
    /// The spans of the columns that are a parent and whose number of elements is loaded.
    pub(super) unsafe fn of_parents(views: &[CColView], parent: &[i16], n: usize) -> Vec<Option<Self>> {
        let mut spans: Vec<Option<Self>> = views.iter().map(|_| None).collect();
        for p in parent.iter().filter_map(|&p| usize::try_from(p).ok()) {
            if let (Some(v), Some(slot @ None)) = (views.get(p), spans.get_mut(p))
                && !v.isnull.is_null()
                && !v.i.is_null()
            {
                let (nulls, counts) = unsafe { (opt_slice(v.isnull, n), opt_slice(v.i, n)) };
                let ends = nulls.iter().zip(counts).scan(0, |end, (&null, &count)| {
                    *end += if null { 0 } else { count as u32 };
                    Some(*end)
                });
                let starts: Vec<u32> = core::iter::once(0).chain(ends).collect();
                let total = starts[n] as usize;
                *slot = Some(Self { starts, changes: Vec::new(), total });
            }
        }
        spans
    }
    /// Gives `row` `new` elements; the rows of a column come in order, a row once for each leaf.
    pub(super) fn change(&mut self, row: usize, new: usize) -> Result<(), SiftError> {
        let (at, end) = (self.starts[row] as usize, self.starts[row + 1] as usize);
        let to = match self.changes.last() {
            Some(c) if c.row == row && c.new == new => return Ok(()),
            Some(c) if c.row >= row => {
                return Err(corrupt_index_err(format!(
                    "corrupt column delta: the leaves of a patch of row {row} hold {} and {new} elements",
                    c.new
                )));
            }
            Some(c) => c.to + c.new + at - (c.at + c.old),
            None => at,
        };
        self.total = self.total - (end - at) + new;
        self.changes.push(SpanChange { row, at, old: end - at, to, new });
        Ok(())
    }
    pub(super) fn is_changed(&self) -> bool {
        !self.changes.is_empty()
    }
    /// Where the elements of a changed row begin.
    pub(super) fn start_of(&self, row: usize) -> Option<usize> {
        self.changes.binary_search_by_key(&row, |c| c.row).ok().map(|i| self.changes[i].to)
    }
    /// How many elements the rows have with the changes.
    pub(super) fn total(&self) -> usize {
        self.total
    }
    /// The changes, and how many elements the rows have without them.
    pub(super) fn changes(&self) -> (&[SpanChange], usize) {
        (&self.changes, self.starts.last().map_or(0, |&end| end as usize))
    }
}
pub(super) fn splice<'a, T: Copy + FromZeros>(
    src: Option<&[T]>,
    changes: &[SpanChange],
    n: usize,
    gap: T,
    cx: &'a HostMemCtx,
) -> Result<&'a mut [T], SiftError> {
    let new_n = changes.iter().fold(n, |total, c| total - c.old + c.new);
    let copy = cx.alloc_zeroed_slice::<T>(new_n.max(1))?;
    if let Some(mut from) = src {
        let mut to = &mut copy[..new_n];
        let mut at = 0;
        for c in changes {
            let (kept, rest) = from.split_at(c.at - at);
            let (head, tail) = to.split_at_mut(kept.len());
            let (values, tail) = tail.split_at_mut(c.new);
            head.copy_from_slice(kept);
            values.fill(gap);
            (from, to, at) = (&rest[c.old..], tail, c.at + c.old);
        }
        to.copy_from_slice(from);
    }
    Ok(&mut copy[..new_n])
}
/// Copies the arrays of a view of `n` values, with null values in place of those that change.
pub(super) unsafe fn splice_view(
    v: &mut CColView,
    changes: &[SpanChange],
    n: usize,
    cx: &HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        if !v.keyp.is_null() {
            v.keyp = splice(Some(opt_slice(v.keyp, n)), changes, n, false, cx)?.as_ptr();
        }
        if v.isnull.is_null() {
            return Ok(());
        }
        v.isnull = splice(Some(opt_slice(v.isnull, n)), changes, n, true, cx)?.as_ptr();
        v.tag = splice((!v.tag.is_null()).then(|| opt_slice(v.tag, n)), changes, n, 0, cx)?.as_ptr();
        if v.kind == SIFT_CELL_INT && !v.i.is_null() {
            v.i = splice(Some(opt_slice(v.i, n)), changes, n, 0, cx)?.as_ptr();
        }
        if v.kind == SIFT_CELL_F8 && !v.f.is_null() {
            v.f = splice(Some(opt_slice(v.f, n)), changes, n, 0.0, cx)?.as_ptr();
        }
        if v.kind != SIFT_CELL_INT && v.kind != SIFT_CELL_F8 && !v.dcode.is_null() {
            v.dcode = splice(Some(opt_slice(v.dcode, n)), changes, n, 0, cx)?.as_ptr();
        }
        let strings = v.kind != SIFT_CELL_INT && v.kind != SIFT_CELL_F8 && v.dcode.is_null();
        if strings && !v.s.is_null() {
            v.s = splice(Some(opt_slice(v.s, n)), changes, n, ptr::null(), cx)?.as_ptr();
        }
        if strings && !v.slen.is_null() {
            v.slen = splice(Some(opt_slice(v.slen, n)), changes, n, 0, cx)?.as_ptr();
        }
        if !v.xpay.is_null() {
            v.xpay = splice(Some(opt_slice(v.xpay, n)), changes, n, ptr::null(), cx)?.as_ptr();
        }
        if !v.xplen.is_null() {
            v.xplen = splice(Some(opt_slice(v.xplen, n)), changes, n, 0, cx)?.as_ptr();
        }
        Ok(())
    }
}
