//! Opens a scope summary for one read: the summary, its parts and the pair edits since it was built.
mod bridge_read;
mod handle;
mod host;
mod layout;
mod named;
mod view;
pub(crate) use self::bridge_read::BridgeRead;
#[cfg(feature = "testing")]
pub(crate) use self::bridge_read::UnnamedPart;
pub use self::bridge_read::{sift_rs_f2b_bridge_subxact_end, sift_rs_f2b_bridge_unlink, sift_rs_f2b_bridge_xact_end};
pub use self::handle::*;
pub use self::layout::*;
pub(crate) use self::named::add_named_parts;
use super::absorb_rt::sift_pg_f2_store_open;
use super::caches::CSiftScopeSpan;
use super::common::host_palloc;
use super::pack_open::CSiftManifestScopeRef;
use super::pg::{
    pg_try_copy, sift_pg_w4_readiness, sift_pg_w4_table_close_nolock, sift_pg_w4_xs_fallback,
    sift_pg_w5b_open_stale_err, sift_pg_w5b_plan_get,
};
use super::pg_leaf::sift_pg_mcxt_create;
use super::scan_storage::CSiftScopeStorage;
use super::slot_abi::CPlanSnapshot;
use super::storage_api::sift_scope_storage_ref;
use super::structs::{CScopeParts, ScopeHandle};
use super::types::{sift_pg_horizon_vac_begin, sift_pg_horizon_vac_end};
use crate::f2::cube::abi::SiftScopeMetaC;
use crate::scope::store::cfg::maps::sift_f2s_supported;
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull, sift_pg_store_is_table};
use crate::scope::store::pg::fact_table::FactTable;
use core::ffi::CStr;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgList};
pub use sift_f2_scope_store::scope_open::OpenRequest;
use sift_f2_scope_store::scope_open::{Opened, Stale, open_scope};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::mcxt::{mcxt_current, pg_mcxt_delete};
/// What a query asks of the summary of scope `ord`.
#[derive(Copy, Clone, Debug)]
pub struct ScopeRead<'a> {
    pub storage: CSiftScopeStorage,
    pub ord: i32,
    pub snap: *mut HostSnap,
    pub excl_col: i32,
    /// The keys read; none reads every key.
    pub keys: &'a [i64],
    pub key_map: *mut CSiftKeyMap,
    pub maps: *const PgList,
    pub span: CSiftScopeSpan,
    pub request: OpenRequest,
}
impl ScopeRead<'_> {
    fn base(&self) -> *mut HostRel {
        self.storage.base
    }
    fn summaries(&self) -> *mut HostRel {
        self.storage.summaries
    }
    /// Opens the summary for the statement of the snapshot, none when it cannot serve it.
    ///
    /// # Safety
    /// The storage relations are open and locked, and the pointers of the read outlive the handle.
    pub unsafe fn open_live(self) -> Result<Option<OpenScope>, SiftError> {
        let (base, summaries) = (self.base(), self.summaries());
        // SAFETY: by contract.
        unsafe {
            if let Some(why) = self.unready()? {
                sift_pg_w4_xs_fallback(why.as_ptr());
                return Ok(None);
            }
            if summaries == base {
                return self.open();
            }
            sift_pg_horizon_vac_begin(base)?;
            let opened = sift_pg_horizon_vac_begin(summaries).and_then(|()| {
                let mut opened = self.open();
                match &mut opened {
                    Ok(Some(scope)) => scope.summary = summaries.cast(),
                    _ => sift_pg_horizon_vac_end(summaries),
                }
                opened
            });
            if !matches!(opened, Ok(Some(_))) {
                sift_pg_horizon_vac_end(base);
            }
            opened
        }
    }
    unsafe fn unready(&self) -> Result<Option<&'static CStr>, SiftError> {
        let (base, mut readiness) = (self.base(), 0);
        // SAFETY: as for `open_live`.
        unsafe {
            let store = self.store()?;
            sift_pg_w4_readiness(base, self.snap, &mut readiness)?;
            Ok(match readiness {
                0 if self.summaries() != base => None,
                0 => (!pg_try_copy(|| sift_f2s_supported(base.cast(), store.cast(), self.ord))?)
                    .then_some(c"scope layout is unsupported"),
                1 => Some(c"scope index is stale"),
                2 => Some(c"serializable transactions require a join"),
                3 => Some(c"scope change tracking is not sealed"),
                4 => Some(c"scope reads require an MVCC snapshot"),
                _ => Some(c"scope index has staged changes"),
            })
        }
    }
    unsafe fn store(&self) -> Result<*mut CF2Store, SiftError> {
        let mut store = ptr::null_mut();
        // SAFETY: the base relation is open.
        unsafe { sift_pg_f2_store_open(self.base(), &mut store) }?;
        Ok(store.cast())
    }
    /// Opens the summary as it is: the caller checked that it can be read.
    ///
    /// # Safety
    /// As for [`Self::open_live`].
    pub(crate) unsafe fn open(mut self) -> Result<Option<OpenScope>, SiftError> {
        // SAFETY: by contract.
        unsafe {
            let store = self.store()?;
            loop {
                let mut opener = Opener::new(&self, store)?;
                let stale = match opener.run()? {
                    Opened::Served => return Ok(OpenScope::from_served(opener.sc)),
                    Opened::Refused(why) => {
                        opener.abandon(why.as_ptr())?;
                        return Ok(None);
                    }
                    Opened::Retry => {
                        opener.abandon(ptr::null())?;
                        self.request.retried = true;
                        continue;
                    }
                    Opened::Stale(stale) => stale,
                };
                let (state, missing) = match stale {
                    Stale::Schema => (3, 0),
                    Stale::Replaced(part_gen) => (4, part_gen),
                    Stale::NullFilter => (5, 0),
                };
                sift_pg_w5b_open_stale_err(self.base(), self.ord, state, missing)?;
            }
        }
    }
}
/// One attempt to open a summary; everything it allocates is in `cx`.
struct Opener<'a> {
    read: &'a ScopeRead<'a>,
    rel: *mut HostRel,
    /// The relation the summary is stored in.
    owner: *mut HostRel,
    heap: *mut HostRel,
    store: *mut CF2Store,
    cx: *mut HostMemCtx,
    plan: *const CPlanSnapshot,
    sref: *const CSiftManifestScopeRef,
    sc: *mut ScopeHandle,
    cfg: *mut CScopeCfgFull,
    p: *mut CScopeParts,
    /// The members changed since the summary, before their translation to codes.
    edits: (*const i64, u32),
}
impl<'a> Opener<'a> {
    unsafe fn new(read: &'a ScopeRead<'a>, store: *mut CF2Store) -> Result<Self, SiftError> {
        let (rel, mut cx, mut plan) = (read.base(), ptr::null_mut(), ptr::null());
        // SAFETY: the relation of the read is open.
        unsafe {
            sift_pg_base::guard::call_host(|eb| {
                let name = c"sift scope reader".as_ptr();
                sift_pg_mcxt_create(mcxt_current(), name, false, &mut cx, eb)
            })?;
            sift_pg_w5b_plan_get(rel, cx, true, &mut plan)?;
        }
        Ok(Self {
            read,
            rel,
            owner: read.summaries(),
            heap: ptr::null_mut(),
            store,
            cx,
            plan: plan.cast(),
            sref: ptr::null(),
            sc: ptr::null_mut(),
            cfg: ptr::null_mut(),
            p: ptr::null_mut(),
            edits: (ptr::null(), 0),
        })
    }
    unsafe fn run(&mut self) -> Result<Opened, SiftError> {
        // SAFETY: `new` created `cx`, and `load` fills what `ScopeOpenHost` reads.
        unsafe {
            let _cx = PgMcxtGuard::switch(self.cx);
            self.load()?;
            open_scope(self, &self.read.request)
        }
    }
    unsafe fn load(&mut self) -> Result<(), SiftError> {
        // SAFETY: the storage relations are open and the plan is a snapshot of the base.
        unsafe {
            self.sc = host_palloc(size_of::<ScopeHandle>(), true)?.cast();
            self.cfg = host_palloc(size_of::<CScopeCfgFull>(), false)?.cast();
            let (plan, read) = (self.plan.cast(), self.read);
            self.sref = pg_try_copy(|| sift_scope_storage_ref(&read.storage, plan, read.ord))?;
            if sift_pg_store_is_table(self.store.cast()) {
                self.heap = self.rel;
                return Ok(());
            }
            self.heap = FactTable::of(&*self.rel)?.into_raw();
            Ok(())
        }
    }
    fn meta(&self) -> &SiftScopeMetaC {
        // SAFETY: `load` allocated the handle zeroed, and the summary is opened into it.
        unsafe { &(*self.sc).meta }
    }
    unsafe fn abandon(self, why: *const core::ffi::c_char) -> Result<(), SiftError> {
        // SAFETY: `run` allocated the handle; nothing of `cx` is used afterwards.
        unsafe {
            sift_pg_w4_xs_fallback(why);
            (*self.sc).close_reader()?;
            pg_mcxt_delete(self.cx);
            if self.heap != self.rel {
                sift_pg_w4_table_close_nolock(self.heap);
            }
        }
        Ok(())
    }
}
