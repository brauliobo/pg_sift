use super::RowArray;

use crate::abi::sift_types::{CSiftCell, CSiftPartSpec};
use crate::f2::storage::abi::base::{sift_f2d_alloc_huge, sift_f2d_repalloc_huge};
use crate::f2::storage::common::{invalid_err, limit_err};
use crate::f2::storage::l0::rowbuf::{
    CRowBuf, SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_CELL_F8, SIFT_CELL_INT, sift_r3_rb_ctx_create_exact,
    sift_r3_rb_elem_cap, sift_r3_rb_row_cap, spec_int_keys,
};
use crate::f2::storage::root::entry::{CStrArena, sift_str_arena_copy};
use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use sift_f2_l0::rows::{Cell, RowHead};
use sift_host::SiftError;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::pg::McxtOps;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::range::{
    SiftBound, sift_bound_clear, sift_bound_pack, sift_bound_push_key_i64, sift_bound_push_key_null,
    sift_bound_push_tid, sift_bound_unpack,
};
use sift_pg_table::rows::host_cell;

type Key = [u8; SIFT_BOUND_BYTES];

#[inline]
fn value_slot_bytes(kind: c_int) -> u32 {
    if kind == SIFT_CELL_INT as i32 || kind == SIFT_CELL_F8 as i32 { 10 } else { 14 }
}

/// Makes `array` hold `room` values, of which those from `kept` on are zeroed when `zero`; a new array always is.
///
/// # Safety
/// `array` must be null or hold `kept` values in memory of `cx`.
impl<T> RowArray<'_, T> {
    unsafe fn grow(self, kept: usize, zero: bool) -> Result<(), SiftError> {
        let Self { slot: array, cx, room } = self;
        let (bytes, kept) = (room * size_of::<T>(), if array.is_null() { 0 } else { kept });
        // SAFETY: the caller promises it.
        unsafe {
            *array = if array.is_null() {
                sift_f2d_alloc_huge(cx, bytes, false)?.into_raw().cast::<core::ffi::c_void>()
            } else {
                sift_f2d_repalloc_huge(
                    sift_pg_base::pg::PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(
                        (*array).cast(),
                        kept * size_of::<T>(),
                    ))
                    .ok_or_else(crate::storage::common::oom_err)?,
                    bytes,
                )?
                .into_raw()
                .cast::<core::ffi::c_void>()
            }
            .cast();
            if (zero || kept == 0) && room > kept {
                sift_pg_base::zero::fill_bytes(array.add(kept), 0, room - kept);
            }
        }
        Ok(())
    }
}
#[inline]
pub(super) fn cap_exceeded() -> SiftError {
    SiftError::invariant("row buffer capacity exceeded")
}
#[inline]
unsafe fn put<T>(array: Option<NonNull<T>>, room: usize, at: usize, value: T) -> Result<(), SiftError> {
    let slot = array.filter(|_| at < room).ok_or_else(cap_exceeded)?;
    unsafe { slot.add(at).write(value) };
    Ok(())
}
fn over_capacity(what: &str, max: u64) -> SiftError {
    limit_err(
        format!("sift: a row buffer holds at most {max} {what}"),
        "Lower maintenance_work_mem or work_mem, so that the rows are written in smaller parts.",
    )
}

/// The room to grow to from `room` so that `need` fits: a quarter more, at least 64 and at most `most`.
fn next_room(room: u64, need: u64, most: u64) -> usize {
    64.max(room + room / 4).max(need).min(most) as usize
}

