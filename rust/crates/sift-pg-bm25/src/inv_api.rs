use crate::SiftTermFreq;
use crate::dispatch::io::{pg_blob_max, pg_dict_max, pg_inv_pool_max, pg_inv_run_docs_limit, pg_seg_postings_knob};
use crate::host::{ContextBox, check_interrupts_err, mcxt_create, pg_mcxt_delete};
use crate::index_access::host::system::bm25a_alloc_small_max;
use crate::runs::entry::run_new_home;
use crate::runs::{CRunIO, CSiftRun, io_put_rs, run_sample_rs, sift_rs_r3_io_init_write, sift_rs_r3_run_finish};
use sift_abi::HostMemCtx;
use sift_bm25::inv_buf::InvTermInput;
use sift_bm25::inv_driver::{InvDriver, InvHost, POOL_MAX_BLOCKS};
use sift_host::SiftError;

struct BuildMemory<'a> {
    parent: &'a HostMemCtx,
}
/// The terms of a document as a buffer takes them.
pub(crate) fn buffer_terms<'t>(terms: &[SiftTermFreq<'t>]) -> Vec<InvTermInput<'t>> {
    let input = |t: &SiftTermFreq<'t>| InvTermInput {
        term: t.term(),
        hash: t.hash,
        tf: t.tf,
        pos: t.positions(),
        r#ref: t.r#ref,
    };
    terms.iter().map(input).collect()
}

#[inline]
fn seg_postings_for(budget: usize) -> u64 {
    let knob = pg_seg_postings_knob();
    sift_pg_core::sys::shm::bm25_runs::sift_rs_seg_postings(budget, knob)
}

impl InvHost for BuildMemory<'_> {
    fn check_reserve(&mut self, build_limit: usize, bytes: usize, rs_live: usize) -> Result<(), SiftError> {
        unsafe extern "C" {
            fn sift_host_postings_limit(
                live: usize,
                bytes: usize,
                limit: usize,
                eb: *mut sift_abi::SiftErrBuf,
            ) -> sift_abi::SiftStatus;
        }
        if build_limit == 0 {
            return Ok(());
        }
        // SAFETY: `self.parent` is a valid PG memory context.
        let live = unsafe { sift_pg_base::pg::mcxt::mcxt_allocated(crate::host::context_ptr(Some(self.parent)), true) }
            .saturating_add(rs_live);
        if bytes.checked_add(bm25a_alloc_small_max()).is_some_and(|need| need <= build_limit.saturating_sub(live)) {
            return Ok(());
        }
        crate::host::call_host(|eb| unsafe { sift_host_postings_limit(live, bytes, build_limit, eb) })
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts_err()
    }
}

impl InvHost for CRunIO {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts_err()
    }
    fn run_sample(&mut self, term: &[u8]) -> Result<(), SiftError> {
        run_sample_rs(self, term)
    }
    fn run_put(&mut self, data: &[u8]) -> Result<(), SiftError> {
        io_put_rs(self, data)
    }
}

#[inline]
fn pool_max() -> u32 {
    let k = pg_inv_pool_max();
    if k > 0 { k } else { POOL_MAX_BLOCKS }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn build_buffer(
    budget: usize,
    scan_budget: usize,
    fill: usize,
    parent: &HostMemCtx,
    positions: bool,
    f21: bool,
    attr_layout: u16,
    nfields: i32,
) -> Result<ContextBox<InvDriver>, SiftError> {
    let mut driver =
        InvDriver::new(budget, positions, seg_postings_for(budget.min(2usize << 30)), pg_blob_max(false), pool_max());
    driver.set_build_limit(scan_budget, fill);
    driver.set_f21(f21, seg_postings_for(driver.budget), pg_blob_max(f21));
    driver.set_attrs(attr_layout)?;
    if nfields > 0 {
        driver.set_fields(nfields)?;
    }
    unsafe { ContextBox::new(Some(parent), driver) }
}

pub(crate) fn add_document(
    driver: &mut InvDriver,
    parent: &HostMemCtx,
    key: u64,
    terms: &[SiftTermFreq<'_>],
    dl: u32,
    doc: &crate::index_access::build::PageDoc,
    room: usize,
) -> Result<Option<bool>, SiftError> {
    let mut inputs = buffer_terms(terms);
    let blocks = pool_max();
    if !driver.admit(&mut inputs, blocks, bm25a_alloc_small_max(), room) {
        return Ok(None);
    }
    let attrs = &doc.attrs[..driver.nattrs()];
    driver
        .add_attrs(
            &mut BuildMemory { parent },
            key,
            &mut inputs,
            dl,
            attrs,
            doc.nulls,
            blocks,
            pg_inv_run_docs_limit(),
            pg_dict_max(driver.f21),
        )
        .map(Some)
}
unsafe fn with_temp_mcxt<T>(
    parent: Option<&HostMemCtx>,
    name: &'static core::ffi::CStr,
    body: impl FnOnce(&HostMemCtx) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    // SAFETY: creates a temporary child memory context, switches to it, runs `body`, and restores/deletes it.
    unsafe {
        let cx = mcxt_create(parent, name, false)?;
        let _old_mcxt = crate::dispatch::switch_context(cx.as_ref());
        let res = body(&*cx);
        drop(_old_mcxt);
        pg_mcxt_delete(cx.as_ref());
        res
    }
}

pub(crate) unsafe fn spill_buffer<'a>(
    driver: &mut InvDriver,
    parent: &'a HostMemCtx,
    home: &mut crate::runs::CRunHome,
) -> Result<&'a mut CSiftRun, SiftError> {
    unsafe {
        let run = run_new_home(Some(parent), home, driver.nf);
        with_temp_mcxt(Some(parent), c"sift inv spill", |_| {
            let mut io = CRunIO::default();
            let run = &mut *run;
            sift_rs_r3_io_init_write(&mut io, run, driver.budget)?;
            let meta = driver.spill_run(&mut io)?;
            run.ndocs = u64::from(meta.ndocs);
            run.sum_dl = meta.sum_dl;
            run.sum_fdl = meta.sum_fdl;
            sift_rs_r3_run_finish(run, &mut io)?;
            run.maxdf = meta.maxdf;
            run.maxblob = meta.maxblob;
            run.dict = meta.dict_bytes;
            Ok(())
        })?;
        Ok(&mut *run)
    }
}
