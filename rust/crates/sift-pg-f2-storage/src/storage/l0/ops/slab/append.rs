use sift_f2_l0::rows::Rows;
use sift_f2_l0::staged::PartRange;
use sift_f2_manifest::SiftPartitionEntry;
use sift_pg_base::guard::{call_host, host_out, opt_slice};
use sift_pg_base::pg::check_interrupts;
use sift_pg_base::zero::FromZeros;

use super::*;
use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::mf::rt_tail::part_tail_read_inner;
use crate::f2::storage::l0::ops::PartLock;
use crate::f2::storage::l0::ops::hot::lock_range_impl;
use crate::f2::storage::l0::ops::pg::slab::slab_commit_batches;
use crate::f2::storage::l0::rowbuf::{RowBufGuard, sift_r3_rowbuf_new_named};
use crate::f2::storage::l0::rows::slab_batches;

pub unsafe extern "C" fn sift_l0_slab_read(
    p_0: *mut sift_abi::HostRel,
    p_1: u64,
    p_2: u32,
    p_3: *mut sift_abi::HostRowBuf,
    p_4: *const sift_pg_base::abi::CSiftPartSpec,
    p_5: *mut sift_abi::HostSnap,
    p_6: *mut *mut u32,
    p_7: *mut c_int,
) -> bool {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, false, |out, eb| {
            sift_r3_l0_slab_read_full(
                p_0,
                p_1,
                p_2,
                p_3,
                p_4,
                p_5,
                SiftR3L0SlabReadFullArgs {
                    tid: 0,
                    want_cols: core::ptr::null(),
                    pages: p_6,
                    npages: p_7,
                    out,
                    err: eb,
                },
            )
        })
    }
}
pub unsafe fn sift_l0_slab_read_cols(
    p_0: *mut sift_abi::HostRel,
    p_1: u64,
    p_2: u32,
    p_3: *mut sift_abi::HostRowBuf,
    p_4: *const sift_pg_base::abi::CSiftPartSpec,
    p_5: *mut sift_abi::HostSnap,
    p_6: *const bool,
) -> bool {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, false, |out, eb| {
            sift_r3_l0_slab_read_full(
                p_0,
                p_1,
                p_2,
                p_3,
                p_4,
                p_5,
                SiftR3L0SlabReadFullArgs {
                    tid: 0,
                    want_cols: p_6,
                    pages: core::ptr::null_mut(),
                    npages: core::ptr::null_mut(),
                    out,
                    err: eb,
                },
            )
        })
    }
}
/// The heap addresses of the rows in the slab at `head`.
///
/// # Safety
/// `rel` must be open, and the spec that of its parts.
pub unsafe fn slab_tids(
    rel: *mut HostRel,
    part_id: u64,
    head: u32,
    spec: &CSiftPartSpec,
) -> Result<Vec<u64>, SiftError> {
    let mut rows = RowBufGuard(ptr::null_mut());
    let no_col = vec![false; spec.ncols.max(0) as usize];
    // SAFETY: the buffer is made here and lives until the addresses are copied.
    unsafe {
        call_host(|err| sift_r3_rowbuf_new_named(spec, c"sift slab addresses".as_ptr(), &raw mut rows.0, err))?;
        host_out(false, |out, err| {
            let (pages, npages) = (ptr::null_mut(), ptr::null_mut());
            let args = SiftR3L0SlabReadFullArgs { tid: 0, want_cols: no_col.as_ptr(), pages, npages, out, err };
            sift_r3_l0_slab_read_full(rel, part_id, head, rows.0.cast(), spec, ptr::null_mut(), args)
        })?;
        Ok(opt_slice((*rows.0).tid, (*rows.0).n as usize).to_vec())
    }
}
#[derive(Debug)]
pub struct SiftR3L0SlabReadFullArgs {
    pub tid: u64,
    pub want_cols: *const bool,
    pub pages: *mut *mut u32,
    pub npages: *mut c_int,
    pub out: *mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_l0_slab_read_full(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    head: u32,
    rb: *mut sift_abi::HostRowBuf,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    snap: *mut sift_abi::HostSnap,
    SiftR3L0SlabReadFullArgs { tid, want_cols, pages, npages, out, err }: SiftR3L0SlabReadFullArgs,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let first = BufGuard::read_share(rel, head)?;
            let is_dir = sift_l0_page_is_dir(first.page_ptr());
            let href = sift_f2_l0::l0_wire::slab_page_is_href(first.page());
            if href {
                drop(first);
                sift_r3_l0_href_read(rel, part_id, head, rb.cast(), snap, want_cols, pages, npages)?;
            } else if is_dir {
                drop(first);
                let start_n = (*rb.cast::<CRowBuf>()).n;
                let mut d = DirDecodeCtx {
                    rel,
                    rb: rb.cast::<CRowBuf>(),
                    spec,
                    want: want_cols,
                    tid,
                    start_n,
                    pages: Vec::new(),
                    collect_pages: !pages.is_null(),
                    err: None,
                };
                let mut hbuf = crate::f2::storage::l0::ops::pg::href_io::CHrefIo::zeroed();
                sift_r3_l0h_href_io_init(&raw mut hbuf, rel, part_id as u32);
                let io_ptr = &raw const hbuf.io;
                let v = CL0ScanVisitor {
                    batch: Some(dd_batch_cb),
                    refs: None,
                    page: Some(dd_page_cb),
                    after_page: None,
                    slab: None,
                    stop: Some(dd_stop_cb),
                    ctx: (&raw mut d).cast(),
                };
                l0_scan_impl(io_ptr, head, &v, true)?;
                if let Some(e) = d.err {
                    return Err(e);
                }
                if !pages.is_null() {
                    let pbuf = scope_alloc(d.pages.len().max(1) * 4, false)?.cast::<u32>();
                    opt_slice_mut(pbuf, d.pages.len()).copy_from_slice(&d.pages);
                    *pages = pbuf;
                }
                write_opt(npages, d.pages.len() as i32);
            } else {
                let start_n = (*rb.cast::<CRowBuf>()).n;
                let mut page_vec = Vec::new();
                walk_slab_chain_checked(rel, part_id as u32, head, first, |blk, bg| {
                    let info = inspect_slab_page(bg.page(), blk, part_id as u32, true)?;
                    let found = visit_page_batches(rel, blk, bg, info.used, info.hdr.nbatches, |bptr| {
                        sift_rs_l0_decode_batch_cols(rel, rb.cast(), spec, bptr, tid, want_cols)?;
                        Ok(tid != 0 && (*rb.cast::<CRowBuf>()).n > start_n)
                    })?;
                    page_vec.push(blk);
                    Ok(if found { INVALID_BLOCK_NUMBER } else { info.hdr.link_blk })
                })?;
                if !pages.is_null() {
                    let pbuf = scope_alloc(page_vec.len().max(1) * 4, false)?.cast::<u32>();
                    opt_slice_mut(pbuf, page_vec.len()).copy_from_slice(&page_vec);
                    *pages = pbuf;
                }
                write_opt(npages, page_vec.len() as i32);
            }
            write_opt(out, href);
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_l0_slab_write_part(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    rb_ptr: *mut CRowBuf,
    d: *mut CPartDesc,
    admission: *const CPartAdmission,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rb = &*rb_ptr.cast::<CRowBuf>();
        let tier = if rb.n >= SIFT_L0_TO_L1_DIRECT_ROWS { SIFT_TIER_WARM_L1 } else { SIFT_TIER_HOT_L0 };
        let mut ok = true;
        if rb.n == 0 {
            (*d).header_blk = INVALID_BLOCK_NUMBER;
            if !admission.is_null() {
                let mut acc = false;
                sift_r3_part_admission_accept(rel, admission, 0, &mut acc)?;
                if !acc {
                    ok = false;
                }
            }
        } else {
            let ncols = (*spec.cast::<c_int>()).max(1) as usize;
            let cols = scope_alloc(ncols * core::mem::size_of::<crate::f2::storage::abi::base::CColIn>(), false)?;
            let res: Result<(), SiftError> = (|| {
                let _ = sift_rowbuf_sort(rb_ptr.cast(), spec.cast());
                let mut moved = false;
                sift_r3_rowbuf_cluster_ex(
                    rb_ptr.cast(),
                    spec.cast(),
                    tier,
                    ptr::null_mut(),
                    ptr::null(),
                    true,
                    ptr::null_mut(),
                    &mut moved,
                )?;
                let mut rows = sift_rowbuf_rows(rb_ptr.cast(), cols.cast(), spec.cast());
                rows.admission = admission.cast();
                let pgen = if admission.is_null() { sift_r3_pf_manifest_new_gen_try(rel)? } else { 0 };
                let level = if tier == SIFT_TIER_WARM_L1 { 1u16 } else { 0u16 };
                sift_r3_part_write_rows(SiftR3PartWriteRowsArgs {
                    rel,
                    part_id: part_id as u32,
                    part_gen: pgen,
                    level,
                    tier,
                    rows: (&raw const rows).cast(),
                    memory: ptr::null_mut(),
                    out: d,
                })?;
                if (*d).header_blk == INVALID_BLOCK_NUMBER {
                    ok = false;
                } else if tier == SIFT_TIER_WARM_L1 {
                    sift_r3_l0c_note_direct_l1();
                }
                Ok(())
            })();
            scope_free(cols);
            res?;
        }
        if ok && rb.dropped_refs {
            sift_r3_l0c_slab_dropped_refs_conflict_try(rel)?;
        }
        write_opt(out, ok);
        Ok(())
    }
}
/// A slab that takes more batches, with the partition it belongs to held.
struct OpenSlab {
    _lock: PartLock,
    entry: SiftPartitionEntry,
    tail: CSiftPartTailView,
    chain: SlabChain,
}

enum Opened {
    Slab(Box<OpenSlab>),
    /// The partition became hot: its batches go to a shard.
    Hot,
    /// The rows of the slab at this block have to be written first.
    Full(u32),
    /// Not possible, for this reason.
    No(c_int),
}

/// Opens the slab of a partition for `count` batches. `shards` says whether they may go to a shard, `started` whether
/// some went there already.
unsafe fn open_slab(
    rel: *mut HostRel,
    range: &PartRange,
    count: usize,
    shards: bool,
    started: bool,
) -> Result<Opened, SiftError> {
    unsafe {
        let (part_id, lo) = (range.part_id, range.key_lo.as_ptr());
        let mut busy = false;
        sift_r3_l0_lock_busy(rel, part_id, &mut busy)?;
        let mut entry = SiftPartitionEntry::default();
        if !lock_range_impl(rel, part_id, lo, range.key_hi.as_ptr(), (&raw mut entry).cast())? {
            return Ok(Opened::No(SIFT_L0_MOVED));
        }
        let lock = PartLock { rel, part_id };
        if shards {
            match sift_r3_l0_settle(rel, part_id, lo, (&raw const entry).cast(), false, busy)? {
                SIFT_L0_HOT => return Ok(Opened::Hot),
                SIFT_L0_REFUSED => return Ok(Opened::No(SIFT_L0_NO_ROOM)),
                _ => {}
            }
        }
        let mut tail = CSiftPartTailView::new_zeroed();
        part_tail_read_inner(rel, &entry, &mut tail)?;
        let head = tail.l0_head;
        if head != INVALID_BLOCK_NUMBER {
            let mut is_dir = false;
            sift_r3_l0_slab_is_dir(rel, part_id, head, &mut is_dir)?;
            if is_dir {
                return Ok(if started { Opened::Full(head) } else { Opened::No(SIFT_L0_NO_ROOM) });
            }
        }
        let chain = chain_to_append(rel, part_id, head)?;
        let (mut max_pages, mut max_rows) = (0, 0);
        sift_l0_slab_eff_limits(&mut max_pages, &mut max_rows);
        if !chain.live && slab_chain_has_room(chain.sealed, chain.pages, count as i32, max_pages) {
            return Ok(Opened::Slab(Box::new(OpenSlab { _lock: lock, entry, tail, chain })));
        }
        Ok(if head == INVALID_BLOCK_NUMBER { Opened::No(SIFT_L0_NO_ROOM) } else { Opened::Full(head) })
    }
}

/// Adds rows to the slab of a partition, and says whether they were, or why not. Those that were `committed` stay
/// there even after an error.
pub(crate) unsafe fn slab_append(
    rel: *mut HostRel,
    range: &PartRange,
    rows: &Rows,
    spec: *const CSiftPartSpec,
    bounds: &CL0Bounds,
    committed: &mut bool,
) -> Result<c_int, SiftError> {
    unsafe {
        let (part_id, lo, hi) = (range.part_id, range.key_lo.as_ptr(), range.key_hi.as_ptr());
        let batches = slab_batches(rows)?.unwrap_or_default();
        if batches.is_empty() || batches.iter().any(|batch| batch.len() > SIFT_L0_SLAB_ROOM) {
            return Ok(SIFT_L0_NO_ROOM);
        }
        let shards = batches.iter().all(|batch| batch.len() <= SIFT_L0_GC_MAX_BYTES);
        let mut left = &batches[..];
        let mut slab = loop {
            check_interrupts()?;
            let started = left.len() < batches.len();
            if shards {
                let recs: Vec<*const c_void> = left.iter().map(|batch| batch.as_ptr().cast()).collect();
                let (mut applied, mut hot) = (0, SIFT_L0_NOT_HOT);
                let count = recs.len() as u32;
                let applied_to = &raw mut applied;
                sift_r3_l0_hot_batches(
                    rel,
                    part_id,
                    lo,
                    hi,
                    recs.as_ptr(),
                    count,
                    bounds,
                    applied_to,
                    committed,
                    &mut hot,
                )?;
                left = &left[applied as usize..];
                if left.is_empty() {
                    return Ok(SIFT_L0_APPENDED);
                }
                if let Some(done) = hot_result_to_append(hot).filter(|_| !started && applied == 0) {
                    return Ok(done);
                }
            }
            match open_slab(rel, range, left.len(), shards, left.len() < batches.len())? {
                Opened::Slab(slab) => break slab,
                Opened::Hot => {}
                Opened::Full(head) => sift_r3_l0_slab_flush_at(rel, part_id, lo, spec, head, &mut false)?,
                Opened::No(reason) => return Ok(reason),
            }
        };
        let is_first = slab.chain.tail == INVALID_BLOCK_NUMBER;
        let OpenSlab { entry, tail, chain, .. } = &mut *slab;
        slab_commit_batches(rel, lo, entry, tail, left, bounds, chain, committed)?;
        let limit = sift_host_limit_get(c"l0_slab_flush_rows".as_ptr(), i64::from(WIRE_FLUSH_ROWS)) as u32;
        let overdue = slab_watchdog_due(chain.rows, chain.pages, chain.sealed, limit);
        drop(slab);
        if is_first || overdue {
            sift_r3_l0_slab_request_flush_ex(rel, part_id, lo, overdue)?;
        }
        Ok(SIFT_L0_APPENDED)
    }
}

pub use super::hooks::sift_r3_l0c_slab_publish_try as sift_r3_l0_slab_publish;
pub(crate) use crate::f2::storage::l0::ops::pg::slab::slab_append_deleting;
