//! V2 preagg builder, streaming spills, and provisional image dictionaries (`v2.c`, `image.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::format::SIFT_PCUBE_ELEMENTS;
use sift_f2_preagg::wire::{SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS};

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::f2_derived_compact_ffi::{SiftPartBuf, host_alloc_bytes};
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2_pc_ffi::preagg_v2_stage::{CPreaggBudget, CPreaggBuild, build_cube_bytes};

use super::super::preagg_distinct::SiftDictEnc;
use super::super::preagg_fold_ffi::{
    sift_rs_preagg_image_codes, sift_rs_preagg_image_finish_leaf, sift_rs_preagg_image_intern,
    sift_rs_preagg_images_free, sift_rs_preagg_images_new, sift_rs_preagg_stream_begin_granule,
    sift_rs_preagg_stream_emit_run, sift_rs_preagg_stream_end_granule,
    sift_rs_preagg_stream_fold_rows, sift_rs_preagg_stream_free, sift_rs_preagg_stream_new,
    sift_rs_preagg_v2_cube_granule,
};
use super::super::preagg_plan::{SiftColIn, SiftPreaggPlan};
use super::super::preagg_soa_pack::SiftPreaggSketchSpec;
use super::delta_merge::{sift_preagg_merge_inputs, sift_preagg_section_open};
use super::engine_v2::{
    CPreaggImage, CPreaggStream, MemoryContextRegisterResetCallback, MemoryContextReset,
    MemoryContextSwitchTo, PgMcxtCallback, StreamRunHdr, bms_is_member, bms_next_member,
    compute_plan_flags, sift_f2c_current_mem_ctx, sift_mem_allocset_create, sift_nan_next,
    sift_part_buf_reserve, sift_preagg_budget_add_granule, sift_preagg_v2_finish_ng,
    sift_preagg_v2_remap_images, sift_spool_budget, sift_spool_close, sift_spool_read,
    sift_spool_rewind, sift_spool_write, sift_stat_add,
};
#[cfg(feature = "testing")]
use super::engine_v2::{
    sift_host_preagg_set_cancel_pending, sift_preagg_engine_probes, sift_test_preagg_cancel_runs,
};
use super::{CPreaggMergePart, CPreaggPriorImageRemap, CPreaggSectionOpener};
use crate::r3_f2_pc_ffi::preagg_v2_stage::sift_preagg_build_fits;

const SIFT_PAG_BUDGET_SLACK: u64 = 65_536;
const SIFT_PREAGG_PART: c_int = 0;
const SIFT_STAT_PREAGG_DICT_SORT_VALUES: c_int = 34;

/* ---- 2. V2 builder & streaming API replacing col/f2/preagg/v2.c ---- */

/// Allocates and initializes a `SiftPreaggBuild` (`sift_preagg_v2_begin`).
///
/// # Safety
/// `plan` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_begin(
    plan: *const SiftPreaggPlan,
    ngranules: u32,
    budget: *mut CPreaggBudget,
) -> *mut CPreaggBuild {
    // SAFETY: zero live `Drop` locals across PG allocations.
    unsafe {
        let b = host_alloc_bytes(size_of::<CPreaggBuild>(), true).cast::<CPreaggBuild>();
        let cur_cx = sift_f2c_current_mem_ctx().cast::<c_void>();
        (*b).own.slack = SIFT_PAG_BUDGET_SLACK;
        (*b).budget = if !budget.is_null() {
            budget
        } else {
            &raw mut (*b).own
        };
        (*b).cx = cur_cx;
        (*b).gcx = sift_mem_allocset_create(cur_cx, c"sift preagg v2 granule".as_ptr());
        (*b).plan = *plan;
        (*b).ng = ngranules;
        sift_part_buf_reserve(&raw mut (*b).dist, 1024);
        (*b).flags = compute_plan_flags(&*plan);
        let nc = (*plan).ncubes.max(0) as usize;
        for k in 0..nc {
            (*b).first[k] =
                host_alloc_bytes(((ngranules as usize) + 1) * size_of::<u32>(), true).cast::<u32>();
            sift_part_buf_reserve(&raw mut (*b).cells[k], 1024);
        }
        b
    }
}

