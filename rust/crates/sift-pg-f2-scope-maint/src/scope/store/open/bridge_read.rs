//! What a scope read holds of the compaction bridge: the pin that keeps its records,
//! the generations that replaced a named part and the retired parts no summary names.
use super::super::dj_rt::{
    sift_pg_bridge_pin_rel, sift_pg_bridge_register_cbs, sift_pg_bridge_register_mcxt, sift_pg_bridge_unpin_lockrel,
};
use super::super::pg::sift_pg_mcxt_of;
use super::super::structs::CScopeParts;
use crate::shared::SiftPartDesc;
use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use sift_host::SiftError;
use std::collections::{BTreeMap, BTreeSet, HashSet};
#[derive(Copy, Clone)]
pub(crate) struct UnnamedPart {
    pub desc: SiftPartDesc,
    pub part_id: u64,
    pub dead: *const c_void,
}
struct Pin {
    lock_rel: u64,
    subxid: u32,
}
#[derive(Default)]
struct ReadHold {
    pin: Option<Pin>,
    replacements: HashSet<u64>,
    unnamed: Vec<UnnamedPart>,
    unnamed_gens: HashSet<u64>,
}
sift_pg_base::pg_backend_local! {
    static HELD: RefCell<BTreeMap<usize, ReadHold>> = const { RefCell::new(BTreeMap::new()) };
    static WARNED_EM: RefCell<BTreeSet<u32>> = const { RefCell::new(BTreeSet::new()) };
    static CALLBACKS: Cell<bool> = const { Cell::new(false) };
}
fn ensure_callbacks() {
    if !CALLBACKS.with(|registered| registered.replace(true)) {
        sift_pg_bridge_register_cbs();
    }
}
pub(crate) fn first_em_warning(oid: u32) -> bool {
    ensure_callbacks();
    WARNED_EM.with(|warned| warned.borrow_mut().insert(oid))
}
fn with_held<R>(f: impl FnOnce(&mut BTreeMap<usize, ReadHold>) -> R) -> R {
    HELD.with(|held| f(&mut held.borrow_mut()))
}
/// The bridge state of one read, dropped with the memory context of its parts.
#[derive(Copy, Clone)]
pub(crate) struct BridgeRead(*const CScopeParts);
impl BridgeRead {
    /// # Safety
    /// `p` was allocated in a memory context and lives while the value is used.
    pub(crate) unsafe fn of(p: &CScopeParts) -> Self {
        Self(p)
    }
    fn update<R>(self, f: impl FnOnce(&mut ReadHold) -> R) -> Result<R, SiftError> {
        let key = self.0.addr();
        if !with_held(|held| held.contains_key(&key)) {
            // SAFETY: `of` takes parts that are a live chunk of a memory context.
            unsafe { sift_pg_bridge_register_mcxt(sift_pg_mcxt_of(self.0), self.0.cast()) }?;
        }
        Ok(with_held(|held| f(held.entry(key).or_default())))
    }
    fn get<R>(self, f: impl FnOnce(&mut ReadHold) -> Option<R>) -> Option<R> {
        with_held(|held| held.get_mut(&self.0.addr()).and_then(f))
    }
    pub(super) fn pin(self) -> Result<(), SiftError> {
        if self.update(|held| held.pin.is_some())? {
            return Ok(());
        }
        ensure_callbacks();
        let (mut lock_rel, mut subxid) = (0, 0);
        // SAFETY: `of` takes live parts, whose relation is open.
        unsafe { sift_pg_bridge_pin_rel((*self.0).relation(), &mut lock_rel, &mut subxid) }?;
        self.update(|held| held.pin = Some(Pin { lock_rel, subxid }))
    }
    pub(super) fn unpin(self) {
        if let Some(pin) = self.get(|held| held.pin.take()) {
            sift_pg_bridge_unpin_lockrel(pin.lock_rel);
        }
    }
    pub(crate) fn mark_replacements(self, gens: impl IntoIterator<Item = u64>) -> Result<(), SiftError> {
        self.update(|held| held.replacements.extend(gens.into_iter().filter(|&g| g != 0)))
    }
    pub(crate) fn is_replacement(self, part_gen: u64) -> bool {
        self.get(|held| Some(held.replacements.contains(&part_gen))) == Some(true)
    }
    pub(crate) fn mark_unnamed(self, part: UnnamedPart) -> Result<(), SiftError> {
        self.update(|held| {
            if part.desc.part_gen != 0 && held.unnamed_gens.insert(part.desc.part_gen) {
                held.unnamed.push(part);
            }
        })
    }
    /// The retired parts the summary does not name, copied one by one: the caller may raise.
    pub(crate) fn unnamed(self) -> impl Iterator<Item = UnnamedPart> {
        (0..).map_while(move |i| self.get(|held| held.unnamed.get(i).copied()))
    }
}
pub extern "C" fn sift_rs_f2b_bridge_xact_end() {
    crate::ffi_catch_or!((), {
        WARNED_EM.with(|warned| warned.borrow_mut().clear());
        with_held(|held| held.values_mut().for_each(|read| read.pin = None));
    });
}
pub extern "C" fn sift_rs_f2b_bridge_subxact_end(is_abort: bool, is_commit: bool, my_subid: u32, parent_subid: u32) {
    crate::ffi_catch_or!((), {
        with_held(|held| {
            for read in held.values_mut() {
                match &mut read.pin {
                    Some(pin) if pin.subxid == my_subid && is_abort => read.pin = None,
                    Some(pin) if pin.subxid == my_subid && is_commit => pin.subxid = parent_subid,
                    _ => {}
                }
            }
        });
    });
}
pub extern "C" fn sift_rs_f2b_bridge_unlink(owner: *const c_void) {
    crate::ffi_catch_or!((), {
        if let Some(ReadHold { pin: Some(pin), .. }) = with_held(|held| held.remove(&owner.addr())) {
            sift_pg_bridge_unpin_lockrel(pin.lock_rel);
        }
    });
}
