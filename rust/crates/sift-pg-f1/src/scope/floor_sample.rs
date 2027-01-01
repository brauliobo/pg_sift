use crate::abi::bm::{
    SIFT_COL_FORMAT_PRESENCE, SIFT_SCOPE_JOURNALS, SIFT_SEG_IMMUTABLE, SIFT_SEG_SCOPE, SiftConnStampC,
    sift_r3_mcxt_current,
};
use crate::bm25::SiftSegEntry;
use crate::scope::SiftScopeStampsC;
use crate::scope::fill::{
    ScopeFillState, sift_rs_scope_fill_begin, sift_rs_scope_fill_end, sift_rs_scope_fill_member,
    sift_scope_fill_stamps, sift_scope_stamp_older,
};
use crate::scope::fill_expand::expand_scope_count;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use core::ffi::c_int;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::pg::{TableRows, guard};
use sift_pg_sys::pg::{GetTransactionSnapshot, RegisterSnapshot, UnregisterSnapshot};
const SCOPE_SAMPLE_MIN_BLOCKS: u32 = 2048;
const SCOPE_SAMPLE_RUNS: usize = 32;
const SCOPE_SAMPLE_RUN_BLOCKS: u32 = 8;
const SCOPE_SAMPLE_SIGMAS: f64 = 3.5;
const SCOPE_SAMPLE_SEED: u64 = 42;
unsafe extern "C" {
    #[cfg(feature = "testing")]
    safe static sift_test_scope_sample_blocks: c_int;
}
use crate::conn::pg::dispatch::{
    ScopeMembers, scope_attribute, sift_r3_meta_floor_get, sift_r3_meta_floor_put, sift_r3_scope_carry_info,
    sift_r3_scope_dir_update_put, sift_r3_scope_precheck_info, sift_r3_scope_sample_check_refuse,
};
fn has_entities(segs: &[SiftSegEntry]) -> bool {
    segs.iter().any(|e| e.kind == SIFT_SEG_IMMUTABLE && (e.flags & SIFT_SEG_SCOPE) == 0)
}
unsafe fn lowered(
    meta: &sift_abi::handles::SiftMetaPageData,
    entities: bool,
    mine: &SiftScopeStampsC,
    s: usize,
) -> ([SiftConnStampC; SIFT_SCOPE_JOURNALS], bool) {
    let mut now = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
    unsafe { sift_r3_meta_floor_get(meta, s as c_int, &mut now) };
    let mut out = now;
    let nj = mine.nj[s] as usize;
    if !entities {
        out[..nj].copy_from_slice(&mine.stamp[s][..nj]);
    } else if now[0].lineage != 0 {
        for j in 0..nj {
            out[j] = sift_scope_stamp_older(now[j], mine.stamp[s][j]);
        }
    }
    let changed = out != now;
    (out, changed)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_floor_get(
    meta: *const sift_abi::handles::SiftMetaPageData,
    scope: c_int,
    out: *mut SiftConnStampC,
) {
    unsafe { sift_r3_meta_floor_get(&*meta, scope, &mut *out.cast()) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_floor_lower_cb(
    meta: *mut sift_abi::handles::SiftMetaPageData,
    dir: *const sift_abi::handles::SiftDirectoryData,
    mine: *const SiftScopeStampsC,
) {
    unsafe {
        let segs = (*dir.cast::<crate::store::types::CSiftF1DirHeader>()).entries();
        let entities = has_entities(segs);
        let mr = &*mine;
        for s in 0..(mr.n as usize) {
            let (next, _) = lowered(&*meta, entities, mr, s);
            sift_r3_meta_floor_put(&mut *meta, s as c_int, &next);
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_floor_put_cb(
    meta: *mut sift_abi::handles::SiftMetaPageData,
    fs: *const SiftScopeStampsC,
) {
    sift_pg_base::ffi_catch_keep!((), {
        unsafe {
            let fr = &*fs;
            for (s, (&count, stamps)) in fr.nj.iter().zip(&fr.stamp).take(fr.n as usize).enumerate() {
                let mut next = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
                for (dst, src) in next.iter_mut().zip(stamps).take(count as usize) {
                    *dst = *src;
                }
                sift_r3_meta_floor_put(&mut *meta, s as c_int, &next);
            }
        }
    })
}
pub(crate) fn sift_rs_scope_floor_lower(index: &HostRel, mine: &SiftScopeStampsC) -> Result<(), SiftError> {
    let dir = crate::store::ops::Directory::read(index)?;
    let meta = dir.header().meta.as_ptr().cast();
    let entities = has_entities(dir.columns());
    let mut change = false;
    for s in 0..mine.n as usize {
        change |= unsafe { lowered(&*meta, entities, mine, s) }.1;
    }
    drop(dir);
    if change {
        unsafe { crate::leaf::pg::lower_directory(index, core::ptr::from_ref(mine).cast())? };
    }
    Ok(())
}
pub unsafe fn sift_scope_floor_raise(
    meta: &mut sift_abi::handles::SiftMetaPageData,
    dir: &crate::store::types::CSiftF1DirHeader,
    mr: &SiftScopeStampsC,
    ent_sl: &[u64],
) {
    unsafe {
        let segs = dir.entries();
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE || (e.flags & SIFT_SEG_SCOPE) != 0 {
                continue;
            }
            if !ent_sl.contains(&e.seg_gen) {
                return;
            }
        }
        for s in 0..(mr.n as usize) {
            let mut next = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
            let nj = mr.nj[s] as usize;
            next[..nj].copy_from_slice(&mr.stamp[s][..nj]);
            sift_r3_meta_floor_put(meta, s as c_int, &next);
        }
    }
}
pub(crate) fn with_switched_mcxt<T>(
    name: &'static core::ffi::CStr,
    f: impl FnOnce(&HostMemCtx) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    unsafe {
        let cx = PgMemCtx::growing(sift_pg_base::pg::context(sift_r3_mcxt_current()), name)?;
        let _current = sift_pg_base::pg::PgMcxtGuard::switch(cx.mcxt().as_ptr());
        f(cx.mcxt())
    }
}
pub fn sift_rs_scope_floor_after_build(index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        with_switched_mcxt(c"sift_col scope floor", |cx| {
            let dir = crate::store::ops::Directory::read(index)?;
            let mut fs = SiftScopeStampsC::default();
            fs.n = sift_r3_scope_carry_info(index, &mut fs.nj)?;
            let segs = dir.columns();
            if !has_entities(segs) {
                let f = sift_rs_scope_fill_begin(Some(index), cx, 0)?
                    .ok_or_else(|| SiftError::invariant("missing scope state"))?;
                sift_scope_fill_stamps(ScopeFillState::borrow(f), &mut fs);
                sift_rs_scope_fill_end(Some(f));
            }
            let mut first = true;
            for e in segs {
                if e.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let seg = cseg_open_impl(index, e, cx)?;
                let sr = &*seg;
                for s in 0..(fs.n as usize) {
                    for j in 0..(fs.nj[s] as usize) {
                        let st = if (s as c_int) < sr.nscope && sr.scope_journals[s] == fs.nj[s] {
                            sr.scope[s][j]
                        } else {
                            SiftConnStampC::default()
                        };
                        fs.stamp[s][j] = if first { st } else { sift_scope_stamp_older(fs.stamp[s][j], st) };
                    }
                }
                first = false;
                cseg_close_impl(seg)?;
            }
            sift_r3_scope_dir_update_put(index, &fs)
        })
    }
}
pub fn sift_rs_scope_precheck(heap: Option<&HostRel>, index: Option<&HostRel>) -> Result<(), SiftError> {
    unsafe {
        let (nscopes, nblocks) = sift_r3_scope_precheck_info(heap, index)?;
        if nscopes == 0 {
            return Ok(());
        }
        if crate::root::am::sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed)
            < i32::from(SIFT_COL_FORMAT_PRESENCE)
        {
            crate::leaf::pg::scope_index_error(index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast())?;
        }
        #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
        let mut min_blocks = SCOPE_SAMPLE_MIN_BLOCKS;
        #[cfg(feature = "testing")]
        {
            let tb = sift_test_scope_sample_blocks;
            if tb > 0 {
                min_blocks = tb as u32;
            }
        }
        if nblocks < min_blocks {
            return Ok(());
        }
        with_switched_mcxt(c"sift scope sample", |cx| {
            let sample_rows = (SCOPE_SAMPLE_RUNS as u64) * u64::from(SCOPE_SAMPLE_RUN_BLOCKS) * 200;
            let fill = sift_rs_scope_fill_begin(index, cx, sample_rows)?
                .ok_or_else(|| SiftError::invariant("missing sample scope state"))?;
            let snap = guard(|| RegisterSnapshot(GetTransactionSnapshot()))?;
            let table = TableRows::new(heap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(), snap);
            let mut members = ScopeMembers::default();
            let run_res = (|| -> Result<(), SiftError> {
                for s in 0..(nscopes as usize) {
                    let attribute = scope_attribute(index, heap, s as c_int)?;
                    let mut prng = sift_pg_sys::pg::pg_prng_state { s0: 0, s1: 0 };
                    sift_pg_sys::pg::pg_prng_seed(&mut prng, SCOPE_SAMPLE_SEED);
                    let mut runs = [(0u32, 0u32); SCOPE_SAMPLE_RUNS];
                    let (mut n, mut rows_sum, mut entries_sum) = (0usize, 0.0f64, 0.0f64);
                    for _ in 0..SCOPE_SAMPLE_RUNS {
                        let start = sift_pg_sys::pg::pg_prng_uint64_range(
                            &mut prng,
                            0,
                            u64::from(nblocks - SCOPE_SAMPLE_RUN_BLOCKS),
                        ) as u32;
                        let blocks = start..start + SCOPE_SAMPLE_RUN_BLOCKS;
                        members.read(table, blocks, attribute, |type_id, datum| {
                            let mut member = 0;
                            sift_rs_scope_fill_member(
                                ScopeFillState::borrow(&*fill),
                                s as c_int,
                                type_id,
                                datum,
                                &mut member,
                            )?;
                            Ok(member)
                        })?;
                        let nrows = members.keys.len() as u32;
                        crate::pg::error::check_interrupts()?;
                        if nrows == 0 {
                            continue;
                        }
                        let st = ScopeFillState::borrow_mut(&mut *fill);
                        let nulls = (!members.nulls.is_empty()).then_some(members.nulls.as_slice());
                        let ent = expand_scope_count(st, s, &members.keys, nulls)?;
                        runs[n] = (nrows, ent);
                        rows_sum += f64::from(nrows);
                        entries_sum += f64::from(ent);
                        n += 1;
                    }
                    if n < SCOPE_SAMPLE_RUNS / 2 {
                        continue;
                    }
                    let (ratio, mut resid) = (entries_sum / rows_sum, 0.0f64);
                    for &(rn, en) in &runs[..n] {
                        let diff = f64::from(en) - ratio * f64::from(rn);
                        resid += diff * diff;
                    }
                    let nf = n as f64;
                    let se = (resid / (nf * (nf - 1.0))).sqrt() / (rows_sum / nf);
                    sift_r3_scope_sample_check_refuse(
                        index,
                        s as c_int,
                        ratio,
                        se,
                        SCOPE_SAMPLE_SIGMAS,
                        rows_sum,
                        n as c_int,
                        SCOPE_SAMPLE_RUN_BLOCKS,
                        nblocks,
                    )?;
                }
                Ok(())
            })();
            let closed = guard(|| UnregisterSnapshot(snap));
            sift_rs_scope_fill_end(Some(fill));
            run_res?;
            Ok(closed?)
        })
    }
}
