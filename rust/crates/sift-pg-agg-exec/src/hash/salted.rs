use crate::abi::vec::{CSiftAggSlot64, SIFT_HT_GROUP_WIDTH};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use sift_abi::HostMemCtx;

/// The group table (`SiftSaltedHT` in `agg/planning.h`).
///
/// `hash` owns the arrays and keeps them as long as `capacity` and `ext_cap` say. A slot without a control byte
/// is uninitialized, so everybody else gets only the occupied ones.
#[repr(C)]
#[derive(Debug, Default)]
pub struct CSiftSaltedHT {
    pub(super) ctrl: *mut u8,
    pub(super) slots: *mut CSiftAggSlot64,
    pub(super) capacity: u32,
    pub(super) mask: u32,
    pub(super) count: u32,
    pub(super) grow_at: u32,
    pub(super) lock_at: u32,
    pub(super) gen_id: u32,
    pub(super) cxt: *mut HostMemCtx,
    pub(super) key_is_wide: bool,
    pub(super) key_is_text: bool,
    pub(super) ext_stride: u32,
    pub(super) ext_dist_off: u32,
    pub(super) ext_used: u32,
    pub(super) ext_cap: u32,
    pub(super) ext_slab: *mut u8,
    pub(super) arena_used: u64,
    pub(super) arena_cap: u64,
    pub(super) arena: *mut c_void,
    pub(super) inline_ext: bool,
}
sift_pg_base::from_zeros!(CSiftSaltedHT);

const OCCUPIED: u64 = 0x8080_8080_8080_8080;

impl CSiftSaltedHT {
    #[inline]
    pub const fn count(&self) -> u32 {
        self.count
    }
    #[inline]
    pub const fn capacity(&self) -> u32 {
        self.capacity
    }
    #[inline]
    pub const fn grow_at(&self) -> u32 {
        self.grow_at
    }
    #[inline]
    pub const fn lock_at(&self) -> u32 {
        self.lock_at
    }
    pub const fn set_lock_at(&mut self, groups: u32) {
        self.lock_at = groups;
    }
    /// Never 0. Changes whenever slots move or groups go, so it dates a pointer to a slot.
    #[inline]
    pub const fn gen_id(&self) -> u32 {
        self.gen_id
    }
    #[inline]
    pub const fn cxt(&self) -> *mut HostMemCtx {
        self.cxt
    }
    #[inline]
    pub const fn key_is_wide(&self) -> bool {
        self.key_is_wide
    }
    #[inline]
    pub const fn key_is_text(&self) -> bool {
        self.key_is_text
    }
    pub const fn set_key_is_text(&mut self) {
        self.key_is_text = true;
    }
    #[inline]
    pub const fn ext_stride(&self) -> u32 {
        self.ext_stride
    }
    #[inline]
    pub const fn ext_used(&self) -> u32 {
        self.ext_used
    }
    #[inline]
    pub const fn ext_cap(&self) -> u32 {
        self.ext_cap
    }
    #[inline]
    pub const fn inline_ext(&self) -> bool {
        self.inline_ext
    }
    pub const fn set_inline_ext(&mut self, inline: bool) {
        self.inline_ext = inline;
    }
    /// The memory of the slots, the states and the keys.
    #[inline]
    pub const fn bytes(&self) -> u64 {
        self.capacity as u64 * (size_of::<CSiftAggSlot64>() as u64 + 1) + self.ext_bytes() + self.arena_cap
    }
    /// The memory of the states that are not in their slots.
    #[inline]
    pub const fn ext_bytes(&self) -> u64 {
        self.ext_cap as u64 * self.ext_stride as u64
    }
    #[inline]
    pub const fn arena_used(&self) -> u64 {
        self.arena_used
    }
    #[inline]
    pub const fn arena_cap(&self) -> u64 {
        self.arena_cap
    }