impl CRowBuf {
    /// Makes an empty buffer in a context of its own, which is named `name` and below the current one.
    ///
    /// # Safety
    /// The arrays of `spec` must have an entry for each of its columns.
    pub(crate) fn create(spec: &CSiftPartSpec, name: &CStr) -> Result<NonNull<Self>, SiftError> {
        // SAFETY: the context is new, and the caller promises the rest.
        unsafe {
            let owner = sift_r3_rb_ctx_create_exact(name)?;
            let context = owner.mcxt();
            let cx = context.as_ptr();
            let made: Result<NonNull<Self>, SiftError> = (|| {
                let mut made = NonNull::new_unchecked(
                    sift_f2d_alloc_huge(cx.as_ref(), size_of::<Self>(), true)?.into_raw().cast::<Self>(),
                );
                let rb = made.as_mut();
                rb.0.cx = cx;
                rb.0.strs.as_mut_ptr().cast::<CStrArena>().write(CStrArena::new(cx.as_ref()));
                rb.0.row_slot_bytes = (size_of::<u64>() + 3 * size_of::<u32>() + SIFT_BOUND_BYTES) as u32;
                let nc = spec.ncols.max(0) as usize;
                if nc == 0 {
                    return Ok(made);
                }
                rb.0.kinds = context.alloc_zeroed_slice(nc)?.as_mut_ptr();
                rb.0.i = context.alloc_zeroed_slice(nc)?.as_mut_ptr();
                rb.0.f = context.alloc_zeroed_slice(nc)?.as_mut_ptr();
                rb.0.s = context.alloc_zeroed_slice(nc)?.as_mut_ptr();
                rb.0.slen = context.alloc_zeroed_slice(nc)?.as_mut_ptr();
                rb.0.isnull = context.alloc_zeroed_slice(nc)?.as_mut_ptr();
                rb.0.tag = context.alloc_zeroed_slice(nc)?.as_mut_ptr();
                rb.0.xpay = context.alloc_zeroed_slice(nc)?.as_mut_ptr();
                rb.0.xplen = context.alloc_zeroed_slice(nc)?.as_mut_ptr();
                copy_opt(spec.kinds, rb.0.kinds, nc);
                rb.0.ncols = spec.ncols;
                if !spec.parent.is_null() {
                    rb.0.parent = context.alloc_zeroed_slice(nc)?.as_mut_ptr();
                    rb.0.estart = context.alloc_zeroed_slice(nc)?.as_mut_ptr();
                    rb.0.nelem = context.alloc_zeroed_slice(nc)?.as_mut_ptr();
                    rb.0.ecap = context.alloc_zeroed_slice(nc)?.as_mut_ptr();
                    copy_opt(spec.parent, rb.0.parent, nc);
                    for c in 0..nc {
                        if let Some(group) = rb.group_of(c).filter(|&group| !rb.is_group(group)) {
                            opt_slice_mut(rb.0.estart, nc)[group] = context.alloc(0u32)?;
                        }
                    }
                    rb.list_groups()?;
                }
                for c in 0..nc {
                    if rb.group_of(c).is_none() {
                        rb.0.row_slot_bytes += value_slot_bytes(rb.kinds()[c]) + if rb.is_group(c) { 4 } else { 0 };
                    }
                }
                Ok(made)
            })();
            let made = made?;
            let _ = owner.into_raw();
            Ok(made)
        }
    }

    /// Lists the groups in the order of their columns, and the members of each.
    fn list_groups(&mut self) -> Result<(), SiftError> {
        let groups: Vec<i16> = (0..self.columns()).filter(|&c| self.is_group(c)).map(|c| c as i16).collect();
        let (mut members, mut from) = (Vec::with_capacity(self.columns()), vec![0i16]);
        for &group in &groups {
            members.extend((0..self.columns()).filter(|&c| self.group_of(c) == Some(group as usize)).map(|c| c as i16));
            from.push(members.len() as i16);
        }
        let list = |list: &[i16]| {
            // SAFETY: the memory is new and has room for the list.
            unsafe {
                let to = sift_f2d_alloc_huge(self.0.cx.as_ref(), size_of_val(list), false)?.into_raw().cast::<i16>();
                copy_opt(list.as_ptr(), to, list.len());
                Ok::<_, SiftError>(to)
            }
        };
        let (listed, child_off, children) = (list(&groups)?, list(&from)?, list(&members)?);
        (self.0.groups, self.0.child_off, self.0.children) = (listed, child_off, children);
        self.0.ngroups = groups.len() as i16;
        Ok(())
    }

