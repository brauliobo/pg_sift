//! The bytes of a row in the temporary files of a build or a sort.
//!
//! The address of the row, a bitmap, the values of the leaves of the table, the elements of the arrays. A bit says
//! that the value of a leaf has a control byte. Two more for each leaf of elements say that the row has the array,
//! and that its elements have control bytes.

use crate::core::rows::{Columns, LeafRow, NULL_VALUE, RowBuf, is_bytes};
use crate::pagg::types::put_zz;
use crate::table::col::api::SiftColDef;
use crate::table::col::dict::SiftColValueC;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::ffi::CItemPointerData;
use sift_abi::varint::{get_varint_upto, put_varint, unzigzag};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;

const PK_NULL: u8 = 1;
const PK_OVERFLOW: u8 = 2;
const PK_LO: u8 = 4;
const PK_TAG: u8 = 3;

const fn is_plain(v: &SiftColValueC) -> bool {
    !v.isnull && !v.overflow && v.lo == 0 && v.tag == 0
}

fn control(v: &SiftColValueC) -> u8 {
    let bit = |set: bool, bit: u8| if set { bit } else { 0 };
    bit(v.isnull, PK_NULL) | bit(v.overflow, PK_OVERFLOW) | bit(v.lo != 0, PK_LO) | (v.tag << PK_TAG)
}

const fn has_bit(bits: &[u8], bit: usize) -> bool {
    bits[bit / 8] >> (bit % 8) & 1 != 0
}

/// # Safety
/// `value` is one of a row whose leaf is `leaf`.
unsafe fn put_value(out: &mut Vec<u8>, leaf: &SiftColDef, value: &SiftColValueC, with_control: bool) {
    if with_control {
        out.push(control(value));
    }
    if value.isnull {
    } else if is_bytes(leaf) {
        put_varint(out, u64::from(value.len));
        // SAFETY: the value of such a leaf points to this many bytes.
        out.extend_from_slice(unsafe { opt_slice(value.as_str_ptr(), value.len as usize) });
    } else if leaf.store == SIFT_COLS_INT {
        put_zz(out, value.v as i64);
    } else {
        out.extend_from_slice(&(value.v as u64).to_le_bytes());
    }
    if value.lo != 0 {
        put_zz(out, value.lo);
    }
}

/// The bytes of a row that are not read yet.
struct Packed<'b>(&'b [u8]);

impl<'b> Packed<'b> {
    fn take(&mut self, len: usize) -> Option<&'b [u8]> {
        let (taken, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(taken)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|byte| byte[0])
    }

    fn number(&mut self) -> Option<u64> {
        let (number, len) = get_varint_upto(self.0, u64::BITS)?;
        self.0 = &self.0[len..];
        Some(number)
    }

    fn address(&mut self) -> Option<CItemPointerData> {
        let part = |bytes: &[u8]| u16::from_ne_bytes([bytes[0], bytes[1]]);
        let bytes = self.take(6)?;
        Some(CItemPointerData { bi_hi: part(bytes), bi_lo: part(&bytes[2..]), ip_posid: part(&bytes[4..]) })
    }

    fn value(&mut self, leaf: &SiftColDef, with_control: bool) -> Option<SiftColValueC> {
        let control = if with_control { self.byte()? } else { 0 };
        let mut value = SiftColValueC {
            isnull: control & PK_NULL != 0,
            overflow: control & PK_OVERFLOW != 0,
            tag: control >> PK_TAG,
            ..NULL_VALUE
        };
        if value.isnull {
        } else if is_bytes(leaf) {
            value.len = u32::try_from(self.number()?).ok()?;
            value.v = self.take(value.len as usize)?.as_ptr().expose_provenance();
        } else if leaf.store == SIFT_COLS_INT {
            value.v = unzigzag(self.number()?) as usize;
        } else {
            value.v = u64::from_le_bytes(self.take(8)?.try_into().ok()?) as usize;
        }
        if control & PK_LO != 0 {
            value.lo = unzigzag(self.number()?);
        }
        Some(value)
    }
}

