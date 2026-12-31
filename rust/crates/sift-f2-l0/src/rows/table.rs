use core::iter::repeat_n;
use core::ops::Range;
use std::rc::Rc;

use sift_abi::range::SiftBound;
use sift_alloc::{Budget, BudgetVec, Full};
use sift_host::SiftError;

use crate::rows::arena::{Arena, Span};
use crate::rows::cell::{Cell, ColumnSource, RowSource};
use crate::rows::column::{ArrayOp, Column, DropFirst, Gather, Keep, Reserve, SwapRemove, Truncate};
use crate::rows::layout::{Group, Layout, RowKey};
use crate::wire::INVALID_XID;

/// How many rows, and elements of one group, a [`Rows`] may hold.
#[derive(Copy, Clone, Debug)]
pub struct Limits {
    pub rows: usize,
    pub elems: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { rows: 26_843_545, elems: 134_217_727 }
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RowHead {
    pub tid: u64,
    pub xmin: u32,
    pub cmin: u32,
    pub subxid: u32,
}

/// Rows held by column, with the elements of each group beside them.
#[derive(Debug)]
pub struct Rows {
    layout: Rc<Layout>,
    limits: Limits,
    tids: BudgetVec<u64>,
    xmins: BudgetVec<u32>,
    cmins: BudgetVec<u32>,
    subxids: BudgetVec<u32>,
    keys: BudgetVec<RowKey>,
    pub(super) columns: Vec<Column>,
    pub(super) starts: Vec<BudgetVec<u32>>,
    pub(super) arena: Arena,
    pub(super) cap: usize,
    mem_bytes: usize,
}

fn over_capacity(what: &str, max: usize) -> SiftError {
    SiftError::limit(
        format!("sift: a row buffer holds at most {max} {what}"),
        "Lower maintenance_work_mem or work_mem, so that the rows are written in smaller parts.",
    )
}

fn grown(old: usize, need: usize, max: usize) -> usize {
    (old + old / 4).max(64).max(need).min(max)
}

impl Rows {
    /// Rows which take no more memory than `budget` has.
    pub fn new(layout: Rc<Layout>, limits: Limits, budget: Budget) -> Result<Self, SiftError> {
        let first = |_: &Group| BudgetVec::collect(&budget, 1, [0]);
        Ok(Self {
            columns: layout.kinds().iter().map(|&kind| Column::new(kind, &budget)).collect::<Result<_, _>>()?,
            starts: layout.groups().iter().map(first).collect::<Result<_, _>>()?,
            layout,
            limits,
            tids: BudgetVec::new(&budget)?,
            xmins: BudgetVec::new(&budget)?,
            cmins: BudgetVec::new(&budget)?,
            subxids: BudgetVec::new(&budget)?,
            keys: BudgetVec::new(&budget)?,
            arena: Arena::new(budget),
            cap: 0,
            mem_bytes: 0,
        })
    }