    /// Makes the arrays of column `c`, which hold `kept` values, hold `room`.
    fn grow_column(&mut self, c: usize, kept: usize, room: usize) -> Result<(), SiftError> {
        let (cx, nc, arrays) = (self.0.cx, self.columns(), &self.0);
        let (int, float) = (self.is_int(c), self.is_float(c));
        // SAFETY: the tables have an entry per column, and their arrays hold `kept` values in the context of the buffer.
        unsafe {
            RowArray { slot: &mut opt_slice_mut(arrays.isnull, nc)[c], cx: cx.as_ref(), room }.grow(kept, false)?;
            RowArray { slot: &mut opt_slice_mut(arrays.tag, nc)[c], cx: cx.as_ref(), room }.grow(kept, false)?;
            if int {
                RowArray { slot: &mut opt_slice_mut(arrays.i, nc)[c], cx: cx.as_ref(), room }.grow(kept, false)?;
            } else if float {
                RowArray { slot: &mut opt_slice_mut(arrays.f, nc)[c], cx: cx.as_ref(), room }.grow(kept, false)?;
            } else {
                RowArray { slot: &mut opt_slice_mut(arrays.s, nc)[c], cx: cx.as_ref(), room }.grow(kept, false)?;
                RowArray { slot: &mut opt_slice_mut(arrays.slen, nc)[c], cx: cx.as_ref(), room }.grow(kept, false)?;
            }
            let payloads = &mut opt_slice_mut(arrays.xpay, nc)[c];
            if !payloads.is_null() {
                RowArray { slot: payloads, cx: cx.as_ref(), room }.grow(kept, true)?;
                RowArray { slot: &mut opt_slice_mut(arrays.xplen, nc)[c], cx: cx.as_ref(), room }.grow(kept, true)?;
            }
        }
        Ok(())
    }

    /// Makes room for `extra` more rows.
    #[inline]
    pub(super) fn reserve(&mut self, extra: usize) -> Result<(), SiftError> {
        let (kept, need) = (self.0.max.max(0) as usize, self.rows() as u64 + extra as u64);
        if need <= kept as u64 {
            return Ok(());
        }
        let most = sift_r3_rb_row_cap() as u64;
        if need > most {
            return Err(over_capacity("rows", most));
        }
        let (cx, room) = (self.0.cx, next_room(kept as u64, need, most));
        // SAFETY: the arrays of the rows hold `kept` of them in the context of the buffer.
        unsafe {
            RowArray { slot: &mut self.0.tid, cx: cx.as_ref(), room }.grow(kept, false)?;
            RowArray { slot: &mut self.0.xmin, cx: cx.as_ref(), room }.grow(kept, false)?;
            RowArray { slot: &mut self.0.cmin, cx: cx.as_ref(), room }.grow(kept, false)?;
            RowArray { slot: &mut self.0.subxid, cx: cx.as_ref(), room }.grow(kept, false)?;
            RowArray { slot: &mut self.0.keys, cx: cx.as_ref(), room }.grow(kept, false)?;
        }
        for c in 0..self.columns() {
            if self.group_of(c).is_some() {
                continue;
            }
            self.grow_column(c, kept, room)?;
            if self.is_group(c) {
                // SAFETY: the starts of a group are one more than the rows, in the context of the buffer.
                unsafe {
                    RowArray {
                        slot: &mut opt_slice_mut(self.0.estart, self.columns())[c],
                        cx: cx.as_ref(),
                        room: room + 1,
                    }
                    .grow(kept + 1, false)?
                };
            }
        }
        self.0.mem_bytes += (room - kept) as u64 * u64::from(self.0.row_slot_bytes);
        self.0.max = room as c_int;
        Ok(())
    }

    /// Makes room for `need` elements in column `c` of a group.
    #[inline]
    pub(crate) fn reserve_elems(&mut self, c: usize, need: u64) -> Result<(), SiftError> {
        // SAFETY: a buffer with groups has a room per column.
        let kept = unsafe { *self.0.ecap.add(c) } as usize;
        if need <= kept as u64 {
            return Ok(());
        }
        let most = sift_r3_rb_elem_cap();
        if need > most {
            return Err(over_capacity("elements of a group", most));
        }
        let room = next_room(kept as u64, need, most);
        self.grow_column(c, kept, room)?;
        self.0.mem_bytes += (room - kept) as u64 * u64::from(value_slot_bytes(self.kinds()[c]));
        // SAFETY: as above.
        unsafe { *self.0.ecap.add(c) = room as u32 };
        Ok(())
    }

