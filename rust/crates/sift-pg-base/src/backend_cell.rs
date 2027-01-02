//! Zero-TLS static storage for single-threaded PostgreSQL backend state.
//!
//! Production PostgreSQL backends are single-threaded processes: worker pthreads
//! spawned by `sift_par_pool` never invoke PG planner, catalog, relcache, GUC,
//! MemoryContext, or SQL-entry code. Under `host-pg` (without `testing`),
//! [`PgBackendCell`] and [`PgBackendLazy`] store backend state in direct static
//! memory, eliminating dynamic TLS descriptor lookups, lazy TLS destructors,
//! and `LocalKey::with` monomorphizations. Under `testing` or
//! non-`host-pg` (`host-embed`) or debug assertions, [`crate::pg_backend_local!`]
//! expands to [`PgBackendTls`], so multi-threaded unit tests and TSan stay
//! race-free and a pool worker that uses backend state fails. Debug assertions
//! cover the unit tests, which get `host-pg` without `testing` when crates build
//! together.

use core::cell::{Cell, OnceCell, RefCell, UnsafeCell};
use core::convert::Infallible;
use core::fmt;
use std::thread::LocalKey;

/// Direct static cell for `const`-initialized single-threaded PG backend state.
#[repr(transparent)]
pub struct PgBackendCell<T>(T);

// SAFETY: Production PostgreSQL backends are single-threaded; `testing`,
// `host-embed` and debug builds expand `pg_backend_local!` to `std::thread_local!`.
unsafe impl<T> Sync for PgBackendCell<T> {}

impl<T> PgBackendCell<T> {
    /// Creates a new backend cell from a `const`-initialized inner value.
    #[inline]
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// Passes a shared reference to the inner value to `f`.
    #[inline]
    pub fn with<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&T) -> R,
    {
        f(&self.0)
    }

    /// Infallible mirror of `std::thread::LocalKey::try_with`.
    #[inline]
    pub fn try_with<F, R>(&self, f: F) -> Result<R, Infallible>
    where
        F: FnOnce(&T) -> R,
    {
        Ok(f(&self.0))
    }
}

impl<T: Copy> PgBackendCell<Cell<T>> {
    /// Returns a copy of the contained value.
    #[inline]
    pub fn get(&self) -> T {
        self.0.get()
    }
}

impl<T> PgBackendCell<Cell<T>> {
    /// Sets the contained value.
    #[inline]
    pub fn set(&self, value: T) {
        self.0.set(value);
    }

    /// Replaces the contained value, returning the previous value.
    #[inline]
    pub fn replace(&self, value: T) -> T {
        self.0.replace(value)
    }

    /// Takes the contained value, leaving `Default::default()` in its place.
    #[inline]
    pub fn take(&self) -> T
    where
        T: Default,
    {
        self.0.take()
    }
}

impl<T> PgBackendCell<RefCell<T>> {
    /// Immutably borrows the wrapped value and passes it to `f`.
    #[inline]
    pub fn with_borrow<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&T) -> R,
    {
        f(&self.0.borrow())
    }

    /// Mutably borrows the wrapped value and passes it to `f`.
    #[inline]
    pub fn with_borrow_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut T) -> R,
    {
        f(&mut self.0.borrow_mut())
    }

    /// Overwrites the wrapped value.
    #[inline]
    pub fn set(&self, value: T) {
        *self.0.borrow_mut() = value;
    }

    /// Replaces the wrapped value, returning the previous value.
    #[inline]
    pub fn replace(&self, value: T) -> T {
        self.0.replace(value)
    }

    /// Takes the wrapped value, leaving `Default::default()` in its place.
    #[inline]
    pub fn take(&self) -> T
    where
        T: Default,
    {
        self.0.take()
    }
}

impl<T: fmt::Debug> fmt::Debug for PgBackendCell<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PgBackendCell").field(&self.0).finish()
    }
}

/// State that no borrow leaves. Its closures cannot call PostgreSQL, which `rust-exit-borrow.py` checks, so a
/// callback that PostgreSQL runs always finds it free.
#[derive(Debug, Default)]
pub struct StateCell<T>(RefCell<T>);

impl<T> StateCell<T> {
    pub const fn new(value: T) -> Self {
        Self(RefCell::new(value))
    }

    /// Reads or changes the state. `f` works on the value alone and cannot keep a reference to it.
    #[inline]
    pub fn with_data<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        f(&mut self.0.borrow_mut())
    }

    /// Puts `value` in place and returns what was there, to be worked on or dropped outside the cell.
    #[inline]
    pub fn replace(&self, value: T) -> T {
        self.0.replace(value)
    }

    #[inline]
    pub fn take(&self) -> T
    where
        T: Default,
    {
        self.0.take()
    }
}