    #[inline]
    pub const fn budget(&self) -> &Budget {
        self.arena.budget()
    }
    #[inline]
    pub fn layout(&self) -> &Layout {
        &self.layout
    }
    #[inline]
    pub const fn shared_layout(&self) -> &Rc<Layout> {
        &self.layout
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.tids.len()
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.tids.is_empty()
    }
    #[inline]
    pub fn tids(&self) -> &[u64] {
        &self.tids
    }
    #[inline]
    pub fn xmins(&self) -> &[u32] {
        &self.xmins
    }
    #[inline]
    pub fn cmins(&self) -> &[u32] {
        &self.cmins
    }
    #[inline]
    pub fn subxids(&self) -> &[u32] {
        &self.subxids
    }
    #[inline]
    pub fn keys(&self) -> &[RowKey] {
        &self.keys
    }
    #[inline]
    pub fn column(&self, col: usize) -> &Column {
        &self.columns[col]
    }
    #[inline]
    pub fn bytes(&self, span: Span) -> &[u8] {
        self.arena.get(span)
    }
    #[inline]
    pub fn cell(&self, col: usize, at: usize) -> Cell<'_> {
        self.columns[col].cell(&self.arena, at)
    }
    #[inline]
    pub const fn row(&self, row: usize) -> impl RowSource + '_ {
        StoredRow { rows: self, row }
    }
    /// The first element of each row in the group at `at`, and the end of the last one.
    #[inline]
    pub fn starts(&self, at: usize) -> &[u32] {
        &self.starts[at]
    }
    /// The elements in the group at `at`.
    #[inline]
    pub fn elem_count(&self, at: usize) -> usize {
        self.starts[at].last().map_or(0, |&end| end as usize)
    }

    /// Bytes charged for the slots of the rows reserved, their elements, texts and payloads.
    #[inline]
    pub const fn mem_bytes(&self) -> usize {
        self.mem_bytes
    }
    /// Bytes charged for the filled rows alone.
    pub fn used_bytes(&self) -> usize {
        let slot = self.layout.row_bytes();
        self.len() * slot + self.mem_bytes.saturating_sub(self.cap * slot)
    }

    /// Whether `extra` rows more would come close to the limits.
    pub fn at_limit(&self, extra: usize) -> bool {
        let room = self.limits.elems - (self.limits.elems / 16).min(1 << 20);
        self.len() + extra >= self.limits.rows || (0..self.starts.len()).any(|at| self.elem_count(at) >= room)
    }
    /// Whether row `row` of `src` leaves every group here within `max` elements.
    pub fn elems_fit(&self, src: &Self, row: usize, max: usize) -> bool {
        let added = |starts: &BudgetVec<u32>| (starts[row + 1] - starts[row]) as usize;
        src.starts.iter().enumerate().all(|(at, from)| self.elem_count(at) + added(from) <= max)
    }

    /// Appends a row; after an error the rows are those from before.
    pub fn push(&mut self, head: RowHead, key: RowKey, row: &impl RowSource) -> Result<(), SiftError> {
        let len = self.len();
        self.push_row(head, key, row).inspect_err(|_| self.truncate(len))
    }

    fn push_row(&mut self, head: RowHead, key: RowKey, row: &impl RowSource) -> Result<(), SiftError> {
        self.reserve(1)?;
        let layout = Rc::clone(&self.layout);
        for (at, group) in layout.groups().iter().enumerate() {
            self.reserve_elems(&group.members, self.elem_count(at) + row.cell(group.col).elem_count())?;
        }
        self.tids.push(head.tid)?;
        self.xmins.push(head.xmin)?;
        self.cmins.push(head.cmin)?;
        self.subxids.push(head.subxid)?;
        self.keys.push(key)?;
        for &col in layout.top() {
            self.mem_bytes += self.columns[col].push(&mut self.arena, &row.cell(col))?;
        }
        for (at, group) in layout.groups().iter().enumerate() {
            let added = row.cell(group.col).elem_count();
            let end = self.elem_count(at) + added;
            for &col in &group.members {
                for j in 0..added {
                    self.mem_bytes += self.columns[col].push(&mut self.arena, &row.elem(at, col, j))?;
                }
            }
            self.starts[at].push(end as u32)?;
        }
        Ok(())
    }

    /// Appends rows whose values come column by column; after an error the rows are those from before.
    pub fn append(&mut self, heads: &[RowHead], source: &mut impl ColumnSource) -> Result<(), SiftError> {
        let len = self.len();
        self.append_columns(heads, source).inspect_err(|_| self.truncate(len))
    }

    fn append_columns(&mut self, heads: &[RowHead], source: &mut impl ColumnSource) -> Result<(), SiftError> {
        let first = self.len();
        self.reserve(heads.len())?;
        for head in heads {
            self.tids.push(head.tid)?;
            self.xmins.push(head.xmin)?;
            self.cmins.push(head.cmin)?;
            self.subxids.push(head.subxid)?;
        }
        let layout = Rc::clone(&self.layout);
        for &col in layout.top() {
            self.append_values(col, heads.len(), source)?;
        }
        for (at, group) in layout.groups().iter().enumerate() {
            let before = self.elem_count(at);
            let mut end = before;
            for row in first..first + heads.len() {
                end += self.cell(group.col, row).elem_count();
                self.starts[at].push(end as u32)?;
            }
            self.reserve_elems(&group.members, end)?;
            for &col in &group.members {
                self.append_values(col, end - before, source)?;
            }
        }
        for (row, head) in heads.iter().enumerate() {
            let key = layout.key_of(|col| self.columns[col].int(first + row), Some(head.tid))?;
            self.keys.push(key)?;
        }
        Ok(())
    }

    fn append_values(&mut self, col: usize, count: usize, source: &mut impl ColumnSource) -> Result<(), SiftError> {
        let Self { columns, arena, mem_bytes, .. } = self;
        let column = &mut columns[col];
        let len = column.len();
        source.values(col, count, &mut |cell| {
            *mem_bytes += column.push(arena, cell)?;
            Ok(())
        })?;
        if column.len() - len == count {
            return Ok(());
        }
        Err(SiftError::invariant(format!("column {col} has {} values for {count}", column.len() - len)))
    }

    /// Appends row `row` of `src`, which has the same layout, as inserted by `xmin` and `cmin`.
    pub fn copy_row(&mut self, src: &Self, row: usize, xmin: u32, cmin: u32) -> Result<(), SiftError> {
        let head = RowHead { tid: src.tids[row], xmin, cmin, subxid: INVALID_XID };
        self.push(head, src.keys[row], &src.row(row))
    }

    fn reserve(&mut self, extra: usize) -> Result<(), SiftError> {
        let (need, max) = (self.len() + extra, self.limits.rows);
        if need <= self.cap {
            return Ok(());
        }
        if need > max {
            return Err(over_capacity("rows", max));
        }
        let cap = grown(self.cap, need, max);
        self.each_row_array(&mut Reserve(cap))?;
        self.starts.iter_mut().try_for_each(|starts| starts.reserve_exact(cap + 1 - starts.len()))?;
        for &col in self.layout.top() {
            self.columns[col].cap = cap;
        }
        self.mem_bytes += (cap - self.cap) * self.layout.row_bytes();
        self.cap = cap;
        Ok(())
    }

    fn reserve_elems(&mut self, members: &[usize], need: usize) -> Result<(), SiftError> {
        let max = self.limits.elems;
        for &col in members {
            let column = &mut self.columns[col];
            if need <= column.cap {
                continue;
            }
            if need > max {
                return Err(over_capacity("elements of a group", max));
            }
            let cap = grown(column.cap, need, max);
            column.each_array(&mut Reserve(cap))?;
            self.mem_bytes += (cap - column.cap) * self.layout.kinds()[col].slot_bytes();
            column.cap = cap;
        }
        Ok(())
    }

    pub(super) fn each_row_array<O: ArrayOp>(&mut self, op: &mut O) -> Result<(), O::Fail> {
        op.apply(&mut self.tids)?;
        op.apply(&mut self.xmins)?;
        op.apply(&mut self.cmins)?;
        op.apply(&mut self.subxids)?;
        op.apply(&mut self.keys)?;
        self.layout.top().iter().try_for_each(|&col| self.columns[col].each_array(op))
    }

    pub fn set_version(&mut self, row: usize, xmin: u32, cmin: u32) {
        self.xmins[row] = xmin;
        self.cmins[row] = cmin;
    }

    /// Puts `cell` in place of value `at` of a column. The bytes charged stay those of the rows appended.
    pub fn set(&mut self, col: usize, at: usize, cell: &Cell<'_>) -> Result<(), Full> {
        self.columns[col].set(&mut self.arena, at, cell)
    }

    /// Puts `tag` and `payload` in place of those of value `at` of a column, and leaves the value.
    pub fn set_payload(&mut self, col: usize, at: usize, tag: u8, payload: &[u8]) -> Result<(), Full> {
        let column = &mut self.columns[col];
        column.tags[at] = tag;
        column.set_payload(&mut self.arena, at, payload)
    }

    /// The top cells with `tag` that carry a payload: the row and the payload of each.
    pub fn payloads_of(&self, tag: u8) -> impl Iterator<Item = (usize, &[u8])> {
        let columns = self.layout.top().iter().map(|&col| &self.columns[col]).filter(|col| !col.payloads.is_empty());
        let cells = columns.flat_map(|col| col.tags.iter().zip(&*col.payloads).enumerate());
        let tagged = cells.filter(move |&(_, (&of, _))| of == tag);
        tagged.map(|(row, (_, &span))| (row, self.arena.get(span))).filter(|(_, payload)| !payload.is_empty())
    }

    /// Takes the tag and the payload from the top cells of `rows` that have `tag`.
    pub fn clear_tag(&mut self, tag: u8, rows: Range<usize>) {
        for &col in self.layout.top() {
            let column = &mut self.columns[col];
            for row in rows.clone() {
                if column.tags[row] != tag {
                    continue;
                }
                column.tags[row] = 0;
                if let Some(payload) = column.payloads.get_mut(row) {
                    *payload = Span::default();
                }
            }
        }
    }

    /// Gives row `row` `count` null elements in the group at `at`, in place of those it has. After an error the rows
    /// are of no more use.
    pub fn renew_elems(&mut self, at: usize, row: usize, count: usize) -> Result<(), SiftError> {
        let starts = &mut self.starts[at];
        let (from, to, end) = (starts[row], starts[row + 1], starts[starts.len() - 1]);
        let total = (end - (to - from)) as usize + count;
        if total > self.limits.elems {
            return Err(over_capacity("elements of a group", self.limits.elems));
        }
        let runs = [(0, from), (end, end + count as u32), (to, end)];
        for &col in &self.layout.groups()[at].members {
            let column = &mut self.columns[col];
            (0..count).try_for_each(|_| column.push(&mut self.arena, &Cell::NULL).map(drop))?;
            column.each_array(&mut Gather(&runs))?;
            column.cap = column.cap.max(total);
        }
        starts[row + 1..].iter_mut().for_each(|start| *start = *start - (to - from) + count as u32);
        Ok(())
    }

    /// Moves a row to heap address `tid`, in its key as well when that holds the address.
    pub fn set_tid(&mut self, row: usize, tid: u64) {
        self.tids[row] = tid;
        if let Some(mut bound) = SiftBound::unpack_bytes(&self.keys[row])
            && bound.set_tid(tid)
        {
            self.keys[row] = bound.pack_bytes();
        }
    }

    /// Drops each row which `drops` answers for, keeps the order of the others, and returns how
    /// many went away.
    pub fn drop_if(&mut self, mut drops: impl FnMut(&Self, usize) -> bool) -> Result<usize, SiftError> {
        let keep = BudgetVec::collect(self.budget(), self.len(), (0..self.len()).map(|row| !drops(self, row)))?;
        let dropped = keep.iter().filter(|&&kept| !kept).count();
        if dropped == 0 {
            return Ok(0);
        }
        let of_group = |starts: &BudgetVec<u32>| {
            let counts = starts.windows(2).map(|row| (row[1] - row[0]) as usize);
            let of_rows = keep.iter().zip(counts).flat_map(|(&kept, count)| repeat_n(kept, count));
            BudgetVec::collect(self.budget(), starts[starts.len() - 1] as usize, of_rows)
        };
        let keep_elems = self.starts.iter().map(of_group).collect::<Result<Vec<_>, _>>()?;
        let layout = Rc::clone(&self.layout);
        for ((group, starts), keep_elems) in layout.groups().iter().zip(&mut self.starts).zip(&keep_elems) {
            for &col in &group.members {
                let Ok(()) = self.columns[col].each_array(&mut Keep(keep_elems));
            }
            let (mut from, mut end, mut rows) = (0, 0, 0);
            for (row, &kept) in keep.iter().enumerate() {
                let to = starts[row + 1];
                if kept {
                    rows += 1;
                    end += to - from;
                    starts[rows] = end;
                }
                from = to;
            }
            starts.truncate(rows + 1);
        }
        let Ok(()) = self.each_row_array(&mut Keep(&keep));
        Ok(dropped)
    }

    /// Gives the rows of subtransaction `sub` to `to`, or drops them when there is none, and
    /// returns how many went away. `ordered` says that they are the last rows.
    pub fn end_sub(&mut self, sub: u32, to: Option<u32>, ordered: bool) -> Result<usize, SiftError> {
        let before = |&id: &u32| id != sub;
        let first = if ordered { self.subxids.iter().rposition(before).map_or(0, |at| at + 1) } else { 0 };
        match to {
            Some(to) => self.subxids[first..].iter_mut().filter(|id| **id == sub).for_each(|id| *id = to),
            None if !ordered => return self.drop_if(|rows, row| rows.subxids[row] == sub),
            None => {
                let dropped = self.len() - first;
                self.truncate(first);
                return Ok(dropped);
            }
        }
        Ok(0)
    }

    /// Drops one row and puts the last one in its place, in a layout without groups.
    pub fn swap_remove(&mut self, row: usize) -> Result<(), SiftError> {
        if !self.starts.is_empty() {
            return Err(SiftError::invariant("a row with elements cannot change places"));
        }
        let Ok(()) = self.each_row_array(&mut SwapRemove(row));
        Ok(())
    }

    /// Keeps the first `len` rows and their elements.
    pub fn truncate(&mut self, len: usize) {
        if len >= self.len() {
            return;
        }
        let layout = Rc::clone(&self.layout);
        for (group, starts) in layout.groups().iter().zip(&mut self.starts) {
            starts.truncate(len + 1);
            for &col in &group.members {
                let Ok(()) = self.columns[col].each_array(&mut Truncate(starts[len] as usize));
            }
        }
        let Ok(()) = self.each_row_array(&mut Truncate(len));
    }

    /// Drops the first `count` rows, all of them with their bytes. It takes no memory, so it cannot fail.
    pub fn drop_first(&mut self, count: usize) {
        if count >= self.len() {
            return self.clear();
        }
        let layout = Rc::clone(&self.layout);
        for (group, starts) in layout.groups().iter().zip(&mut self.starts) {
            let gone = starts[count];
            let Ok(()) = DropFirst(count).apply(starts);
            starts.iter_mut().for_each(|start| *start -= gone);
            for &col in &group.members {
                let Ok(()) = self.columns[col].each_array(&mut DropFirst(gone as usize));
            }
        }
        let Ok(()) = self.each_row_array(&mut DropFirst(count));
    }

    /// Drops all rows with their bytes, and keeps the slots.
    pub fn clear(&mut self) {
        self.truncate(0);
        self.arena.clear();
        self.mem_bytes = self.cap * self.layout.row_bytes();
    }
}

struct StoredRow<'a> {
    rows: &'a Rows,
    row: usize,
}

impl RowSource for StoredRow<'_> {
    #[inline]
    fn cell(&self, col: usize) -> Cell<'_> {
        self.rows.cell(col, self.row)
    }
    #[inline]
    fn elem(&self, group: usize, col: usize, at: usize) -> Cell<'_> {
        self.rows.cell(col, self.rows.starts[group][self.row] as usize + at)
    }
}
