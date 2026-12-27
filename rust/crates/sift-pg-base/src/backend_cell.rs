//! Zero-TLS static storage for single-threaded PostgreSQL backend state.
//!
//! Production PostgreSQL backends are single-threaded processes: worker pthreads
//! spawned by `sift_par_pool` never invoke PG planner, catalog, relcache, GUC,
//! MemoryContext, or SQL-entry code. Under `host-pg` (without `testing`/`test`),
//! [`PgBackendCell`] and [`PgBackendLazy`] store backend state in direct static
//! memory, eliminating dynamic TLS descriptor lookups, lazy TLS destructors,
//! and `LocalKey::with` monomorphizations. Under `testing`, `test`, or
//! non-`host-pg` (`host-embed`), [`crate::pg_backend_local!`] expands to
//! `std::thread_local!` so multi-threaded unit tests and TSan stay race-free.

use core::cell::{Cell, OnceCell, RefCell};
use core::convert::Infallible;
use core::fmt;

/// Direct static cell for `const`-initialized single-threaded PG backend state.
#[repr(transparent)]
pub struct PgBackendCell<T>(T);

// SAFETY: Production PostgreSQL backends are single-threaded; `testing`, `test`,
// and `host-embed` builds expand `pg_backend_local!` to `std::thread_local!`.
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

/// Direct static lazily-initialized cell for non-`const` single-threaded PG
/// backend state (such as `RefCell<HashMap<..>>`).
pub struct PgBackendLazy<T> {
    cell: OnceCell<T>,
    init: fn() -> T,
}

// SAFETY: Production PostgreSQL backends are single-threaded; `testing`, `test`,
// and `host-embed` builds expand `pg_backend_local!` to `std::thread_local!`.
unsafe impl<T> Sync for PgBackendLazy<T> {}

impl<T> PgBackendLazy<T> {
    /// Creates an uninitialized lazy cell backed by `init`.
    #[inline]
    pub const fn new(init: fn() -> T) -> Self {
        Self {
            cell: OnceCell::new(),
            init,
        }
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
        f.debug_tuple("PgBackendLazy")
            .field(&self.cell.get())
            .finish()
    }
}

/// Type alias matching the static type produced by [`crate::pg_backend_local!`]
/// for `const`-initialized entries (for helpers that accept `&'static` handles).
#[cfg(all(feature = "host-pg", not(feature = "testing"), not(test)))]
pub type PgBackendStatic<T> = PgBackendCell<T>;

/// Type alias matching the static type produced by [`crate::pg_backend_local!`]
/// for `const`-initialized entries under `testing`, `test`, or `host-embed`.
#[cfg(any(not(feature = "host-pg"), feature = "testing", test))]
pub type PgBackendStatic<T> = std::thread::LocalKey<T>;

/// Declares single-threaded PostgreSQL backend statics without TLS overhead in
/// production `host-pg` builds, while falling back to `std::thread_local!` in
/// `testing`, `test`, and `host-embed` builds.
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
        #[cfg(all(feature = "host-pg", not(feature = "testing"), not(test)))]
        $(#[$attr])*
        $vis static $name: $crate::backend_cell::PgBackendCell<$ty> =
            $crate::backend_cell::PgBackendCell::new($init);
        #[cfg(any(not(feature = "host-pg"), feature = "testing", test))]
        ::std::thread_local! {
            $(#[$attr])*
            $vis static $name: $ty = const { $init };
        }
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
        #[cfg(all(feature = "host-pg", not(feature = "testing"), not(test)))]
        $(#[$attr])*
        $vis static $name: $crate::backend_cell::PgBackendLazy<$ty> =
            $crate::backend_cell::PgBackendLazy::new(|| $init);
        #[cfg(any(not(feature = "host-pg"), feature = "testing", test))]
        ::std::thread_local! {
            $(#[$attr])*
            $vis static $name: $ty = $init;
        }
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
