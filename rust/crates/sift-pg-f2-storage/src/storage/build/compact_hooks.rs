use crate::f2::consts::SIFT_IOS_MAINT_SEQ;
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::f2::storage::abi::base::{
    sift_f2d_fsm_release_try, sift_f2d_part_read_sec_try, sift_f2d_xid_fxid_at, sift_f2d_xid_horizon_status,
};
use crate::f2::storage::abi::consts::{SEC_KEY_MARKS, SIFT_H_ABORTED, SIFT_H_COMMITTED_NEW, SIFT_H_COMMITTED_OLD};
use crate::f2::storage::build::metadata_hooks::sift_f2d_xid_horizon_next;
use crate::f2::storage::compact::runner::CCompactDead;
use crate::f2::storage::l0::delvec::dv::DvWalk;
use crate::f2::storage::l0::delvec::{CDvGran, sift_dv_gran_free, sift_r3_dv_gran_bits, sift_r3_dv_release};
use crate::f2::storage::meta::key_marks::HeldKeyMarks;
use crate::f2::storage::part::marks::{CKeySpec, sift_f2_part_key_spec};
use crate::f2::storage::root::entry::{sift_f2_spec_key_sig, sift_rs_f2_part_key_sig};
use crate::f2::storage::root::stor::sift_f2d_phase_compact_marks_overlap;
use crate::pg::externs::sift_r3_host_alloc_exact_cx;
use crate::storage::abi::{PartViewRef, structs::CSiftPartDesc};
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PART_EXT_KEY_MARKS;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_wire::key_marks::reader::KeyMarks;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_base::zero::FromZeros;
pub(crate) struct ScratchCx {
    _guard: Option<sift_pg_base::pg::PgMcxtGuard>,
    pub cx: *mut sift_abi::HostMemCtx,
}
impl ScratchCx {
    pub(crate) unsafe fn enter(name: *const core::ffi::c_char) -> Result<Self, sift_host::SiftError> {
        unsafe {
            let old = crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current();
            let cx = crate::f2::storage::abi::base::sift_f2d_mcxt_create(
                old.as_ref(),
                crate::storage::root::required_cstr(sift_pg_base::pg::borrow::PgRef::from_raw(name))?,
            )?
            .into_raw();
            let _guard = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            Ok(Self { _guard: Some(_guard), cx })
        }
    }
}
impl Drop for ScratchCx {
    fn drop(&mut self) {
        self._guard.take();
        unsafe {
            crate::f2::storage::common::pg_mcxt_delete(self.cx);
        }
    }
}
/* ---- Dead bits walk ---- */
unsafe fn w4b_without_row(
    mut bits: *mut u64,
    all: *const u64,
    rows: u16,
    row: u16,
) -> Result<*mut u64, sift_host::SiftError> {
    unsafe {
        if bits as *const u64 == all {
            let words = usize::from(rows).div_ceil(64);
            let cp = alloc_typed::<u64>(words, false)?;
            sift_pg_base::guard::copy_opt(all, cp, words);
            bits = cp;
        }
        *bits.add(usize::from(row >> 6)) &= !(1u64 << (row & 63));
        Ok(bits)
    }
}

