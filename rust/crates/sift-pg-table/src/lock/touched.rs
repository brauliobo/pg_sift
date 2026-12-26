//! Thin C-ABI FFI shim for `src/table/f2/lock/touched.c`.
//!
//! All dense chunk indexing, open-addressed linear-probing hash table logic,
//! subtransaction doubly-linked lists, and spill triggers live in
//! `#![forbid(unsafe_code)]` `sift_table_f2::lock::touched::TouchedCore`.
//!
//! This shim implements `PgTouchedStorage` so chunks and hash arrays allocate
//! directly inside `sift_rowlock_txn_cx()` with `sift_cache_room` and
//! `sift_mem_release_os` accounting (preserving `6a467ef3c5`).

use core::cell::{Cell, RefCell};
use core::mem::{align_of, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shm::RelFileLocator;
use sift_table_f2::lock::RowLockKey;
use sift_table_f2::lock::spill::TouchedSpillRec;
use sift_table_f2::lock::touched::{TOUCHED_CHUNK, TouchedCore, TouchedRowSlot, TouchedStorage};

use crate::ffi_guard;
use crate::host_helpers::{host_alloc, host_free};

use crate::common::CSiftTouched;

/// Host memory/budget callbacks registered by PostgreSQL at `_PG_init`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTouchedHostOps {
    pub txn_cx: unsafe extern "C" fn() -> *mut HostMemCtx,
    pub cache_room: unsafe extern "C" fn(bytes: usize) -> bool,
    pub release_os: unsafe extern "C" fn(bytes: usize),
}

enum ChunkBuf {
    Pg(*mut TouchedRowSlot),
    Rust(Box<[TouchedRowSlot]>),
}

#[derive(Default)]
enum IxBuf {
    #[default]
    Empty,
    Pg {
        ptr: *mut u32,
        cap: usize,
    },
    Rust(Vec<u32>),
}

#[derive(Default)]
struct PgTouchedStorage {
    chunks: Vec<ChunkBuf>,
    ix: IxBuf,
}

impl TouchedStorage for PgTouchedStorage {
    #[inline]
    fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    #[inline]
    fn row_at(&self, ci: usize, off: usize) -> TouchedRowSlot {
        match &self.chunks[ci] {
            ChunkBuf::Pg(p) => {
                // SAFETY: `off < TOUCHED_CHUNK` inside allocated PG chunk.
                unsafe { *p.add(off) }
            }
            ChunkBuf::Rust(b) => b[off],
        }
    }

    #[inline]
    fn set_row_at(&mut self, ci: usize, off: usize, slot: TouchedRowSlot) {
        match &mut self.chunks[ci] {
            ChunkBuf::Pg(p) => {
                // SAFETY: `off < TOUCHED_CHUNK` inside allocated PG chunk.
                unsafe { *p.add(off) = slot };
            }
            ChunkBuf::Rust(b) => b[off] = slot,
        }
    }

    fn push_chunk(&mut self) -> Result<(), SiftError> {
        let host = TOUCHED_HOST.with(Cell::get);
        let chunk_bytes = TOUCHED_CHUNK * size_of::<TouchedRowSlot>();
        let buf = if let Some(ops) = host {
            // SAFETY: allocates in charged `sift_rowlock_txn_cx()`; `cache_room` ran outside borrow.
            let p = unsafe {
                let cx = (ops.txn_cx)();
                host_alloc(cx, chunk_bytes, align_of::<TouchedRowSlot>(), false)
                    .cast::<TouchedRowSlot>()
            };
            if p.is_null() {
                return Err(SiftError::Oom {
                    msg: "out of memory allocating row-lock touched chunk".to_owned(),
                    hint: String::new(),
                });
            }
            ChunkBuf::Pg(p)
        } else {
            ChunkBuf::Rust(vec![TouchedRowSlot::default(); TOUCHED_CHUNK].into_boxed_slice())
        };
        self.chunks.push(buf);
        Ok(())
    }

    #[inline]
    fn ix_len(&self) -> usize {
        match &self.ix {
            IxBuf::Empty => 0,
            IxBuf::Pg { cap, .. } => *cap,
            IxBuf::Rust(v) => v.len(),
        }
    }

