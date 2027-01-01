//! Maps the shared memory of the leases into this process. Everything behind these references is atomic or locked.

use crate::abi::consts::INVALID_DSA_POINTER;
use crate::abi::consts::SIFT_TID_DYN_SHARDS;
use crate::common::DsaAttachReq;
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{
    MemoryContextDelete, dsa_detach, dsa_get_total_size, sift_pg_tranche_new, sift_pg_tranche_register,
};
use crate::csys::dsmreg_entry::{dsm_find, dsm_try};
use crate::csys::shm_dsmreg::note_mapped_bytes;
use crate::pg::externs::{sift_shm_host_dsa_addr, sift_shm_host_dsa_alloc_zero_nooom, sift_shm_host_dsa_free};
use crate::shm::dhash::{CDHashLocal, DHashCtrl, DHashTable};
use crate::shm::lease::{LeaseHead, LeaseSlot, LeaseTable, sift_lease_slot_count};
use crate::shm::retired::Overflow;
use crate::shm::tid::{CHUNK_SLOTS, CShmTidLease, TidChunks, TidTable};
use core::cell::{Cell, UnsafeCell};
use core::ffi::{CStr, c_int, c_void};
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicU32, Ordering};
use sift_f2_tier::fc_shm::FC_SHARDS;
use sift_host::SiftError;
use sift_pg_agg_exec::gpu::shared::GpuShared;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::shmem::{ShmGuard, ShmLock};
use sift_pg_base::zero::zero_slice;
use sift_pg_f2_storage::storage::tier::index::TierIndex;
use sift_shm::RelFileLocator;

const LINE: usize = 128;
const GPU_SHARED: &CStr = c"sift_gpu_shm";
const TID_CHUNKS: &CStr = c"sift_shm_tid_dyn_1";
const TIER_CACHE: &CStr = c"sift_tier_filecache";

/// `None` until the first use, then the memory, or `None` in it when the server has no room for it or mapping failed.
type Mapped<T> = Cell<Option<Option<T>>>;

sift_pg_base::pg_backend_local! {
    static TID_TABLE: Mapped<&'static TidTable> = const { Cell::new(None) };
    static TID_DYNAMIC: Mapped<&'static TidDynamic> = const { Cell::new(None) };
    static TIER_INDEX: Mapped<&'static TierIndex> = const { Cell::new(None) };
    static TID_AREA: Cell<*mut u8> = const { Cell::new(ptr::null_mut()) };
    static TID_AREA_CONTEXT: Cell<*mut u8> = const { Cell::new(ptr::null_mut()) };
    static TID_EXIT_REGISTERED: Cell<bool> = const { Cell::new(false) };
    static GPU: Mapped<&'static GpuShared> = const { Cell::new(None) };
    static LEASE_TABLE: Mapped<LeaseTable> = const { Cell::new(None) };
    static RETIRED_OVERFLOW: UnsafeCell<CDHashLocal> = const {
        UnsafeCell::new(CDHashLocal {
            ctrl: ptr::null_mut(),
            area: ptr::null_mut(),
            area_cx: ptr::null_mut(),
            exit_registered: false,
        })
    };
}

fn once<T: Copy>(
    mapped: &Mapped<T>,
    map: impl FnOnce() -> Result<Option<T>, SiftError>,
) -> Result<Option<T>, SiftError> {
    if let Some(value) = mapped.get() {
        return Ok(value);
    }
    mapped.set(Some(None));
    let value = map()?;
    mapped.set(Some(value));
    Ok(value)
}

pub(crate) fn aligned(at: *mut u8) -> *mut u8 {
    at.map_addr(|addr| addr.next_multiple_of(LINE))
}

/// Shared memory that starts with a value of this type.
///
/// # Safety
/// `init` must make a valid value from memory of `bytes()` bytes, of which `zeroed()` are zero, and all that later uses
/// find in it.
pub(crate) unsafe trait Segment: Sized {
    fn bytes() -> usize {
        size_of::<Self>()
    }

    /// How many of the first bytes `init` gets as zeros.
    fn zeroed() -> usize {
        Self::bytes()
    }

    /// # Safety
    /// `at` must point to memory of `bytes()` bytes that no other process uses yet, the first `zeroed()` of them zero.
    unsafe fn init(_at: *mut Self) {}
}

unsafe extern "C" fn init_segment<T: Segment>(at: *mut c_void, _arg: *mut c_void) {
    let at = aligned(at.cast());
    // SAFETY: the registry passes the new segment, which `segment` asked for with this size.
    unsafe {
        zero_slice(at, T::zeroed());
        T::init(at.cast());
    }
}

