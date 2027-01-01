//! Pages of an open relation of Format 1, checked before anybody reads or changes them.
use crate::store::host::sift_f1c_recovery_in_progress;
use crate::store::shims::sift_f1c_dir_has_page_try;
use crate::store::store::page_corrupt;
use sift_abi::HostRel;
use sift_host::{RelHandle, SiftError, SiftErrorKind};
use sift_page::{PageAt, PageBytes, PageEdit, PageEditor, PageId, PageSource, PinnedPage, payload};
use sift_pg_base::pg::pages::PgPages;
/// The pages of a Format 1 relation. A page that a standby recycled during a scan asks for a retry.
///
/// # Safety
/// As for [`PgPages::new`].
pub(crate) unsafe fn f1_pages(rel: &HostRel) -> PgPages<'_> {
    // SAFETY: the caller keeps the promises of `new`.
    unsafe { PgPages::new(RelHandle::from_raw(rel.as_ptr()), refuse_page) }
}
/// The pages of an open index.
pub fn sift_index_pages(index: &HostRel) -> PgPages<'_> {
    // SAFETY: a `&HostRel` is an open relation, and every pin belongs to the current resource owner.
    unsafe { f1_pages(index.as_ptr()) }
}
fn refuse_page(pages: &PgPages<'_>, at: PageAt, expected: Option<PageId>, found: SiftError) -> SiftError {
    let Some(id) = expected else {
        return found;
    };
    // SAFETY: the source keeps its relation open.
    let rel = unsafe { &*pages.rel().as_raw() };
    if id.generation != 0 && sift_f1c_recovery_in_progress() {
        match sift_f1c_dir_has_page_try(rel, id.generation, id.kind, at.block.as_u32()) {
            Ok(true) => {}
            Ok(false) => {
                let msg = "sift segment recycled during scan, retry".to_owned();
                return SiftError::new(SiftErrorKind::Serialization { msg });
            }
            Err(failed) => return failed,
        }
    }
    match found.kind() {
        SiftErrorKind::CorruptIndex { .. } => page_corrupt(rel, id.kind, found.damage_text().into_owned()),
        _ => found,
    }
}
/// Shows the share-locked page `block` to `read` when it is the page that `id` names.
pub(crate) fn read_page<R>(
    pages: &PgPages<'_>,
    block: u32,
    id: PageId,
    read: impl FnOnce(&PageBytes) -> Result<R, SiftError>,
) -> Result<R, SiftError> {
    let at = PageAt::main(block);
    let pin = pages.pin(at)?;
    let found = {
        let page = pin.read()?;
        match payload(at.block, &page, id) {
            Ok(_) => return read(&page),
            Err(found) => found,
        }
    };
    Err(PageSource::refuse(pages, Some(at), id, found))
}
/// Lets `change` edit the page `block` that `id` names, and logs the page when it reports a change.
pub(crate) fn change_page(
    pages: &PgPages<'_>,
    block: u32,
    id: PageId,
    change: impl FnOnce(&mut PageBytes) -> Result<bool, SiftError>,
) -> Result<(), SiftError> {
    let at = PageAt::main(block);
    let mut edit = pages.edit()?;
    let slot = edit.change(at)?;
    if let Err(found) = payload(at.block, edit.page(slot), id).map(|_| ()) {
        drop(edit);
        return Err(PageSource::refuse(pages, Some(at), id, found));
    }
    if change(edit.page_mut(slot))? {
        edit.commit()?;
    }
    Ok(())
}
