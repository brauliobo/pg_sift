use crate::f2::manifest::col_delta_batch::{
    sift_col_delta_decode_move, sift_col_delta_recs_init_hdrs, sift_col_delta_recs_next,
};
use crate::f2::manifest::col_delta_types::{CSiftColDeltaMove, CSiftColDeltaRecs};
use crate::f2::storage::abi::structs::{CSiftPartSpec, CSiftPartTailView, CSiftPartitionEntry};
use crate::f2::storage::col_delta::{
    CCdAnchor, CPlanPartList, CPlanSnapshotPrefix, CSiftF2Loc, CXidCache, McxtRestoreGuard,
    SiftCdPgMoveDeletedTryArgs, SiftCdPgSlabVisitTryArgs, SiftCdPgValidateLocateTryArgs,
    SiftCdPgWalkReverseTryArgs, cd_anchor_of, cd_corrupt, check_interrupts, run_pg_out,
    sift_cd_pg_chunk_space, sift_cd_pg_l0_scan_try, sift_cd_pg_mcxt_op, sift_cd_pg_misc_hook,
    sift_cd_pg_move_deleted_try, sift_cd_pg_part_tail_read_captured_try,
    sift_cd_pg_slab_page_check, sift_cd_pg_slab_visit_try, sift_cd_pg_store_spec_try,
    sift_cd_pg_tmp_close, sift_cd_pg_tmp_open, sift_cd_pg_tmp_read, sift_cd_pg_tmp_write,
    sift_cd_pg_validate_consts, sift_cd_pg_validate_locate_try, sift_cd_pg_vis_inserted,
    sift_cd_pg_walk_reverse_try, sift_cd_pg_xid_cache_init, sift_host_pg_mcxt_create_small,
    sift_r3_host_alloc_exact_cx,
};
use crate::f2::storage::common::{err_from_buf, pg_alloc_in, pg_mcxt_delete};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::col_delta::srv_validate::{move_slot_hash, tid_bit_pos};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;
use sift_pg_base::pg::externs::sift_r3_host_mcxt_allocated;
use sift_pg_base::zero::FromZeros;
use std::ffi::CString;
const LIVE_GENERATION: u64 = u64::MAX;
const REMAP_RESIDENT_BYTES: usize = 2 * BLCKSZ;
const REMAP_WALK_BYTES: usize = 2 * BLCKSZ + size_of::<CSiftColDeltaRecs>();
use crate::f2::storage::abi::INVALID_BLOCK_NUMBER;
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
            let mut eb = SiftErrBuf::default();
            let _ = unsafe { sift_cd_pg_tmp_close(&mut self.file, &mut eb) };
            self.file = -1;
        }
        if !self.page.is_null() {
            unsafe { crate::c::sift_host_free(self.page) };
            self.page = ptr::null_mut();
        }
        if !self.resident.is_null() {
            unsafe { crate::c::sift_host_free(self.resident) };
            self.resident = ptr::null_mut();
        }
        self.offset = -1;
        self.dirty = false;
    }
    fn flush(&mut self) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        if self.file < 0 {
            let st = unsafe { sift_cd_pg_tmp_open(&mut self.file, &mut eb) };
            sift_pg_base::pg::error::check_status(st, &eb)?;
        }
        self.writes += 1;
        let st = unsafe { sift_cd_pg_tmp_write(self.file, self.page.cast(), self.offset, &mut eb) };
        sift_pg_base::pg::error::check_status(st, &eb)?;
        Ok(())
    }
    fn at(&mut self, mut pos: u64, write: bool) -> Result<*mut u8, SiftError> {
        self.accesses += 1;
        if (pos as usize) < self.bytes {
            if self.resident.is_null() {
                self.resident = pg_alloc_in(ptr::null_mut(), self.bytes, true)?;
            }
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
                let mut eb = SiftErrBuf::default();
                let st = unsafe {
                    sift_cd_pg_tmp_read(self.file, self.page.cast(), offset, &mut nread, &mut eb)
                };
                sift_pg_base::pg::error::check_status(st, &eb)?;
            }
            let nr = nread.max(0) as usize;
            if nr < BLCKSZ {
                unsafe { ptr::write_bytes(self.page.add(nr), 0, BLCKSZ - nr) };
            }
            self.offset = offset;
            self.dirty = false;
        }
        self.dirty |= write;
        Ok(unsafe { self.page.add((pos as usize) % BLCKSZ) })
    }
    fn resident_bytes(&self) -> usize {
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
            let slot = unsafe { *self.pages.at(off, false)?.cast::<MoveSlot>() };
            if slot.gen_id == 0 || (slot.gen_id == gen_id && slot.row == row) {
                return Ok(off);
            }
            i = (i + 1) & mask;
        }
    }
    fn slot_find(&mut self, item: MoveSlot, insert: bool) -> Result<bool, SiftError> {
        let pos = self.slot_pos(item.gen_id, item.row)?;
        let slot = unsafe { *self.pages.at(pos, false)?.cast::<MoveSlot>() };
        let found = slot.gen_id != 0;
        if insert && (!found || slot.seq < item.seq) {
            let dst = self.pages.at(pos, true)?.cast::<MoveSlot>();
            unsafe { *dst = item };
        }
        Ok(found)
    }
    fn start_live(&mut self) -> Result<(), SiftError> {
        let np = unsafe { (*self.parts).nparts }.max(0) as usize;
        for p in 0..np {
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
    unsafe {
        if insert {
            *b |= mask;
        }
        Ok((*b & mask) != 0)
    }
}
unsafe extern "C" fn count_part_moves_cb(arg: *mut c_void, page: *const c_char, _depth: c_int) {
    let nentries = unsafe { ptr::read_unaligned(page.byte_add(PAGE_HDR_SZ + 6).cast::<u16>()) };
    unsafe { *arg.cast::<u64>() += nentries as u64 };
}
unsafe extern "C" fn part_moves_page_cb(arg: *mut c_void, page: *const c_char, depth: c_int) {
    let moves = unsafe { &mut *arg.cast::<PartMoves>() };
    if moves.err.is_some() {
        return;
    }
    let pd_lower = unsafe { ptr::read_unaligned(page.byte_add(12).cast::<u16>()) } as usize;
    let first = unsafe { page.cast::<u8>().add(PAGE_HDR_SZ + CD_PAGE_DATA_SZ) };
    let end = unsafe { page.cast::<u8>().add(pd_lower) };
    let mut recs: CSiftColDeltaRecs = FromZeros::new_zeroed();
    unsafe { sift_col_delta_recs_init_hdrs(&mut recs, first, end) };
    let mut rec = ptr::null();
    let mut h = SiftColDeltaEntryHdr::default();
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
    cx: *mut sift_abi::HostMemCtx,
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
        let bytes = unsafe { sift_r3_host_mcxt_allocated(self.cx, false) } + REMAP_WALK_BYTES;
        if bytes > self.peak {
            self.peak = bytes;
        }
    }
}
struct SlabReader {
    validation: *mut SiftCdiValidation,
    index: *mut HostRel,
    spec: *const CSiftPartSpec,
    image: [u8; BLCKSZ],
    data: bool,
    err: Option<SiftError>,
}
unsafe extern "C" fn copy_slab_page_cb(arg: *mut c_void, blk: u32, pg: *const c_char) {
    unsafe { sift_cd_pg_misc_hook(0, 3, ptr::null()) };
    let s = unsafe { &mut *arg.cast::<SlabReader>() };
    if s.err.is_some() {
        return;
    }
    let mut is_data = false;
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
    unsafe { ptr::copy_nonoverlapping(pg.cast::<u8>(), s.image.as_mut_ptr(), BLCKSZ) };
    unsafe { (*s.validation).slab_reads += 1 };
}
unsafe fn remember_tid_cb(arg: *mut c_void, tid: u64) {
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
    unsafe { sift_cd_pg_misc_hook(0, 4, ptr::null()) };
    let s = unsafe { &mut *arg.cast::<SlabReader>() };
    if s.err.is_some() || !s.data {
        return;
    }
    let c = unsafe { &mut *s.validation };
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        sift_cd_pg_slab_visit_try(SiftCdPgSlabVisitTryArgs {
            index: s.index,
            blk,
            pg: s.image.as_ptr().cast(),
            spec: s.spec,
            xc: (&raw mut c.xc).cast(),
            on_tid: remember_tid_cb,
            arg,
            err: &mut eb,
        })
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
    let c = unsafe { &mut *reader.validation };
    if !c.built && tv.l0_head == INVALID_BLOCK_NUMBER {
        return Ok(());
    }
    let off = part_id * (size_of::<SlabHead>() as u64);
    let prior = unsafe { *c.heads.at(off, false)?.cast::<SlabHead>() };
    if (prior.head == tv.l0_head && prior.generation == tv.tail_gen)
        || (prior.head == 0 && tv.l0_head == INVALID_BLOCK_NUMBER)
    {
        return Ok(());
    }
    if prior.head != 0 {
        c.changes += 1;
    } else {
        c.distinct += 1;
    }
    let dst = c.heads.at(off, true)?.cast::<SlabHead>();
    unsafe {
        *dst = SlabHead {
            generation: tv.tail_gen,
            head: tv.l0_head,
            _pad: 0,
        };
    }
    if tv.l0_head == INVALID_BLOCK_NUMBER {
        return Ok(());
    }
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        sift_cd_pg_l0_scan_try(
            reader.index,
            part_id as u32,
            tv.l0_head,
            copy_slab_page_cb,
            visit_slab_page_cb,
            core::ptr::from_mut(reader).cast(),
            &mut eb,
        )
    };
    if let Some(e) = reader.err.take() {
        return Err(e);
    }
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok(())
}
unsafe fn collect_part(
    index: *mut HostRel,
    entry: &CSiftPartitionEntry,
    anchor: &CCdAnchor,
    moves: &mut PartMoves,
    tids: &mut RemapPages,
    max_heap_tuples: u64,
    version: u64,
) -> Result<(), SiftError> {
    let mut bound = unsafe { (*moves.parts).nparts }.max(0) as u64;
    let mut why = ptr::null();
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        sift_cd_pg_walk_reverse_try(SiftCdPgWalkReverseTryArgs {
            rel: index,
            part_id: entry.part_id as u32,
            ver: version,
            anchor,
            cb: count_part_moves_cb,
            arg: (&raw mut bound).cast(),
            why_out: &mut why,
            err: &mut eb,
        })
    };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    if !why.is_null() {
        return Err(cd_corrupt(index, why, entry.part_id, true));
    }
    moves.capacity = (bound.saturating_mul(2)).max(1).next_power_of_two();
    let bytes = (moves.capacity as usize).saturating_mul(size_of::<MoveSlot>());
    moves.pages = RemapPages::new(bytes.min(REMAP_RESIDENT_BYTES));
    let mut eb2 = SiftErrBuf::default();
    let st2 = unsafe {
        sift_cd_pg_walk_reverse_try(SiftCdPgWalkReverseTryArgs {
            rel: index,
            part_id: entry.part_id as u32,
            ver: version,
            anchor,
            cb: part_moves_page_cb,
            arg: core::ptr::from_mut(moves).cast(),
            why_out: &mut why,
            err: &mut eb2,
        })
    };
    if let Some(e) = moves.err.take() {
        return Err(e);
    }
    sift_pg_base::pg::error::check_status(st2, &eb2)?;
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
        let p = unsafe { (*moves.pages.at(live_pos, false)?.cast::<MoveSlot>()).tid } as usize;
        let part_desc = unsafe { (*moves.parts).parts.add(p) };
        let mut deleted = false;
        let mut deb = SiftErrBuf::default();
        let dst = unsafe {
            sift_cd_pg_move_deleted_try(SiftCdPgMoveDeletedTryArgs {
                index,
                part_id: entry.part_id as u32,
                part: part_desc,
                g: (slot.row >> 16) as u32,
                row: (slot.row & 0xFFFF) as u16,
                xc: moves.xc.cast(),
                del_out: &mut deleted,
                err: &mut deb,
            })
        };
        sift_pg_base::pg::error::check_status(dst, &deb)?;
        if !deleted {
            tid_bit(tids, slot.tid, max_heap_tuples, true)?;
        }
    }
    Ok(())
}
unsafe fn build_membership(
    c: &mut SiftCdiValidation,
    index: *mut HostRel,
    view: &CPlanSnapshotPrefix,
) -> Result<(), SiftError> {
    unsafe { sift_cd_pg_misc_hook(0, 5, ptr::null()) };
    let _g = unsafe { McxtRestoreGuard::switch_to(c.cx) };
    let mut spec = ptr::null();
    let mut seb = SiftErrBuf::default();
    let sst = unsafe { sift_cd_pg_store_spec_try(index, &mut spec, &mut seb) };
    sift_pg_base::pg::error::check_status(sst, &seb)?;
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
        let (entry, parts) = unsafe { (&*view.partitions.add(i), view.partlists.add(i)) };
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        let mut teb = SiftErrBuf::default();
        let tst = unsafe {
            sift_cd_pg_part_tail_read_captured_try(
                index,
                entry,
                view.manifest_version,
                &mut tv,
                &mut teb,
            )
        };
        sift_pg_base::pg::error::check_status(tst, &teb)?;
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
        unsafe { sift_cd_pg_misc_hook(2, 0, msg.as_ptr()) };
    }
    Ok(())
}
unsafe fn locate_member_cb(
    view_raw: *const c_void,
    read_raw: *const c_void,
    tid: u64,
    _loc: *mut CSiftF2Loc,
    arg: *mut c_void,
) -> bool {
    let (rel, c, view) = unsafe {
        (
            *read_raw.cast::<*mut c_void>(),
            &mut *arg.cast::<SiftCdiValidation>(),
            &*view_raw.cast::<CPlanSnapshotPrefix>(),
        )
    };
    unsafe { sift_cd_pg_misc_hook(1, 2, ptr::null()) };
    run_pg_out(rel.cast(), false, || unsafe {
        if !c.built || c.version != view.manifest_version {
            build_membership(c, rel.cast(), view)?;
        }
        let _g = McxtRestoreGuard::switch_to(c.cx);
        c.probes += 1;
        let mut found = c.insertions > 0 && tid_bit(&mut c.slabs, tid, c.max_heap_tuples, false)?;
        if !found {
            c.misses += 1;
            if !c.tids.page.is_null() {
                c.remaps += 1;
                found = tid_bit(&mut c.tids, tid, c.max_heap_tuples, false)?;
            }
        }
        Ok(found)
    })
}
pub unsafe extern "C" fn sift_cdi_validation_begin(
    snapshot: *mut sift_abi::HostSnap,
) -> *mut SiftCdiValidation {
    run_pg_out(ptr::null_mut(), ptr::null_mut(), || unsafe {
        let cur = sift_cd_pg_mcxt_op(0, ptr::null_mut());
        let mut cx = ptr::null_mut();
        let mut ceb = SiftErrBuf::default();
        let st = sift_host_pg_mcxt_create_small(
            cur,
            c"sift validation remaps".as_ptr(),
            &mut cx,
            &mut ceb,
        );
        sift_pg_base::pg::error::check_status(st, &ceb)?;
        let mut visit = ptr::null_mut();
        let mut veb = SiftErrBuf::default();
        let vst = sift_r3_host_alloc_exact_cx(cx, c"sift f2 visit".as_ptr(), &mut visit, &mut veb);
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
            visit: visit.cast(),
            xc: FromZeros::new_zeroed(),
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
    })
}
pub unsafe extern "C" fn sift_cdi_validation_end(c: *mut SiftCdiValidation) {
    if c.is_null() {
        return;
    }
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
    unsafe { sift_cd_pg_misc_hook(2, 0, msg.as_ptr()) };
    val.slabs.close();
    val.heads.close();
    val.tids.close();
    let cx = val.cx;
    drop(val);
    unsafe { pg_mcxt_delete(cx) };
}
pub unsafe extern "C" fn sift_cdi_validation_holds(
    index: *mut HostRel,
    c: *mut SiftCdiValidation,
    tid: u64,
) -> bool {
    run_pg_out(index, false, || unsafe {
        let val = &mut *c;
        let mut found = false;
        let mut leb = SiftErrBuf::default();
        let st = sift_cd_pg_validate_locate_try(SiftCdPgValidateLocateTryArgs {
            visit: val.visit,
            index,
            tid,
            xc: (&raw mut val.xc).cast(),
            cb: locate_member_cb,
            arg: c.cast(),
            found_out: &mut found,
            err: &mut leb,
        });
        sift_pg_base::pg::error::check_status(st, &leb)?;
        Ok(found)
    })
}