/// Folds one granule of one cube (`sift_preagg_v2_cube_granule`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_cube_granule(
    cd: *const SiftPreaggCubeDesc,
    sketches: *const SiftPreaggSketchSpec,
    cols: *const SiftColIn,
    ncols: c_int,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    plan: *const SiftPreaggPlan,
    budget: *mut CPreaggBudget,
    cells: *mut SiftPartBuf,
    dist: *mut SiftPartBuf,
    ncells: *mut u32,
    cflags: *mut u8,
) -> bool {
    let mut probes = 0u64;
    let mut ok = false;
    // SAFETY: delegates directly to `sift_rs_preagg_v2_cube_granule`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_v2_cube_granule(
                cd,
                sketches,
                cols,
                ncols,
                nrows,
                dicts,
                selected,
                plan,
                budget,
                sift_nan_next.as_ptr(),
                cells,
                dist,
                ncells,
                cflags,
                &mut probes,
                &mut ok,
                eb,
            )
        });
        #[cfg(feature = "testing")]
        {
            sift_preagg_engine_probes += probes as i64;
        }
    }
    ok
}

unsafe extern "C" fn stream_free_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to `CPreaggStream`.
    unsafe {
        let s = &mut *arg.cast::<CPreaggStream>();
        if !s.rs.is_null() {
            sift_rs_preagg_stream_free(s.rs);
            s.rs = ptr::null_mut();
        }
    }
}

/// Begins a streaming part preaggregate builder (`sift_preagg_stream_begin`).
///
/// # Safety
/// `plan` and `budget` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stream_begin(
    plan: *const SiftPreaggPlan,
    budget: *mut CPreaggBudget,
    runs: *const CPreaggSectionOpener,
) -> *mut CPreaggStream {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let s = host_alloc_bytes(size_of::<CPreaggStream>(), true).cast::<CPreaggStream>();
        let cur_cx = sift_f2c_current_mem_ctx().cast::<c_void>();
        (*s).plan = *plan;
        (*s).budget = budget;
        (*s).opener = if (*budget).cap != 0 {
            runs
        } else {
            ptr::null()
        };
        (*s).cx = cur_cx;
        (*s).run_cx = sift_mem_allocset_create(cur_cx, c"sift preagg stream run".as_ptr());
        (*s).flags = compute_plan_flags(&*plan);
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_stream_new(plan, sift_nan_next.as_ptr(), &raw mut (*s).rs, eb)
        });
        (*s).reset_cb = PgMcxtCallback {
            func: Some(stream_free_cb),
            arg: s.cast(),
            next: ptr::null_mut(),
        };
        MemoryContextRegisterResetCallback((*s).cx, &raw mut (*s).reset_cb);
        s
    }
}

unsafe fn stream_fits(s: &CPreaggStream, bytes: u64) -> bool {
    let nc = s.plan.ncubes.max(0) as u32;
    let all_mask = if nc >= 64 { u64::MAX } else { (1u64 << nc) - 1 };
    let mut elements = false;
    for k in 0..(nc as usize) {
        if (s.plan.cube[k].flags & SIFT_PCUBE_ELEMENTS) != 0 {
            elements = true;
        }
    }
    // SAFETY: `s.budget` is valid.
    unsafe {
        let b = &*s.budget;
        const AGG_CAP: u64 = 67_108_864;
        const EXPLICIT_SLACK: u64 = 16u64 << 20;
        if (s.plan.exempt & all_mask) == all_mask {
            let mut cap = EXPLICIT_SLACK.max(b.data / 100 * 50).min(AGG_CAP);
            if b.cap != 0 {
                cap = cap.min(b.cap);
            }
            b.used_exempt + bytes <= cap
        } else {
            let data = if elements {
                b.data.max(b.elem_data)
            } else {
                b.data
            };
            b.used[usize::from(elements)] + bytes <= data / 100 * 4 + b.slack
                && b.used[0] + b.used[1] + b.used_exempt + bytes <= AGG_CAP
        }
    }
}