    #[inline]
    fn ix_get(&self, idx: usize) -> u32 {
        match &self.ix {
            IxBuf::Empty => 0,
            IxBuf::Pg { ptr, cap } => {
                debug_assert!(idx < *cap);
                // SAFETY: `idx < cap` for live PG-allocated `u32` array.
                unsafe { *ptr.add(idx) }
            }
            IxBuf::Rust(v) => v[idx],
        }
    }

    #[inline]
    fn ix_set(&mut self, idx: usize, val: u32) {
        match &mut self.ix {
            IxBuf::Empty => {}
            IxBuf::Pg { ptr, cap } => {
                debug_assert!(idx < *cap);
                // SAFETY: `idx < cap` for live PG-allocated `u32` array.
                unsafe { *ptr.add(idx) = val };
            }
            IxBuf::Rust(v) => v[idx] = val,
        }
    }

    fn alloc_ix(&mut self, cap: usize) -> Result<(), SiftError> {
        let host = TOUCHED_HOST.with(Cell::get);
        let bytes = cap * size_of::<u32>();
        let new_ix = if let Some(ops) = host {
            // SAFETY: allocates zeroed hash index in `sift_rowlock_txn_cx()`; `cache_room` ran outside borrow.
            let p = unsafe {
                let cx = (ops.txn_cx)();
                host_alloc(cx, bytes, align_of::<u32>(), true).cast::<u32>()
            };
            if p.is_null() {
                return Err(SiftError::Oom {
                    msg: "out of memory allocating row-lock touched index".to_owned(),
                    hint: String::new(),
                });
            }
            IxBuf::Pg { ptr: p, cap }
        } else {
            IxBuf::Rust(vec![0u32; cap])
        };
        let old_ix = core::mem::replace(&mut self.ix, new_ix);
        if let IxBuf::Pg { ptr, .. } = old_ix {
            // SAFETY: `ptr` was allocated by `host_alloc` in `sift_rowlock_txn_cx()`.
            unsafe { host_free(ptr.cast()) };
        }
        Ok(())
    }

    fn trim_storage(&mut self, ntouched: usize) {
        let host = TOUCHED_HOST.with(Cell::get);
        let keep = ntouched.div_ceil(TOUCHED_CHUNK);
        let mut freed = 0usize;
        while self.chunks.len() > keep {
            if let Some(chunk) = self.chunks.pop() {
                freed += TOUCHED_CHUNK * size_of::<TouchedRowSlot>();
                if let ChunkBuf::Pg(p) = chunk {
                    // SAFETY: `p` was allocated in `sift_rowlock_txn_cx()`.
                    unsafe { host_free(p.cast()) };
                }
            }
        }
        if ntouched == 0 {
            if self.chunks.is_empty() {
                let _ = core::mem::take(&mut self.chunks);
            }
            let old_ix = core::mem::take(&mut self.ix);
            match old_ix {
                IxBuf::Pg { ptr, cap } => {
                    freed += cap * size_of::<u32>();
                    // SAFETY: `ptr` was allocated in `sift_rowlock_txn_cx()`.
                    unsafe { host_free(ptr.cast()) };
                }
                IxBuf::Rust(v) => {
                    freed += v.capacity() * size_of::<u32>();
                }
                IxBuf::Empty => {}
            }
        }
        if freed > 0
            && let Some(ops) = host
        {
            // SAFETY: releases freed memory back to OS when threshold met.
            unsafe { (ops.release_os)(freed) };
        }
    }

    fn reset_cx_gone(&mut self) {
        let chunks = core::mem::take(&mut self.chunks);
        for c in chunks {
            if let ChunkBuf::Rust(b) = c {
                drop(b);
            }
        }
        let ix = core::mem::take(&mut self.ix);
        if let IxBuf::Rust(v) = ix {
            drop(v);
        }
    }
}

thread_local! {
    static TOUCHED_HOST: Cell<Option<CTouchedHostOps>> = const { Cell::new(None) };
    static TOUCHED: RefCell<TouchedCore<PgTouchedStorage>> = RefCell::new(TouchedCore::default());
}

