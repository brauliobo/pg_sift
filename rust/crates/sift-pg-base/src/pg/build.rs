//! What Rust makes with the server and owns: lists and sets that grow in a memory context, and tuple slots.
//!
//! Each value carries the lifetime of its context, so it cannot outlive the memory it lies in.
use core::{marker::PhantomData, ops::Deref, ptr, ptr::NonNull};
use sift_abi::{HostMemCtx, HostRel, HostSlot, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_sys::pg::{self, Bitmapset, List, NodeTag, TupleTableSlot, TupleTableSlotOps};

use super::borrow::{PgCell, PgCells, PgSet};
use super::{McxtOps, McxtRef, PgError, guard, owned::in_destructor};

/// A list that grows in a memory context. Without an item it is NIL.
#[derive(Debug)]
pub struct PgListBuf<'a, C> {
    list: *mut List,
    cx: McxtRef<'a>,
    cells: PhantomData<PgCells<'a, C>>,
}

impl<'a, C: PgCell> PgListBuf<'a, C> {
    pub const fn new_in(cx: McxtRef<'a>) -> Self {
        Self { list: ptr::null_mut(), cx, cells: PhantomData }
    }

    /// The items as a finished list, NIL for none.
    pub fn list_in(cx: McxtRef<'a>, items: &[C::Item]) -> Result<PgCells<'a, C>, PgError> {
        let mut list = Self::new_in(cx);
        list.extend(items)?;
        Ok(list.into_list())
    }

    pub fn push(&mut self, item: C::Item) -> Result<(), PgError> {
        self.extend(&[item])
    }

    /// Adds all items under one guard, so it costs less than a `push` for each. After an error the list is as before.
    pub fn extend(&mut self, items: &[C::Item]) -> Result<(), PgError> {
        let (list, kind) = (self.list, C::list_tag());
        let before = self.list().len();
        let grown = self.cx.switch(|| {
            guard(|| {
                items.iter().fold(list, |list, &item| {
                    let cell = C::cell(item);
                    // SAFETY: the list is NIL or of this kind, and the cell holds what the kind says.
                    unsafe {
                        match kind {
                            NodeTag::T_IntList => pg::lappend_int(list, cell.int_value),
                            NodeTag::T_OidList => pg::lappend_oid(list, cell.oid_value),
                            _ => pg::lappend(list, cell.ptr_value),
                        }
                    }
                })
            })
        });
        match grown {
            Ok(list) => self.list = list,
            // SAFETY: the list has at least the items that it had, and only this value refers to it.
            Err(_) if before > 0 => unsafe { (*list).length = before as i32 },
            Err(_) => {}
        }
        grown.map(drop)
    }

    #[inline]
    pub fn list(&self) -> PgCells<'_, C> {
        // SAFETY: the list lives in the context, and `extend` needs this value alone.
        unsafe { PgCells::from_raw(self.list) }
    }

    #[inline]
    pub fn into_list(self) -> PgCells<'a, C> {
        // SAFETY: the list lives in the context and does not change any more.
        unsafe { PgCells::from_raw(self.list) }
    }
}

/// A set of small integers that grows in a memory context. Without a member it is NULL.
#[derive(Debug)]
pub struct PgSetBuf<'a> {
    set: *mut Bitmapset,
    cx: McxtRef<'a>,
}

impl<'a> PgSetBuf<'a> {
    pub const fn new_in(cx: McxtRef<'a>) -> Self {
        Self { set: ptr::null_mut(), cx }
    }

    pub fn insert(&mut self, member: u32) -> Result<(), PgError> {
        self.change(member, true)
    }

    pub fn remove(&mut self, member: u32) -> Result<(), PgError> {
        self.change(member, false)
    }

    fn change(&mut self, member: u32, add: bool) -> Result<(), PgError> {
        let Ok(member) = i32::try_from(member) else {
            return Err(SiftError::invariant("a member of a set is too large").into());
        };
        let set = self.set;
        // SAFETY: the set is NULL or lives in the context, and only this value refers to it.
        self.set = self.cx.switch(|| {
            guard(|| unsafe { if add { pg::bms_add_member(set, member) } else { pg::bms_del_member(set, member) } })
        })?;
        Ok(())
    }

