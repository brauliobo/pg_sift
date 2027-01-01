use super::ent_rt::{DEC_BATCH, SIFT_F2S_NEED_ALL, decode_sel};
use super::pg_leaf::sift_pg_mcxt_create;
use super::slot_abi::SiftScopeRowsFullC;
use super::structs::{CScopeParts, CScopeSlot};
use core::cell::Cell;
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::mcxt::host_mcxt_reset;
/// A memory context below that of the scope, made when it is first needed.
#[derive(Debug)]
pub(crate) struct ScopeCx(Cell<*mut HostMemCtx>);
impl ScopeCx {
    pub(crate) fn get(&self, parts: &CScopeParts, name: &'static CStr) -> Result<*mut HostMemCtx, SiftError> {
        if self.0.get().is_null() {
            let mut cx = ptr::null_mut();
            // SAFETY: `parts.cx` is the context the scope lives in, so it outlives this call.
            call_host(|err| unsafe {
                sift_pg_mcxt_create(sift_pg_base::pg::context(parts.cx), name.as_ptr(), false, &mut cx, err)
            })?;
            self.0.set(cx);
        }
        Ok(self.0.get())
    }
    pub(crate) fn reset(&self, parts: &CScopeParts, name: &'static CStr) -> Result<*mut HostMemCtx, SiftError> {
        let cx = self.get(parts, name)?;
        // SAFETY: only `get` sets the context, to one that lives as long as the scope.
        unsafe { host_mcxt_reset(cx) }?;
        Ok(cx)
    }
}
/// What was last read of one granule, allocated in a context of its own.
pub(crate) struct GranuleCache<K, T> {
    cx: ScopeCx,
    held: Cell<bool>,
    key: Cell<K>,
    value: Cell<T>,
}
impl<K: Copy + PartialEq, T: Copy> GranuleCache<K, T> {
    pub(crate) fn held(&self, key: K) -> Option<T> {
        (self.held.get() && self.key.get() == key).then(|| self.value.get())
    }
    /// The value held for `key`, or the one `read` allocates in the emptied context.
    pub(crate) fn get(
        &self,
        parts: &CScopeParts,
        name: &'static CStr,
        key: K,
        read: impl FnOnce() -> T,
    ) -> Result<T, SiftError> {
        if let Some(value) = self.held(key) {
            return Ok(value);
        }
        self.held.set(false);
        let cx = self.cx.reset(parts, name)?;
        // SAFETY: the context was just made or emptied, and lives as long as the scope.
        let _cx = unsafe { PgMcxtGuard::switch(cx) };
        let value = read();
        self.key.set(key);
        self.value.set(value);
        self.held.set(true);
        Ok(value)
    }
}
/// All columns, including members, belong to the last-granule context.
#[derive(Copy, Clone)]
pub(crate) struct CubeRows(SiftScopeRowsFullC);
impl CubeRows {
    pub(crate) unsafe fn decode(p: &CScopeParts, slot: &CScopeSlot, g: u32) -> Self {
        unsafe {
            let rings = p.cfg().nrings;
            let mut rows: SiftScopeRowsFullC = sift_pg_base::zero::FromZeros::new_zeroed();
            rows.want_extra = if rings > 1 { ((1u32 << (rings - 1)) - 1) as u8 } else { 0 };
            rows.want_filter = p.excl_leaf >= 0;
            decode_sel(p, slot, g, None, SIFT_F2S_NEED_ALL, DEC_BATCH, &mut rows);
            #[cfg(feature = "testing")]
            if sift_pg_col::test::gucs::SIFT_TEST_SCOPE_OMIT_MEMBERS.load(core::sync::atomic::Ordering::Relaxed) {
                rows.member = ptr::null();
                rows.member_null = ptr::null();
            }
            Self(rows)
        }
    }
    pub(crate) fn rows(&self) -> &SiftScopeRowsFullC {
        &self.0
    }
}
/// The members of the rows of one granule.
#[derive(Copy, Clone, Debug)]
pub(crate) struct MemberRows {
    pub(crate) n: u32,
    pub(crate) members: *const i64,
    pub(crate) nulls: *const u8,
}
/// The headers of consecutive granules of one slot, read at once.
#[derive(Copy, Clone, Debug)]
pub(crate) struct HeaderBatch {
    pub(crate) slot: i32,
    pub(crate) first: u32,
    pub(crate) end: u32,
    pub(crate) headers: *mut c_char,
}
impl HeaderBatch {
    pub(crate) fn covers(&self, slot: i32, g: u32) -> bool {
        self.slot == slot && (self.first..self.end).contains(&g)
    }
}