    /// Sets value `at` of column `c`, copying its text and payload.
    ///
    /// # Safety
    /// The text and the payload of `cell` must be readable.
    #[inline]
    pub(super) fn set_host_cell(&mut self, c: usize, at: usize, cell: &CSiftCell) -> Result<(), SiftError> {
        let room = self.room_of(c);
        if at >= room {
            return Err(cap_exceeded());
        }
        // SAFETY: the arrays of a column have room for as many values, and the caller promises the rest.
        unsafe {
            let isnull_p = self.entry_at(NonNull::new(self.0.isnull), c).unwrap_or(ptr::null_mut());
            let tag_p = self.entry_at(NonNull::new(self.0.tag), c).unwrap_or(ptr::null_mut());
            if isnull_p.is_null() || tag_p.is_null() {
                return Err(cap_exceeded());
            }
            isnull_p.add(at).write(cell.isnull);
            tag_p.add(at).write(cell.tag);
            let kind = self.kind(c);
            if kind == SIFT_CELL_INT as c_int {
                let p = self.entry_at(NonNull::new(self.0.i), c).unwrap_or(ptr::null_mut());
                if p.is_null() {
                    return Err(cap_exceeded());
                }
                p.add(at).write(if cell.isnull { 0 } else { cell.i });
            } else if kind == SIFT_CELL_F8 as c_int {
                let p = self.entry_at(NonNull::new(self.0.f), c).unwrap_or(ptr::null_mut());
                if p.is_null() {
                    return Err(cap_exceeded());
                }
                p.add(at).write(if cell.isnull { 0.0 } else { cell.f });
            } else {
                let sp = self.entry_at(NonNull::new(self.0.s), c).unwrap_or(ptr::null_mut());
                let lp = self.entry_at(NonNull::new(self.0.slen), c).unwrap_or(ptr::null_mut());
                if sp.is_null() || lp.is_null() {
                    return Err(cap_exceeded());
                }
                let (mut text, mut len) = (ptr::null(), 0);
                if !cell.isnull {
                    text = sift_str_arena_copy(
                        &mut *self.0.strs.as_mut_ptr().cast(),
                        sift_pg_base::guard::opt_slice(cell.s.cast(), cell.slen as usize),
                    )
                    .as_ptr()
                    .cast();
                    len = cell.slen;
                    self.0.mem_bytes += u64::from(len) + 1;
                }
                sp.add(at).write(text);
                lp.add(at).write(len);
            }
            let has_xpay = self.entry_at(NonNull::new(self.0.xpay), c).is_some_and(|p| !p.is_null());
            if cell.xplen > 0 || has_xpay {
                let cx = self.0.cx;
                let payloads = &mut *self.0.xpay.add(c);
                let lens = &mut *self.0.xplen.add(c);
                let mut copy = ptr::null_mut::<u8>();
                if cell.xplen > 0 {
                    copy = sift_f2d_alloc_huge(cx.as_ref(), cell.xplen as usize, false)?.into_raw().cast();
                    copy_opt(cell.xp.cast(), copy, cell.xplen as usize);
                    if payloads.is_null() {
                        RowArray { slot: lens, cx: cx.as_ref(), room }.grow(0, true)?;
                        RowArray { slot: payloads, cx: cx.as_ref(), room }.grow(0, true)?;
                    }
                }
                if !payloads.is_null() {
                    put(NonNull::new(*payloads), room, at, copy.cast::<c_char>().cast_const())?;
                    put(NonNull::new(*lens), room, at, cell.xplen)?;
                }
                self.0.mem_bytes += u64::from(cell.xplen);
            }
        }
        Ok(())
    }

    /// Sets value `at` of column `c`.
    pub fn set(&mut self, c: usize, at: usize, cell: Cell<'_>) -> Result<(), SiftError> {
        // SAFETY: the text and the payload are borrowed.
        self.set_host_cell(c, at, &host_cell(cell))
    }

    /// Gives row `r` another address, also in its key.
    pub fn set_tid(&mut self, r: usize, tid: u64) {
        let n = self.rows();
        // SAFETY: each row has an address and a key.
        unsafe {
            opt_slice_mut(self.0.tid, n)[r] = tid;
            let key = opt_slice_mut(self.0.keys, n)[r].as_mut_ptr();
            let mut bound: SiftBound = FromZeros::new_zeroed();
            if sift_bound_unpack(key, &mut bound) && bound.set_tid(tid) {
                sift_bound_pack(&bound, key);
            }
        }
    }