/// The segment of `T`, made if it is new. It stays mapped until the process ends.
pub(crate) fn segment<T: Segment>(name: &CStr) -> Result<Option<NonNull<T>>, SiftError> {
    // SAFETY: the registry calls `init_segment` once, before any other process can map the segment.
    let at = unsafe { dsm_try(name, T::bytes() + LINE, init_segment::<T>) }?;
    Ok(NonNull::new(aligned(at.cast()).cast()))
}

/// The segment of `T`, which has a lock tranche that this process names here.
fn segment_with_locks<T: Segment>(
    name: &CStr,
    locks: &CStr,
    tranche: fn(&T) -> c_int,
) -> Result<Option<&'static T>, SiftError> {
    let named = |at: NonNull<T>| {
        // SAFETY: the segment holds a valid value, and it stays mapped.
        unsafe {
            let value = at.as_ref();
            sift_pg_tranche_register(tranche(value), locks.as_ptr());
            value
        }
    };
    Ok(segment::<T>(name)?.map(named))
}

// SAFETY: every field is atomic, and zero bytes are a table without leases.
unsafe impl Segment for TidTable {}

pub(crate) fn tid_table() -> Result<Option<&'static TidTable>, SiftError> {
    TID_TABLE.with(|mapped| {
        once(mapped, || {
            // SAFETY: the segment holds a valid table, and it stays mapped.
            Ok(segment::<TidTable>(c"sift_shm_tid_lease_1")?.map(|at| unsafe { at.as_ref() }))
        })
    })
}

/// The table if this process has mapped it before.
pub(crate) fn mapped_tid_table() -> Option<&'static TidTable> {
    TID_TABLE.with(Cell::get).flatten()
}

// SAFETY: `init` zeroes what is not only bytes and makes every lock ready.
unsafe impl Segment for GpuShared {
    fn zeroed() -> usize {
        0
    }

    unsafe fn init(at: *mut Self) {
        // SAFETY: the caller passes the new segment.
        unsafe { Self::init(&mut *at.cast(), sift_pg_tranche_new(GPU_SHARED.as_ptr())) }
    }
}

/// What the sessions share with the worker of the device; without `create` only when a session has made it.
pub fn gpu_shared(create: bool) -> Result<Option<&'static GpuShared>, SiftError> {
    GPU.with(|mapped| {
        if !create && mapped.get().is_none() && dsm_find(GPU_SHARED)?.is_none() {
            return Ok(None);
        }
        once(mapped, || segment_with_locks(GPU_SHARED, GPU_SHARED, |shared: &GpuShared| shared.tranche))
    })
}

fn lease_slots() -> usize {
    // SAFETY: a setting of the server, read on the backend thread.
    sift_lease_slot_count(unsafe { pg::sift_crt_pg_max_backends() } as i32) as usize
}

/// What follows the head of the lease segment: the slots and the hash table of the retired pools.
fn lease_parts(head: *mut LeaseHead) -> (*mut LeaseSlot, *mut DHashCtrl) {
    const { assert!(size_of::<LeaseHead>().is_multiple_of(LINE) && size_of::<LeaseSlot>().is_multiple_of(LINE)) };
    let slots = head.wrapping_add(1).cast::<LeaseSlot>();
    (slots, slots.wrapping_add(lease_slots()).cast())
}

// SAFETY: the size covers the head, the slots and the hash table that `init` makes.
unsafe impl Segment for LeaseHead {
    fn bytes() -> usize {
        size_of::<Self>() + lease_slots() * size_of::<LeaseSlot>() + size_of::<DHashCtrl>()
    }

    unsafe fn init(head: *mut Self) {
        let (slots, overflow) = lease_parts(head);
        // SAFETY: the caller passes the new segment of this size.
        unsafe {
            let tranche = sift_pg_tranche_new(c"sift_shm_lease".as_ptr());
            LeaseTable::init(head, slots, lease_slots(), tranche);
            DHashCtrl::init(overflow, tranche, size_of::<RelFileLocator>() as u32, size_of::<Overflow>() as u32);
        }
    }
}

/// The table if this process has mapped it before.
pub(crate) fn mapped_lease_table() -> Option<LeaseTable> {
    LEASE_TABLE.with(Cell::get).flatten()
}

pub(crate) fn lease_table() -> Result<Option<LeaseTable>, SiftError> {
    LEASE_TABLE.with(|mapped| {
        once(mapped, || {
            let head = segment_with_locks(c"sift_shm_lease_4", c"sift_shm_lease", |head: &LeaseHead| head.tranche)?;
            let Some(head) = head else { return Ok(None) };
            let (slots, overflow) = lease_parts(ptr::from_ref(head).cast_mut());
            // SAFETY: `init` made these parts, and they stay mapped. The number of backends is fixed while
            // the server runs, so every process finds the same parts.
            let slots = unsafe { opt_slice(slots, lease_slots()) };
            Ok(Some(LeaseTable { head, slots, overflow }))
        })
    })
}

