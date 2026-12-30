#![cfg(all(feature = "host-pg", feature = "testing"))]

use core::{cell::Cell, ffi::c_void, ptr};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::{self, PgMemCtx};
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

thread_local! {
    static FAIL: Cell<bool> = const { Cell::new(false) };
    static LIVE: Cell<usize> = const { Cell::new(0) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sift_pg_try_call(
    thunk: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if FAIL.replace(false) {
        // SAFETY: the host provides an exclusive error slot.
        unsafe { (*err).set(SiftStatus::ErrInvalidParam, "failed", "", "") };
        return SiftStatus::ErrInvalidParam;
    }
    // SAFETY: the thunk's exclusive state is live for this invocation.
    unsafe { thunk(arg) };
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_alloc(
    _: *mut HostMemCtx,
    _: *mut c_void,
    bytes: usize,
    align: usize,
    zero: bool,
    _: *mut SiftErrBuf,
) -> *mut u8 {
    assert!(bytes <= 128 && align <= 64);
    LIVE.set(LIVE.get() + 1);
    let layout = Layout::from_size_align(128, 64).unwrap();
    // SAFETY: the fixed layout covers every test allocation.
    unsafe {
        if zero {
            alloc_zeroed(layout)
        } else {
            alloc(layout)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sift_host_free(p: *mut u8) {
    LIVE.set(LIVE.get() - 1);
    // SAFETY: each test allocation uses this layout and is freed once.
    unsafe { dealloc(p, Layout::from_size_align(128, 64).unwrap()) }
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_pg_mcxt_delete(_: *mut HostMemCtx, _: *mut SiftErrBuf) -> SiftStatus {
    assert_eq!(LIVE.get(), 0);
    SiftStatus::Ok
}

#[test]
fn owned_allocations_release_before_context_and_on_errors() {
    let mut slot = 0u8;
    // SAFETY: the test host treats this live slot as an opaque context.
    let cx = unsafe { PgMemCtx::from_raw(ptr::from_mut(&mut slot).cast()) }.unwrap();
    let mut value = cx.boxed(String::from("abc")).unwrap();
    value.push('d');
    assert_eq!(&*value, "abcd");
    let mut slice = cx.copy_slice(&[1, 2, 3]).unwrap();
    slice[1] = 4;
    assert_eq!(&*slice, &[1, 4, 3]);
    assert!(cx.copy_slice::<u8>(&[]).unwrap().is_empty());
    assert_eq!(*pg::alloc_val_in::<u64>(&cx).unwrap(), 0);
    assert_eq!(&*pg::alloc_slice_in::<u32>(&cx, 2).unwrap(), &[0, 0]);
    assert!(pg::alloc_slice_in::<u64>(&cx, usize::MAX).is_err());
    FAIL.set(true);
    assert!(cx.boxed(String::from("error")).is_err());
    assert_eq!(LIVE.get(), 2);
}

#[test]
fn copied_slices_stay_live_for_their_context() {
    let copy = pg::palloc_copy_in_checked(ptr::null_mut(), &[7u64, 8]).unwrap();
    assert_eq!(LIVE.get(), 1);
    // SAFETY: the copy holds two initialized values and is freed once.
    unsafe {
        assert_eq!(core::slice::from_raw_parts(copy, 2), &[7, 8]);
        sift_host_free(copy.cast());
    }
    assert!(!pg::palloc_copy_in_checked::<u64>(ptr::null_mut(), &[]).unwrap().is_null());
}

use pg::{
    BufferLock,
    scope::{Backend, BufferPin},
};
use sift_abi::{
    HostRel, HostSnap,
    handles::{ErrorContextCallback, ResourceOwnerData},
};

#[unsafe(no_mangle)]
static mut CurrentResourceOwner: *mut ResourceOwnerData = ptr::null_mut();
#[unsafe(no_mangle)]
static mut CurrentMemoryContext: *mut HostMemCtx = ptr::null_mut();
#[unsafe(no_mangle)]
static mut error_context_stack: *mut ErrorContextCallback = ptr::null_mut();

thread_local! {
    static EVENTS: std::cell::RefCell<Vec<i32>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn event(id: i32) {
    EVENTS.with_borrow_mut(|events| events.push(id));
}

#[unsafe(no_mangle)]
extern "C" fn relation_open(_: u32, mode: i32) -> *mut HostRel {
    event(10 + mode);
    ptr::dangling_mut()
}
#[unsafe(no_mangle)]
extern "C" fn relation_close(_: *mut HostRel, mode: i32) {
    event(-10 - mode);
}
#[unsafe(no_mangle)]
extern "C" fn table_close(_: *mut HostRel, _: i32) {
    event(100);
}
#[unsafe(no_mangle)]
extern "C" fn index_close(_: *mut HostRel, _: i32) {
    event(101);
}
#[unsafe(no_mangle)]
extern "C" fn GetTransactionSnapshot() -> *mut HostSnap {
    ptr::dangling_mut()
}
#[unsafe(no_mangle)]
extern "C" fn RegisterSnapshot(snap: *mut HostSnap) -> *mut HostSnap {
    event(20);
    snap
}
#[unsafe(no_mangle)]
extern "C" fn UnregisterSnapshot(_: *mut HostSnap) {
    event(-20);
}
#[unsafe(no_mangle)]
extern "C" fn PushActiveSnapshot(_: *mut HostSnap) {
    event(30);
}
#[unsafe(no_mangle)]
extern "C" fn PopActiveSnapshot() {
    event(-30);
}
#[unsafe(no_mangle)]
extern "C" fn sift_pg_lock_buffer(_: i32, mode: i32) {
    event(mode);
}
#[unsafe(no_mangle)]
extern "C" fn ReleaseBuffer(id: i32) {
    event(-id);
}

#[test]
fn scopes_balance_acquisitions_and_restore_globals() {
    // SAFETY: only this test accesses the isolated backend globals and stub resources.
    unsafe {
        let api = pg::scope::SnapshotApi::new(
            GetTransactionSnapshot,
            RegisterSnapshot,
            PushActiveSnapshot,
            PopActiveSnapshot,
        );
        Backend::run(|backend| {
            CurrentResourceOwner = ptr::dangling_mut();
            CurrentMemoryContext = ptr::dangling_mut();
            error_context_stack = ptr::dangling_mut();
            backend
                .with_relation(42, |rel| {
                    assert!(!rel.as_ptr().is_null());
                    backend
                        .with_snapshot(&api, |snap| {
                            snap.with_active(|| {
                                snap.with_active(|| {
                                    FAIL.set(true);
                                    assert!(snap.with_active(|| ()).is_err());
                                })
                                .unwrap();
                            })
                            .unwrap();
                        })
                        .unwrap();
                })
                .unwrap();
            FAIL.set(true);
            assert!(backend.with_relation(42, |_| ()).is_err());
            FAIL.set(true);
            assert!(backend.with_snapshot(&api, |_| ()).is_err());
        });
        assert!(CurrentResourceOwner.is_null());
        assert!(CurrentMemoryContext.is_null());
        assert!(error_context_stack.is_null());
    }
    assert_eq!(EVENTS.take(), [11, 20, 30, 30, -30, -30, -20, -11]);
}

#[test]
fn failed_lock_does_not_unlock_and_unwind_releases_pin_last() {
    let result = std::panic::catch_unwind(|| {
        // SAFETY: the test grants one unlocked pin for the duration of the closure.
        unsafe {
            BufferPin::with_pin(7, |pin| {
                assert!(pin.with_lock(BufferLock::UNLOCK, |_| ()).is_err());
                FAIL.set(true);
                assert!(pin.with_lock(BufferLock::SHARE, |_| ()).is_err());
                pin.with_lock(BufferLock::SHARE, |p| assert_eq!(p.id(), 7))
                    .unwrap();
                pin.with_lock(BufferLock::EXCLUSIVE, |_| panic!("stop"))
                    .unwrap();
            });
        }
    });
    assert!(result.is_err());
    assert_eq!(EVENTS.take(), [1, 0, 2, 0, -7]);
}
