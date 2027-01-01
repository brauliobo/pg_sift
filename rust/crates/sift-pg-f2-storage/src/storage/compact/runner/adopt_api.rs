use crate::f2::storage::abi::base::{
    CDvXmaxEntry, CGranuleDesc, CPendDelRec, INVALID_BLOCK_NUMBER, sift_f2d_current_mcxt, sift_f2d_mcxt_reset,
};
use crate::f2::storage::abi::structs::CSiftPartDesc;
#[cfg(feature = "testing")]
use crate::f2::storage::abi::structs::CSiftPartSpec;
use crate::f2::storage::compact::runner::part_io::sift_compact_open_input;
use crate::f2::storage::l0::del::{CandSet, sift_rs_del_locate_part_with_cs};
use crate::f2::storage::l0::delvec::dv::DvWalk;
use crate::f2::storage::l0::delvec::dv_exports::sift_dv_gran_free;
use crate::f2::storage::l0::delvec::{CDvGran, CDvMark};
use crate::f2::storage::l0::delvec::{merge_dv_image, sift_r3_dv_release, sift_r3_dv_write_streams_try, with_dv_image};
use crate::guard::opt_slice;
use crate::host::CXidHorizonCache;
use crate::storage::compact::CompactFold;
use crate::storage::compact::runner::pg_leaves::sift_f2c_fold_vtable;
#[cfg(feature = "testing")]
use crate::storage::compact::runner::pg_try::run_pg_call;
use crate::storage::compact::runner::pg_try::{McxtSwitchGuard, SIFT_COMPACT_ADOPT_MAX, pg_try};
use crate::storage::l0::delvec::CDv;
use core::cell::RefCell;
#[cfg(feature = "testing")]
use core::{ffi::c_int, ptr};
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_compact::compact_exec::{
    AdoptDelRec, collect_set_bit_rows, keep_meanwhile_entry, keep_unsettled_entry, run_adopt_deletes,
};
use sift_host::SiftError;
use sift_pg_base::pg::{PgMemCtx, PgSlice};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::{GranuleReader, PartReader};
use sift_pg_core::sys::common::CFullTransactionId;
struct AdoptReadState<'a> {
    rel: &'a HostRel,
    part_id: u64,
    d: &'a CSiftPartDesc,
    opened: Option<(PartReader<'a>, PgSlice<'a, CGranuleDesc>, PgMemCtx<'a>)>,
    fold: CompactFold,
}