/// Registers PG host allocation/budget callbacks for `lock_touched`.
///
/// # Safety
/// `ops` must be null or point to a valid `CTouchedHostOps`.
pub unsafe fn sift_rs_touched_set_host_ops(ops: *const CTouchedHostOps) {
    // SAFETY: caller guarantees `ops` is null or readable.
    let val = unsafe { ops.as_ref() }.copied();
    TOUCHED_HOST.with(|c| c.set(val));
}

/// Invoked from the PG `sift_rowlock_txn_cx()` reset callback when PG deletes the context.
pub fn sift_rs_touched_cx_gone() {
    TOUCHED.with(|cell| cell.borrow_mut().cx_gone());
}

/// Collects staged (`part_id == 0`) TIDs for `loc` into `dst`, returning count written.
pub fn collect_staged_tids_for(loc: RelFileLocator, dst: &mut [u64]) -> u32 {
    TOUCHED.with(|cell| cell.borrow().collect_staged_tids(loc, dst))
}

/// Callback invoked when `sift_rs_touched_add_by` spills `TOUCHED_SPILL_AT` top-level rows.
pub type SpillWriteCb =
    unsafe extern "C" fn(recs: *const CSiftTouched, n: u32, err: *mut SiftErrBuf) -> SiftStatus;

/// Adds `(k, part_id, xid, sub)` to the backend's touched-row table, spilling top-level
/// rows through `spill_cb` when `TOUCHED_SPILL_AT` is reached and `can_spill` is true.
///
/// # Safety
/// `k` and `added_out` must be valid pointers; `err` must be null or writable.
pub unsafe fn sift_rs_touched_add_by(
    k: *const RowLockKey,
    part_id: u64,
    xid: u32,
    sub: u32,
    can_spill: bool,
    spill_cb: Option<SpillWriteCb>,
    added_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `k` is a valid `SiftRowLockKey`.
        let key = unsafe { *k };
        let host = TOUCHED_HOST.with(Cell::get);
        let already = TOUCHED.with(|cell| cell.borrow().lookup(&key, xid).is_some());
        if already {
            if !added_out.is_null() {
                // SAFETY: caller guarantees `added_out` is writable.
                unsafe { *added_out = false };
            }
            return Ok(());
        }
        let spill_batch = if can_spill && spill_cb.is_some() {
            TOUCHED.with(|cell| {
                let mut tbl = cell.borrow_mut();
                if tbl.should_spill(sub) {
                    Some(tbl.take_spill_batch())
                } else {
                    None
                }
            })
        } else {
            None
        };
        if let (Some(batch), Some(cb)) = (spill_batch, spill_cb) {
            let c_batch: Vec<CSiftTouched> = batch
                .iter()
                .copied()
                .map(crate::common::CSiftTouched::from)
                .collect();
            let mut local_eb = SiftErrBuf::zeroed();
            // SAFETY: `cb` wraps PG spill I/O in `SIFT_HOST_TRY` and returns `SiftStatus`.
            let st = unsafe { cb(c_batch.as_ptr(), c_batch.len() as u32, &mut local_eb) };
            if st != SiftStatus::Ok {
                TOUCHED.with(|cell| cell.borrow_mut().restore_spill_batch(batch));
                if !err.is_null() {
                    // SAFETY: caller guarantees `err` is writable.
                    unsafe { *err = local_eb };
                }
                return Err(crate::common::host_err(st, &local_eb));
            }
        }
        if let Some(ops) = host {
            let room_need = TOUCHED.with(|cell| cell.borrow().next_growth_room());
            if room_need > 0 {
                // SAFETY: called outside `TOUCHED` borrow so cache eviction cannot re-enter.
                let _ = unsafe { (ops.cache_room)(room_need) };
            }
        }
        TOUCHED.with(|cell| {
            cell.borrow_mut().insert_unchecked(TouchedSpillRec {
                key,
                part_id,
                xid,
                subxid: sub,
            })
        })?;
        if !added_out.is_null() {
            // SAFETY: caller guarantees `added_out` is writable.
            unsafe { *added_out = true };
        }
        Ok(())
    })
}

/// Removes entry `i`, moving the last entry into slot `i`; returns former index of moved entry or `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_touched_remove(i: u32) -> i32 {
    TOUCHED.with(|cell| {
        let mut tbl = cell.borrow_mut();
        if (i as usize) >= tbl.ntouched {
            return -1;
        }
        tbl.remove(i as usize)
    })
}

