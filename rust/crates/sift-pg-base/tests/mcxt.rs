#![cfg(all(feature = "host-pg", feature = "testing"))]

use core::{
    cell::{Cell, RefCell},
    ffi::c_void,
    ptr,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::{McxtRef, PgBox, PgMemCtx, PgSlice, PgVec, mcxt_current, pg_try_call};
use std::{
    alloc::{Layout, alloc, alloc_zeroed, dealloc},
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
};

struct Chunk {
    context: *mut HostMemCtx,
    ptr: *mut u8,
    layout: Layout,
}

thread_local! {
    static CHUNKS: RefCell<Vec<Chunk>> = const { RefCell::new(Vec::new()) };
    static FAIL_ALLOC: Cell<bool> = const { Cell::new(false) };
    static FAIL_TRY: Cell<bool> = const { Cell::new(false) };
    static DELETED: Cell<usize> = const { Cell::new(0) };
}

#[unsafe(no_mangle)]
static mut CurrentMemoryContext: *mut HostMemCtx = ptr::null_mut();

fn release(chunk: &Chunk) {
    // SAFETY: the registry holds each live chunk once, with its own layout.
    unsafe { dealloc(chunk.ptr, chunk.layout) }
}

fn chunks_in(context: McxtRef<'_>) -> usize {
    CHUNKS.with_borrow(|all| all.iter().filter(|c| c.context == context.as_ptr()).count())
}

fn fail(err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: the caller of the host stub provides an exclusive error slot.
    unsafe { (*err).set(SiftStatus::ErrOom, "failed", "", "") };
    SiftStatus::ErrOom
}

fn host_alloc(context: *mut HostMemCtx, bytes: usize, align: usize, zero: bool) -> *mut u8 {
    let layout = Layout::from_size_align(bytes, align.max(8)).unwrap();
    // SAFETY: the host never asks for an empty chunk.
    let ptr = unsafe {
        if zero {
            alloc_zeroed(layout)
        } else {
            alloc(layout)
        }
    };
    CHUNKS.with_borrow_mut(|all| {
        all.push(Chunk {
            context,
            ptr,
            layout,
        });
    });
    ptr
}

fn take_chunk(ptr: *mut u8) -> Chunk {
    CHUNKS.with_borrow_mut(|all| {
        let at = all.iter().position(|c| c.ptr == ptr).expect("live chunk");
        all.swap_remove(at)
    })
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_alloc(
    context: *mut HostMemCtx,
    _: *mut c_void,
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut u8 {
    if FAIL_ALLOC.replace(false) {
        fail(err);
        return ptr::null_mut();
    }
    host_alloc(context, bytes, align, zero)
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_realloc(
    old: *mut u8,
    _: *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut u8 {
    if FAIL_ALLOC.replace(false) {
        fail(err);
        return ptr::null_mut();
    }
    let chunk = take_chunk(old);
    let new = host_alloc(chunk.context, bytes, chunk.layout.align(), false);
    // SAFETY: both chunks are live and distinct, and the copy stays within the shorter one.
    unsafe { new.copy_from_nonoverlapping(old, chunk.layout.size().min(bytes)) };
    release(&chunk);
    new
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_free(ptr: *mut u8) {
    if !ptr.is_null() {
        release(&take_chunk(ptr));
    }
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_pg_mcxt_reset(context: *mut HostMemCtx, _: *mut SiftErrBuf) -> SiftStatus {
    CHUNKS.with_borrow_mut(|all| {
        all.retain(|chunk| {
            let keep = chunk.context != context;
            if !keep {
                release(chunk);
            }
            keep
        });
    });
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_pg_mcxt_delete(
    context: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    DELETED.set(DELETED.get() + 1);
    sift_host_pg_mcxt_reset(context, err)
}

/// Restores the entry context on error, as `PG_TRY` with a quiet catch does.
#[unsafe(no_mangle)]
unsafe extern "C" fn sift_pg_try_call(
    thunk: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: tests own the thread's current context, and the thunk's state is live for this call.
    unsafe {
        let entered = CurrentMemoryContext;
        thunk(arg);
        if FAIL_TRY.replace(false) {
            CurrentMemoryContext = entered;
            return fail(err);
        }
    }
    SiftStatus::Ok
}

fn with_context<R>(body: impl FnOnce(&mut PgMemCtx<'_>) -> R) -> R {
    let mut slot = 0u8;
    // SAFETY: the host treats the live slot as an opaque context that only this owner uses.
    let mut context = unsafe { PgMemCtx::from_raw(ptr::from_mut(&mut slot).cast()) }.unwrap();
    let result = body(&mut context);
    let before = DELETED.get();
    drop(context);
    assert_eq!(DELETED.get(), before + 1);
    assert_eq!(CHUNKS.with_borrow(Vec::len), 0);
    result
}

fn current() -> *mut HostMemCtx {
    // SAFETY: each test thread reads its context between complete scopes.
    unsafe { mcxt_current() }
}

#[test]
fn owned_values_drop_once_and_free_their_chunk() {
    let shared = Rc::new(());
    with_context(|context| {
        let cx = context.mcxt();
        let mut value = cx.boxed(String::from("abc")).unwrap();
        value.push('d');
        assert_eq!(&*value, "abcd");
        let held = cx.boxed(Rc::clone(&shared)).unwrap();
        assert_eq!(Rc::strong_count(&shared), 2);
        drop(held);
        assert_eq!(Rc::strong_count(&shared), 1);
        assert_eq!(chunks_in(cx), 1);

        let mut copied = cx.copy_slice(&[1, 2, 3]).unwrap();
        copied[1] = 4;
        assert_eq!(&*copied, &[1, 4, 3]);
        assert!(cx.copy_slice::<u8>(&[]).unwrap().is_empty());
        assert_eq!(*cx.zeroed::<u64>().unwrap(), 0);
        assert_eq!(&*cx.zeroed_slice::<u32>(2).unwrap(), &[0, 0]);
        assert!(cx.zeroed_slice::<u64>(usize::MAX).is_err());

        FAIL_ALLOC.set(true);
        assert!(cx.boxed(Rc::clone(&shared)).is_err());
        assert_eq!(Rc::strong_count(&shared), 1);
    });
}

#[test]
fn raw_round_trip_keeps_one_owner() {
    with_context(|context| {
        let cx = context.mcxt();
        let raw: *mut [u16] = cx.copy_slice(&[5u16, 6]).unwrap().into_raw();
        assert_eq!(chunks_in(cx), 1);
        // SAFETY: into_raw released the only owner of this live chunk.
        let owned: PgSlice<'_, u16> = unsafe { PgBox::from_raw(raw) }.unwrap();
        assert_eq!(&*owned, &[5, 6]);
        drop(owned);
        assert_eq!(chunks_in(cx), 0);
        // SAFETY: null owns nothing.
        assert!(unsafe { PgBox::<u64>::from_raw(ptr::null_mut()) }.is_none());
    });
}

#[test]
fn abandoned_owners_are_reclaimed_by_reset() {
    with_context(|context| {
        let cx = context.mcxt();
        let leaked = cx.zeroed_slice::<u32>(4).unwrap().leak();
        leaked[3] = 9;
        assert_eq!(leaked, &[0, 0, 0, 9]);
        core::mem::forget(cx.boxed(7u64).unwrap());
        let mut skipped = PgVec::new_in(cx);
        skipped.push(1u8).unwrap();
        core::mem::forget(skipped);
        assert_eq!(chunks_in(cx), 3);
        context.reset().unwrap();
        assert_eq!(chunks_in(context.mcxt()), 0);
        assert_eq!(*context.mcxt().boxed(3u8).unwrap(), 3);
    });
}

#[test]
fn vector_grows_in_its_own_context() {
    with_context(|context| {
        let mut other = 0u8;
        // SAFETY: the host treats the live slot as an opaque context.
        let other = unsafe { McxtRef::from_raw(ptr::from_mut(&mut other).cast()) };
        let cx = context.mcxt();
        let mut vec = PgVec::new_in(cx);
        assert_eq!((vec.capacity(), chunks_in(cx)), (0, 0));
        other.switch(|| {
            for i in 0..100u32 {
                vec.push(i).unwrap();
            }
        });
        assert_eq!(
            (vec.capacity(), chunks_in(cx), chunks_in(other)),
            (128, 1, 0)
        );
        vec.extend_from_slice(&[7; 28]).unwrap();
        assert_eq!(vec.capacity(), 128);
        vec[0] = 5;
        assert_eq!((vec[0], vec[99], vec[127]), (5, 99, 7));

        FAIL_ALLOC.set(true);
        assert!(vec.push(1).is_err());
        assert!(vec.reserve(usize::MAX).is_err());
        assert_eq!((vec.len(), vec[99]), (128, 99));
        assert_eq!(vec.into_slice().unwrap().len(), 128);
        assert_eq!(chunks_in(cx), 0);
    });
}

#[test]
fn vector_drops_each_value_once() {
    #[repr(align(64))]
    struct Wide(Rc<()>);
    let shared = Rc::new(());
    with_context(|context| {
        let cx = context.mcxt();
        let mut vec = PgVec::with_capacity_in(cx, 1).unwrap();
        for _ in 0..5 {
            vec.push(Wide(Rc::clone(&shared))).unwrap();
            assert!(ptr::from_ref(&vec[0]).is_aligned());
        }
        assert_eq!(Rc::strong_count(&vec[4].0), 6);
        vec.clear();
        assert_eq!((Rc::strong_count(&shared), chunks_in(cx)), (1, 1));
        vec.push(Wide(Rc::clone(&shared))).unwrap();
        let slice = vec.into_slice().unwrap();
        assert_eq!((slice.len(), Rc::strong_count(&shared)), (1, 2));
        drop(slice);
        assert_eq!(Rc::strong_count(&shared), 1);

        let mut units = PgVec::new_in(cx);
        for _ in 0..9 {
            units.push(()).unwrap();
        }
        assert_eq!(units.len(), 9);
        assert!(PgVec::<u8>::new_in(cx).into_slice().unwrap().is_empty());
    });
}

#[test]
fn switch_restores_on_return_error_and_unwind() {
    let entry = current();
    with_context(|context| {
        let mut nested = 0u8;
        // SAFETY: the host treats the live slot as an opaque context.
        let nested = unsafe { McxtRef::from_raw(ptr::from_mut(&mut nested).cast()) };
        let cx = context.mcxt();
        cx.switch(|| {
            assert_eq!(current(), cx.as_ptr());
            // SAFETY: the selected context outlives this scope.
            let here = unsafe { McxtRef::from_raw(ptr::null_mut()) };
            nested.switch(|| {
                assert_eq!(current(), nested.as_ptr());
                assert_eq!(here.as_ptr(), cx.as_ptr());
                assert_eq!(*here.boxed(1u8).unwrap(), 1);
                FAIL_TRY.set(true);
                // SAFETY: the thunk owns no value with a destructor.
                let failed = unsafe {
                    pg_try_call(|| CurrentMemoryContext = ptr::without_provenance_mut(8))
                };
                assert!(failed.is_err());
                assert_eq!(current(), nested.as_ptr());
            });
            assert_eq!(current(), cx.as_ptr());
            let panicked = catch_unwind(AssertUnwindSafe(|| nested.switch(|| panic!("stop"))));
            assert!(panicked.is_err());
            assert_eq!(current(), cx.as_ptr());
        });
        assert_eq!(current(), entry);
    });
}