unsafe fn stream_section(
    s: *mut CPreaggStream,
    images: *const *const SiftDictEnc,
    reset_after: bool,
    len: *mut u64,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let sr = &mut *s;
        let b = sift_preagg_v2_begin(&raw const sr.plan, 1, sr.budget);
        let mut ncells = [0u32; SIFT_PREAGG_MAX_CUBES];
        let mut max_groups = 0u64;
        (*b).member_rows = sr.member_rows;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_stream_emit_run(
                sr.rs,
                sr.plan.ncubes,
                sr.budget,
                (*b).cells.as_mut_ptr(),
                &raw mut (*b).dist,
                ncells.as_mut_ptr(),
                (*b).cube_flags.as_mut_ptr(),
                sr.cube_elems.as_mut_ptr(),
                reset_after,
                eb,
            )
        });
        let nc = sr.plan.ncubes.max(0) as usize;
        for k in 0..nc {
            *(*b).first[k].add(1) = ncells[k];
            (*b).cube_elems[k] = sr.cube_elems[k];
            if u64::from(ncells[k]) > max_groups {
                max_groups = u64::from(ncells[k]);
            }
        }
        if !images.is_null() && !sift_preagg_v2_remap_images(b, 1, images, sr.plan.ncols) {
            return ptr::null_mut();
        }
        let mut bytes = (*b).dist.len;
        for k in 0..nc {
            bytes += build_cube_bytes(&*b, k);
        }
        if !sift_preagg_build_fits(b, 1, &raw const (*b).dist, -1, 0, max_groups)
            || !stream_fits(sr, bytes)
        {
            return ptr::null_mut();
        }
        sift_preagg_v2_finish_ng(b, (*b).ng, len)
    }
}

unsafe fn stream_spill_run(s: *mut CPreaggStream) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_PSTREAM_SPILL_RUN,
    );
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let sr = &mut *s;
        let old = MemoryContextSwitchTo(sr.run_cx);
        let mut hdr = StreamRunHdr {
            len: 0,
            rows: sr.rows,
        };
        let sec = stream_section(s, ptr::null(), true, &mut hdr.len);
        MemoryContextSwitchTo(old);
        if sec.is_null() {
            return false;
        }
        if sr.runs.is_null() {
            let saved = MemoryContextSwitchTo(sr.cx);
            sr.runs = sift_spool_budget(((*sr.budget).cap / 2) as usize);
            MemoryContextSwitchTo(saved);
        }
        sift_spool_write(sr.runs, (&raw const hdr).cast(), size_of::<StreamRunHdr>());
        sift_spool_write(sr.runs, sec, hdr.len as usize);
        sr.nruns += 1;
        sr.rows = 0;
        MemoryContextReset(sr.run_cx);
        #[cfg(feature = "testing")]
        if sr.nruns == sift_test_preagg_cancel_runs {
            sift_host_preagg_set_cancel_pending();
        }
        true
    }
}

/// Folds a granule into streaming preaggregate `s` (`sift_preagg_stream_add`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stream_add(
    s: *mut CPreaggStream,
    cols: *const SiftColIn,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    bytes: u64,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let sr = &mut *s;
        let ncols = sr.plan.ncols;
        let cap = (*sr.budget).cap;
        let mut ok = false;
        let mut row = 0;
        sift_preagg_budget_add_granule(sr.budget.cast(), bytes, nrows, ncols);
        sr.dicts = dicts;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_stream_begin_granule(
                sr.rs,
                cols,
                ncols,
                nrows,
                dicts,
                selected,
                &raw mut sr.member_rows,
                &mut ok,
                eb,
            )
        });
        while ok && row < nrows {
            let mut next_row = nrows;
            let mut status = 0;
            let mut probes = 0u64;
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_preagg_stream_fold_rows(
                    sr.rs,
                    cols,
                    ncols,
                    row,
                    nrows,
                    dicts,
                    selected,
                    cap,
                    !sr.opener.is_null(),
                    &raw mut sr.rows,
                    &mut next_row,
                    &mut status,
                    &mut probes,
                    eb,
                )
            });
            #[cfg(feature = "testing")]
            {
                sift_preagg_engine_probes += probes as i64;
            }
            if status == 2 {
                return false;
            }
            row = next_row;
            if status == 1 {
                ok = stream_spill_run(s);
            }
        }
        if ok {
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_preagg_stream_end_granule(sr.rs, &mut ok, eb)
            });
        }
        ok
    }
}

unsafe extern "C" fn stream_read_run(arg: *const c_void, at: c_int) -> CPreaggMergePart {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_PSTREAM_READ_RUN,
    );
    // SAFETY: `arg` points to `CPreaggStream`.
    unsafe {
        let s = &*arg.cast::<CPreaggStream>();
        let mut hdr = StreamRunHdr { len: 0, rows: 0 };
        if at == 0 {
            sift_spool_rewind(s.runs);
        }
        sift_spool_read(s.runs, (&raw mut hdr).cast(), size_of::<StreamRunHdr>());
        let sec = host_alloc_bytes(hdr.len as usize, false);
        sift_spool_read(s.runs, sec.cast(), hdr.len as usize);
        CPreaggMergePart {
            rel: (*s.opener).index,
            part: sift_preagg_section_open(s.opener, sec.cast(), hdr.len, hdr.rows, 1),
            cube: 0,
            first_gran: 0,
            ngrans: 0,
            _pad0: 0,
            remap: None,
            remap_arg: ptr::null(),
        }
    }
}

