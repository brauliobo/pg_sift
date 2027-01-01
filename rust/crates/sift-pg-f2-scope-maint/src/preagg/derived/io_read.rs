use crate::c::CAbiHost;
use crate::guard::opt_slice_mut;
use crate::preagg::derived::abi::{DerivedBranchEntry, DirShape, SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::pages::DirPages;
use core::ffi::c_int;
use core::ptr::{self, NonNull};
use sift_abi::handles::SiftBlockSort;
use sift_f2_derived::host_io::dir_read::{DecodedDirRoot, DerivedRecSink, read_cursor_node_io, read_dir_io};
use sift_f2_derived::host_io::ledger_queries::{
    RetireDiffSink, ledgers_payloads_identical_io, ledgers_same_records_io, records_unsettled_carry_ok,
    retirement_diff_io,
};
use sift_host::SiftError;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_core::sys::runtime::spool::RecordSpool;
struct CRecSink<'a> {
    spool: Option<RecordSpool<SiftDerivedRecord>>,
    records: &'a mut [SiftDerivedRecord],
    pos: usize,
}
impl DerivedRecSink for CRecSink<'_> {
    fn put_record(&mut self, rec: &sift_f2_derived::record::DerivedRecord) -> Result<(), SiftError> {
        let record = SiftDerivedRecord::from(*rec);
        if let Some(spool) = self.spool {
            return spool.push(&record);
        }
        if let Some(slot) = self.records.get_mut(self.pos) {
            *slot = record;
            self.pos += 1;
        }
        Ok(())
    }
}
fn apply_decoded_root(led: &mut SiftDerivedLedger, root: &DecodedDirRoot) {
    unsafe {
        sift_pg_base::guard::copy_opt(root.link_header_bytes.as_ptr(), ptr::from_mut(&mut led.header).cast::<u8>(), 48);
    }
    led.keyed = root.keyed;
    led.v3 = root.v3;
    led.v4 = root.v4;
    led.root_blk = root.root_blk;
    let f = &root.fields;
    led.has_dv = f.has_dv;
    led.lookup_certified = f.lookup_certified;
    led.has_diag = f.has_diag;
    led.total_slack_bytes = f.total_slack_bytes;
    led.diag_flags = f.diag_flags;
    led.diag_dirty_granules = f.diag_dirty_granules;
    led.next_slice_id = f.next_slice_id;
    led.corr_ack_seq = f.corr_ack_seq;
    led.epoch_digest = root.epoch_digest;
    led.epoch_levels = root.epoch_levels;
    led.epoch_pages = root.epoch_pages;
    led.validated = f.validated;
    led.resume = f.resume;
    led.certified_lookup = f.certified_lookup;
}
pub(crate) unsafe fn sift_rs_derived_dir_read_io(
    pages: &mut DirPages<'_>,
    root_blk: u32,
    root_gen: u64,
    nrecords: u32,
    packed: bool,
    slices: bool,
    expect_v3: bool,
    expect_v4: bool,
    header_only: bool,
    first_out: *mut SiftDerivedRecord,
    ledger: &mut SiftDerivedLedger,
    pages_read_out: &mut u64,
    epoch_pages_read_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cx = McxtRef::from_raw(ptr::null_mut());
        let spool = ledger.input;
        let in_memory = if header_only || spool.is_some() { 0 } else { nrecords as usize };
        let mut sink = CRecSink { spool, records: cx.alloc_zeroed_slice(in_memory)?, pos: 0 };
        let res = read_dir_io(
            pages,
            &CAbiHost,
            &mut sink,
            root_blk,
            root_gen,
            nrecords as usize,
            packed,
            slices,
            expect_v3,
            expect_v4,
            header_only,
            !first_out.is_null(),
        )?;

        apply_decoded_root(ledger, &res.root);
        ledger.epochs = CountedArray::copy_in(cx, &res.epochs)?;
        if let Some(ref r0) = res.first_record
            && !first_out.is_null()
        {
            first_out.write((*r0).into());
        }
        if !header_only {
            ledger.records =
                sift_pg_base::abi::counted::BorrowedCountedArray::from_slice(&sink.records[..sink.pos])?.into_raw();
            ledger.blocks = CountedArray::copy_in(cx, &res.blocks)?;
            ledger.leaf_ends = CountedArray::copy_in(cx, &res.leaf_ends)?;
            ledger.epoch_leaf_ends = CountedArray::copy_in(cx, &res.epoch_leaf_ends)?;
            ledger.epochs_rev = res.epochs_rev;
            ledger.n = res.nrecords as i32;
            ledger.gens.set(res.gens);
            ledger.has_batch_cd = res.has_batch_cd;
            ledger.gens_valid.set(true);
        }
        *pages_read_out = res.pages_read;
        *epoch_pages_read_out = res.epoch_pages_read;

        Ok(())
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCursorNodeOutC {
    pub level: c_int,
    pub count: c_int,
    pub fence_first_gen: u64,
    pub fence_first_gran: u32,
    pub _pad0: u32,
    pub fence_last_gen: u64,
    pub fence_last_end: u64,
    pub store_leaf: bool,
    pub _pad1: [u8; 7],
    pub epoch_pages_read: u64,
}
pub(crate) unsafe fn sift_rs_derived_cursor_read_node_io(
    pages: &mut DirPages<'_>,
    blk: u32,
    root_gen: u64,
    shape: *mut DirShape,
    ledger: &mut SiftDerivedLedger,
    packed: bool,
    slices: bool,
    level: c_int,
    at: c_int,
    wanted_gen: u64,
    wanted_granule: u32,
    v3_branch_out: *mut DerivedBranchEntry,
    v2_branch_out: *mut u32,
    leaf_out: *mut SiftDerivedRecord,
    node_out: &mut SiftCursorNodeOutC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (sh, lm) = (*shape, ledger.header.link_mode);
        let res = read_cursor_node_io(
            pages,
            &CAbiHost,
            blk,
            root_gen,
            sh.nrecords.max(0) as usize,
            sh.levels.max(0) as usize,
            sh.fan.max(0) as usize,
            &sh.count,
            sh.keyed,
            sh.v3,
            sh.v4,
            lm,
            packed,
            slices,
            if level < 0 { None } else { Some(level as usize) },
            at.max(0) as usize,
            wanted_gen,
            wanted_granule,
        )?;

        if let Some(ref dr) = res.root {
            apply_decoded_root(ledger, dr);
            let s = &mut *shape;
            s.keyed = dr.keyed;
            s.v3 = dr.v3;
            s.v4 = dr.v4;
            s.fan = dr.fan as i32;
            s.levels = dr.levels as i32;
            s.npages = dr.npages as i32;
            s.count = dr.count;
            s.offset = dr.offset;
        }
        let cnt = if res.level > 0 {
            if !res.v3_branches.is_empty() && !v3_branch_out.is_null() {
                opt_slice_mut(v3_branch_out, res.v3_branches.len()).copy_from_slice(&res.v3_branches);
                res.v3_branches.len() as i32
            } else if !res.v2_branches.is_empty() && !v2_branch_out.is_null() {
                opt_slice_mut(v2_branch_out, res.v2_branches.len()).copy_from_slice(&res.v2_branches);
                res.v2_branches.len() as i32
            } else {
                0
            }
        } else {
            if res.store_leaf && !res.leaf_records.is_empty() && !leaf_out.is_null() {
                for (i, &record) in res.leaf_records.iter().enumerate() {
                    leaf_out.add(i).write(record.into());
                }
            }
            res.leaf_records.len() as i32
        };
        *node_out = SiftCursorNodeOutC {
            level: res.level as i32,
            count: cnt,
            fence_first_gen: res.fence_first_gen,
            fence_first_gran: res.fence_first_gran,
            _pad0: 0,
            fence_last_gen: res.fence_last_gen,
            fence_last_end: res.fence_last_end,
            store_leaf: res.store_leaf,
            _pad1: [0; 7],
            epoch_pages_read: res.epoch_pages_read,
        };

        Ok(())
    }
}
/// Whether two ledgers of as many records have the same ones, or at least the same payloads.
pub(crate) fn ledgers_equal(
    mut a: &SiftDerivedLedger,
    mut b: &SiftDerivedLedger,
    payloads_only: bool,
) -> Result<bool, SiftError> {
    let n = a.len();
    if payloads_only {
        ledgers_payloads_identical_io(&mut a, &mut b, n)
    } else {
        ledgers_same_records_io(&mut a, &mut b, n)
    }
}
struct CRetireSink(NonNull<SiftBlockSort>);
impl RetireDiffSink for CRetireSink {
    fn put_live_gen(&mut self, derived_gen: u64) -> Result<(), SiftError> {
        unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                crate::f2::preagg::common::sift_bsort_put_raw(
                    self.0.as_ptr(),
                    derived_gen,
                    ptr::from_ref(&derived_gen).cast::<u8>(),
                    8,
                );
            })
        }
    }
    fn put_retired_part(&mut self, derived_gen: u64, part_raw: &[u8; 312]) -> Result<(), SiftError> {
        unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                crate::f2::preagg::common::sift_bsort_put_raw(self.0.as_ptr(), derived_gen, part_raw.as_ptr(), 312);
            })
        }
    }
}
/// # Safety
/// `sort` is live and takes records.
pub(crate) unsafe fn retirement_diff(
    mut ledger: &SiftDerivedLedger,
    mut previous: &SiftDerivedLedger,
    sort: NonNull<SiftBlockSort>,
) -> Result<(), SiftError> {
    let (now, before) = (ledger.len(), previous.len());
    let link_mode = ledger.header.link_mode;
    retirement_diff_io(&mut ledger, now, &mut previous, before, link_mode, &mut CRetireSink(sort))
}
/// Whether every summary of a source allows its deletes to settle later.
pub(crate) fn unsettled_carry_ok(
    mut previous: &SiftDerivedLedger,
    src_gen: u64,
    by_granule: bool,
) -> Result<bool, SiftError> {
    let (first, count) = (previous.lower(src_gen)?, previous.len());
    records_unsettled_carry_ok(&mut previous, count, first, src_gen, by_granule)
}