/// Releases excess memory once the touched table drains.
#[unsafe(no_mangle)]
pub extern "C" fn sift_touched_trim() {
    TOUCHED.with(|cell| cell.borrow_mut().trim());
}

/// Forgets a single `(k, xid)` entry if present.
///
/// # Safety
/// `k` must be a valid `SiftRowLockKey` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_touched_forget(k: *const RowLockKey, xid: u32) {
    // SAFETY: caller passes a valid `SiftRowLockKey` pointer.
    let Some(key) = (unsafe { k.as_ref() }) else {
        return;
    };
    TOUCHED.with(|cell| {
        let mut tbl = cell.borrow_mut();
        if let Some(pos) = tbl.lookup(key, xid) {
            let _ = tbl.remove(pos);
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_touched_count() -> u32 {
    TOUCHED.with(|cell| cell.borrow().ntouched as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_touched_staged_count() -> u32 {
    TOUCHED.with(|cell| cell.borrow().nstaged)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_touched_at(i: u32) -> CSiftTouched {
    TOUCHED.with(|cell| {
        let tbl = cell.borrow();
        if (i as usize) < tbl.ntouched {
            crate::common::CSiftTouched::from(tbl.rec_at(i as usize))
        } else {
            crate::common::CSiftTouched::default()
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_touched_key(i: u32) -> RowLockKey {
    TOUCHED.with(|cell| {
        let tbl = cell.borrow();
        if (i as usize) < tbl.ntouched {
            tbl.key_of(tbl.row_at(i as usize))
        } else {
            RowLockKey::default()
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_touched_sub_first(sub: u32) -> i32 {
    TOUCHED.with(|cell| {
        let tbl = cell.borrow();
        tbl.find_sub(sub).map(|p| tbl.subs[p].head).unwrap_or(-1)
    })
}

/// Returns a host-allocated (`palloc`) array of indices in descending order for rows of
/// `(loc, part_id)` held by `sub`, or null when none.
///
/// # Safety
/// `loc` and `n_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_touched_sub_of(
    loc: *const RelFileLocator,
    part_id: u64,
    sub: u32,
    n_out: *mut u32,
) -> *mut u32 {
    // SAFETY: caller guarantees `loc` is valid when non-null and `n_out` is writable.
    unsafe {
        if !n_out.is_null() {
            *n_out = 0;
        }
        let Some(&loc_ref) = loc.as_ref() else {
            return ptr::null_mut();
        };
        let indices = TOUCHED.with(|cell| cell.borrow().collect_sub_of(loc_ref, part_id, sub));
        if indices.is_empty() {
            return ptr::null_mut();
        }
        let buf = host_alloc(ptr::null_mut(), indices.len() * 4, 4, false).cast::<u32>();
        if buf.is_null() {
            return ptr::null_mut();
        }
        ptr::copy_nonoverlapping(indices.as_ptr(), buf, indices.len());
        if !n_out.is_null() {
            *n_out = indices.len() as u32;
        }
        buf
    }
}

/// Callback type matching `void (*retag)(const SiftTouched *, SubTransactionId)`.
pub type RetagCb = unsafe extern "C" fn(t: *const CSiftTouched, parent: u32);

/// Promotes all touched entries of `sub` to `parent`, invoking `retag` for each entry.
///
/// # Safety
/// `retag` must not longjmp across Rust frames.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_touched_promote(sub: u32, parent: u32, retag: Option<RetagCb>) {
    let entries = TOUCHED.with(|cell| cell.borrow_mut().promote_sub(sub, parent));
    if let Some(cb) = retag {
        for rec in entries {
            let crec = crate::common::CSiftTouched::from(rec);
            // SAFETY: caller guarantees `retag` does not longjmp.
            unsafe { cb(&crec, parent) };
        }
    }
}

/// Closes an empty subtransaction list on subxact abort.
#[unsafe(no_mangle)]
pub extern "C" fn sift_touched_sub_close(sub: u32) {
    TOUCHED.with(|cell| cell.borrow_mut().sub_close(sub));
}

/// Clears all touched-row state at transaction end.
#[unsafe(no_mangle)]
pub extern "C" fn sift_touched_reset() {
    TOUCHED.with(|cell| cell.borrow_mut().reset());
}