/// Finishes streaming preaggregate `s` (`sift_preagg_stream_finish`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stream_finish(
    s: *mut CPreaggStream,
    images: *const *const SiftDictEnc,
    len: *mut u64,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let sr = &mut *s;
        if sr.nruns == 0 {
            return stream_section(s, images, false, len);
        }
        if sr.rows > 0 && !stream_spill_run(s) {
            return ptr::null_mut();
        }
        let dicts = super::super::preagg_merge_ffi::SiftPreaggMergeDictsC {
            base: sr.dicts,
            derived: ptr::null(),
            ncols: sr.plan.ncols,
            nderived: 0,
        };
        let merged = sift_preagg_merge_inputs(
            stream_read_run,
            s.cast(),
            sr.nruns,
            1,
            sr.flags,
            SIFT_PREAGG_PART,
            &dicts,
            len,
        );
        sift_spool_close(sr.runs);
        merged
    }
}

/// Returns per-cube element counts for `s` (`sift_preagg_stream_cube_elems`).
///
/// # Safety
/// `s` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stream_cube_elems(s: *const CPreaggStream) -> *const u64 {
    if s.is_null() {
        ptr::null()
    } else {
        // SAFETY: `s` is non-null.
        unsafe { (*s).cube_elems.as_ptr() }
    }
}

/// Returns member row count for `s` (`sift_preagg_stream_member_rows`).
///
/// # Safety
/// `s` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stream_member_rows(s: *const CPreaggStream) -> u64 {
    if s.is_null() {
        0
    } else {
        // SAFETY: `s` is non-null.
        unsafe { (*s).member_rows }
    }
}

/* ---- 3. Provisional image dictionary API replacing col/f2/preagg/image.c ---- */

unsafe extern "C" fn images_free_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to `CPreaggImage`.
    unsafe {
        let img = &mut *arg.cast::<CPreaggImage>();
        if !img.rs.is_null() {
            sift_rs_preagg_images_free(img.rs);
            img.rs = ptr::null_mut();
        }
    }
}

/// Begins provisional image dictionaries (`sift_preagg_images_begin`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_images_begin(
    leaves: *const c_void,
    ncols: c_int,
    dicts: *mut *const SiftDictEnc,
) -> *mut CPreaggImage {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let cur_cx = sift_f2c_current_mem_ctx().cast::<c_void>();
        let cx = sift_mem_allocset_create(cur_cx, c"sift preagg image dictionaries".as_ptr());
        let images = host_alloc_bytes(size_of::<CPreaggImage>(), true).cast::<CPreaggImage>();
        let ncap = ncols.max(1) as usize;
        let active = host_alloc_bytes(ncap * size_of::<c_int>(), false).cast::<c_int>();
        let mut nactive: c_int = 0;
        let mut bit = -1;
        loop {
            bit = bms_next_member(leaves, bit);
            if bit < 0 || nactive >= ncols.max(1) {
                break;
            }
            *active.add(nactive as usize) = bit;
            nactive += 1;
        }
        (*images).cx = cx;
        (*images).ncols = ncols;
        (*images).provisional =
            host_alloc_bytes(ncap * size_of::<SiftDictEnc>(), true).cast::<SiftDictEnc>();
        for i in 0..(nactive.max(0) as usize) {
            let c = *active.add(i) as usize;
            *dicts.add(c) = (*images).provisional.add(c);
        }
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_images_new(ncols, active, nactive, &raw mut (*images).rs, eb)
        });
        sift_host_free(active.cast());
        (*images).reset_cb = PgMcxtCallback {
            func: Some(images_free_cb),
            arg: images.cast(),
            next: ptr::null_mut(),
        };
        MemoryContextRegisterResetCallback(cx, &raw mut (*images).reset_cb);
        images
    }
}

