use core::cmp::Ordering;
use std::rc::Rc;

use sift_alloc::{BudgetVec, Full};
use sift_host::sort::sort_unstable_by;

use crate::rowbuf::cmp_f8;
use crate::rows::cell::Value;
use crate::rows::column::{Column, Gather, Permute, Values};
use crate::rows::table::Rows;
use crate::wire::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};

const fn descends(flags: u8) -> bool {
    flags & SIFT_KEY_DESC as u8 != 0
}
const fn nulls_first(flags: u8) -> bool {
    flags & SIFT_KEY_NULLS_FIRST as u8 != 0
}

/// The order of two values, or nulls, of a sort column with these flags.
pub fn cmp_values(a: Option<Value<'_>>, b: Option<Value<'_>>, flags: u8) -> Ordering {
    let order = match (a, b) {
        (Some(Value::Int(a)), Some(Value::Int(b))) => a.cmp(&b),
        (Some(Value::Float(a)), Some(Value::Float(b))) => cmp_f8(a, b),
        (Some(Value::Text(a)), Some(Value::Text(b))) => a.cmp(b),
        (Some(_), Some(_)) => Ordering::Equal,
        (a, b) if nulls_first(flags) => return b.is_none().cmp(&a.is_none()),
        (a, b) => return a.is_none().cmp(&b.is_none()),
    };
    if descends(flags) { order.reverse() } else { order }
}

struct RowOrder<'a> {
    rows: &'a Rows,
    keys: Vec<(&'a Column, u8)>,
}

impl<'a> RowOrder<'a> {
    fn new(rows: &'a Rows) -> Self {
        let keys = rows.layout().sort().iter();
        Self { rows, keys: keys.map(|key| (rows.column(key.col), key.flags)).collect() }
    }

    #[inline]
    fn cmp_from(&self, start: usize, a: usize, b: usize) -> Ordering {
        for &(column, flags) in &self.keys[start..] {
            let nulls = column.nulls();
            let order = match (nulls[a], nulls[b]) {
                (false, false) if descends(flags) => column.cmp_values(&self.rows.arena, b, a),
                (false, false) => column.cmp_values(&self.rows.arena, a, b),
                (null_a, null_b) if nulls_first(flags) => null_b.cmp(&null_a),
                (null_a, null_b) => null_a.cmp(&null_b),
            };
            if order != Ordering::Equal {
                return order;
            }
        }
        self.rows.tids()[a].cmp(&self.rows.tids()[b])
    }

    #[inline]
    fn cmp(&self, a: usize, b: usize) -> Ordering {
        self.cmp_from(0, a, b)
    }

    fn holds(&self) -> bool {
        (1..self.rows.len()).all(|row| self.cmp(row - 1, row) != Ordering::Greater)
    }

    fn perm(&self) -> Result<BudgetVec<i32>, Full> {
        let len = self.rows.len();
        let leading = self.keys.first().map(|&(column, flags)| (column.values(), column.nulls(), flags));
        let Some((Values::Int(values), nulls, flags)) = leading else {
            let mut perm = BudgetVec::collect(self.rows.budget(), len, 0..len as i32)?;
            sort_unstable_by(&mut perm, &mut |&a, &b| self.cmp(a as usize, b as usize));
            return Ok(perm);
        };
        let no_nulls0 = !nulls.contains(&true);
        if no_nulls0
            && let Some(&(col1, flags1)) = self.keys.get(1)
            && let Values::Int(values1) = col1.values()
            && !col1.nulls().contains(&true)
        {
            let (d0, d1) = (descends(flags), descends(flags1));
            let mut keyed = BudgetVec::collect(
                self.rows.budget(),
                len,
                (0..len).map(|row| {
                    let k0 = if d0 { !values[row] } else { values[row] };
                    let k1 = if d1 { !values1[row] } else { values1[row] };
                    (k0, k1, row as i32)
                }),
            )?;
            if self.keys.len() == 2 {
                let tids = self.rows.tids();
                sort_unstable_by(&mut keyed, &mut |a, b| {
                    a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| tids[a.2 as usize].cmp(&tids[b.2 as usize]))
                });
            } else {
                sort_unstable_by(&mut keyed, &mut |a, b| {
                    a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| self.cmp_from(2, a.2 as usize, b.2 as usize))
                });
            }
            return BudgetVec::collect(self.rows.budget(), len, keyed.iter().map(|&(_, _, row)| row));
        }
        let image = |row: usize| match (nulls[row], descends(flags)) {
            (true, _) if nulls_first(flags) => i64::MIN,
            (true, _) => i64::MAX,
            (false, true) => !values[row],
            (false, false) => values[row],
        };
        let mut keyed = BudgetVec::collect(self.rows.budget(), len, (0..len).map(|row| (image(row), row as i32)))?;
        let start = usize::from(no_nulls0);
        sort_unstable_by(&mut keyed, &mut |a, b| {
            a.0.cmp(&b.0).then_with(|| self.cmp_from(start, a.1 as usize, b.1 as usize))
        });
        BudgetVec::collect(self.rows.budget(), len, keyed.iter().map(|&(_, row)| row))
    }
}

impl Rows {
    /// The order of the rows by the sort columns, then by address.
    pub fn sort_perm(&self) -> Result<BudgetVec<i32>, Full> {
        RowOrder::new(self).perm()
    }

    /// Sorts the rows and returns whether any moved.
    pub fn sort(&mut self) -> Result<bool, Full> {
        let order = RowOrder::new(self);
        if order.holds() {
            return Ok(false);
        }
        let perm = order.perm()?;
        self.permute(&perm)?;
        Ok(true)
    }

    /// Puts row `perm[at]` at `at`; `perm` names every row once.
    pub fn permute(&mut self, perm: &[i32]) -> Result<(), Full> {
        let layout = Rc::clone(self.shared_layout());
        for (at, group) in layout.groups().iter().enumerate() {
            let starts = &mut self.starts[at];
            let run = |&row: &i32| (starts[row as usize], starts[row as usize + 1]);
            let runs = starts.beside(perm.len(), perm.iter().map(run))?;
            for &col in &group.members {
                let column = &mut self.columns[col];
                column.each_array(&mut Gather(&runs))?;
                column.cap = column.len().max(1);
            }
            let mut end = 0;
            for (start, &(from, to)) in starts[1..].iter_mut().zip(&*runs) {
                end += to - from;
                *start = end;
            }
        }
        let cap = self.cap;
        self.each_row_array(&mut Permute { perm, cap })
    }
}