    #[inline]
    pub fn set(&self) -> PgSet<'_> {
        // SAFETY: the set lives in the context, and a change needs this value alone.
        unsafe { PgSet::from_raw(self.set) }
    }

    #[inline]
    pub fn into_set(self) -> PgSet<'a> {
        // SAFETY: the set lives in the context and does not change any more.
        unsafe { PgSet::from_raw(self.set) }
    }
}

/// How a slot keeps its row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SlotKind {
    /// Values and null marks.
    Virtual,
    Heap,
    Minimal,
    /// A tuple in a pinned buffer.
    BufferHeap,
}

impl SlotKind {
    const fn ops(self) -> *const TupleTableSlotOps {
        match self {
            Self::Virtual => &raw const pg::TTSOpsVirtual,
            Self::Heap => &raw const pg::TTSOpsHeapTuple,
            Self::Minimal => &raw const pg::TTSOpsMinimalTuple,
            Self::BufferHeap => &raw const pg::TTSOpsBufferHeapTuple,
        }
    }
}

/// A tuple slot of its own, outside of the executor. Drop gives back what its row pins, and the slot. What it can do is in [`Slot`](super::executor::Slot).
///
/// It belongs to the current resource owner. When its context is reset first, the memory is gone with it and the resource owner gives back the pins.
#[derive(Debug)]
pub struct OwnedTupleSlot<'a> {
    slot: NonNull<HostSlot>,
    lives: PhantomData<(&'a HostMemCtx, *mut ())>,
}

impl<'a> OwnedTupleSlot<'a> {
    pub fn new_in(cx: McxtRef<'a>, columns: &'a PgTupleDesc, kind: SlotKind) -> Result<Self, PgError> {
        let columns = ptr::from_ref(columns).cast_mut().cast();
        // SAFETY: the descriptor lives as long as the slot.
        Self::made(cx, || unsafe { pg::MakeSingleTupleTableSlot(columns, kind.ops()) }.cast())
    }

    /// An empty slot for rows with the columns of `other`.
    pub fn like(cx: McxtRef<'a>, other: &'a HostSlot, kind: SlotKind) -> Result<Self, PgError> {
        // SAFETY: the other slot is live, and so is its descriptor for as long as this slot lives.
        Self::made(cx, || unsafe {
            let other = other.as_ptr().cast::<TupleTableSlot>();
            pg::MakeSingleTupleTableSlot((*other).tts_tupleDescriptor, kind.ops()).cast()
        })
    }

    /// A slot for the rows of a table, of the kind that its access method reads into.
    pub fn for_table(cx: McxtRef<'a>, table: &'a HostRel) -> Result<Self, PgError> {
        let table = ptr::from_ref(table).cast_mut().cast();
        // SAFETY: the table is open for as long as the slot lives, and no list registers the slot.
        Self::made(cx, || unsafe { pg::table_slot_create(table, ptr::null_mut()) }.cast())
    }

    fn made(cx: McxtRef<'a>, make: impl FnOnce() -> *mut HostSlot) -> Result<Self, PgError> {
        let slot = NonNull::new(cx.switch(|| guard(make))?);
        slot.map(|slot| Self { slot, lives: PhantomData })
            .ok_or_else(|| SiftError::invariant("PostgreSQL made no slot").into())
    }
}

impl Deref for OwnedTupleSlot<'_> {
    type Target = HostSlot;

    #[inline]
    fn deref(&self) -> &HostSlot {
        // SAFETY: this value owns the slot.
        unsafe { self.slot.as_ref() }
    }
}

impl Drop for OwnedTupleSlot<'_> {
    fn drop(&mut self) {
        if !in_destructor() {
            // SAFETY: this value owns the slot, and giving back what it holds raises nothing.
            unsafe { pg::ExecDropSingleTupleTableSlot(self.slot.as_ptr().cast()) }
        }
    }
}
