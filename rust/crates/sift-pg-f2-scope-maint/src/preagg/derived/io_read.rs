use crate::c::CAbiHost;
use crate::f2::preagg::common::host_alloc_array;
use crate::guard::opt_slice_mut;
use crate::preagg::derived::abi::{DerivedBranchEntry, DirShape, SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::io::{CPageHost, CRecReader, SiftDerivedIoHostC};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_derived::host_io::dir_read::{DecodedDirRoot, DerivedRecSink, read_cursor_node_io, read_dir_io};
use sift_f2_derived::host_io::ledger_queries::{
    RetireDiffSink, granule_record_pos_io, ledgers_payloads_identical_io, ledgers_same_records_io, lower_bound_io,
    records_unsettled_carry_ok, retirement_diff_io,
};
use sift_host::SiftError;
struct CRecSink {
    ctx: *mut c_void,
    records_ptr: *mut SiftDerivedRecord,
    pos: usize,
}
impl DerivedRecSink for CRecSink {
    fn put_raw(&mut self, raw: &[u8; 384]) -> Result<(), SiftError> {
        unsafe {
            if !self.ctx.is_null() {
                sift_pg_base::pg::pg_try_call(|| {
                    sift_pg_core::sys::runtime::spool::sift_spool_write(
                        self.ctx.cast(),
                        raw.as_ptr().cast(),
                        size_of::<SiftDerivedRecord>(),
                    );
                })?;
            } else if !self.records_ptr.is_null() {
                sift_pg_base::guard::copy_opt(raw.as_ptr(), self.records_ptr.add(self.pos).cast::<u8>(), 384);
                self.pos += 1;
            }
            Ok(())
        }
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
fn alloc_copy_slice<T: Copy>(src: &[T], min_one: bool) -> *mut T {
    let cap = if min_one { src.len().max(1) } else { src.len() };
    unsafe {
        let p = host_alloc_array::<T>(cap, false);
        if !src.is_empty() {
            opt_slice_mut(p, src.len()).copy_from_slice(src);
        }
        p
    }
}
pub(crate) unsafe fn sift_rs_derived_dir_read_io(
    host: &SiftDerivedIoHostC,
    root_blk: u32,
    root_gen: u64,
    nrecords: u32,
    packed: bool,
    slices: bool,
    expect_v3: bool,
    expect_v4: bool,
    header_only: bool,
    first_out: *mut SiftDerivedRecord,
    sink_ctx: *mut c_void,
    ledger: *mut SiftDerivedLedger,
    pages_read_out: &mut u64,
    epoch_pages_read_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut h, rec_ptr) = (CPageHost(*host), (*ledger).records);
        let mut sink = CRecSink { ctx: sink_ctx, records_ptr: rec_ptr, pos: 0 };
        let res = read_dir_io(
            &mut h,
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

        let led = &mut *ledger;
        apply_decoded_root(led, &res.root);
        if !res.epochs.is_empty() {
            led.epochs = alloc_copy_slice(&res.epochs, false);
        }
        if let Some(ref raw0) = res.first_record
            && !first_out.is_null()
        {
            sift_pg_base::guard::copy_opt(raw0.as_ptr(), first_out.cast::<u8>(), 384);
        }
        if !header_only {
            led.blocks = alloc_copy_slice(&res.blocks, true);
            led.nblocks = res.blocks.len() as i32;
            led.leaf_end = alloc_copy_slice(&res.leaf_ends, true);
            led.nleaves = res.leaf_ends.len() as i32;
            if !res.epoch_leaf_ends.is_empty() {
                led.epoch_leaf_end = alloc_copy_slice(&res.epoch_leaf_ends, false);
                led.epoch_nleaves = res.epoch_leaf_ends.len() as i32;
            }
            led.epochs_rev = res.epochs_rev;
            led.n = res.nrecords as i32;
            led.gens = res.gens;
            led.has_batch_cd = res.has_batch_cd;
            led.gens_valid = true;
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
    host: &SiftDerivedIoHostC,
    blk: u32,
    root_gen: u64,
    shape: *mut DirShape,
    ledger: *mut SiftDerivedLedger,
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
        let (mut h, sh, lm) = (CPageHost(*host), *shape, (*ledger).header.link_mode);
        let res = read_cursor_node_io(
            &mut h,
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
            apply_decoded_root(&mut *ledger, dr);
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
                for (i, r) in res.leaf_records.iter().enumerate() {
                    sift_pg_base::guard::copy_opt(r.as_ptr(), leaf_out.add(i).cast::<u8>(), 384);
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
pub(crate) unsafe fn sift_rs_derived_lower_io(
    ledger: *mut SiftDerivedLedger,
    target_gen: u64,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        let (n, hv, hp, hg) = {
            let l = &*ledger;
            (l.n.max(0) as usize, l.hint_valid, l.hint_pos.max(0) as usize, l.hint_gen)
        };
        let mut r = CRecReader(ledger);
        let pos = lower_bound_io(&mut r, n, hv, hp, hg, target_gen)?;

        let l = &mut *ledger;
        if n > 0 {
            l.hint_pos = pos as i32;
            l.hint_gen = target_gen;
            l.hint_valid = true;
        }
        Ok(pos as i32)
    }
}
pub(crate) unsafe fn sift_rs_derived_granule_pos_io(
    ledger: *const SiftDerivedLedger,
    src_gen: u64,
    granule: u32,
) -> Result<c_int, sift_host::SiftError> {
    let n = unsafe { (*ledger).n.max(0) as usize };
    let mut r = CRecReader(ledger.cast_mut());
    let pos = granule_record_pos_io(&mut r, n, src_gen, granule)?;
    Ok(pos as i32)
}
pub(crate) unsafe fn sift_rs_derived_ledgers_equal_io(
    a: *const SiftDerivedLedger,
    b: *const SiftDerivedLedger,
    payloads_only: bool,
    same_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let n = unsafe { (*a).n.max(0) as usize };
    let mut ra = CRecReader(a.cast_mut());
    let mut rb = CRecReader(b.cast_mut());
    let same = if payloads_only {
        ledgers_payloads_identical_io(&mut ra, &mut rb, n)?
    } else {
        ledgers_same_records_io(&mut ra, &mut rb, n)?
    };
    *same_out = same;
    Ok(())
}
struct CRetireSink(*mut c_void);
impl RetireDiffSink for CRetireSink {
    fn put_live_gen(&mut self, derived_gen: u64) -> Result<(), SiftError> {
        unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                crate::f2::preagg::common::sift_bsort_put_raw(
                    self.0.cast(),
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
                crate::f2::preagg::common::sift_bsort_put_raw(self.0.cast(), derived_gen, part_raw.as_ptr(), 312);
            })
        }
    }
}
pub(crate) unsafe fn sift_rs_derived_retirement_diff_io(
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    sink_ctx: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let (cur_n, prev_n, lm) = unsafe {
        let ledger = &*ledger;
        (ledger.n.max(0) as usize, (*previous).n.max(0) as usize, ledger.header.link_mode)
    };
    let mut cur_r = CRecReader(ledger.cast_mut());
    let mut prev_r = CRecReader(previous.cast_mut());
    let mut sink = CRetireSink(sink_ctx);
    retirement_diff_io(&mut cur_r, cur_n, &mut prev_r, prev_n, lm, &mut sink)
}
/// Whether every summary of a source allows its deletes to settle later.
///
/// # Safety
/// `previous` is a live ledger nobody else reads during the call.
pub(crate) unsafe fn unsettled_carry_ok(
    previous: *const SiftDerivedLedger,
    start_pos: c_int,
    src_gen: u64,
    by_granule: bool,
) -> Result<bool, SiftError> {
    let n = unsafe { (*previous).n.max(0) as usize };
    let mut r = CRecReader(previous.cast_mut());
    records_unsettled_carry_ok(&mut r, n, start_pos.max(0) as usize, src_gen, by_granule)
}
