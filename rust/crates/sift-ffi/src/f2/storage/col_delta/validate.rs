//! Concurrent validation membership & TID remap workspace
//! (replaces `src/host_pg/f2_coldelta_pg_validate.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::col_delta::srv_validate::{move_slot_hash, tid_bit_pos};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::{
    sift_col_delta_decode_move, sift_col_delta_recs_init_hdrs, sift_col_delta_recs_next,
};
use crate::f2_fsm_manifest_ffi::col_delta_types::{CSiftColDeltaMove, CSiftColDeltaRecs};
use crate::f2_store::col_delta::{
    CCdAnchor, CPlanPartList, CPlanSnapshotPrefix, CSiftF2Loc, CXidCache, McxtGuard, cd_anchor_of,
    cd_corrupt, check_interrupts, run_pg_out, sift_cd_pg_chunk_space, sift_cd_pg_l0_scan_try,
    sift_cd_pg_mcxt_op, sift_cd_pg_misc_hook, sift_cd_pg_move_deleted_try,
    sift_cd_pg_part_tail_read_captured_try, sift_cd_pg_slab_page_check, sift_cd_pg_slab_visit_try,
    sift_cd_pg_store_spec_try, sift_cd_pg_tmp_io_try, sift_cd_pg_validate_consts,
    sift_cd_pg_validate_locate_try, sift_cd_pg_vis_inserted, sift_cd_pg_walk_reverse_try,
    sift_cd_pg_xid_cache_init, sift_host_pg_mcxt_create_small, sift_r3_host_alloc_exact_cx,
};
use crate::f2_store::common::pg_alloc_in;
use crate::f2_store::common::pg_mcxt_delete;
use crate::f2d_storage_ffi::abi_structs::{CSiftPartSpec, CSiftPartTailView, CSiftPartitionEntry};
use crate::f2d_storage_ffi::err_from_buf;
use crate::r3_core_ffi::cachebudget::sift_r3_host_mcxt_allocated;