/// The hash table for pools that found no room, or `None` when it cannot be used.
pub(crate) fn retired_overflow(create: bool) -> Result<Option<DHashTable>, SiftError> {
    let Some(table) = mapped_lease_table() else { return Ok(None) };
    // SAFETY: the table is part of the lease segment, and the state of this process stays where it is.
    unsafe {
        DHashTable::attach(RETIRED_OVERFLOW.with(UnsafeCell::get), table.overflow, create, c"sift_dhash".as_ptr())
    }
}

#[repr(C)]
#[derive(Debug)]
pub(crate) struct AreaUsers {
    pinned: bool,
    pub(crate) users: u32,
}
const _: () = assert!(core::mem::offset_of!(AreaUsers, users) == 4);

/// `SiftShmDsa` of C, which attaches the area.
#[repr(C, align(128))]
#[derive(Debug)]
pub(crate) struct AreaState {
    handle: AtomicU32,
    state: ShmLock<AreaUsers>,
}

impl AreaState {
    /// # Safety
    /// `at` must point to zeroed memory that no other process uses yet.
    pub(crate) unsafe fn init(at: *mut Self, tranche: c_int) {
        // SAFETY: as the caller promises.
        unsafe { ShmLock::init(&raw mut (*at).state, tranche, |_| ()) };
    }

    pub(crate) fn lock(&self) -> ShmGuard<'_, AreaUsers> {
        self.state.lock()
    }
}

#[repr(C)]
#[derive(Debug)]
struct TidDynamic {
    tranche: c_int,
    area: AreaState,
    shards: [TidChunks; SIFT_TID_DYN_SHARDS],
}

// SAFETY: `init` makes every lock ready, and zero bytes are valid for the rest.
unsafe impl Segment for TidDynamic {
    unsafe fn init(at: *mut Self) {
        // SAFETY: the caller passes the new segment.
        unsafe {
            (*at).tranche = sift_pg_tranche_new(c"sift_shm_tid_dyn".as_ptr());
            AreaState::init(&raw mut (*at).area, (*at).tranche);
            for i in 0..SIFT_TID_DYN_SHARDS {
                TidChunks::init(&raw mut (*at).shards[i], (*at).tranche);
            }
        }
    }
}

fn tid_dynamic() -> Result<Option<&'static TidDynamic>, SiftError> {
    let find = || segment_with_locks(TID_CHUNKS, c"sift_shm_tid_dyn", |dynamic: &TidDynamic| dynamic.tranche);
    TID_DYNAMIC.with(|mapped| once(mapped, find))
}

// SAFETY: `init` makes every lock ready, and zero bytes are valid for the rest.
unsafe impl Segment for TierIndex {
    unsafe fn init(at: *mut Self) {
        // SAFETY: the caller passes the new segment.
        unsafe {
            let tranche = sift_pg_tranche_new(TIER_CACHE.as_ptr());
            (*at).tranche.store(tranche, Ordering::Relaxed);
            ShmLock::init(&raw mut (*at).dirs, tranche, |_| ());
            for i in 0..FC_SHARDS {
                ShmLock::init(&raw mut (*at).shards[i], tranche, |_| ());
            }
        }
    }
}

/// The index of cached chunks of tiered parts. None when the server has no room for it.
pub fn tier_index() -> Result<Option<&'static TierIndex>, SiftError> {
    TIER_INDEX.with(|mapped| {
        once(mapped, || {
            let Some(at) = segment::<TierIndex>(TIER_CACHE)? else { return Ok(None) };
            // SAFETY: the segment holds a valid index, and it stays mapped. The call names its tranche in this process.
            unsafe {
                let index = at.as_ref();
                sift_pg_tranche_register(index.tranche.load(Ordering::Relaxed), TIER_CACHE.as_ptr());
                Ok(Some(index))
            }
        })
    })
}

/// The memory in which shards allocate chunks of leases. A chunk is freed only when no process is left.
#[derive(Debug)]
pub(crate) struct TidArea {
    area: *mut u8,
    dynamic: &'static TidDynamic,
}

impl TidArea {
    /// The area if this process has attached it before.
    pub(crate) fn mapped() -> Option<Self> {
        let area = TID_AREA.with(Cell::get);
        let dynamic = TID_DYNAMIC.with(Cell::get).flatten()?;
        (!area.is_null()).then_some(Self { area, dynamic })
    }

