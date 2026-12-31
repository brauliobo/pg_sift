use core::ops::Range;

use sift_abi::bytes::{put_u16_at, put_u32_at, u64_at};
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_abi::varint::{VARINT_MAX_BYTES, write_varint};
use sift_alloc::{BudgetVec, Full};
use sift_f2_wire::abi_consts::shared::SIFT_L0_COMPACT_HDR;
use sift_f2_wire::abi_consts::storage::{SIFT_L0_BATCH_HDR_SIZE, SIFT_L0_BATCH_ROW_COMPACT};
use sift_host::SiftError;

use crate::batch_wire::{
    BatchHeader, CELL_BYTES_MAX, CELL_NULL, CELL_TAGGED, CELL_VALUE_TAGGED, get_varint, take_slice,
};
use crate::rows::cell::{Cell, CellRow, ColumnSource, Value};
use crate::rows::layout::{Kind, Layout};
use crate::rows::table::{RowHead, Rows};
use crate::wire::{INVALID_XID, SIFT_BOUND_BYTES, unzigzag, zigzag};

/// Runs of fewer rows than this are written row by row, longer ones as a granule.
const COMPACT_ROWS: usize = 16;

/// A granule of rows from the start of a span on, after room for the header of a batch, and the end of those which
/// fit; `None` when the first does not.
pub type GranuleBatch = Option<(usize, BudgetVec<u8>)>;

/// Reads the batches which hold a granule instead of compact rows.
pub trait GranuleReader {
    /// The heads of the rows which `pick` takes from `batch`, and their values.
    fn rows<'a>(
        &'a mut self,
        batch: &'a [u8],
        pick: &'a Pick<'_>,
    ) -> Result<(Vec<RowHead>, impl ColumnSource), SiftError>;
    fn tids(&mut self, batch: &[u8]) -> Result<Vec<u64>, SiftError>;
}

/// What a reader takes from a batch: every row or the one at `tid`, and all columns or those of
/// `cols`. Rows with only some columns get no key.
#[derive(Copy, Clone, Debug, Default)]
pub struct Pick<'a> {
    pub tid: Option<u64>,
    pub cols: Option<&'a [bool]>,
}

impl Pick<'_> {
    #[inline]
    fn takes(&self, col: usize) -> bool {
        self.cols.is_none_or(|cols| cols[col])
    }
}

/// Encodes the rows as slab batches, one or more for each run with the same inserter and command.
/// Returns `None` when a batch would grow past what one allocation holds. `granule` encodes a long run of rows.
pub fn encode_batches(
    rows: &Rows,
    mut granule: impl FnMut(Range<usize>) -> Result<GranuleBatch, SiftError>,
) -> Result<Option<Vec<BudgetVec<u8>>>, SiftError> {
    let version = |row: usize| (rows.xmins()[row], rows.cmins()[row]);
    let mut batches = Vec::new();
    let mut rest = 0..rows.len();
    while !rest.is_empty() {
        let from = rest.start;
        let same = |&row: &usize| version(row) == version(from);
        let to = from + rest.clone().take_while(same).count();
        let batch = if to - from < COMPACT_ROWS {
            let bound = compact_bound(rows, from..to);
            if bound < PG_MAX_ALLOC_SIZE { Some((to, encode_compact(rows, from..to, bound)?)) } else { None }
        } else {
            granule(from..to)?.map(|(end, mut batch)| {
                put_granule_header(&mut batch, rows, from..end);
                (end, batch)
            })
        };
        let Some((end, bytes)) = batch else {
            return Ok(None);
        };
        batches.push(bytes);
        rest.start = end;
    }
    Ok(Some(batches))
}

fn put_granule_header(batch: &mut [u8], rows: &Rows, span: Range<usize>) {
    let (keys, first) = (&rows.keys()[span.clone()], span.start);
    let bytes = batch.len() as u32;
    put_u32_at(batch, 0, span.len() as u32);
    put_u32_at(batch, 4, bytes);
    put_u32_at(batch, 8, rows.xmins()[first]);
    put_u32_at(batch, 12, rows.cmins()[first]);
    let (lo, hi) = keys.iter().fold((&keys[0], &keys[0]), |(lo, hi), key| (lo.min(key), hi.max(key)));
    batch[16..16 + SIFT_BOUND_BYTES].copy_from_slice(lo);
    batch[16 + SIFT_BOUND_BYTES..SIFT_L0_BATCH_HDR_SIZE].copy_from_slice(hi);
}

fn mask_bytes(layout: &Layout) -> usize {
    (2 * layout.top().len()).div_ceil(8)
}

fn compact_bound(rows: &Rows, span: Range<usize>) -> usize {
    let layout = rows.layout();
    let cell_bytes = |col: usize, at: usize| {
        let cell = rows.cell(col, at);
        let text = if let Some(Value::Text(text)) = cell.value { text.len() } else { 0 };
        CELL_BYTES_MAX as usize + text + cell.payload.len()
    };
    let top: usize = layout.top().iter().map(|&col| span.clone().map(|row| cell_bytes(col, row)).sum::<usize>()).sum();
    let elems: usize = layout
        .groups()
        .iter()
        .enumerate()
        .map(|(at, group)| {
            let starts = rows.starts(at);
            let of_rows = starts[span.start] as usize..starts[span.end] as usize;
            let member = |&col: &usize| of_rows.clone().map(|j| cell_bytes(col, j)).sum::<usize>();
            group.members.iter().map(member).sum::<usize>()
        })
        .sum();
    SIFT_L0_COMPACT_HDR + 7 + span.len() * (10 + mask_bytes(layout)) + top + elems
}