/// Turns the rows of an index into bytes and back.
#[derive(Copy, Clone, Debug)]
pub(crate) struct RowCodec<'c> {
    pub columns: Columns<'c>,
    tops: usize,
    children: usize,
}

impl<'c> RowCodec<'c> {
    pub(crate) fn new(columns: Columns<'c>) -> Self {
        let leaves = columns.leaves();
        let tops = leaves.iter().filter(|leaf| leaf.parent < 0).count();
        Self { columns, tops, children: leaves.len() - tops }
    }

    const fn bitmap_len(&self) -> usize {
        (self.tops + 2 * self.children).div_ceil(8)
    }

    /// Appends the bytes of `row` to `out`.
    pub(crate) fn pack(&self, row: &LeafRow<'_>, out: &mut Vec<u8>) -> Result<(), SiftError> {
        self.columns.check(row)?;
        let (leaves, tid) = (self.columns.leaves(), row.tid());
        for part in [tid.bi_hi, tid.bi_lo, tid.ip_posid] {
            out.extend_from_slice(&part.to_ne_bytes());
        }
        let bitmap = out.len();
        out.resize(bitmap + self.bitmap_len(), 0);
        let set = |out: &mut Vec<u8>, bit: usize| out[bitmap + bit / 8] |= 1 << (bit % 8);
        let tops = leaves.iter().zip(row.values()).filter(|(leaf, _)| leaf.parent < 0);
        for (bit, (leaf, value)) in tops.enumerate() {
            let irregular = !is_plain(value);
            if irregular {
                set(out, bit);
            }
            // SAFETY: the value is that of this leaf.
            unsafe { put_value(out, leaf, value, irregular) };
        }
        for (child, (at, leaf)) in leaves.iter().enumerate().filter(|(_, leaf)| leaf.parent >= 0).enumerate() {
            let Some(elements) = row.elements(at) else { continue };
            let irregular = !elements.iter().all(is_plain);
            set(out, self.tops + child);
            if irregular {
                set(out, self.tops + self.children + child);
            }
            for element in elements {
                // SAFETY: the element is of this leaf.
                unsafe { put_value(out, leaf, element, irregular) };
            }
        }
        Ok(())
    }

    /// The row at the start of `bytes`, and how many bytes it takes.
    pub(crate) fn unpack<'r>(&self, bytes: &'r [u8], buf: &'r mut RowBuf) -> Result<(LeafRow<'r>, usize), SiftError>
    where
        'c: 'r,
    {
        let mut packed = Packed(bytes);
        let tid = self
            .read(&mut packed, buf)
            .ok_or_else(|| SiftError::invariant("a row of a temporary file has an unknown form"))?;
        let used = bytes.len() - packed.0.len();
        // SAFETY: each value was read for its leaf, and its bytes are in `bytes`.
        Ok((unsafe { buf.row(tid, self.columns) }, used))
    }

    fn read(&self, packed: &mut Packed<'_>, buf: &mut RowBuf) -> Option<CItemPointerData> {
        let leaves = self.columns.leaves();
        buf.clear(leaves.len());
        let tid = packed.address()?;
        let bitmap = packed.take(self.bitmap_len())?;
        for (bit, (at, leaf)) in leaves.iter().enumerate().filter(|(_, leaf)| leaf.parent < 0).enumerate() {
            buf.set(at, packed.value(leaf, has_bit(bitmap, bit))?);
        }
        for (child, (at, leaf)) in leaves.iter().enumerate().filter(|(_, leaf)| leaf.parent >= 0).enumerate() {
            if !has_bit(bitmap, self.tops + child) {
                continue;
            }
            let (array, irregular) =
                (buf.value(leaf.parent as usize), has_bit(bitmap, self.tops + self.children + child));
            let count = if array.isnull { 0 } else { array.v };
            buf.start_elements(at);
            for _ in 0..count {
                buf.push_element(packed.value(leaf, irregular)?);
            }
        }
        Some(tid)
    }
}