macro_rules! forward_state {
    ($cell:ident, $inner:ident) => {
        impl<T> $cell<StateCell<T>> {
            #[inline]
            #[track_caller]
            pub fn with_data<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
                self.$inner().with_data(f)
            }

            #[inline]
            #[track_caller]
            pub fn replace(&self, value: T) -> T {
                self.$inner().replace(value)
            }

            #[inline]
            #[track_caller]
            pub fn take(&self) -> T
            where
                T: Default,
            {
                self.$inner().take()
            }
        }
    };
}

forward_state!(PgBackendCell, state);
forward_state!(PgBackendLazy, get_or_init);

impl<T> PgBackendCell<StateCell<T>> {
    #[inline]
    const fn state(&self) -> &StateCell<T> {
        &self.0
    }
}

impl<T> PgBackendTls<StateCell<T>> {
    #[inline]
    #[track_caller]
    pub fn with_data<R>(&'static self, f: impl FnOnce(&mut T) -> R) -> R {
        self.with(|state| state.with_data(f))
    }

    #[inline]
    #[track_caller]
    pub fn replace(&'static self, value: T) -> T {
        self.with(|state| state.replace(value))
    }

    #[inline]
    #[track_caller]
    pub fn take(&'static self) -> T
    where
        T: Default,
    {
        self.with(StateCell::take)
    }
}

/// The same methods for a `StateCell` in a plain `thread_local!`.
pub trait LocalState<T> {
    fn with_data<R>(&'static self, f: impl FnOnce(&mut T) -> R) -> R;
    fn replace(&'static self, value: T) -> T;
    fn take(&'static self) -> T
    where
        T: Default;
}

impl<T> LocalState<T> for LocalKey<StateCell<T>> {
    #[inline]
    fn with_data<R>(&'static self, f: impl FnOnce(&mut T) -> R) -> R {
        self.with(|state| state.with_data(f))
    }

    #[inline]
    fn replace(&'static self, value: T) -> T {
        self.with(|state| state.replace(value))
    }

    #[inline]
    fn take(&'static self) -> T
    where
        T: Default,
    {
        self.with(StateCell::take)
    }
}

/// Direct static lazily-initialized cell for non-`const` single-threaded PG
/// backend state (such as `RefCell<HashMap<..>>`).
pub struct PgBackendLazy<T> {
    cell: OnceCell<T>,
    init: fn() -> T,
}

// SAFETY: Production PostgreSQL backends are single-threaded; `testing`,
// `host-embed` and debug builds expand `pg_backend_local!` to `std::thread_local!`.
unsafe impl<T> Sync for PgBackendLazy<T> {}

impl<T> PgBackendLazy<T> {
    /// Creates an uninitialized lazy cell backed by `init`.
    #[inline]
    pub const fn new(init: fn() -> T) -> Self {
        Self { cell: OnceCell::new(), init }
    }

    #[inline]
    fn get_or_init(&self) -> &T {
        if let Some(val) = self.cell.get() {
            return val;
        }
        self.init_slow()
    }

    #[cold]
    #[inline(never)]
    fn init_slow(&self) -> &T {
        self.cell.get_or_init(self.init)
    }

    /// Passes a shared reference to the initialized value to `f`.
    #[inline]
    pub fn with<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&T) -> R,
    {
        f(self.get_or_init())
    }

    /// Infallible mirror of `std::thread::LocalKey::try_with`.
    #[inline]
    pub fn try_with<F, R>(&self, f: F) -> Result<R, Infallible>
    where
        F: FnOnce(&T) -> R,
    {
        Ok(f(self.get_or_init()))
    }
}

impl<T: Copy> PgBackendLazy<Cell<T>> {
    /// Returns a copy of the contained value.
    #[inline]
    pub fn get(&self) -> T {
        self.get_or_init().get()
    }
}

impl<T> PgBackendLazy<Cell<T>> {
    /// Sets the contained value.
    #[inline]
    pub fn set(&self, value: T) {
        self.get_or_init().set(value);
    }

    /// Replaces the contained value, returning the previous value.
    #[inline]
    pub fn replace(&self, value: T) -> T {
        self.get_or_init().replace(value)
    }

    /// Takes the contained value, leaving `Default::default()` in its place.
    #[inline]
    pub fn take(&self) -> T
    where
        T: Default,
    {
        self.get_or_init().take()
    }
}

impl<T> PgBackendLazy<RefCell<T>> {
    /// Immutably borrows the wrapped value and passes it to `f`.
    #[inline]
    pub fn with_borrow<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&T) -> R,
    {
        f(&self.get_or_init().borrow())
    }

    /// Mutably borrows the wrapped value and passes it to `f`.
    #[inline]
    pub fn with_borrow_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut T) -> R,
    {
        f(&mut self.get_or_init().borrow_mut())
    }

    /// Overwrites the wrapped value.
    #[inline]
    pub fn set(&self, value: T) {
        *self.get_or_init().borrow_mut() = value;
    }

    /// Replaces the wrapped value, returning the previous value.
    #[inline]
    pub fn replace(&self, value: T) -> T {
        self.get_or_init().replace(value)
    }

    /// Takes the wrapped value, leaving `Default::default()` in its place.
    #[inline]
    pub fn take(&self) -> T
    where
        T: Default,
    {
        self.get_or_init().take()
    }
}

impl<T: fmt::Debug> fmt::Debug for PgBackendLazy<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PgBackendLazy").field(&self.cell.get()).finish()
    }
}