/// Writes a batch of at most `bound` bytes.
fn encode_compact(rows: &Rows, span: Range<usize>, bound: usize) -> Result<BudgetVec<u8>, SiftError> {
    let layout = rows.layout();
    let mut buf = BudgetVec::collect(rows.budget(), bound, [])?;
    buf.resize(SIFT_L0_COMPACT_HDR, 0)?;
    let mut mask = vec![0u8; mask_bytes(layout)];
    let mut before = None;
    for row in span.clone() {
        let tid = rows.tids()[row];
        match before.replace(tid) {
            None => buf.extend_from_slice(&tid.to_le_bytes())?,
            Some(before) => put_varint(&mut buf, zigzag(tid.wrapping_sub(before) as i64))?,
        }
        mask.fill(0);
        for (at, &col) in layout.top().iter().enumerate() {
            mask[at / 4] |= rows.cell(col, row).state() << (2 * (at % 4));
        }
        buf.extend_from_slice(&mask)?;
        for &col in layout.top() {
            put_cell(&mut buf, &rows.cell(col, row))?;
        }
        for (at, group) in layout.groups().iter().enumerate() {
            let starts = rows.starts(at);
            for &col in &group.members {
                for j in starts[row] as usize..starts[row + 1] as usize {
                    let cell = rows.cell(col, j);
                    buf.push(cell.state())?;
                    put_cell(&mut buf, &cell)?;
                }
            }
        }
    }
    buf.resize(buf.len().next_multiple_of(8), 0)?;
    let bytes = buf.len() as u32;
    put_u16_at(&mut buf, 0, span.len() as u16);
    put_u16_at(&mut buf, 2, SIFT_L0_BATCH_ROW_COMPACT);
    put_u32_at(&mut buf, 4, bytes);
    put_u32_at(&mut buf, 8, rows.xmins()[span.start]);
    put_u32_at(&mut buf, 12, rows.cmins()[span.start]);
    Ok(buf)
}

#[inline]
fn put_varint(buf: &mut BudgetVec<u8>, value: u64) -> Result<(), Full> {
    let mut bytes = [0; VARINT_MAX_BYTES];
    let len = write_varint(&mut bytes, value);
    buf.extend_from_slice(&bytes[..len])
}

/// Appends a cell after its state: tag, payload length plus one or 0 for none, then the value.
#[inline]
fn put_cell(buf: &mut BudgetVec<u8>, cell: &Cell<'_>) -> Result<(), Full> {
    if cell.tag != 0 {
        buf.push(cell.tag)?;
        if cell.payload.is_empty() {
            buf.push(0)?;
        } else {
            put_varint(buf, cell.payload.len() as u64 + 1)?;
            buf.extend_from_slice(cell.payload)?;
        }
    }
    match cell.value {
        None => {}
        Some(Value::Int(value)) => put_varint(buf, zigzag(value))?,
        Some(Value::Float(value)) => buf.extend_from_slice(&value.to_le_bytes())?,
        Some(Value::Text(text)) => {
            put_varint(buf, text.len() as u64)?;
            buf.extend_from_slice(text)?;
        }
    }
    Ok(())
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    tid: Option<u64>,
}

