//! The payload of a column-delta patch that replaces a group of leaves, folded into the rows it belongs to.
//!
//! ```text
//! leaves u16 | per leaf: column u16, kind u8, is element u8, count u32, cells
//! cell: flags u8 (1 null, 2 payload, 4 tag) | tag u8 | payload: length u32, bytes | or value: 8 bytes, or length u32, text
//! ```

use sift_f2_l0::rows::{Cell, Kind, Rows, Value};
use sift_host::SiftError;

const NULL: u8 = 1;
const PAYLOAD: u8 = 2;
const TAG: u8 = 4;

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], SiftError> {
        let (taken, rest) =
            self.0.split_at_checked(len).ok_or_else(|| crate::corrupt_data("a group patch ends inside a cell"))?;
        self.0 = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], SiftError> {
        let mut array = [0; N];
        array.copy_from_slice(self.take(N)?);
        Ok(array)
    }

    fn bytes(&mut self) -> Result<&'a [u8], SiftError> {
        let len = u32::from_le_bytes(self.array()?);
        self.take(len as usize)
    }

    fn cell(&mut self, kind: Kind) -> Result<Cell<'a>, SiftError> {
        let [flags] = self.array()?;
        let mut cell = Cell::NULL;
        if flags & TAG != 0 {
            [cell.tag] = self.array()?;
        }
        if flags & PAYLOAD != 0 {
            cell.payload = self.bytes()?;
        }
        let stored = flags & (NULL | PAYLOAD) == 0;
        cell.value = (flags & NULL == 0).then_some(match kind {
            Kind::Int if stored => Value::Int(i64::from_le_bytes(self.array()?)),
            Kind::Float if stored => Value::Float(f64::from_le_bytes(self.array()?)),
            Kind::Text if stored => Value::Text(self.bytes()?),
            Kind::Int => Value::Int(0),
            Kind::Float => Value::Float(0.0),
            Kind::Text => Value::Text(&[]),
        });
        Ok(cell)
    }
}

const fn kind_of(code: u8) -> Kind {
    match code {
        1 => Kind::Int,
        3 => Kind::Float,
        _ => Kind::Text,
    }
}

/// Changes the cells of `row` which the patch holds, in the columns that `wants` answers for. A row gets as many
/// elements in a group as the patch has for it; those it has no value for are null.
pub fn fold_group(rows: &mut Rows, row: usize, payload: &[u8], wants: impl Fn(usize) -> bool) -> Result<(), SiftError> {
    let mut reader = Reader(payload);
    let layout = std::rc::Rc::clone(rows.shared_layout());
    let mut counts = vec![None; layout.groups().len()];
    for _ in 0..u16::from_le_bytes(reader.array()?) {
        let col = usize::from(u16::from_le_bytes(reader.array()?));
        let [kind, is_elem] = reader.array()?;
        let count = u32::from_le_bytes(reader.array()?);
        if count as usize > reader.0.len() {
            return Err(crate::corrupt_data("a group patch counts more cells than it has bytes"));
        }
        let wanted = col < layout.ncols() && wants(col);
        let group = layout.groups().iter().position(|group| is_elem != 0 && wanted && group.members.contains(&col));
        if let Some(group) = group {
            match counts[group].replace(count) {
                None => rows.renew_elems(group, row, count as usize)?,
                Some(before) if before == count => {}
                Some(_) => return Err(crate::corrupt_data("a group patch has leaves of different lengths")),
            }
        }
        for at in 0..count as usize {
            let cell = reader.cell(kind_of(kind))?;
            let to = match group {
                Some(group) => rows.starts(group)[row] as usize + at,
                None if is_elem == 0 && at == 0 && wanted => row,
                None => continue,
            };
            if cell.value.is_some() && layout.kinds()[col] != kind_of(kind) {
                return Err(crate::corrupt_data(format!(
                    "a group patch holds a value of another kind for column {col}"
                )));
            }
            rows.set(col, to, &cell)?;
        }
    }
    Ok(())
}