pub unsafe fn sift_f2d_compact_dv_walk_bits_try(
    rel: &HostRel,
    d: *const c_void,
    grows: &[u16],
    hc: *mut c_void,
    sealed: bool,
    dead: *mut CCompactDead,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let caller_cx = crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current();
        let _walk = ScratchCx::enter(c"sift compact dv walk".as_ptr())?;
        let mut w = DvWalk::begin(&*rel, &*d.cast::<sift_pg_base::abi::CSiftPartDesc>(), grows)?;
        let dr = &mut *dead;
        dr.stream_len = w.stream().len() as u32;
        let hc_next = sift_f2d_xid_horizon_next(&*hc.cast());
        loop {
            let mut g: CDvGran = FromZeros::new_zeroed();
            if !w.next(&mut g)? {
                break;
            }
            let id = g.granule_id as usize;
            let _caller_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(caller_cx);
            let all = sift_r3_dv_gran_bits(&g).inspect_err(|_| sift_dv_gran_free(&mut g))?.leak().as_mut_ptr();
            *dr.all.add(id) = all;
            if !sealed {
                let mut settled = all;
                let mut committed = all;
                let grow_id = grows[id];
                for i in 0..g.ndead as usize {
                    let x = (*g.xmax.add(i)).xmax;
                    if x == 0 {
                        continue;
                    }
                    let hs = sift_f2d_xid_horizon_status(hc, x);
                    if hs == SIFT_H_COMMITTED_OLD {
                        let fx = sift_f2d_xid_fxid_at(hc_next, x);
                        if fx > dr.stripped {
                            dr.stripped = fx;
                        }
                        continue;
                    }
                    if hs != SIFT_H_ABORTED {
                        dr.unsettled = true;
                    }
                    let row = *g.rows.add(i);
                    settled = w4b_without_row(settled, all, grow_id, row)?;
                    if hs != SIFT_H_COMMITTED_NEW {
                        committed = w4b_without_row(committed, all, grow_id, row)?;
                    }
                }
                *dr.settled.add(id) = settled;
                *dr.committed.add(id) = committed;
            }
            drop(_caller_mcxt);
            sift_dv_gran_free(&mut g);
        }
        Ok(())
    }
}
/* ---- Compact key ranges ---- */
struct PartRangeEntry {
    marks: HeldKeyMarks,
    loaded: bool,
}
impl PartRangeEntry {
    fn exact(&self) -> Option<KeyMarks<'_>> {
        self.marks.get().filter(|marks| marks.has_hi() && marks.is_exact())
    }
}
pub(crate) struct CompactRanges<'a> {
    rel: &'a HostRel,
    part_id: u32,
    key_sig: u32,
    keys: CKeySpec,
    parts: &'a [CSiftPartDesc],
    range: Vec<PartRangeEntry>,
    cx: sift_pg_base::pg::PgMemCtx<'a>,
}

impl<'a> CompactRanges<'a> {
    pub(crate) unsafe fn open(
        rel: &'a HostRel,
        part_id: u32,
        spec: &sift_pg_base::abi::CSiftPartSpec,
        parts: &'a [CSiftPartDesc],
    ) -> Result<Option<Self>, sift_host::SiftError> {
        unsafe {
            let mut keys = CKeySpec::default();
            if parts.len() < 2 || !sift_f2_part_key_spec(spec, &mut keys) {
                return Ok(None);
            }
            let old = crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current();
            let cx = crate::f2::storage::abi::base::sift_f2d_mcxt_create(old.as_ref(), c"sift compact key ranges")?;
            let range =
                parts.iter().map(|_| PartRangeEntry { marks: FromZeros::new_zeroed(), loaded: false }).collect();
            Ok(Some(Self { rel, part_id, key_sig: sift_f2_spec_key_sig(spec), keys, parts, range, cx }))
        }
    }
}