    pub(crate) fn attach(create: bool) -> Result<Option<Self>, SiftError> {
        let Some(dynamic) = tid_dynamic()? else { return Ok(None) };
        let mut area = TID_AREA.with(Cell::get);
        if area.is_null() {
            let mut context = TID_AREA_CONTEXT.with(Cell::get);
            let mut registered = TID_EXIT_REGISTERED.with(Cell::get);
            let mut local = area;
            let request = DsaAttachReq {
                shared: (&raw const dynamic.area).cast_mut().cast(),
                tranche: dynamic.tranche,
                local: (&raw mut local).cast(),
                cx: (&raw mut context).cast(),
                registered: &raw mut registered,
                create,
                keep: false,
                ctx_name: c"sift shm tid dyn area".as_ptr(),
                test_name: c"tid_dyn_area".as_ptr(),
                leave: leave_area_cb,
                arg: 0,
            };
            // SAFETY: the request points to live values, and the shared state has the layout of C.
            area = guard(|| unsafe { pg::sift_crt_pg_attach_dsa((&raw const request).cast()) })?;
            TID_AREA.with(|cell| cell.set(local));
            TID_AREA_CONTEXT.with(|cell| cell.set(context));
            TID_EXIT_REGISTERED.with(|cell| cell.set(registered));
        }
        Ok((!area.is_null()).then_some(Self { area, dynamic }))
    }

    /// The chunks of a shard, also without the memory that holds them.
    pub(crate) fn chunks(shard: usize) -> Result<Option<&'static TidChunks>, SiftError> {
        Ok(tid_dynamic()?.and_then(|dynamic| dynamic.shards.get(shard)))
    }

    pub(crate) fn shard(&self, shard: usize) -> &'static TidChunks {
        &self.dynamic.shards[shard]
    }

    /// The chunk at a pointer that a [`TidChunks`] holds.
    pub(crate) fn chunk(&self, pointer: u64) -> &'static [CShmTidLease; CHUNK_SLOTS] {
        // SAFETY: only `new_chunk` makes these pointers. The chunk has room for the leases after the next
        // line, is zeroed, and stays until the last process has left.
        unsafe { &*aligned(sift_shm_host_dsa_addr(self.area.cast(), pointer).cast()).cast() }
    }

    pub(crate) fn new_chunk(&self) -> Option<(u64, &'static [CShmTidLease; CHUNK_SLOTS])> {
        let bytes = size_of::<[CShmTidLease; CHUNK_SLOTS]>() + LINE;
        // SAFETY: the area is attached.
        let pointer = unsafe { sift_shm_host_dsa_alloc_zero_nooom(self.area.cast(), bytes) };
        (pointer != INVALID_DSA_POINTER).then(|| (pointer, self.chunk(pointer)))
    }

    pub(crate) fn note_size(&self) {
        // SAFETY: the area is attached.
        note_mapped_bytes(TID_CHUNKS, unsafe { dsa_get_total_size(self.area.cast()) } as u64);
    }

    fn detach(self) {
        let context = TID_AREA_CONTEXT.with(|cell| cell.replace(ptr::null_mut()));
        TID_AREA.with(|cell| cell.set(ptr::null_mut()));
        // SAFETY: this process attached the area in this context and forgets both here.
        unsafe {
            dsa_detach(self.area.cast());
            if !context.is_null() {
                MemoryContextDelete(context.cast());
            }
        }
    }
}

unsafe extern "C" fn leave_area_cb(_code: c_int, _arg: usize) {
    leave_area();
}

/// Detaches at the end of the process. The last one frees the chunks, while no shard can add one.
fn leave_area() {
    let Some(area) = TidArea::mapped() else {
        return;
    };
    let dynamic = area.dynamic;
    {
        let mut state = dynamic.area.lock();
        if state.users > 1 || state.pinned {
            state.users -= 1;
            area.detach();
            return;
        }
    }
    let growing: Vec<_> = dynamic.shards.iter().map(TidChunks::stop_growing).collect();
    let mut state = dynamic.area.lock();
    state.users = state.users.saturating_sub(1);
    let last = state.users == 0 && !state.pinned;
    if last {
        for pointer in dynamic.shards.iter().flat_map(|chunks| chunks.take_all()) {
            // SAFETY: no process uses the chunk any more, and its pointer is gone.
            unsafe { sift_shm_host_dsa_free(area.area.cast(), pointer) };
        }
        dynamic.area.handle.store(0, Ordering::Relaxed);
    }
    area.detach();
    drop(state);
    drop(growing);
    if last {
        note_mapped_bytes(TID_CHUNKS, 0);
    }
}
