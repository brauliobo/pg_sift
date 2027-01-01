//! Opens a scope summary for one read: the summary, its parts and the pair edits since it was built.
mod bridge_read;
mod handle;
mod host;
mod layout;
mod named;
mod source;
mod view;
#[cfg(feature = "testing")]
pub(crate) use self::bridge_read::UnnamedPart;
pub(crate) use self::bridge_read::{BridgeRead, first_em_warning};
pub use self::bridge_read::{sift_rs_f2b_bridge_subxact_end, sift_rs_f2b_bridge_unlink, sift_rs_f2b_bridge_xact_end};
pub use self::handle::*;
pub use self::layout::*;
pub(crate) use self::named::add_named_parts;
pub use self::source::*;
use super::absorb_rt::sift_pg_f2_store_open;
use super::caches::CSiftScopeSpan;
use super::common::host_palloc;
use super::pack_open::CSiftManifestScopeRef;
use super::pg::phase_stats::note_fallback;
use super::pg::{pg_try_copy, sift_pg_w4_table_close_nolock, sift_pg_w5b_open_stale_err, sift_pg_w5b_plan_get};
use super::pg_leaf::sift_pg_mcxt_create;
use super::scan_storage::{CSiftScopeStorage, base_readiness};
use super::slot_abi::CPlanSnapshot;
use super::storage_rt::storage_ref;
use super::structs::{CScopeParts, ScopeHandle};
use super::types::{sift_pg_horizon_vac_begin, sift_pg_horizon_vac_end};
use crate::f2::cube::abi::SiftScopeMetaC;
use crate::scope::store::cfg::maps::sift_f2s_supported;
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull, sift_pg_store_is_table};
use crate::scope::store::pg::fact_table::FactTable;
use core::ffi::CStr;
use core::marker::PhantomData;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgList};
pub use sift_f2_scope_store::scope_open::OpenRequest;
use sift_f2_scope_store::scope_open::{Opened, Stale, open_scope};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::pg::mcxt::{mcxt_current, pg_mcxt_delete};
use sift_pg_base::pg::{OpenRel, PgMcxtGuard};
/// The codes of keys that no stored key has, of an execution that keeps them for `'a`.
#[derive(Copy, Clone, Debug)]
pub struct KeyCodes<'a>(ptr::NonNull<CSiftKeyMap>, PhantomData<&'a CSiftKeyMap>);
impl KeyCodes<'_> {
    /// # Safety
    /// `codes` is null, or a key map that nobody frees for the lifetime.
    pub unsafe fn from_raw(codes: *mut CSiftKeyMap) -> Option<Self> {
        ptr::NonNull::new(codes).map(|codes| Self(codes, PhantomData))
    }
    pub(crate) fn as_ptr(codes: Option<Self>) -> *mut CSiftKeyMap {
        codes.map_or(ptr::null_mut(), |codes| codes.0.as_ptr())
    }
}
/// The maps that a plan reads.
#[derive(Copy, Clone, Debug)]
pub struct PlannedMaps<'k>(&'k PgList);
impl PlannedMaps<'_> {
    /// # Safety
    /// `maps` is null, or the list of maps of a planned scope, which lives for the lifetime.
    pub unsafe fn from_raw(maps: *const PgList) -> Option<Self> {
        // SAFETY: the caller's promise.
        unsafe { maps.as_ref() }.map(Self)
    }
}
/// What a query asks of the summary of scope `ord`. The open scope borrows what has the lifetime `'a`.
#[derive(Debug)]
pub struct ScopeRead<'a, 'k> {
    pub base: &'a HostRel,
    /// The index that stores the summary, which the open scope takes over; none when the base does.
    pub summary: Option<OpenRel>,
    pub summary_gen: u64,
    pub ord: i32,
    pub snap: &'a HostSnap,
    pub excl_col: i32,
    /// The keys read; none reads every key.
    pub keys: &'k [i64],
    pub key_map: Option<KeyCodes<'a>>,
    pub maps: Option<PlannedMaps<'k>>,
    pub span: CSiftScopeSpan,
    pub request: OpenRequest,
}
impl<'a> ScopeRead<'a, '_> {
    fn summaries(&self) -> *mut HostRel {
        self.summary.as_deref().unwrap_or(self.base).as_ptr()
    }
    fn storage(&self) -> CSiftScopeStorage {
        CSiftScopeStorage {
            summary_gen: self.summary_gen,
            ..CSiftScopeStorage::new(self.base.as_ptr(), self.summaries())
        }
    }
    fn key_map(&self) -> *mut CSiftKeyMap {
        KeyCodes::as_ptr(self.key_map)
    }
    /// Opens the summary for the statement of the snapshot, none when it cannot serve it.
    pub fn open_live(mut self) -> Result<Option<OpenScope<'a>>, SiftError> {
        if let Some(why) = self.unready()? {
            note_fallback(why);
            return Ok(None);
        }
        if self.summary.is_none() {
            return self.open();
        }
        let (base, summaries) = (self.base.as_ptr(), self.summaries());
        // SAFETY: the base is open for `'a` and the summary until the scope that `open` gives closes.
        unsafe {
            sift_pg_horizon_vac_begin(base)?;
            let opened = sift_pg_horizon_vac_begin(summaries).and_then(|()| {
                let opened = self.open();
                if !matches!(opened, Ok(Some(_))) {
                    sift_pg_horizon_vac_end(summaries);
                }
                opened
            });
            if !matches!(opened, Ok(Some(_))) {
                sift_pg_horizon_vac_end(base);
            }
            opened
        }
    }
    fn unready(&self) -> Result<Option<&'static CStr>, SiftError> {
        let base = self.base.as_ptr();
        // SAFETY: the relation is open and the snapshot live.
        unsafe {
            let store = self.store()?;
            let readiness = pg_try_copy(|| base_readiness(base, self.snap.as_ptr()))??;
            Ok(match readiness {
                0 if self.summary.is_some() => None,
                0 => {
                    (!pg_try_copy(|| sift_f2s_supported(&*store, self.ord))?).then_some(c"scope layout is unsupported")
                }
                1 => Some(c"scope index is stale"),
                2 => Some(c"serializable transactions require a join"),
                3 => Some(c"scope change tracking is not sealed"),
                4 => Some(c"scope reads require an MVCC snapshot"),
                _ => Some(c"scope index has staged changes"),
            })
        }
    }
    fn store(&self) -> Result<*mut CF2Store, SiftError> {
        let mut store = ptr::null_mut();
        // SAFETY: the base relation is open.
        unsafe { sift_pg_f2_store_open(self.base.as_ptr().cast::<sift_abi::HostRel>().as_ref(), &mut store) }?;
        Ok(store.cast())
    }
    /// Opens the summary as it is: the caller checked that it can be read. The scope takes the summary over.
    pub(crate) fn open(&mut self) -> Result<Option<OpenScope<'a>>, SiftError> {
        let store = self.store()?;
        loop {
            // SAFETY: the relations of the read are open and its snapshot is live.
            let stale = unsafe {
                let mut opener = Opener::new(self, &mut *store)?;
                match opener.run()? {
                    Opened::Served => {
                        let scope = ptr::from_mut(opener.sc);
                        return Ok(OpenScope::from_served(scope, self.summary.take()));
                    }
                    Opened::Refused(why) => {
                        note_fallback(why);
                        opener.abandon()?;
                        return Ok(None);
                    }
                    Opened::Retry => {
                        opener.abandon()?;
                        self.request.retried = true;
                        continue;
                    }
                    Opened::Stale(stale) => stale,
                }
            };
            let (state, missing) = match stale {
                Stale::Schema => (3, 0),
                Stale::Replaced(part_gen) => (4, part_gen),
                Stale::NullFilter => (5, 0),
            };
            // SAFETY: the relation is open.
            unsafe { sift_pg_w5b_open_stale_err(self.base.as_ptr(), self.ord, state, missing) }?;
        }
    }
}
/// One attempt to open a summary; everything it allocates is in `cx`.
struct Opener<'r, 'cx> {
    read: &'r ScopeRead<'r, 'r>,
    rel: *mut HostRel,
    /// The relation the summary is stored in.
    owner: *mut HostRel,
    heap: *mut HostRel,
    store: &'cx mut CF2Store,
    cx: *mut HostMemCtx,
    plan: &'cx CPlanSnapshot,
    sref: Option<&'cx CSiftManifestScopeRef>,
    sc: &'cx mut ScopeHandle,
    cfg: &'cx mut CScopeCfgFull,
    p: Option<&'cx mut CScopeParts>,
    /// The members changed since the summary, before their translation to codes.
    edits: &'cx [i64],
}
fn unopened() -> SiftError {
    SiftError::invariant("scope parts are read before they are opened")
}
impl<'r, 'cx> Opener<'r, 'cx> {
    /// # Safety
    /// The relations of the read are open and its snapshot is live while the opened scope is used.
    unsafe fn new(read: &'r ScopeRead<'r, 'r>, store: &'cx mut CF2Store) -> Result<Self, SiftError> {
        let (rel, mut cx, mut plan) = (read.base.as_ptr(), ptr::null_mut(), ptr::null());
        // SAFETY: the relation of the read is open; `cx` holds the handle, the plan and the reference.
        unsafe {
            sift_pg_base::guard::call_host(|eb| {
                let name = c"sift scope reader".as_ptr();
                sift_pg_mcxt_create(sift_pg_base::pg::context(mcxt_current()), name, false, &mut cx, eb)
            })?;
            sift_pg_w5b_plan_get(&*rel, sift_pg_base::pg::context(cx), true, &mut plan)?;
            let _cx = PgMcxtGuard::switch(cx);
            let sc = &mut *host_palloc(size_of::<ScopeHandle>(), true)?.cast::<ScopeHandle>();
            let cfg = &mut *host_palloc(size_of::<CScopeCfgFull>(), false)?.cast::<CScopeCfgFull>();
            let sref = pg_try_copy(|| storage_ref(&read.storage(), plan.cast(), read.ord))??.as_ref();
            let heap = if sift_pg_store_is_table(ptr::from_ref(store).cast()) {
                rel
            } else {
                FactTable::of(&*rel)?.into_raw()
            };
            let (owner, plan) = (read.summaries(), &*plan.cast::<CPlanSnapshot>());
            Ok(Self { read, rel, owner, heap, store, cx, plan, sref, sc, cfg, p: None, edits: &[] })
        }
    }
    unsafe fn run(&mut self) -> Result<Opened, SiftError> {
        // SAFETY: `new` created `cx`.
        unsafe {
            let _cx = PgMcxtGuard::switch(self.cx);
            open_scope(self, &self.read.request)
        }
    }
    fn meta(&self) -> &SiftScopeMetaC {
        &self.sc.meta
    }
    fn parts(&mut self) -> Result<&mut CScopeParts, SiftError> {
        self.p.as_deref_mut().ok_or_else(unopened)
    }
    unsafe fn abandon(self) -> Result<(), SiftError> {
        // SAFETY: `new` allocated the handle; nothing of `cx` is used afterwards.
        unsafe {
            self.sc.close_reader()?;
            pg_mcxt_delete(self.cx);
            if self.heap != self.rel {
                sift_pg_w4_table_close_nolock(self.heap);
            }
        }
        Ok(())
    }
}