use sift_abi::pg::BLCKSZ;
const LIVE_GENERATION: u64 = u64::MAX;
const REMAP_RESIDENT_BYTES: usize = 2 * BLCKSZ;
const REMAP_WALK_BYTES: usize = 2 * BLCKSZ + size_of::<CSiftColDeltaRecs>();
use crate::f2_store::abi::INVALID_BLOCK_NUMBER as INVALID_BLK;
const PAGE_HDR_SZ: usize = 24;
const CD_PAGE_DATA_SZ: usize = 64;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct MoveSlot {
    gen_id: u64,
    row: u64,
    tid: u64,
    seq: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct SlabHead {
    generation: u64,
    head: u32,
    _pad: u32,
}

#[derive(Debug)]
struct RemapPages {
    resident: *mut u8,
    bytes: usize,
    page: *mut u8,
    offset: i64,
    file: c_int,
    dirty: bool,
    reads: u64,
    writes: u64,
    accesses: u64,
}

impl RemapPages {
    fn new(bytes: usize) -> Self {
        Self {
            resident: ptr::null_mut(),
            bytes,
            page: ptr::null_mut(),
            offset: -1,
            file: -1,
            dirty: false,
            reads: 0,
            writes: 0,
            accesses: 0,
        }
    }

    fn close(&mut self) {
        if self.file >= 0 {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: closes PG temporary file handle.
            let _ = unsafe {
                sift_cd_pg_tmp_io_try(
                    3,
                    &mut self.file,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                    &mut eb,
                )
            };
            self.file = -1;
        }
        if !self.page.is_null() {
            // SAFETY: frees PG allocation.
            unsafe { crate::c_host::sift_host_free(self.page.cast()) };
            self.page = ptr::null_mut();
        }
        if !self.resident.is_null() {
            // SAFETY: frees PG allocation.
            unsafe { crate::c_host::sift_host_free(self.resident.cast()) };
            self.resident = ptr::null_mut();
        }
        self.offset = -1;
        self.dirty = false;
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        if self.file < 0 {
            // SAFETY: opens PG temporary file under `SIFT_HOST_TRY`.
            let st = unsafe {
                sift_cd_pg_tmp_io_try(
                    0,
                    &mut self.file,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        self.writes += 1;
        // SAFETY: writes `BLCKSZ` bytes at `self.offset` under `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_cd_pg_tmp_io_try(
                2,
                &mut self.file,
                self.page.cast(),
                self.offset,
                ptr::null_mut(),
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    }

    fn at(&mut self, mut pos: u64, write: bool) -> Result<*mut u8, SiftError> {
        self.accesses += 1;
        if (pos as usize) < self.bytes {
            if self.resident.is_null() {
                self.resident = pg_alloc_in(ptr::null_mut(), self.bytes, true)?;
            }
            // SAFETY: `pos < self.bytes` is inside `self.resident`.
            return Ok(unsafe { self.resident.add(pos as usize) });
        }
        pos -= self.bytes as u64;
        let offset = (pos - (pos % BLCKSZ as u64)) as i64;
        if self.offset != offset {
            if self.page.is_null() {
                self.page = pg_alloc_in(ptr::null_mut(), BLCKSZ, false)?;
            }
            if self.dirty {
                self.flush()?;
            }
            let mut nread = 0i64;
            if self.file >= 0 {
                self.reads += 1;
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: reads `BLCKSZ` bytes from temp file under `SIFT_HOST_TRY`.
                let st = unsafe {
                    sift_cd_pg_tmp_io_try(
                        1,
                        &mut self.file,
                        self.page.cast(),
                        offset,
                        &mut nread,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }
            let nr = nread.max(0) as usize;
            if nr < BLCKSZ {
                // SAFETY: zeroes unwritten tail of `self.page`.
                unsafe { ptr::write_bytes(self.page.add(nr), 0, BLCKSZ - nr) };
            }
            self.offset = offset;
            self.dirty = false;
        }
        self.dirty |= write;
        // SAFETY: `pos % BLCKSZ` is inside `self.page`.
        Ok(unsafe { self.page.add((pos as usize) % BLCKSZ) })
    }

    fn resident_bytes(&self) -> usize {
        // SAFETY: queries PG chunk space for non-null allocations.
        let r = if self.resident.is_null() {
            0
        } else {
            unsafe { sift_cd_pg_chunk_space(self.resident.cast()) }
        };
        let p = if self.page.is_null() {
            0
        } else {
            unsafe { sift_cd_pg_chunk_space(self.page.cast()) }
        };
        r + p
    }
}

impl Drop for RemapPages {
    fn drop(&mut self) {
        self.close();
    }
}

struct PartMoves {
    pages: RemapPages,
    capacity: u64,
    xc: *mut CXidCache,
    parts: *const CPlanPartList,
    records: u64,
    err: Option<SiftError>,
}

impl PartMoves {
    fn slot_pos(&mut self, gen_id: u64, row: u64) -> Result<u64, SiftError> {
        let mask = self.capacity - 1;
        let mut i = move_slot_hash(gen_id, row, mask);
        loop {
            let off = i * (size_of::<MoveSlot>() as u64);
            // SAFETY: `MoveSlot` is 32 bytes aligned within page.
            let slot = unsafe { *self.pages.at(off, false)?.cast::<MoveSlot>() };
            if slot.gen_id == 0 || (slot.gen_id == gen_id && slot.row == row) {
                return Ok(off);
            }
            i = (i + 1) & mask;
        }
    }

    fn slot_find(&mut self, item: MoveSlot, insert: bool) -> Result<bool, SiftError> {
        let pos = self.slot_pos(item.gen_id, item.row)?;
        // SAFETY: reads `MoveSlot` at `pos`.
        let slot = unsafe { *self.pages.at(pos, false)?.cast::<MoveSlot>() };
        let found = slot.gen_id != 0;
        if insert && (!found || slot.seq < item.seq) {
            let dst = self.pages.at(pos, true)?.cast::<MoveSlot>();
            // SAFETY: writes `MoveSlot` at `pos`.
            unsafe { *dst = item };
        }
        Ok(found)
    }

    fn start_live(&mut self) -> Result<(), SiftError> {
        // SAFETY: `self.parts` is valid `CPlanPartList`.
        let np = unsafe { (*self.parts).nparts }.max(0) as usize;
        for p in 0..np {
            // SAFETY: `parts[p]` is in bounds.
            let pgen = unsafe { (*(*self.parts).parts.add(p)).part_gen };
            self.slot_find(
                MoveSlot {
                    gen_id: pgen,
                    row: LIVE_GENERATION,
                    tid: p as u64,
                    seq: 0,
                },
                true,
            )?;
        }
        Ok(())
    }
}

fn tid_bit(
    pages: &mut RemapPages,
    tid: u64,
    max_heap_tuples: u64,
    insert: bool,
) -> Result<bool, SiftError> {
    let (byte_off, mask) = tid_bit_pos(tid, max_heap_tuples);
    let b = pages.at(byte_off, insert)?;
    // SAFETY: `b` points to 1 byte inside `pages`.
    unsafe {
        if insert {
            *b |= mask;
        }
        Ok((*b & mask) != 0)
    }
}

unsafe extern "C" fn count_part_moves_cb(arg: *mut c_void, page: *const c_char, _depth: c_int) {
    // SAFETY: `SiftColDeltaPageData.nentries` sits at byte 6 after 24-byte PG page header.
    let nentries =
        unsafe { ptr::read_unaligned(page.cast::<u8>().add(PAGE_HDR_SZ + 6).cast::<u16>()) };
    // SAFETY: `arg` points to `u64` counter.
    unsafe { *arg.cast::<u64>() += nentries as u64 };
}

unsafe extern "C" fn part_moves_page_cb(arg: *mut c_void, page: *const c_char, depth: c_int) {
    // SAFETY: `arg` points to live `PartMoves`.
    let moves = unsafe { &mut *arg.cast::<PartMoves>() };
    if moves.err.is_some() {
        return;
    }
    // SAFETY: reads `pd_lower` at byte 12 of PG `PageHeaderData` to compute page end.
    let pd_lower = unsafe { ptr::read_unaligned(page.cast::<u8>().add(12).cast::<u16>()) } as usize;
    let first = unsafe { page.cast::<u8>().add(PAGE_HDR_SZ + CD_PAGE_DATA_SZ) };
    let end = unsafe { page.cast::<u8>().add(pd_lower) };
    // SAFETY: initializes record iterator.
    let mut recs: CSiftColDeltaRecs = unsafe { zeroed() };
    unsafe { sift_col_delta_recs_init_hdrs(&mut recs, first, end) };
    let mut rec = ptr::null();
    let mut h: SiftColDeltaEntryHdr = unsafe { zeroed() };
    let mut seq = (depth as u64) << 32;
    while unsafe { sift_col_delta_recs_next(&mut recs, &mut rec, &mut h) } {
        let mut mv = CSiftColDeltaMove::default();
        if unsafe { sift_col_delta_decode_move(&recs, rec, &h, &mut mv) }
            && unsafe { sift_cd_pg_vis_inserted(moves.xc.cast(), h.xmin, h.cid) }
        {
            let res: Result<(), SiftError> = (|| {
                if moves.records == 0 {
                    moves.start_live()?;
                }
                moves.records += 1;
                if moves.slot_find(
                    MoveSlot {
                        gen_id: mv.part_gen,
                        row: LIVE_GENERATION,
                        tid: 0,
                        seq: 0,
                    },
                    false,
                )? {
                    moves.slot_find(
                        MoveSlot {
                            gen_id: mv.part_gen,
                            row: ((mv.granule_id as u64) << 16) | (mv.row_ordinal as u64),
                            tid: mv.new_tid,
                            seq,
                        },
                        true,
                    )?;
                }
                Ok(())
            })();
            if let Err(e) = res {
                moves.err = Some(e);
                return;
            }
        }
        seq += 1;
    }
}

#[derive(Debug)]
pub struct SiftCdiValidation {
    cx: *mut c_void,
    visit: *mut c_void,
    xc: CXidCache,
    tids: RemapPages,
    slabs: RemapPages,
    heads: RemapPages,
    max_heap_tuples: u64,
    par_worker: c_int,
    version: u64,
    built: bool,
    distinct: u64,
    changes: u64,
    slab_reads: u64,
    insertions: u64,
    probes: u64,
    misses: u64,
    remaps: u64,
    peak: usize,
}

impl SiftCdiValidation {
    fn note_peak(&mut self) {
        // SAFETY: reads memory allocated in `self.cx`.
        let bytes = unsafe { sift_r3_host_mcxt_allocated(self.cx, false) } + REMAP_WALK_BYTES;
        if bytes > self.peak {
            self.peak = bytes;
        }
    }
}

struct SlabReader {
    validation: *mut SiftCdiValidation,
    index: *mut c_void,
    spec: *const CSiftPartSpec,
    image: [u8; BLCKSZ],
    data: bool,
    err: Option<SiftError>,
}

unsafe extern "C" fn copy_slab_page_cb(arg: *mut c_void, blk: u32, pg: *const c_char) {
    // SAFETY: records phase visit.
    unsafe { sift_cd_pg_misc_hook(0, 3, ptr::null()) };
    let s = unsafe { &mut *arg.cast::<SlabReader>() };
    if s.err.is_some() {
        return;
    }
    let mut is_data = false;
    // SAFETY: checks page type and checksum.
    let ok = unsafe { sift_cd_pg_slab_page_check(pg, &mut is_data) };
    s.data = is_data;
    if !is_data {
        return;
    }
    if !ok {
        let msg = CString::new(format!("Block {blk}: damaged slab page.")).unwrap_or_default();
        s.err = Some(cd_corrupt(s.index, msg.as_ptr(), 0, false));
        return;
    }
    // SAFETY: copies `BLCKSZ` bytes from slab page.
    unsafe { ptr::copy_nonoverlapping(pg.cast::<u8>(), s.image.as_mut_ptr(), BLCKSZ) };
    // SAFETY: `s.validation` is valid.
    unsafe { (*s.validation).slab_reads += 1 };
}

unsafe extern "C" fn remember_tid_cb(arg: *mut c_void, tid: u64) {
    // SAFETY: `arg` points to `SlabReader`.
    let s = unsafe { &mut *arg.cast::<SlabReader>() };
    if s.err.is_some() {
        return;
    }
    let c = unsafe { &mut *s.validation };
    if let Err(e) = tid_bit(&mut c.slabs, tid, c.max_heap_tuples, true) {
        s.err = Some(e);
        return;
    }
    c.insertions += 1;
}

unsafe extern "C" fn visit_slab_page_cb(arg: *mut c_void, blk: u32) {
    // SAFETY: records phase visit.
    unsafe { sift_cd_pg_misc_hook(0, 4, ptr::null()) };
    let s = unsafe { &mut *arg.cast::<SlabReader>() };
    if s.err.is_some() || !s.data {
        return;
    }
    let c = unsafe { &mut *s.validation };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: decodes slab page TIDs under `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_cd_pg_slab_visit_try(
            s.index,
            blk,
            s.image.as_ptr().cast(),
            s.spec,
            (&raw mut c.xc).cast(),
            remember_tid_cb,
            arg,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok && s.err.is_none() {
        s.err = Some(err_from_buf(st, &eb));
    }
}

unsafe fn collect_slab(
    reader: &mut SlabReader,
    part_id: u64,
    tv: &CSiftPartTailView,
) -> Result<(), SiftError> {
    // SAFETY: `reader.validation` is valid.
    let c = unsafe { &mut *reader.validation };
    if !c.built && tv.l0_head == INVALID_BLK {
        return Ok(());
    }
    let off = part_id * (size_of::<SlabHead>() as u64);
    // SAFETY: reads prior `SlabHead`.
    let prior = unsafe { *c.heads.at(off, false)?.cast::<SlabHead>() };
    if (prior.head == tv.l0_head && prior.generation == tv.tail_gen)
        || (prior.head == 0 && tv.l0_head == INVALID_BLK)
    {
        return Ok(());
    }
    if prior.head != 0 {
        c.changes += 1;
    } else {
        c.distinct += 1;
    }
    let dst = c.heads.at(off, true)?.cast::<SlabHead>();
    // SAFETY: writes updated `SlabHead`.
    unsafe {
        *dst = SlabHead {
            generation: tv.tail_gen,
            head: tv.l0_head,
            _pad: 0,
        };
    }
    if tv.l0_head == INVALID_BLK {
        return Ok(());
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: scans L0 slab chain under `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_cd_pg_l0_scan_try(
            reader.index,
            part_id as u32,
            tv.l0_head,
            copy_slab_page_cb,
            visit_slab_page_cb,
            (reader as *mut SlabReader).cast(),
            &mut eb,
        )
    };
    if let Some(e) = reader.err.take() {
        return Err(e);
    }
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

unsafe fn collect_part(
    index: *mut c_void,
    entry: &CSiftPartitionEntry,
    anchor: &CCdAnchor,
    moves: &mut PartMoves,
    tids: &mut RemapPages,
    max_heap_tuples: u64,
    version: u64,
) -> Result<(), SiftError> {
    // SAFETY: `moves.parts` is valid.
    let mut bound = unsafe { (*moves.parts).nparts }.max(0) as u64;
    let mut why: *const c_char = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: first reverse pass counts entries under `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_cd_pg_walk_reverse_try(
            index,
            entry.part_id as u32,
            version,
            anchor,
            count_part_moves_cb,
            (&raw mut bound).cast(),
            &mut why,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if !why.is_null() {
        return Err(cd_corrupt(index, why, entry.part_id, true));
    }
    moves.capacity = (bound.saturating_mul(2)).max(1).next_power_of_two();
    let bytes = (moves.capacity as usize).saturating_mul(size_of::<MoveSlot>());
    moves.pages = RemapPages::new(bytes.min(REMAP_RESIDENT_BYTES));
    let mut eb2 = SiftErrBuf::zeroed();
    // SAFETY: second reverse pass populates `moves.pages` under `SIFT_HOST_TRY`.
    let st2 = unsafe {
        sift_cd_pg_walk_reverse_try(
            index,
            entry.part_id as u32,
            version,
            anchor,
            part_moves_page_cb,
            (moves as *mut PartMoves).cast(),
            &mut why,
            &mut eb2,
        )
    };
    if let Some(e) = moves.err.take() {
        return Err(e);
    }
    if st2 != SiftStatus::Ok {
        return Err(err_from_buf(st2, &eb2));
    }
    if !why.is_null() {
        return Err(cd_corrupt(index, why, entry.part_id, true));
    }
    let slots_per_blk = (BLCKSZ / size_of::<MoveSlot>()) as u64;
    if moves.records == 0 {
        return Ok(());
    }
    for i in 0..moves.capacity {
        if i % slots_per_blk == 0 {
            check_interrupts()?;
        }
        let off = i * (size_of::<MoveSlot>() as u64);
        // SAFETY: reads `MoveSlot` at `off`.
        let slot = unsafe { *moves.pages.at(off, false)?.cast::<MoveSlot>() };
        if slot.gen_id == 0 || slot.row == LIVE_GENERATION {
            continue;
        }
        let item_off = slot.tid & 0xFFFF;
        if item_off == 0 || item_off > max_heap_tuples {
            return Err(cd_corrupt(
                index,
                c"a column delta remaps a row to an invalid heap offset".as_ptr(),
                0,
                false,
            ));
        }
        let live_pos = moves.slot_pos(slot.gen_id, LIVE_GENERATION)?;
        // SAFETY: reads part index stored in `LIVE_GENERATION` sentinel.
        let p = unsafe { (*moves.pages.at(live_pos, false)?.cast::<MoveSlot>()).tid } as usize;
        // SAFETY: `parts[p]` is valid.
        let part_desc = unsafe { (*moves.parts).parts.add(p) };
        let mut deleted = false;
        let mut deb = SiftErrBuf::zeroed();
        // SAFETY: checks deletion vector under `SIFT_HOST_TRY`.
        let dst = unsafe {
            sift_cd_pg_move_deleted_try(
                index,
                entry.part_id as u32,
                part_desc,
                (slot.row >> 16) as u32,
                (slot.row & 0xFFFF) as u16,
                moves.xc.cast(),
                &mut deleted,
                &mut deb,
            )
        };
        if dst != SiftStatus::Ok {
            return Err(err_from_buf(dst, &deb));
        }
        if !deleted {
            tid_bit(tids, slot.tid, max_heap_tuples, true)?;
        }
    }
    Ok(())
}

unsafe fn build_membership(
    c: &mut SiftCdiValidation,
    index: *mut c_void,
    view: &CPlanSnapshotPrefix,
) -> Result<(), SiftError> {
    // SAFETY: records phase visit.
    unsafe { sift_cd_pg_misc_hook(0, 5, ptr::null()) };
    let _g = unsafe { McxtGuard::switch_to(c.cx) };
    let mut spec: *const CSiftPartSpec = ptr::null();
    let mut seb = SiftErrBuf::zeroed();
    // SAFETY: gets `&sift_f2_store_open(index)->spec` under `SIFT_HOST_TRY`.
    let sst = unsafe { sift_cd_pg_store_spec_try(index, &mut spec, &mut seb) };
    if sst != SiftStatus::Ok {
        return Err(err_from_buf(sst, &seb));
    }
    let mut reader = SlabReader {
        validation: c as *mut SiftCdiValidation,
        index,
        spec,
        image: [0u8; BLCKSZ],
        data: false,
        err: None,
    };
    c.tids.close();
    c.tids = RemapPages::new(0);
    let mut chains = 0i32;
    let mut spilled = 0i32;
    let mut records = 0u64;
    for i in 0..view.npartitions.max(0) as usize {
        check_interrupts()?;
        // SAFETY: `view.partitions` and `view.partlists` cover `npartitions`.
        let entry = unsafe { &*view.partitions.add(i) };
        let parts = unsafe { view.partlists.add(i) };
        // SAFETY: `CSiftPartTailView` is POD.
        let mut tv: CSiftPartTailView = unsafe { zeroed() };
        let mut teb = SiftErrBuf::zeroed();
        // SAFETY: reads captured tail view under `SIFT_HOST_TRY`.
        let tst = unsafe {
            sift_cd_pg_part_tail_read_captured_try(
                index,
                entry,
                view.manifest_version,
                &mut tv,
                &mut teb,
            )
        };
        if tst != SiftStatus::Ok {
            return Err(err_from_buf(tst, &teb));
        }
        unsafe { collect_slab(&mut reader, entry.part_id, &tv)? };
        if unsafe { (*parts).nparts } == 0 || !tv.has_col_delta {
            continue;
        }
        let anchor = cd_anchor_of(&tv);
        let mut moves = PartMoves {
            pages: RemapPages::new(0),
            capacity: 0,
            xc: &raw mut c.xc,
            parts,
            records: 0,
            err: None,
        };
        unsafe {
            collect_part(
                index,
                entry,
                &anchor,
                &mut moves,
                &mut c.tids,
                c.max_heap_tuples,
                view.manifest_version,
            )?;
        }
        chains += 1;
        if moves.pages.file >= 0 {
            spilled += 1;
        }
        records += moves.records;
        c.note_peak();
        moves.pages.close();
    }
    c.note_peak();
    c.version = view.manifest_version;
    c.built = true;
    if chains > 0 {
        let msg = CString::new(format!(
            "sift validation remaps: chains={chains} scans={} records={records} peak_bytes={} spilled_chains={spilled}",
            2 * chains,
            c.peak
        ))
        .unwrap_or_default();
        // SAFETY: emits `elog(DEBUG1)`.
        unsafe { sift_cd_pg_misc_hook(2, 0, msg.as_ptr()) };
    }
    Ok(())
}

unsafe extern "C" fn locate_member_cb(
    view_raw: *const c_void,
    read_raw: *const c_void,
    tid: u64,
    _loc: *mut CSiftF2Loc,
    arg: *mut c_void,
) -> bool {
    // SAFETY: `SiftStructRead`'s first field is `Relation rel`.
    let rel = unsafe { *read_raw.cast::<*mut c_void>() };
    let c = unsafe { &mut *arg.cast::<SiftCdiValidation>() };
    let view = unsafe { &*view_raw.cast::<CPlanSnapshotPrefix>() };
    // SAFETY: test gate hook.
    unsafe { sift_cd_pg_misc_hook(1, 2, ptr::null()) };
    run_pg_out(rel, false, || {
        // SAFETY: builds membership if needed and probes slab/remap bitmaps.
        unsafe {
            if !c.built || c.version != view.manifest_version {
                build_membership(c, rel, view)?;
            }
            let _g = McxtGuard::switch_to(c.cx);
            c.probes += 1;
            let mut found =
                c.insertions > 0 && tid_bit(&mut c.slabs, tid, c.max_heap_tuples, false)?;
            if !found {
                c.misses += 1;
                if !c.tids.page.is_null() {
                    c.remaps += 1;
                    found = tid_bit(&mut c.tids, tid, c.max_heap_tuples, false)?;
                }
            }
            Ok(found)
        }
    })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_validation_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_validation_begin(
    snapshot: *mut c_void,
) -> *mut SiftCdiValidation {
    run_pg_out(ptr::null_mut(), ptr::null_mut(), || {
        // SAFETY: allocates validation contexts and initializes XID cache.
        unsafe {
            let cur = sift_cd_pg_mcxt_op(0, ptr::null_mut());
            let mut cx = ptr::null_mut();
            let mut ceb = SiftErrBuf::zeroed();
            let st = sift_host_pg_mcxt_create_small(
                cur,
                c"sift validation remaps".as_ptr(),
                &mut cx,
                &mut ceb,
            );
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &ceb));
            }
            let mut visit = ptr::null_mut();
            let mut veb = SiftErrBuf::zeroed();
            let vst =
                sift_r3_host_alloc_exact_cx(cx, c"sift f2 visit".as_ptr(), &mut visit, &mut veb);
            if vst != SiftStatus::Ok {
                pg_mcxt_delete(cx);
                return Err(err_from_buf(vst, &veb));
            }
            let mut max_ht = 0u64;
            let mut par_w = -1i32;
            let mut tid_kb = 32usize;
            sift_cd_pg_validate_consts(&mut max_ht, &mut par_w, &mut tid_kb);
            let mut val = Box::new(SiftCdiValidation {
                cx,
                visit,
                xc: zeroed(),
                tids: RemapPages::new(0),
                slabs: RemapPages::new(tid_kb * 1024),
                heads: RemapPages::new(BLCKSZ),
                max_heap_tuples: max_ht,
                par_worker: par_w,
                version: 0,
                built: false,
                distinct: 0,
                changes: 0,
                slab_reads: 0,
                insertions: 0,
                probes: 0,
                misses: 0,
                remaps: 0,
                peak: 0,
            });
            sift_cd_pg_xid_cache_init((&raw mut val.xc).cast(), snapshot);
            Ok(Box::into_raw(val))
        }
    })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_validation_end`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_validation_end(c: *mut SiftCdiValidation) {
    if c.is_null() {
        return;
    }
    // SAFETY: reclaims Rust `SiftCdiValidation`.
    let mut val = unsafe { Box::from_raw(c) };
    let membership =
        val.slabs.resident_bytes() + val.heads.resident_bytes() + 2 * size_of::<RemapPages>();
    val.note_peak();
    let msg = CString::new(format!(
        "sift validation slabs: heads={} changed={} pages={} tids={} probes={} misses={} remaps={} reads={} writes={} prefix={} peak={} accesses={} participant={} membership={} decoder={}",
        val.distinct,
        val.changes,
        val.slab_reads,
        val.insertions,
        val.probes,
        val.misses,
        val.remaps,
        val.slabs.reads + val.heads.reads,
        val.slabs.writes + val.heads.writes,
        val.slabs.bytes,
        val.peak,
        val.slabs.accesses + val.heads.accesses,
        val.par_worker,
        membership,
        size_of::<SlabReader>()
    ))
    .unwrap_or_default();
    // SAFETY: emits `elog(DEBUG1)`.
    unsafe { sift_cd_pg_misc_hook(2, 0, msg.as_ptr()) };
    val.slabs.close();
    val.heads.close();
    val.tids.close();
    let cx = val.cx;
    drop(val);
    // SAFETY: deletes PG `MemoryContext`.
    unsafe { pg_mcxt_delete(cx) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_validation_holds`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_validation_holds(
    index: *mut c_void,
    c: *mut SiftCdiValidation,
    tid: u64,
) -> bool {
    run_pg_out(index, false, || {
        // SAFETY: runs `sift_f2_locate_read_in` with `locate_member_cb`.
        unsafe {
            let val = &mut *c;
            let mut found = false;
            let mut leb = SiftErrBuf::zeroed();
            let st = sift_cd_pg_validate_locate_try(
                val.visit,
                index,
                tid,
                (&raw mut val.xc).cast(),
                locate_member_cb,
                c.cast(),
                &mut found,
                &mut leb,
            );
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &leb));
            }
            Ok(found)
        }
    })
}