    #[inline]
    pub(super) fn ctrl(&self) -> &[u8] {
        let len = if self.ctrl.is_null() { 0 } else { self.capacity as usize + SIFT_HT_GROUP_WIDTH };
        // SAFETY: `hash` allocates and initializes the control bytes together with `capacity`.
        unsafe { sift_pg_base::guard::opt_slice(self.ctrl, len) }
    }
    #[inline]
    pub(super) fn ctrl_mut(&mut self) -> &mut [u8] {
        let len = if self.ctrl.is_null() { 0 } else { self.capacity as usize + SIFT_HT_GROUP_WIDTH };
        // SAFETY: as in `ctrl`, and the table is borrowed for writing.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.ctrl, len) }
    }
    #[inline]
    pub(super) fn ext_slab_mut(&mut self) -> &mut [u8] {
        let len = if self.ext_slab.is_null() { 0 } else { self.ext_cap as usize * self.ext_stride as usize };
        // SAFETY: `hash` allocates and zeroes `ext_slab` together with `ext_cap` and `ext_stride`.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.ext_slab, len) }
    }
    /// The wide key bytes of an occupied slot of this table, or empty if inline.
    ///
    /// # Safety
    /// `slot` must be an occupied slot of this table.
    #[inline]
    pub(super) unsafe fn wide_key_bytes<'a>(&'a self, slot: &'a CSiftAggSlot64) -> &'a [u8] {
        if !self.key_is_wide {
            return &[];
        }
        unsafe {
            let wk = crate::abi::pg_leaves::u64_p::<crate::abi::inline::WideKeyHdr>(slot.key[0]).cast_const();
            let bytes = wk.cast::<u8>().add(size_of::<crate::abi::inline::WideKeyHdr>());
            sift_pg_base::guard::opt_slice(bytes, (*wk).len as usize)
        }
    }
    /// The first occupied slot from `pos` on, or `capacity`.
    #[inline]
    pub fn next_occupied(&self, pos: u32) -> u32 {
        let ctrl = self.ctrl();
        for p in (pos..self.capacity).step_by(8) {
            let Some(word) = ctrl[p as usize..].first_chunk::<8>() else { break };
            let occupied = u64::from_le_bytes(*word) & OCCUPIED;
            if occupied != 0 {
                return (p + occupied.trailing_zeros() / 8).min(self.capacity);
            }
        }
        self.capacity
    }
    #[inline]
    pub fn occupied(&self) -> impl Iterator<Item = u32> + '_ {
        core::iter::successors(Some(self.next_occupied(0)), move |&at| Some(self.next_occupied(at + 1)))
            .take_while(move |&at| at < self.capacity)
    }
    /// The slot at `at` when a group has it.
    #[inline]
    pub fn slot(&self, at: u32) -> Option<&CSiftAggSlot64> {
        if at >= self.capacity || self.ctrl()[at as usize] & 0x80 == 0 {
            return None;
        }
        // SAFETY: `at` is below `capacity`, and a slot is written before its control byte.
        Some(unsafe { &*self.slot_ptr(at) })
    }
    #[inline]
    pub fn groups(&self) -> impl Iterator<Item = &CSiftAggSlot64> {
        self.occupied().filter_map(|at| self.slot(at))
    }
    /// The address of a slot, for a writer that cannot borrow the table.
    ///
    /// # Safety
    /// It is used only while [`gen_id`](Self::gen_id) stays the same.
    #[inline]
    pub const unsafe fn slot_ptr(&self, at: u32) -> *mut CSiftAggSlot64 {
        self.slots.wrapping_add(at as usize)
    }
    /// The aggregate state of a group of this table.
    #[inline]
    pub fn state<'a>(&'a self, slot: &'a CSiftAggSlot64) -> &'a [u8] {
        let stride = self.ext_stride as usize;
        if self.inline_ext {
            return &slot.agg_raw[..stride];
        }
        let len = if self.ext_slab.is_null() { 0 } else { self.ext_cap as usize * stride };
        // SAFETY: `hash` allocates and zeroes the states together with `ext_cap`.
        let states = unsafe { sift_pg_base::guard::opt_slice(self.ext_slab, len) };
        &states[slot.ext_idx as usize * stride..][..stride]
    }
    /// The aggregate state of the group at `at`, when there is one.
    pub fn state_mut(&mut self, at: u32) -> Option<&mut [u8]> {
        let (stride, ext_idx) = (self.ext_stride as usize, self.slot(at)?.ext_idx);
        if self.inline_ext {
            // SAFETY: the slot is occupied, and the table is borrowed for writing.
            return Some(unsafe { &mut (&mut (*self.slot_ptr(at)).agg_raw)[..stride] });
        }
        let len = if self.ext_slab.is_null() { 0 } else { self.ext_cap as usize * stride };
        // SAFETY: as in `state`, and the table is borrowed for writing.
        let states = unsafe { sift_pg_base::guard::opt_slice_mut(self.ext_slab, len) };
        Some(&mut states[ext_idx as usize * stride..][..stride])
    }
    /// The address of the state with the number `ext_idx`, for a writer that cannot borrow the table.
    ///
    /// # Safety
    /// `ext_idx` is below [`ext_used`](Self::ext_used), and no group is added while the address is used.
    #[inline]
    pub const unsafe fn state_ptr_at(&self, ext_idx: u32) -> *mut u8 {
        self.ext_slab.wrapping_add(ext_idx as usize * self.ext_stride as usize)
    }
    /// The address of the state of a group, for a writer that cannot borrow the table.
    ///
    /// # Safety
    /// `slot` is an occupied slot of this table, and no group is added while the address is used.
    #[inline]
    pub const unsafe fn state_ptr(&self, slot: *const CSiftAggSlot64) -> *mut u8 {
        if self.inline_ext {
            return slot.cast::<u8>().cast_mut().wrapping_add(offset_of!(CSiftAggSlot64, agg_raw));
        }
        // SAFETY: the caller gives an occupied slot, which is initialized.
        unsafe { self.state_ptr_at((*slot).ext_idx) }
    }
}
