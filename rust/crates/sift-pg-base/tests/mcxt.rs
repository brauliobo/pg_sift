#![cfg(all(feature = "host-pg", feature = "testing"))]

#[path = "common/no_report.rs"]
mod no_report;

use core::{
    cell::{Cell, RefCell},
    ffi::c_void,
    ptr,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::entry::{CallScope, FromPgSlice};
use sift_pg_base::pg::{McxtOps, McxtRef, PgBox, PgMemCtx, PgOwned, PgSlice, PgVec, guard, mcxt_current, pg_try_call};
use sift_pg_base::zero::FromZeros;
use std::{
    alloc::{Layout, alloc, alloc_zeroed, dealloc},
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    sync::{Mutex, PoisonError},
};

type Release = unsafe extern "C" fn(*mut c_void);

struct Chunk {
    context: *mut HostMemCtx,
    ptr: *mut u8,
    layout: Layout,
}

thread_local! {
    static CHUNKS: RefCell<Vec<Chunk>> = const { RefCell::new(Vec::new()) };
    static CALLBACKS: RefCell<Vec<(*mut HostMemCtx, Release, *mut c_void)>> = const { RefCell::new(Vec::new()) };
    static FAIL_ALLOC: Cell<bool> = const { Cell::new(false) };
    static FAIL_TRY: Cell<bool> = const { Cell::new(false) };
    static FAIL_REGISTER: Cell<bool> = const { Cell::new(false) };
    static DELETED: Cell<usize> = const { Cell::new(0) };
}

/// The current context is one symbol for the whole program, as in PostgreSQL: tests that have a context take turns.
static ONE_CONTEXT: Mutex<()> = Mutex::new(());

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
    let ptr = unsafe { if zero { alloc_zeroed(layout) } else { alloc(layout) } };
    CHUNKS.with_borrow_mut(|all| {
        all.push(Chunk { context, ptr, layout });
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
extern "C" fn sift_host_realloc(old: *mut u8, _: *mut c_void, bytes: usize, err: *mut SiftErrBuf) -> *mut u8 {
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
extern "C" fn sift_host_mcxt_register_cb(
    context: *mut HostMemCtx,
    release: Release,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if FAIL_REGISTER.replace(false) {
        return fail(err);
    }
    CALLBACKS.with_borrow_mut(|all| all.push((context, release, arg)));
    SiftStatus::Ok
}

/// Runs `body` as `sift_guard` does when no error is raised.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn sift_guard(
    body: unsafe extern "C-unwind" fn(*mut c_void),
    arg: *mut c_void,
    _: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: the guard passes a body with its own live argument.
    unsafe { body(arg) };
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
extern "C" fn MemoryContextReset(context: *mut HostMemCtx) {
    let pop = || {
        CALLBACKS.with_borrow_mut(|all| {
            let at = all.iter().rposition(|(owner, ..)| *owner == context)?;
            Some(all.remove(at))
        })
    };
    while let Some((_, release, arg)) = pop() {
        // SAFETY: the callback stays live until the chunks below are released.
        unsafe { release(arg) };
    }
    CHUNKS.with_borrow_mut(|all| {
        all.retain(|chunk| {
            let keep = chunk.context != context;
            if !keep {
                release(chunk);
            }
            keep
        });
    });
}

#[unsafe(no_mangle)]
extern "C" fn MemoryContextDelete(context: *mut HostMemCtx) {
    DELETED.set(DELETED.get() + 1);
    MemoryContextReset(context);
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
    let _turn = ONE_CONTEXT.lock().unwrap_or_else(PoisonError::into_inner);
    let mut slot = 0u8;
    // SAFETY: the host treats the live slot as an opaque context that only this owner uses.
    let mut context = unsafe { PgMemCtx::from_owned(ptr::from_mut(&mut slot).cast()) }.unwrap();
    let result = body(&mut context);
    let before = DELETED.get();
    drop(context);
    assert_eq!(DELETED.get(), before + 1);
    assert_eq!(CHUNKS.with_borrow(Vec::len), 0);
    result
}

fn current() -> *mut HostMemCtx {
    // SAFETY: only the test whose turn it is reads or sets the context.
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
fn context_allocations_live_until_reset() {
    with_context(|context| {
        fn keep<'cx>(cx: McxtRef<'cx>) -> (&'cx mut u64, &'cx mut [u16], &'cx mut [u32]) {
            (cx.alloc(7).unwrap(), cx.alloc_slice(&[5, 6]).unwrap(), cx.alloc_zeroed_slice(3).unwrap())
        }
        let (value, copy, zeroed) = keep(context.mcxt());
        *value += 1;
        zeroed[1] = 4;
        assert_eq!((*value, &*copy, &*zeroed), (8, &[5, 6][..], &[0, 4, 0][..]));
        assert_eq!(chunks_in(context.mcxt()), 3);
        context.reset().unwrap();
        assert_eq!(chunks_in(context.mcxt()), 0);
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
        assert_eq!((vec.capacity(), chunks_in(cx), chunks_in(other)), (128, 1, 0));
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
fn counted_array_matches_c_and_leaves_copies_alone() {
    #[repr(C)]
    struct CPair {
        count: i32,
        items: *const u16,
    }
    with_context(|context| {
        let cx = context.mcxt();
        let empty = CountedArray::<u16>::new_zeroed();
        assert_eq!((&*empty, empty.count()), (&[][..], 0));
        let mut grown = empty;
        // SAFETY: nothing reads the arrays after the context ends.
        unsafe {
            grown.push(cx, 7).unwrap();
            let shared = grown;
            grown.push(cx, 8).unwrap();
            assert_eq!((&*shared, &*grown), (&[7][..], &[7, 8][..]));
            for value in 9..15 {
                grown.push(cx, value).unwrap();
            }
            let full = grown;
            FAIL_ALLOC.set(true);
            assert!(grown.push(cx, 15).is_err());
            grown.push(cx, 15).unwrap();
            assert_eq!((&*full, full.len()), (&[7, 8, 9, 10, 11, 12, 13, 14][..], 8));
        }
        assert_eq!(&*grown, &[7, 8, 9, 10, 11, 12, 13, 14, 15]);
        assert_eq!((size_of::<CountedArray<u16>>(), align_of::<CountedArray<u16>>()), (size_of::<CPair>(), 8));
        assert_eq!(
            (
                size_of::<sift_pg_base::abi::counted::BorrowedCountedArray<'_, u16>>(),
                align_of::<sift_pg_base::abi::counted::BorrowedCountedArray<'_, u16>>(),
            ),
            (size_of::<CPair>(), 8)
        );
        let borrowed = sift_pg_base::abi::counted::BorrowedCountedArray::from_slice(&[3u16, 4]).unwrap();
        assert_eq!((&*borrowed, borrowed.count()), (&[3u16, 4][..], 2));
        // SAFETY: `cx` outlives `copied` within `with_context`.
        let copied = unsafe { CountedArray::copy_in(cx, &[5u16, 6, 7]) }.unwrap();
        assert_eq!((&*copied, copied.count()), (&[5u16, 6, 7][..], 3));
        // SAFETY: both types hold an int and then a pointer.
        let pair = unsafe { &*ptr::from_ref(&grown).cast::<CPair>() };
        assert_eq!((pair.count, pair.items), (9, grown.as_ptr()));
    });
}

#[test]
fn an_array_counted_wrong_by_c_is_refused() {
    #[repr(C)]
    struct CPair {
        count: i32,
        items: *const u16,
    }
    let items = [7u16, 8];
    for (count, items, valid) in [
        (2, items.as_ptr(), true),
        (0, ptr::null(), true),
        (0, items.as_ptr(), true),
        (-1, items.as_ptr(), false),
        (i32::MIN, ptr::null(), false),
        (2, ptr::null(), false),
    ] {
        let pair = CPair { count, items };
        // SAFETY: both types hold an int and then a pointer.
        let array = unsafe { &*ptr::from_ref(&pair).cast::<CountedArray<u16>>() };
        assert_eq!(array.check().is_ok(), valid, "{count}");
    }
}

#[test]
fn switch_restores_on_return_error_and_unwind() {
    with_context(|context| {
        let entry = current();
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
                let failed = unsafe { pg_try_call(|| CurrentMemoryContext = ptr::without_provenance_mut(8)) };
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

#[test]
fn owned_state_drops_once_with_its_context() {
    struct UsesGuard(Rc<Cell<Option<bool>>>);
    impl Drop for UsesGuard {
        fn drop(&mut self) {
            self.0.set(Some(guard(|| ()).is_ok()));
        }
    }
    let shared = Rc::new(());
    let refused = Rc::new(Cell::new(None));
    with_context(|context| {
        let opaque = context.mcxt().own(Rc::clone(&shared)).unwrap().as_opaque();
        // SAFETY: the state is live and not borrowed.
        unsafe {
            assert!(PgOwned::<u64>::from_opaque(opaque).is_err());
            assert!(PgOwned::<u64>::from_opaque(ptr::null_mut()).is_err());
            let mut state = PgOwned::<Rc<()>>::from_opaque(opaque).unwrap();
            assert!(Rc::ptr_eq(state.get().unwrap(), &shared));
        }
        assert_eq!(Rc::strong_count(&shared), 2);
        context.reset().unwrap();
        assert_eq!(Rc::strong_count(&shared), 1);

        let state = context.mcxt().own(Rc::clone(&shared)).unwrap();
        let opaque = state.as_opaque();
        drop(state.take());
        assert_eq!(Rc::strong_count(&shared), 1);
        // SAFETY: the chunk is live, and `take` ended the only borrow.
        assert!(unsafe { PgOwned::<Rc<()>>::from_opaque(opaque) }.unwrap().get().is_none());

        context.mcxt().own(UsesGuard(Rc::clone(&refused))).unwrap();
        FAIL_ALLOC.set(true);
        assert!(context.mcxt().own(Rc::clone(&shared)).is_err());
        assert_eq!(Rc::strong_count(&shared), 1);
    });
    assert_eq!(refused.get(), Some(false));
    assert!(guard(|| ()).is_ok());
    drop(UsesGuard(Rc::clone(&refused)));
    assert_eq!(refused.get(), Some(true));
}

#[test]
fn a_resource_is_not_taken_when_its_release_cannot_be_registered() {
    unsafe extern "C" fn give_back(held: *mut c_void) {
        // SAFETY: the counter outlives the context.
        unsafe { (*held.cast::<Cell<i32>>()).update(|held| held - 1) }
    }
    let held = Cell::new(0);
    let shared = Rc::new(());
    with_context(|context| {
        let take = || {
            // SAFETY: as above.
            unsafe { context.mcxt().on_reset(give_back, (&raw const held).cast_mut().cast()) }?;
            held.set(held.get() + 1);
            Ok::<_, sift_host::SiftError>(())
        };
        FAIL_REGISTER.set(true);
        assert!(take().is_err());
        assert_eq!(held.get(), 0);
        FAIL_REGISTER.set(true);
        assert!(context.mcxt().own(Rc::clone(&shared)).is_err());
        assert_eq!(Rc::strong_count(&shared), 1);
        take().unwrap();
        assert_eq!(held.get(), 1);
        context.reset().unwrap();
        assert_eq!(held.get(), 0);
    });
    assert_eq!(held.get(), 0);
}

#[test]
fn a_pointer_and_a_count_become_one_slice() {
    let mut values = [1, 2, 3];
    let (first, none, call) = (values.as_mut_ptr(), ptr::null_mut::<i32>(), CallScope::default());
    // SAFETY: the array holds at least as many values as each accepted count.
    unsafe {
        assert_eq!(<&[i32]>::from_pg(first, 2, &call).unwrap(), [1, 2]);
        assert_eq!(<Option<&[i32]>>::from_pg(first, 3, &call).unwrap(), Some(&[1, 2, 3][..]));
        <&mut [i32]>::from_pg(first, 3, &call).unwrap()[2] = 9;
        assert!(<&[i32]>::from_pg(none, 0, &call).unwrap().is_empty());
        assert!(<&mut [i32]>::from_pg(none, 0, &call).unwrap().is_empty());
        assert_eq!(<Option<&[i32]>>::from_pg(none, 4, &call).unwrap(), None);
        for (at, count) in [(none, 1), (first, -1)] {
            assert!(<&[i32]>::from_pg(at, count, &call).is_err());
            assert!(<&mut [i32]>::from_pg(at, count, &call).is_err());
        }
        assert!(<Option<&[i32]>>::from_pg(first, -1, &call).is_err());
    }
    assert_eq!(values, [1, 2, 9]);
}

#[test]
fn failed_scan_allocation_stops_before_initialization() {
    with_context(|context| {
        let cx = context.mcxt();
        FAIL_ALLOC.set(true);
        let mut initialized = false;
        let result = (|| {
            let _cursor = sift_pg_base::pg::gateway::palloc_aligned_in_checked(cx.as_ptr(), 128, 8, true)?;
            initialized = true;
            Ok(())
        })();
        assert_eq!(result, Err(sift_host::SiftError::oom("failed", "")));
        assert!(!initialized);
        assert_eq!(chunks_in(cx), 0);
    });
}
