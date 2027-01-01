//! The pages of a granule directory, read and written through shared buffers.

use crate::f2::consts::{F2C_PV_READ_EPOCHS, F2C_PV_WRITE_EPOCHS};
use crate::f2::preagg::common::f2c_phase_visit;
use crate::f2::preagg::pdl::derived_run::sift_derived_v3_phase_visit;
use crate::host::UncommittedGuard;
use sift_abi::HostRel;
use sift_f2_derived::host_io::DerivedPageHost;
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;
use sift_page::{PageAt, PageSource, PinnedPage};
use sift_pg_base::pg::pages::PgPages;
use sift_pg_f2_storage::manifest::rt::bulk::write_page_images;
use sift_pg_f2_storage::manifest::rt::io_meta::f2_pages;

#[derive(Debug)]
pub(crate) struct DirPages<'r> {
    index: &'r HostRel,
    pages: PgPages<'r>,
    guard: Option<&'r mut UncommittedGuard>,
}

impl<'r> DirPages<'r> {
    pub(crate) fn reading(index: &'r HostRel) -> Self {
        // SAFETY: a `&HostRel` is an open relation, and `read_page` drops its pin before it returns.
        Self { index, pages: f2_pages(index), guard: None }
    }

    /// New pages come from `guard`, which gives them back when the transaction fails.
    pub(crate) fn writing(index: &'r HostRel, guard: &'r mut UncommittedGuard) -> Self {
        Self { guard: Some(guard), ..Self::reading(index) }
    }
}

impl DerivedPageHost for DirPages<'_> {
    fn note_read_epochs(&mut self) {
        f2c_phase_visit(F2C_PV_READ_EPOCHS);
    }

    fn note_write_epochs(&mut self) {
        f2c_phase_visit(F2C_PV_WRITE_EPOCHS);
    }

    fn note_v3_check_branch(&mut self) {
        sift_derived_v3_phase_visit(0);
    }

    fn note_v3_branch_summary(&mut self) {
        sift_derived_v3_phase_visit(1);
    }

    fn read_page(&mut self, blk: u32, out: &mut [u8; BLCKSZ]) -> Result<(), SiftError> {
        out.copy_from_slice(&*self.pages.pin(PageAt::main(blk))?.read()?);
        Ok(())
    }

    fn alloc_meta(&mut self) -> Result<u32, SiftError> {
        let guard = self.guard.as_deref_mut().ok_or_else(|| SiftError::invalid("no guard for a new directory page"))?;
        guard.alloc_meta(self.index)
    }

    fn write_pages(&mut self, blks: &[u32], images: &[[u8; BLCKSZ]]) -> Result<(), SiftError> {
        write_page_images(self.index, blks, images)
    }
}