std::thread_local! {
    static POOL_WORKER: Cell<bool> = const { Cell::new(false) };
}

/// Marks this thread as a pool worker, which must not use backend state.
pub fn mark_pool_worker() {
    POOL_WORKER.set(true);
}

/// Backend state behind a pointer, for state that C reads by name or that is too large to copy.
#[repr(transparent)]
#[derive(Debug)]
pub struct PgBackendRaw<T>(UnsafeCell<T>);

// SAFETY: `as_ptr` is the only way in, and test builds stop a pool worker that calls it.
unsafe impl<T> Sync for PgBackendRaw<T> {}

impl<T> PgBackendRaw<T> {
    /// Creates the state from its first value.
    pub const fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    /// Pointer to the state, for the backend thread only.
    #[inline]
    #[track_caller]
    pub fn as_ptr(&self) -> *mut T {
        #[cfg(any(not(feature = "host-pg"), feature = "testing"))]
        assert_owner_thread(core::any::type_name::<T>());
        self.0.get()
    }
}

#[track_caller]
fn assert_owner_thread(state: &str) {
    assert!(!POOL_WORKER.get(), "a pool worker used {state}, state of the backend thread");
}

/// Stops a pool worker that is about to read state of PostgreSQL.
#[inline]
#[track_caller]
pub fn assert_backend_thread() {
    assert!(!POOL_WORKER.get(), "a pool worker used state of the backend thread");
}

/// Per-thread backend state of test builds, where production has one static.
/// Stores `Box<T>` lazily in TLS so static `PT_TLS` stays small regardless of `size_of::<T>()`.
pub struct PgBackendTls<T: 'static> {
    slot: &'static LocalKey<OnceCell<Box<T>>>,
    init: fn() -> T,
    name: &'static str,
}

impl<T> PgBackendTls<T> {
    /// Wraps the thread-local slot behind a [`crate::pg_backend_local!`] static.
    pub const fn new(slot: &'static LocalKey<OnceCell<Box<T>>>, init: fn() -> T, name: &'static str) -> Self {
        Self { slot, init, name }
    }