impl AdoptReadState<'_> {
    fn append(&mut self, gid: u32, kept: &[(u16, u32, u32)], del: &mut Vec<AdoptDelRec>) -> Result<(), SiftError> {
        if kept.is_empty() {
            return Ok(());
        }
        let (reader, dir, _) = match &mut self.opened {
            Some(opened) => opened,
            None => {
                let (part, owned) = unsafe { sift_compact_open_input(self.rel, self.d, self.part_id as u32)? };
                let reader = PartReader { rel: self.rel, part: part.open() };
                let dir = crate::storage::granule::part::read_exports::sift_r3_part_granule_dir(reader)?;
                self.opened.insert((reader, dir, owned))
            }
        };
        let input = GranuleReader { reader: *reader, dir };
        let mut tids = unsafe { crate::storage::granule::part::read_tids::sift_r3_part_read_tids(input, gid)? };
        if let Some(state) = self.fold.0
            && let Some(cb) = sift_f2c_fold_vtable().and_then(|v| v.row_tids)
        {
            pg_try(|| unsafe {
                cb(state.as_ptr().cast(), self.d.part_gen, gid, tids.as_mut_ptr(), tids.len() as u32)
            })?;
        }
        del.extend(kept.iter().map(|&(row, xmax, cmax)| AdoptDelRec { tid: tids[usize::from(row)], xmax, cmax }));
        Ok(())
    }
}
#[derive(Default)]
struct AdoptionSlot {
    marks: Vec<CDvMark>,
    grows: Vec<u16>,
}
use crate::f2::storage::common::check_interrupts;
#[cfg(feature = "testing")]
use crate::f2::storage::compact::runner::drop_api::sift_manifest_read_parts;
use crate::f2::storage::compact::runner::f2cv_op::sift_f2c_adopt_limit;
#[cfg(feature = "testing")]
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2c_test_compact_delete_take, sift_f2c_test_delete_aborted_subxact,
};
pub use crate::pg::externs::sift_manifest_new_gen;
#[cfg(feature = "testing")]
use crate::storage::compact::runner::rust_deps::sift_del_bulk;
#[cfg(feature = "testing")]
use crate::storage::compact::runner::rust_deps::sift_manifest_find_entry;
fn collect_kept_del_rows<F>(
    rows: &[u16],
    xmaxs: &[CDvXmaxEntry],
    hc: &mut CXidHorizonCache,
    min_xm: u32,
    mut keep: F,
) -> Result<Vec<(u16, u32, u32)>, SiftError>
where
    F: FnMut(u16, u32, i32) -> bool,
{
    let mut kept = Vec::new();
    for (k, &row) in rows.iter().enumerate() {
        check_interrupts()?;
        let (xm, cm) = xmaxs.get(k).map_or((0, 0), |e| (e.xmax, e.cmax));
        let st =
            if xm >= min_xm { unsafe { (crate::host::bindings().crt.sift_xid_horizon_status)(hc, xm) } } else { 0 };
        if keep(row, xm, st) {
            kept.push((row, xm, cm));
        }
    }
    Ok(kept)
}
fn reserve_deletes_inner(del: &mut Vec<AdoptDelRec>, more: i64) -> Result<(), SiftError> {
    let max_adopt = sift_f2c_adopt_limit();
    let max_i64 = if max_adopt > 0 { i64::from(max_adopt) } else { SIFT_COMPACT_ADOPT_MAX };
    let cur_n = del.len() as i64;
    if more > max_i64 - cur_n {
        return Err(SiftError::limit(
            format!("sift: a compaction adopts at most {max_i64} deletes that reached its inputs"),
            "Run VACUUM again once the deletes settle.",
        ));
    }
    del.try_reserve(more as usize).map_err(|_| crate::storage::common::oom_err())
}
pub unsafe fn sift_compact_collect_meanwhile(
    rel: &HostRel,
    part_id: u32,
    d: &CSiftPartDesc,
    committed: &[Option<&[u64]>],
    dv: &CDv,
    fold: CompactFold,
    del: &mut Vec<AdoptDelRec>,
) -> Result<(), SiftError> {
    unsafe {
        let mut hc: CXidHorizonCache = FromZeros::new_zeroed();
        (crate::host::bindings().crt.sift_xid_horizon_init)(&mut hc, CFullTransactionId { value: 0 });

        let mut st = AdoptReadState { rel, part_id: u64::from(part_id), d, opened: None, fold };
        let ndirty = dv.ndirty.max(0) as usize;
        let grans = opt_slice(dv.gran, ndirty);
        let mut keep_per_g: Vec<Vec<(u16, u32, u32)>> = Vec::with_capacity(ndirty);
        let mut total = 0i64;
        for dg in grans {
            let ndead = dg.ndead.max(0) as usize;
            let rows = opt_slice(dg.rows, ndead);
            let xmaxs = if dg.xmax.is_null() { &[] } else { opt_slice(dg.xmax, ndead) };
            let cwords = committed[dg.granule_id as usize];
            let kept = collect_kept_del_rows(rows, xmaxs, &mut hc, 3, |row, xm, st| {
                keep_meanwhile_entry(cwords, row, xm, st)
            })?;
            total += kept.len() as i64;
            keep_per_g.push(kept);
        }
        if total == 0 {
            return Ok(());
        }
        reserve_deletes_inner(del, total)?;
        for (i, kept) in keep_per_g.iter().enumerate() {
            st.append(grans[i].granule_id, kept, del)?;
        }
        Ok(())
    }
}

pub fn sift_compact_collect_settled_dead(
    rel: &HostRel,
    part_id: u64,
    d: &CSiftPartDesc,
    gr: &[u16],
    settled: &[Option<&[u64]>],

    fold: CompactFold,
    del: &mut Vec<AdoptDelRec>,
) -> Result<(), SiftError> {
    let mut st = AdoptReadState { rel, part_id, d, opened: None, fold };
    for g in 0..gr.len() as u32 {
        let nrows = gr[g as usize];
        let Some(words) = settled[g as usize] else {
            continue;
        };
        let rows = collect_set_bit_rows(words, nrows);
        if rows.is_empty() {
            continue;
        }
        reserve_deletes_inner(del, rows.len() as i64)?;
        let kept: Vec<(u16, u32, u32)> = rows.into_iter().map(|r| (r, 0, 0)).collect();
        st.append(g, &kept, del)?;
    }
    Ok(())
}

