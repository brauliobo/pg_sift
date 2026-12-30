use core::ptr::NonNull;
use sift_abi::{
    HostMemCtx, HostSnap,
    handles::{ErrorContextCallback, ResourceOwnerData},
};
use sift_host::SiftError;

use super::{BufferLock, LockMode, PgRel, externs, pg_try_call, relation_open_try};

#[derive(Debug)]
pub struct SnapshotApi {
    get: unsafe extern "C" fn() -> *mut HostSnap,
    register: unsafe extern "C" fn(*mut HostSnap) -> *mut HostSnap,
    push: unsafe extern "C" fn(*mut HostSnap),
    pop: unsafe extern "C" fn(),
}

impl SnapshotApi {
    /// SAFETY: bind PostgreSQL's GetTransactionSnapshot, RegisterSnapshot,
    /// PushActiveSnapshot and PopActiveSnapshot in that order.
    pub const unsafe fn new(
        get: unsafe extern "C" fn() -> *mut HostSnap,
        register: unsafe extern "C" fn(*mut HostSnap) -> *mut HostSnap,
        push: unsafe extern "C" fn(*mut HostSnap),
        pop: unsafe extern "C" fn(),
    ) -> Self {
        Self {
            get,
            register,
            push,
            pop,
        }
    }
}

#[derive(Debug)]
pub struct Backend {
    owner: *mut ResourceOwnerData,
    memory: *mut HostMemCtx,
    errors: *mut ErrorContextCallback,
}

impl Backend {
    /// SAFETY: Enter on the backend thread in a live transaction. Keep saved
    /// state valid, balance external resources and contain every throwing leaf
    /// in PG_TRY for the duration of the scope.
    pub unsafe fn run<R>(body: impl FnOnce(&Self) -> R) -> R {
        // SAFETY: the caller guarantees exclusive backend-thread access.
        let saved = unsafe {
            Self {
                owner: externs::CurrentResourceOwner,
                memory: externs::CurrentMemoryContext,
                errors: externs::error_context_stack,
            }
        };
        body(&saved)
    }

    pub fn with_relation<R>(
        &self,
        oid: u32,
        body: impl FnOnce(&PgRel) -> R,
    ) -> Result<R, SiftError> {
        // SAFETY: the transaction is live and the lock protects the relation until close.
        let relation = unsafe { relation_open_try(oid, LockMode::ACCESS_SHARE) }?;
        Ok(body(&relation))
    }

    pub fn with_snapshot<R>(
        &self,
        api: &SnapshotApi,
        body: impl FnOnce(&Snapshot<'_>) -> R,
    ) -> Result<R, SiftError> {
        // SAFETY: both calls use the current transaction and only pass a PG pointer.
        let ptr = unsafe { pg_try_call(|| (api.register)((api.get)())) }?;
        let snapshot =
            NonNull::new(ptr).ok_or_else(|| SiftError::invariant("null transaction snapshot"))?;
        Ok(body(&Snapshot(snapshot, api)))
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        // SAFETY: run keeps all saved globals live and scopes nested restores in LIFO order.
        unsafe {
            externs::error_context_stack = self.errors;
            externs::CurrentMemoryContext = self.memory;
            externs::CurrentResourceOwner = self.owner;
        }
    }
}

#[derive(Debug)]
pub struct Snapshot<'a>(NonNull<HostSnap>, &'a SnapshotApi);

impl Snapshot<'_> {
    pub fn as_ptr(&self) -> *mut HostSnap {
        self.0.as_ptr()
    }

    pub fn with_active<R>(&self, body: impl FnOnce() -> R) -> Result<R, SiftError> {
        struct Active<'a>(&'a SnapshotApi);
        impl Drop for Active<'_> {
            fn drop(&mut self) {
                // SAFETY: each successful push owns one balanced pop.
                unsafe { (self.0.pop)() }
            }
        }
        // SAFETY: the registered snapshot remains live and the guard is installed after success.
        unsafe { pg_try_call(|| (self.1.push)(self.as_ptr())) }?;
        let _active = Active(self.1);
        Ok(body())
    }
}

impl Drop for Snapshot<'_> {
    fn drop(&mut self) {
        // SAFETY: the owning scope holds one registration with the current owner.
        unsafe { externs::UnregisterSnapshot(self.as_ptr()) }
    }
}

#[derive(Debug)]
pub struct BufferPin(i32, core::marker::PhantomData<*mut ()>);

impl BufferPin {
    /// SAFETY: transfer one unlocked, valid pin held by this backend. Do not
    /// acquire another lock on this buffer or change owners during the scope.
    pub unsafe fn with_pin<R>(buffer: i32, body: impl FnOnce(&mut Self) -> R) -> R {
        body(&mut Self(buffer, core::marker::PhantomData))
    }

    pub fn id(&self) -> i32 {
        self.0
    }

    pub fn with_lock<R>(
        &mut self,
        mode: BufferLock,
        body: impl FnOnce(&Self) -> R,
    ) -> Result<R, SiftError> {
        struct Locked<'a>(&'a BufferPin);
        impl Drop for Locked<'_> {
            fn drop(&mut self) {
                // SAFETY: the pin outlives the acquired lock.
                unsafe { externs::sift_pg_lock_buffer(self.0.id(), BufferLock::UNLOCK.as_raw()) }
            }
        }
        if mode == BufferLock::UNLOCK {
            return Err(SiftError::invalid("expected a buffer content lock"));
        }
        let id = self.id();
        // SAFETY: the exclusive borrow prevents recursive locking through the pin.
        unsafe { pg_try_call(|| externs::sift_pg_lock_buffer(id, mode.as_raw())) }?;
        let locked = Locked(self);
        Ok(body(locked.0))
    }
}

impl Drop for BufferPin {
    fn drop(&mut self) {
        // SAFETY: the transferred pin is unlocked when its scope ends.
        unsafe { externs::ReleaseBuffer(self.id()) }
    }
}