    /// Passes a shared reference to the initialized value to `f`.
    #[inline]
    #[track_caller]
    pub fn with<F, R>(&'static self, f: F) -> R
    where
        F: FnOnce(&T) -> R,
    {
        assert_owner_thread(self.name);
        self.slot.with(|cell| f(cell.get_or_init(|| Box::new((self.init)()))))
    }

    /// Mirror of `std::thread::LocalKey::try_with`.
    #[inline]
    #[track_caller]
    pub fn try_with<F, R>(&'static self, f: F) -> Result<R, std::thread::AccessError>
    where
        F: FnOnce(&T) -> R,
    {
        assert_owner_thread(self.name);
        self.slot.try_with(|cell| f(cell.get_or_init(|| Box::new((self.init)()))))
    }
}

impl<T: Copy> PgBackendTls<Cell<T>> {
    #[inline]
    #[track_caller]
    pub fn get(&'static self) -> T {
        self.with(Cell::get)
    }
}

impl<T> PgBackendTls<Cell<T>> {
    #[inline]
    #[track_caller]
    pub fn set(&'static self, value: T) {
        self.with(|c| c.set(value));
    }

    #[inline]
    #[track_caller]
    pub fn replace(&'static self, value: T) -> T {
        self.with(|c| c.replace(value))
    }

    #[inline]
    #[track_caller]
    pub fn take(&'static self) -> T
    where
        T: Default,
    {
        self.with(Cell::take)
    }
}

impl<T> PgBackendTls<RefCell<T>> {
    #[inline]
    #[track_caller]
    pub fn with_borrow<F, R>(&'static self, f: F) -> R
    where
        F: FnOnce(&T) -> R,
    {
        self.with(|c| f(&c.borrow()))
    }

    #[inline]
    #[track_caller]
    pub fn with_borrow_mut<F, R>(&'static self, f: F) -> R
    where
        F: FnOnce(&mut T) -> R,
    {
        self.with(|c| f(&mut c.borrow_mut()))
    }

    #[inline]
    #[track_caller]
    pub fn set(&'static self, value: T) {
        self.with(|c| *c.borrow_mut() = value);
    }

    #[inline]
    #[track_caller]
    pub fn replace(&'static self, value: T) -> T {
        self.with(|c| c.replace(value))
    }

    #[inline]
    #[track_caller]
    pub fn take(&'static self) -> T
    where
        T: Default,
    {
        self.with(RefCell::take)
    }
}

impl<T> fmt::Debug for PgBackendTls<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PgBackendTls").field(&self.name).finish()
    }
}

/// Type alias matching the static type produced by [`crate::pg_backend_local!`]
/// for `const`-initialized entries (for helpers that accept `&'static` handles).
#[cfg(all(feature = "host-pg", not(feature = "testing"), not(debug_assertions)))]
pub type PgBackendStatic<T> = PgBackendCell<T>;

/// Type alias matching the static type produced by [`crate::pg_backend_local!`]
/// for `const`-initialized entries under `testing`, `host-embed` or debug assertions.
#[cfg(any(not(feature = "host-pg"), feature = "testing", debug_assertions))]
pub type PgBackendStatic<T> = PgBackendTls<T>;

/// Declares single-threaded PostgreSQL backend statics without TLS overhead in
/// production `host-pg` builds, while falling back to heap-backed `std::thread_local!` in
/// `testing`, `host-embed` and debug builds.
///
/// Only use for state strictly accessed on the PostgreSQL backend main thread;
/// never use for state reachable from `sift_par_pool` worker pthreads, the
/// global allocator, or the panic hook.
#[macro_export]
macro_rules! pg_backend_local {
    () => {};
    (
        $(#[$attr:meta])*
        $vis:vis static $name:ident : $ty:ty = const { $init:expr };
        $($rest:tt)*
    ) => {
        #[cfg(all(feature = "host-pg", not(feature = "testing"), not(debug_assertions)))]
        $(#[$attr])*
        $vis static $name: $crate::backend_cell::PgBackendCell<$ty> =
            $crate::backend_cell::PgBackendCell::new($init);
        #[cfg(any(not(feature = "host-pg"), feature = "testing", debug_assertions))]
        $(#[$attr])*
        $vis static $name: $crate::backend_cell::PgBackendTls<$ty> = {
            ::std::thread_local! {
                static SLOT: ::core::cell::OnceCell<::std::boxed::Box<$ty>> = const { ::core::cell::OnceCell::new() };
            }
            $crate::backend_cell::PgBackendTls::new(&SLOT, || $init, stringify!($name))
        };
        $crate::pg_backend_local!($($rest)*);
    };
    (
        $(#[$attr:meta])*
        $vis:vis static $name:ident : $ty:ty = const { $init:expr }
    ) => {
        $crate::pg_backend_local! {
            $(#[$attr])*
            $vis static $name: $ty = const { $init };
        }
    };
    (
        $(#[$attr:meta])*
        $vis:vis static $name:ident : $ty:ty = $init:expr;
        $($rest:tt)*
    ) => {
        #[cfg(all(feature = "host-pg", not(feature = "testing"), not(debug_assertions)))]
        $(#[$attr])*
        $vis static $name: $crate::backend_cell::PgBackendLazy<$ty> =
            $crate::backend_cell::PgBackendLazy::new(|| $init);
        #[cfg(any(not(feature = "host-pg"), feature = "testing", debug_assertions))]
        $(#[$attr])*
        $vis static $name: $crate::backend_cell::PgBackendTls<$ty> = {
            ::std::thread_local! {
                static SLOT: ::core::cell::OnceCell<::std::boxed::Box<$ty>> = const { ::core::cell::OnceCell::new() };
            }
            $crate::backend_cell::PgBackendTls::new(&SLOT, || $init, stringify!($name))
        };
        $crate::pg_backend_local!($($rest)*);
    };
    (
        $(#[$attr:meta])*
        $vis:vis static $name:ident : $ty:ty = $init:expr
    ) => {
        $crate::pg_backend_local! {
            $(#[$attr])*
            $vis static $name: $ty = $init;
        }
    };
}
