use crate::store::ops::CSiftDirChange;
use crate::store::types::{CSiftExtent, CSiftF1MetaPage, CSiftSegEntry};
use crate::store::upd_run::try_store_update;
use core::ptr;
use sift_f1_store::dir_substrate::wire::SiftSegKind;
use sift_host::SiftError;
/// The meta page and the working copy of the directory while an update of both is open.
pub(crate) struct DirEdit<'a> {
    pub(crate) meta: &'a mut CSiftF1MetaPage,
    segs: &'a mut [CSiftSegEntry],
    used: usize,
}
pub(crate) type DirMutator<'a> = &'a mut dyn FnMut(&mut DirEdit<'_>);
impl<'a> DirEdit<'a> {
    /// `segs` is the whole room of the copy, of which the first `used` entries are the directory.
    pub(crate) fn new(meta: &'a mut CSiftF1MetaPage, segs: &'a mut [CSiftSegEntry], used: usize) -> Self {
        Self { meta, segs, used }
    }
    /// The number of entries, which passes the room when an update announced too few new ones; the update then fails.
    pub(crate) fn len(&self) -> usize {
        self.used
    }
    pub(crate) fn segs(&self) -> &[CSiftSegEntry] {
        &self.segs[..self.used.min(self.segs.len())]
    }
    pub(crate) fn segs_mut(&mut self) -> &mut [CSiftSegEntry] {
        let n = self.used.min(self.segs.len());
        &mut self.segs[..n]
    }
    pub(crate) fn generation_mut(&mut self, generation: u64) -> impl Iterator<Item = &mut CSiftSegEntry> {
        self.segs_mut().iter_mut().filter(move |s| s.generation == generation)
    }
    pub(crate) fn push(&mut self, entry: CSiftSegEntry) {
        if let Some(slot) = self.segs.get_mut(self.used) {
            *slot = entry;
        }
        self.used += 1;
    }
    /// Adds written segments and counts their rows.
    pub(crate) fn publish(&mut self, segs: &[CSiftSegEntry]) {
        for &seg in segs {
            self.push(seg);
            self.meta.ndocs += seg.ndocs;
        }
    }
    /// Seals the write buffer `sealed` and opens `fresh` in its place.
    pub(crate) fn swap_active(&mut self, sealed: u64, fresh: CSiftSegEntry) {
        for s in self.generation_mut(sealed) {
            s.kind = SiftSegKind::WbufSealed as u8;
        }
        self.push(fresh);
    }
}
/// Changes the directory of `rel` in one logged step; `nadd` bounds the entries that `edit` adds.
pub(crate) fn update_dir(
    rel: *mut sift_abi::HostRel,
    nadd: usize,
    edit: impl FnMut(&mut DirEdit<'_>),
) -> Result<(), SiftError> {
    update_dir_release(rel, nadd, &[], edit)
}
/// Like [`update_dir`], and frees the blocks of `release` with the same record.
pub(crate) fn update_dir_release(
    rel: *mut sift_abi::HostRel,
    nadd: usize,
    release: &[CSiftExtent],
    mut edit: impl FnMut(&mut DirEdit<'_>),
) -> Result<(), SiftError> {
    let chg = CSiftDirChange {
        release: release.as_ptr(),
        nrelease: release.len() as i32,
        nadd: nadd as i32,
        ..CSiftDirChange::default()
    };
    try_store_update(rel, &chg, Some(&mut edit), true, ptr::null_mut())
}