    /// Begins a row after the last one; it counts when `end_row` ends it.
    #[inline]
    fn begin_row(&mut self, head: RowHead, key: &Key) -> Result<usize, SiftError> {
        self.reserve(1)?;
        let (room, at) = (self.0.max as usize, self.rows());
        // SAFETY: the arrays of the rows have room for `max` of them.
        unsafe {
            put(NonNull::new(self.0.tid), room, at, head.tid)?;
            put(NonNull::new(self.0.xmin), room, at, head.xmin)?;
            put(NonNull::new(self.0.cmin), room, at, head.cmin)?;
            put(NonNull::new(self.0.subxid), room, at, head.subxid)?;
            put(NonNull::new(self.0.keys), room, at, *key)?;
        }
        Ok(at)
    }

    /// Makes room for `count` elements of the row that is being added in the group at place `at`, and returns the place
    /// of the first one.
    #[inline]
    fn begin_elems(&mut self, at: usize, count: usize) -> Result<usize, SiftError> {
        let first = self.elems(self.groups()[at] as usize);
        for place in 0..self.members(at).len() {
            self.reserve_elems(self.members(at)[place] as usize, first as u64 + count as u64)?;
        }
        Ok(first)
    }

    /// Ends the elements of row `row` in group `g`, which are `count`.
    #[inline]
    fn end_elems(&mut self, g: usize, row: usize, count: usize) -> Result<(), SiftError> {
        let (first, room) = (self.elems(g), self.0.max as usize + 1);
        // SAFETY: a group has a start more than there is room for rows, and a number of elements.
        unsafe {
            let starts = self.column(g).eoff.cast_mut();
            put(NonNull::new(starts), room, row, first as u32)?;
            put(NonNull::new(starts), room, row + 1, (first + count) as u32)?;
            opt_slice_mut(self.0.nelem, self.columns())[g] = (first + count) as u32;
        }
        Ok(())
    }

    /// Adds a row: a cell per column, and per member of a group an array of a cell per element.
    ///
    /// # Safety
    /// The texts and payloads of the cells must be readable, and each array of elements as long as the cell of its
    /// group says.
    pub(super) unsafe fn add_row(
        &mut self,
        head: RowHead,
        key: &Key,
        cells: &[CSiftCell],
        elems: &[Option<NonNull<CSiftCell>>],
    ) -> Result<(), SiftError> {
        let row = self.begin_row(head, key)?;
        for (c, cell) in cells.iter().enumerate().take(self.columns()) {
            if self.group_of(c).is_none() {
                // SAFETY: the caller promises it.
                {
                    self.set_host_cell(c, row, cell)?
                };
            }
        }
        for at in 0..self.groups().len() {
            let g = self.groups()[at] as usize;
            let count = if cells[g].isnull { 0 } else { cells[g].i as u32 as usize };
            let first = self.begin_elems(at, count)?;
            for place in 0..self.members(at).len() {
                let c = self.members(at)[place] as usize;
                for elem in 0..count {
                    // SAFETY: the caller promises it.
                    unsafe {
                        self.set_host_cell(
                            c,
                            first + elem,
                            elems[c].ok_or_else(|| SiftError::invariant("missing group member"))?.add(elem).as_ref(),
                        )?
                    };
                }
            }
            self.end_elems(g, row, count)?;
        }
        self.0.n += 1;
        Ok(())
    }