/// Interns one string into `images` (`sift_preagg_image_intern`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_image_intern(
    images: *mut CPreaggImage,
    leaf: c_int,
    bytes: *const c_char,
    len: u32,
    code_out: *mut u32,
) -> bool {
    let mut ok = false;
    // SAFETY: delegates directly to `sift_rs_preagg_image_intern`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_image_intern(
                (*images).rs,
                leaf,
                bytes,
                len,
                code_out,
                &raw mut (*(*images).provisional.add(leaf as usize)).n,
                &mut ok,
                eb,
            )
        });
    }
    ok
}

/// Adds all entries of `src` dictionary into `images` (`sift_preagg_image_add_dict`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_image_add_dict(
    images: *mut CPreaggImage,
    leaf: c_int,
    src: *const SiftDictEnc,
    remap_out: *mut u32,
) -> bool {
    if src.is_null() {
        return true;
    }
    // SAFETY: `src` is valid.
    unsafe {
        for i in 0..(*src).n {
            let mut code = 0u32;
            if !sift_preagg_image_intern(
                images,
                leaf,
                *(*src).p.add(i as usize),
                *(*src).len.add(i as usize),
                &mut code,
            ) {
                return false;
            }
            if !remap_out.is_null() {
                *remap_out.add(i as usize) = code;
            }
        }
    }
    true
}

/// Encodes column values as provisional image codes (`sift_preagg_image_codes`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_image_codes(
    images: *mut CPreaggImage,
    leaf: c_int,
    col: *mut SiftColIn,
    nrows: c_int,
    selected: *const bool,
    strip_header: bool,
    dict: *const SiftDictEnc,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let old = sift_f2c_current_mem_ctx().cast::<c_void>();
        let codes =
            host_alloc_bytes((nrows.max(1) as usize) * size_of::<u32>(), true).cast::<u32>();
        let mut ok = false;
        if !images.is_null() {
            MemoryContextSwitchTo((*images).cx);
        }
        let rs = if !images.is_null() {
            (*images).rs
        } else {
            ptr::null_mut()
        };
        let prov = if !images.is_null() {
            (*images).provisional.add(leaf as usize)
        } else {
            ptr::null_mut()
        };
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_image_codes(
                rs,
                leaf,
                col,
                nrows,
                selected,
                strip_header,
                dict,
                codes,
                prov,
                &mut ok,
                eb,
            )
        });
        if !images.is_null() {
            MemoryContextSwitchTo(old);
        }
        if ok {
            (*col).dcode = codes;
        }
        ok
    }
}

/// Finalizes sorted dictionaries for `leaves` (`sift_preagg_images_finish`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_images_finish(
    images: *mut CPreaggImage,
    leaves: *const c_void,
    dicts: *mut *const SiftDictEnc,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut c = -1;
        loop {
            c = bms_next_member(leaves, c);
            if c < 0 {
                break;
            }
            let prov_n = (*(*images).provisional.add(c as usize)).n;
            if prov_n > 0 {
                sift_stat_add(SIFT_STAT_PREAGG_DICT_SORT_VALUES, i64::from(prov_n));
            }
            let mut ok = false;
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_preagg_image_finish_leaf(
                    (*images).rs,
                    c,
                    dicts.add(c as usize),
                    &mut ok,
                    eb,
                )
            });
            if !ok {
                return false;
            }
        }
        let _ = SIFT_PREAGG_MAX_DIMS;
        true
    }
}

/// Remaps a copied cell's prior image key into `images` (`sift_preagg_remap_prior_image_key`).
///
/// # Safety
/// `arg` and `key` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_remap_prior_image_key(
    arg: *mut c_void,
    leaf: c_int,
    key: *mut i64,
) -> bool {
    // SAFETY: `arg` points to `CPreaggPriorImageRemap`.
    unsafe {
        let ctx = &*arg.cast::<CPreaggPriorImageRemap>();
        if leaf < 0 || leaf >= ctx.ncols || !bms_is_member(leaf, ctx.local) {
            return true;
        }
        if ctx.prior_dicts.is_null() {
            return false;
        }
        let pd = *ctx.prior_dicts.add(leaf as usize);
        if pd.is_null() {
            return false;
        }
        let old_code = (*key) as u32;
        if old_code >= (*pd).n {
            return false;
        }
        let mut new_code = 0u32;
        if !sift_preagg_image_intern(
            ctx.images.cast(),
            leaf,
            *(*pd).p.add(old_code as usize),
            *(*pd).len.add(old_code as usize),
            &mut new_code,
        ) {
            return false;
        }
        *key = i64::from(new_code);
        true
    }
}