pub unsafe fn sift_compact_collect_unsettled_dead(
    rel: &HostRel,
    part_id: u64,
    d: &CSiftPartDesc,
    gr: &[u16],
    all: &[Option<&[u64]>],
    settled: &[Option<&[u64]>],
    hc: &mut CXidHorizonCache,

    fold: CompactFold,
    del: &mut Vec<AdoptDelRec>,
) -> Result<(), SiftError> {
    unsafe {
        if d.dv_blk == INVALID_BLOCK_NUMBER || all.iter().all(Option::is_none) {
            return Ok(());
        }
        let caller_cx = sift_f2d_current_mcxt();
        let walk_cx = pg_try(move || {
            sift_mem_allocset_create(sift_pg_base::pg::context(caller_cx), c"sift compact unsettled dv").as_ptr()
        })?;
        let _walk_owned = super::pg_try::ReleaseContext(sift_pg_base::pg::PgMemCtx::from_owned(walk_cx));
        let _walk_sw = McxtSwitchGuard::switch(walk_cx);
        let mut st = AdoptReadState { rel, part_id, d, opened: None, fold };
        let mut w = DvWalk::begin(rel, &*d, gr)?;
        let walk_res = (|| -> Result<(), SiftError> {
            loop {
                let mut g: CDvGran = FromZeros::new_zeroed();
                let g_ptr = &raw mut g;
                if !w.next(&mut g)? {
                    break;
                }
                let dg = &g;
                let step_res = (|| -> Result<(), SiftError> {
                    if (dg.granule_id as usize) < gr.len() {
                        let _sw = McxtSwitchGuard::switch(caller_cx);
                        let all_w = all[dg.granule_id as usize];
                        if all_w.is_some() {
                            let set_w = settled[dg.granule_id as usize];
                            let ndead = dg.ndead.max(0) as usize;
                            let rows = opt_slice(dg.rows, ndead);
                            let xmaxs = if dg.xmax.is_null() { &[] } else { opt_slice(dg.xmax, ndead) };
                            let kept = collect_kept_del_rows(rows, xmaxs, hc, 1, |r, xm, xs| {
                                keep_unsettled_entry(all_w, set_w, r, xm, xs)
                            })?;
                            if !kept.is_empty() {
                                reserve_deletes_inner(del, kept.len() as i64)?;
                                st.append(dg.granule_id, &kept, del)?;
                            }
                        }
                    }
                    Ok(())
                })();
                sift_dv_gran_free(g_ptr);
                step_res?;
            }
            Ok(())
        })();
        walk_res
    }
}
pub unsafe fn sift_compact_adopt_deletes(
    rel: &HostRel,
    part_id: u64,
    recs: &[AdoptDelRec],
    outputs: &mut [CSiftPartDesc],
) -> Result<bool, SiftError> {
    unsafe {
        let caller = sift_f2d_current_mcxt();
        let scratch = pg_try(move || {
            sift_mem_allocset_create(sift_pg_base::pg::context(caller), c"sift compact adopt").as_ptr()
        })?;
        let _scratch_owned = sift_pg_base::pg::PgMemCtx::from_owned(scratch);
        let nout_u = outputs.len();
        let outputs = RefCell::new(outputs);
        let slots: RefCell<Vec<AdoptionSlot>> = RefCell::new((0..nout_u).map(|_| AdoptionSlot::default()).collect());
        run_adopt_deletes(
            recs,
            nout_u,
            |k, twice, done| {
                check_interrupts()?;
                let c_twice: Vec<CPendDelRec> =
                    twice.iter().map(|r| CPendDelRec { tid: r.tid, xmax: r.xmax, cmax: r.cmax }).collect();
                let _sw = McxtSwitchGuard::switch(scratch);
                let outputs = outputs.borrow();
                let cs = CandSet::build(&c_twice);
                let has_marks =
                    sift_rs_del_locate_part_with_cs(rel, &outputs[k], part_id, &cs, 0, 0, done, None, |hit| {
                        if hit.marks.is_empty() {
                            return Ok(false);
                        }
                        slots.borrow_mut()[k] = AdoptionSlot { marks: hit.marks, grows: hit.grows.to_vec() };
                        Ok(true)
                    })?;
                drop(_sw);
                sift_f2d_mcxt_reset(scratch);
                Ok(has_marks)
            },
            |k| {
                let _sw = McxtSwitchGuard::switch(scratch);
                let slots_b = slots.borrow();
                let sl = &slots_b[k];
                let outk = &mut outputs.borrow_mut()[k];
                let original = *outk;
                let mut replacement = original;
                let stream = with_dv_image(rel, &original, &sl.grows, |base, _| {
                    let dv_gen = pg_try(move || sift_manifest_new_gen(rel.as_ptr(), 1))?;
                    merge_dv_image(base, &sl.marks, original.part_gen, dv_gen, &sl.grows)
                })?;
                sift_r3_dv_write_streams_try(rel, part_id as u32, &[stream], &mut [&mut replacement], None)?;
                *outk = replacement;
                sift_r3_dv_release(rel, &original)?;
                drop(_sw);
                sift_f2d_mcxt_reset(scratch);
                Ok(())
            },
        )
    }
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_compact_test_delete_first(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    d: *const CSiftPartDesc,
    spec: *const CSiftPartSpec,
    count: c_int,
    xmax: u32,
) {
    unsafe {
        let rel = &*rel;
        let mut recs = Vec::new();
        run_pg_call(Some(rel), || {
            let (part, _cx) = sift_compact_open_input(rel, &*d, part_id as u32)?;
            let reader = PartReader { rel, part: part.open() };
            let dir = crate::storage::granule::part::read_exports::sift_r3_part_granule_dir(reader)?;
            let tids = crate::storage::granule::part::read_tids::sift_r3_part_read_tids(
                GranuleReader { reader, dir: &dir },
                0,
            )?;
            recs.extend(tids.iter().take(count.max(0) as usize).map(|&tid| CPendDelRec { tid, xmax, cmax: 0 }));
            Ok(())
        });
        let n = recs.len();
        let _ = sift_del_bulk(
            rel,
            part_id,
            key_lo,
            if recs.is_empty() { ptr::null() } else { recs.as_ptr() },
            n as i32,
            false,
            spec,
        );
    }
}
#[cfg(feature = "testing")]
pub unsafe fn sift_compact_test_delete_meanwhile(
    rel: &HostRel,
    part_id: u64,
    key_lo: &[u8; crate::storage::abi::SIFT_BOUND_BYTES],
    d: &CSiftPartDesc,
    spec: &CSiftPartSpec,
) {
    unsafe {
        let mut xmax = 0u32;
        let n = sift_f2c_test_compact_delete_take(&mut xmax);
        sift_compact_test_delete_first(rel.as_ptr(), part_id, key_lo.as_ptr(), d, spec, n, xmax);
    }
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_compact_test_delete_aborted(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    part_gen: u64,
    spec: *const CSiftPartSpec,
    n: c_int,
) {
    unsafe {
        let mut e: crate::f2::storage::abi::structs::CSiftPartitionEntry = FromZeros::new_zeroed();
        if !sift_manifest_find_entry(&*rel, part_id, key_lo, (&raw mut e).cast()) {
            run_pg_call(rel.as_ref(), || {
                Err(SiftError::invalid(format!("sift test: partition {part_id} is not in the manifest")))
            });
            return;
        }
        let parts = sift_manifest_read_parts(&*rel, &e);
        let Some(part) = parts.as_deref().and_then(|ps| ps.iter().find(|d| d.part_gen == part_gen)) else {
            run_pg_call(rel.as_ref(), || Err(SiftError::invalid("sift test: input part is missing")));
            return;
        };
        sift_f2c_test_delete_aborted_subxact(rel, part_id, key_lo, part, spec, n);
    }
}
#[inline]
pub unsafe fn sift_mem_allocset_create<'a>(parent: &'a HostMemCtx, name: &core::ffi::CStr) -> &'a HostMemCtx {
    unsafe {
        sift_pg_base::pg::context(
            (crate::host::bindings().crt.sift_mem_allocset_create)(parent.as_ptr(), name.as_ptr()).cast(),
        )
    }
}