    /// Adds row `r` of `from`, a buffer of the same columns, with the versions of `head`.
    pub fn copy_row(&mut self, from: &Self, r: usize, [xmin, cmin, subxid]: [u32; 3]) -> Result<(), SiftError> {
        let row = self.begin_row(RowHead { tid: from.tids()[r], xmin, cmin, subxid }, &from.keys()[r])?;
        let nc = self.columns();
        let has_groups = !self.groups().is_empty();
        // SAFETY: `row < self.0.max`, `r < from.rows()`, and both buffers share the same column layout.
        unsafe {
            let from_rows = from.rows();
            assert!(r < from_rows, "sift: row {r} out of range for row buffer");
            for c in 0..nc {
                if has_groups && self.group_of(c).is_some() {
                    continue;
                }
                let from_xpay = from.entry_at(NonNull::new(from.0.xpay), c).is_some_and(|p| !p.is_null());
                let self_xpay = self.entry_at(NonNull::new(self.0.xpay), c).is_some_and(|p| !p.is_null());
                if from_xpay || self_xpay {
                    self.set_host_cell(c, row, &from.written_cell(c, r))?;
                    continue;
                }
                let src_null_p = from.entry_at(NonNull::new(from.0.isnull), c).unwrap_or(ptr::null_mut());
                let dst_null_p = self.entry_at(NonNull::new(self.0.isnull), c).unwrap_or(ptr::null_mut());
                let dst_tag_p = self.entry_at(NonNull::new(self.0.tag), c).unwrap_or(ptr::null_mut());
                if src_null_p.is_null() || dst_null_p.is_null() || dst_tag_p.is_null() {
                    self.set_host_cell(c, row, &from.written_cell(c, r))?;
                    continue;
                }
                let isnull = *src_null_p.add(r);
                dst_null_p.add(row).write(isnull);
                let src_tag_p = from.entry_at(NonNull::new(from.0.tag), c).unwrap_or(ptr::null_mut());
                dst_tag_p.add(row).write(if src_tag_p.is_null() { 0 } else { *src_tag_p.add(r) });
                let kind = self.kind(c);
                if kind == SIFT_CELL_INT as c_int {
                    let src_p = from.entry_at(NonNull::new(from.0.i), c).unwrap_or(ptr::null_mut());
                    let dst_p = self.entry_at(NonNull::new(self.0.i), c).unwrap_or(ptr::null_mut());
                    dst_p.add(row).write(if isnull { 0 } else { *src_p.add(r) });
                } else if kind == SIFT_CELL_F8 as c_int {
                    let src_p = from.entry_at(NonNull::new(from.0.f), c).unwrap_or(ptr::null_mut());
                    let dst_p = self.entry_at(NonNull::new(self.0.f), c).unwrap_or(ptr::null_mut());
                    dst_p.add(row).write(if isnull { 0.0 } else { *src_p.add(r) });
                } else {
                    self.set_host_cell(c, row, &from.written_cell(c, r))?;
                }
            }
        }
        for at in 0..self.groups().len() {
            let g = self.groups()[at] as usize;
            let (begin, end) = (from.starts(g)[r] as usize, from.starts(g)[r + 1] as usize);
            let count = end - begin;
            let first = self.begin_elems(at, count)?;
            for place in 0..self.members(at).len() {
                let c = self.members(at)[place] as usize;
                if count == 0 {
                    continue;
                }
                // SAFETY: `first + count <= self.room_of(c)` from `begin_elems`, and `begin..end` is in `from`.
                unsafe {
                    let from_xpay = from.entry_at(NonNull::new(from.0.xpay), c).is_some_and(|p| !p.is_null());
                    let self_xpay = self.entry_at(NonNull::new(self.0.xpay), c).is_some_and(|p| !p.is_null());
                    let kind = self.kind(c);
                    let is_num = kind == SIFT_CELL_INT as c_int || kind == SIFT_CELL_F8 as c_int;
                    let src_null_p = from.entry_at(NonNull::new(from.0.isnull), c).unwrap_or(ptr::null_mut());
                    let dst_null_p = self.entry_at(NonNull::new(self.0.isnull), c).unwrap_or(ptr::null_mut());
                    let dst_tag_p = self.entry_at(NonNull::new(self.0.tag), c).unwrap_or(ptr::null_mut());
                    if !from_xpay
                        && !self_xpay
                        && !src_null_p.is_null()
                        && !dst_null_p.is_null()
                        && !dst_tag_p.is_null()
                    {
                        let src_tag_p = from.entry_at(NonNull::new(from.0.tag), c).unwrap_or(ptr::null_mut());
                        for elem in 0..count {
                            dst_null_p.add(first + elem).write(*src_null_p.add(begin + elem));
                            dst_tag_p.add(first + elem).write(if src_tag_p.is_null() {
                                0
                            } else {
                                *src_tag_p.add(begin + elem)
                            });
                        }
                        if is_num {
                            let is_int = kind == SIFT_CELL_INT as c_int;
                            let src_i = from.entry_at(NonNull::new(from.0.i), c).unwrap_or(ptr::null_mut());
                            let dst_i = self.entry_at(NonNull::new(self.0.i), c).unwrap_or(ptr::null_mut());
                            let src_f = from.entry_at(NonNull::new(from.0.f), c).unwrap_or(ptr::null_mut());
                            let dst_f = self.entry_at(NonNull::new(self.0.f), c).unwrap_or(ptr::null_mut());
                            for elem in 0..count {
                                let isnull = *src_null_p.add(begin + elem);
                                if is_int {
                                    dst_i.add(first + elem).write(if isnull { 0 } else { *src_i.add(begin + elem) });
                                } else {
                                    dst_f.add(first + elem).write(if isnull { 0.0 } else { *src_f.add(begin + elem) });
                                }
                            }
                        } else {
                            let src_s = from.entry_at(NonNull::new(from.0.s), c).unwrap_or(ptr::null_mut());
                            let src_len = from.entry_at(NonNull::new(from.0.slen), c).unwrap_or(ptr::null_mut());
                            let dst_s = self.entry_at(NonNull::new(self.0.s), c).unwrap_or(ptr::null_mut());
                            let dst_len = self.entry_at(NonNull::new(self.0.slen), c).unwrap_or(ptr::null_mut());
                            let arena = &mut *self.0.strs.as_mut_ptr().cast();
                            let mut added = 0u64;
                            for elem in 0..count {
                                if *src_null_p.add(begin + elem) {
                                    dst_s.add(first + elem).write(ptr::null());
                                    dst_len.add(first + elem).write(0);
                                } else {
                                    let len = *src_len.add(begin + elem);
                                    let bytes = opt_slice((*src_s.add(begin + elem)).cast(), len as usize);
                                    dst_s.add(first + elem).write(sift_str_arena_copy(arena, bytes).as_ptr().cast());
                                    dst_len.add(first + elem).write(len);
                                    added += u64::from(len) + 1;
                                }
                            }
                            self.0.mem_bytes += added;
                        }
                    } else {
                        for elem in 0..count {
                            self.set_host_cell(c, first + elem, &from.cell(c, begin + elem))?;
                        }
                    }
                }
            }
            self.end_elems(g, row, count)?;
        }
        self.0.n += 1;
        Ok(())
    }
}