fn load_part_marks(r: &mut CompactRanges<'_>, idx: usize) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !r.range[idx].loaded {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(r.cx.mcxt().as_ptr());
            let (part, _part_cx) = sift_compact_open_input(r.rel, &r.parts[idx], r.part_id)?;
            let res: Result<(), sift_host::SiftError> = (|| {
                let sig = sift_rs_f2_part_key_sig(r.rel, part)?;
                if sig == r.key_sig {
                    let section = sift_f2d_part_read_sec_try(
                        sift_pg_col::host::types::PartReader { rel: r.rel, part: part.open() },
                        SEC_KEY_MARKS,
                    )?;
                    let len = section.as_ref().map_or(0, |bytes| bytes.len() as u64);
                    let blob =
                        section.map_or(core::ptr::null_mut::<core::ffi::c_void>(), |bytes| bytes.into_raw().cast());
                    let ngranules = part.ngranules();
                    if !blob.is_null() {
                        let key = &*(&raw const r.keys).cast();
                        if let Ok(marks) = HeldKeyMarks::open(
                            sift_pg_base::guard::opt_slice(blob.cast(), len as usize),
                            key,
                            ngranules,
                        ) && marks.get().is_some_and(|marks| marks.check().is_ok())
                        {
                            r.range[idx].marks = marks;
                        }
                    }
                }
                Ok(())
            })();
            drop(_mcxt);
            res?;
            r.range[idx].loaded = true;
        }
        Ok(())
    }
}
pub(crate) fn ranges_overlap(
    ranges: Option<&mut CompactRanges<'_>>,
    x: usize,
    y: usize,
    pruning: bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        sift_f2d_phase_compact_marks_overlap();
        let Some(rr) = ranges else { return Ok(!pruning) };
        if rr.parts[x].ext_flags & rr.parts[y].ext_flags & SIFT_PART_EXT_KEY_MARKS == 0 {
            return Ok(!pruning);
        }
        load_part_marks(rr, x)?;
        if rr.range[x].exact().is_none() {
            return Ok(!pruning);
        }
        load_part_marks(rr, y)?;
        let (Some(x), Some(y)) = (rr.range[x].exact(), rr.range[y].exact()) else { return Ok(!pruning) };
        let (mut i, mut j, mut found) = (0u32, 0u32, false);
        while i != x.ngranules() && j != y.ngranules() {
            let (Some(xhi), Some(yhi)) = (x.hi(i), y.hi(j)) else {
                found = !pruning;
                break;
            };
            let xlo = x.lo(i);
            let ylo = y.lo(j);
            if xhi < ylo {
                i += 1;
            } else if yhi < xlo {
                j += 1;
            } else if !pruning || (xhi > ylo && yhi > xlo) {
                found = true;
                break;
            } else if xhi <= yhi {
                i += 1;
            } else {
                j += 1;
            }
        }

        Ok(found)
    }
}
pub(crate) unsafe fn open_maint_part<'a>(
    rel: &HostRel,
    d: &CSiftPartDesc,
    part_id: u32,
) -> Result<PartViewRef<'a>, sift_host::SiftError> {
    unsafe {
        let part =
            crate::f2::storage::part::base::sift_r3_part_open(&*rel, d.header_blk, d.part_gen, part_id)?.into_raw();
        (*part).io_mode = SIFT_IOS_MAINT_SEQ;
        sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)
    }
}
pub(crate) unsafe fn sift_compact_open_input<'a>(
    rel: &HostRel,
    d: &CSiftPartDesc,
    part_id: u32,
) -> Result<(PartViewRef<'a>, PgMemCtx<'a>), sift_host::SiftError> {
    unsafe {
        let old = crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current();
        let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |p, eb| {
            sift_r3_host_alloc_exact_cx(old, c"sift compact input".as_ptr(), p, eb)
        })?;
        let owned = PgMemCtx::from_owned(cx).ok_or_else(crate::storage::common::oom_err)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        Ok((open_maint_part(rel, d, part_id)?, owned))
    }
}
pub fn sift_f2d_compact_release_outputs_try(
    rel: &HostRel,
    part_id: u64,
    out: &mut [CSiftPartDesc],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for slot in out {
            let d = *slot;
            if d.header_blk == INVALID_BLOCK_NUMBER {
                continue;
            }
            slot.header_blk = INVALID_BLOCK_NUMBER;
            slot.dv_blk = INVALID_BLOCK_NUMBER;
            let part = open_maint_part(rel, &d, part_id as u32)?;
            let blocks = part.blocks();
            sift_f2d_fsm_release_try(&*rel, &blocks)?;
            sift_r3_dv_release(&*rel, &d)?;
        }
        Ok(())
    }
}
pub fn sift_f2d_compact_release_outputs_quiet(rel: &HostRel, part_id: u64, out: &mut [CSiftPartDesc]) {
    unsafe {
        if sift_f2d_compact_release_outputs_try(rel, part_id, out).is_err() {
            sift_fsm_note_orphans(&(*rel.as_ptr()).locator());
        }
    }
}