impl<'a> Reader<'a> {
    fn new(batch: &'a [u8], header: &BatchHeader) -> Self {
        Self { data: &batch[SIFT_L0_COMPACT_HDR..header.bytes as usize], pos: 0, tid: None }
    }
    #[inline]
    const fn left(&self) -> usize {
        self.data.len() - self.pos
    }
    #[inline]
    fn varint(&mut self) -> Result<u64, SiftError> {
        get_varint(self.data, &mut self.pos)
    }
    #[inline]
    fn take(&mut self, len: usize) -> Result<&'a [u8], SiftError> {
        take_slice(self.data, &mut self.pos, len)
    }

    fn next_tid(&mut self) -> Result<u64, SiftError> {
        let tid = match self.tid {
            Some(before) => before.wrapping_add(unzigzag(self.varint()?) as u64),
            None if self.left() < 8 => {
                return Err(SiftError::corrupt_index("sift: a compact slab batch ends inside an address"));
            }
            None => u64_at(self.take(8)?, 0),
        };
        self.tid = Some(tid);
        Ok(tid)
    }

    fn mask(&mut self, len: usize) -> Result<&'a [u8], SiftError> {
        if self.left() < len {
            return Err(SiftError::corrupt_index("sift: a compact slab batch ends inside its null bits"));
        }
        self.take(len)
    }

    #[inline]
    fn cell(&mut self, kind: Kind, state: u8) -> Result<Cell<'a>, SiftError> {
        if state > CELL_VALUE_TAGGED {
            return Err(SiftError::corrupt_index(format!("sift: a compact slab batch holds a cell of state {state}")));
        }
        let mut cell = Cell::NULL;
        if state == CELL_TAGGED || state == CELL_VALUE_TAGGED {
            cell.tag = self.take(1)?[0];
            let len = self.varint()?;
            if len > 0 {
                cell.payload = self.take((len - 1) as usize)?;
            }
        }
        if state != CELL_NULL && state != CELL_TAGGED {
            cell.value = Some(match kind {
                Kind::Int => Value::Int(unzigzag(self.varint()?)),
                Kind::Float => Value::Float(f64::from_bits(u64_at(self.take(8)?, 0))),
                Kind::Text => {
                    let len = self.varint()? as usize;
                    Value::Text(self.take(len)?)
                }
            });
        }
        Ok(cell)
    }

    /// Reads the elements of one member, which begin with their state each.
    fn elems(
        &mut self,
        kind: Kind,
        count: usize,
        mut take: impl FnMut(Cell<'a>) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        if count > self.left() {
            return Err(SiftError::corrupt_index(format!(
                "sift: a compact slab batch holds {count} elements in {} bytes",
                self.left()
            )));
        }
        for _ in 0..count {
            let state = self.take(1)?[0];
            take(self.cell(kind, state)?)?;
        }
        Ok(())
    }

    /// Reads the top cells of a row into `cells`.
    fn top_cells(&mut self, layout: &Layout, cells: &mut [Cell<'a>]) -> Result<(), SiftError> {
        let mask = self.mask(mask_bytes(layout))?;
        for (at, &col) in layout.top().iter().enumerate() {
            let state = (mask[at / 4] >> (2 * (at % 4))) & 3;
            cells[col] = self.cell(layout.kinds()[col], state)?;
        }
        Ok(())
    }
}

impl Rows {
    /// Appends the rows which `pick` takes from `batch`, which has the layout of these rows.
    pub fn append_batch(
        &mut self,
        batch: &[u8],
        pick: &Pick<'_>,
        granules: &mut impl GranuleReader,
    ) -> Result<(), SiftError> {
        let header = BatchHeader::read(batch)?;
        if !header.compact {
            let (heads, mut values) = granules.rows(batch, pick)?;
            return self.append(&heads, &mut values);
        }
        let layout = std::rc::Rc::clone(self.shared_layout());
        let mut reader = Reader::new(batch, &header);
        let mut cells = vec![Cell::NULL; layout.ncols()];
        let elems = layout.kinds().iter().map(|_| BudgetVec::new(self.budget()));
        let mut elems: Vec<BudgetVec<Cell<'_>>> = elems.collect::<Result<_, _>>()?;
        for _ in 0..header.nrows {
            let tid = reader.next_tid()?;
            let wanted = pick.tid.is_none_or(|want| want == tid);
            if !wanted && header.nrows == 1 {
                return Ok(());
            }
            reader.top_cells(&layout, &mut cells)?;
            for group in layout.groups() {
                let count = cells[group.col].elem_count();
                let taken = pick.takes(group.col);
                for &col in &group.members {
                    let to = &mut elems[col];
                    to.clear();
                    reader.elems(layout.kinds()[col], count, |cell| {
                        if taken {
                            to.push(cell)?;
                        }
                        Ok(())
                    })?;
                }
            }
            if !wanted {
                continue;
            }
            for &col in layout.top() {
                if !pick.takes(col) {
                    cells[col] = Cell::NULL;
                }
            }
            let key = match pick.cols {
                None => layout.key_of(|col| cells[col].int(), Some(tid))?,
                Some(_) => [0; SIFT_BOUND_BYTES],
            };
            let head = RowHead { tid, xmin: header.xmin, cmin: header.cmin, subxid: INVALID_XID };
            self.push(head, key, &CellRow { cells: &cells, elems: &elems })?;
            if pick.tid.is_some() {
                break;
            }
        }
        Ok(())
    }
}

/// The heap addresses of the rows in `batch`.
pub fn batch_tids(batch: &[u8], layout: &Layout, granules: &mut impl GranuleReader) -> Result<Vec<u64>, SiftError> {
    let header = BatchHeader::read(batch)?;
    let nrows = usize::from(header.nrows);
    if nrows > SIFT_GRANULE_ROWS {
        return Err(SiftError::corrupt_index(format!("sift: invalid slab batch of {nrows} rows")));
    }
    if !header.compact {
        return granules.tids(batch);
    }
    let mut reader = Reader::new(batch, &header);
    let mut cells = vec![Cell::NULL; layout.ncols()];
    let mut tids = Vec::with_capacity(nrows);
    for row in 0..nrows {
        tids.push(reader.next_tid()?);
        if row + 1 == nrows {
            break;
        }
        reader.top_cells(layout, &mut cells)?;
        for group in layout.groups() {
            let count = cells[group.col].elem_count();
            for &col in &group.members {
                reader.elems(layout.kinds()[col], count, |_| Ok(()))?;
            }
        }
    }
    Ok(tids)
}