pub(super) fn key_bound_err() -> SiftError {
    invalid_err(
        "the bound of a row holds its leading integer key columns, at most SIFT_BOUND_COMPS, and, with no more, its address",
    )
}

/// The key of a row: the bound of its leading integer key columns and, when these are all, of its address.
pub(crate) fn pack_row_key(spec: &CSiftPartSpec, cells: &[CSiftCell], tid: Option<u64>) -> Result<Key, SiftError> {
    let mut key = [0; SIFT_BOUND_BYTES];
    if spec.nsort == 0 {
        return Ok(key);
    }
    // SAFETY: a spec has a column for each of its sort columns, and the bound is initialized before it is read.
    unsafe {
        let mut bound: SiftBound = FromZeros::new_zeroed();
        sift_bound_clear(&mut bound);
        let ncomp = (spec_int_keys(spec) as usize).min(SIFT_BOUND_COMPS);
        let cols = opt_slice(spec.sort_cols, ncomp);
        let mut pushed = cols.iter().zip(spec.sort_flags).all(|(&col, flags)| {
            let cell = &cells[usize::from(col)];
            if cell.isnull {
                sift_bound_push_key_null(&mut bound, flags.into())
            } else {
                sift_bound_push_key_i64(&mut bound, cell.i, flags.into())
            }
        });
        if let Some(tid) = tid.filter(|_| pushed && ncomp >= spec.nsort as usize) {
            pushed = sift_bound_push_tid(&mut bound, tid);
        }
        if !pushed {
            return Err(key_bound_err());
        }
        sift_bound_pack(&bound, key.as_mut_ptr());
    }
    Ok(key)
}
