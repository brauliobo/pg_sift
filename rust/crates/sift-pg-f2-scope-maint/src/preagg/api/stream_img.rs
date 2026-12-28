use super::super::distinct::SiftDictEnc;
use super::super::fold::{
    SiftRsPreaggImageCodesArgs, SiftRsPreaggStreamBeginGranuleArgs, SiftRsPreaggStreamEmitRunArgs,
    SiftRsPreaggStreamFoldRowsArgs, SiftRsPreaggV2CubeGranuleArgs, sift_rs_preagg_image_codes,
    sift_rs_preagg_image_finish_leaf, sift_rs_preagg_image_intern, sift_rs_preagg_images_free,
    sift_rs_preagg_images_new, sift_rs_preagg_stream_begin_granule, sift_rs_preagg_stream_emit_run,
    sift_rs_preagg_stream_end_granule, sift_rs_preagg_stream_fold_rows, sift_rs_preagg_stream_free,
    sift_rs_preagg_stream_new, sift_rs_preagg_v2_cube_granule,
};
use super::super::plan::{SiftColIn, SiftPreaggPlan};
use super::super::soa_pack::SiftPreaggSketchSpec;
use super::delta_merge::{
    SiftPreaggMergeInputsArgs, sift_preagg_merge_inputs, sift_preagg_section_open,
};
use super::engine_v2::{
    CPreaggImage, CPreaggStream, MemoryContextReset, MemoryContextSwitchTo, PgMcxtCallback,
    StreamRunHdr, bms_is_member, bms_next_member, compute_plan_flags, register_reset_callback,
    sift_f2c_current_mem_ctx, sift_mem_allocset_create, sift_nan_next, sift_part_buf_reserve,
    sift_preagg_budget_add_granule, sift_preagg_v2_finish_ng, sift_preagg_v2_remap_images,
    sift_spool_budget, sift_spool_close, sift_spool_read, sift_spool_rewind, sift_spool_write,
    sift_stat_add,
};
#[cfg(feature = "testing")]
use super::engine_v2::{
    sift_host_preagg_set_cancel_pending, sift_preagg_engine_probes, sift_test_preagg_cancel_runs,
};
use super::{CPreaggMergePart, CPreaggPriorImageRemap, CPreaggSectionOpener};
use crate::c::sift_host_free;
use crate::f2::consts::SIFT_PAG_BUDGET_SLACK;
use crate::f2::preagg::common::{SIFT_PREAGG_PART, SIFT_STAT_PREAGG_DICT_SORT_VALUES};
use crate::host::{build_cube_bytes, host_alloc_bytes, sift_preagg_build_fits};
use crate::shared::{CPreaggBudget, CPreaggBuild, SiftPartBuf, SiftPreaggCubeDesc};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PCUBE_ELEMENTS;
use sift_f2_preagg::wire::{SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
/* ---- 2. V2 builder & streaming API replacing col/f2/preagg/v2.c ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_begin(
    plan: *const SiftPreaggPlan,
    ngranules: u32,
    budget: *mut CPreaggBudget,
) -> *mut CPreaggBuild {
    unsafe {
        let b = host_alloc_bytes(size_of::<CPreaggBuild>(), true).cast::<CPreaggBuild>();
        let cur_cx = sift_f2c_current_mem_ctx().cast::<u8>();
        (*b).own.slack = SIFT_PAG_BUDGET_SLACK;
        (*b).budget = if !budget.is_null() {
            budget
        } else {
            &raw mut (*b).own
        };
        (*b).cx = cur_cx.cast();
        (*b).gcx =
            sift_mem_allocset_create(cur_cx.cast(), c"sift preagg v2 granule".as_ptr()).cast();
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
#[derive(Debug)]
pub struct SiftPreaggV2CubeGranuleArgs {
    pub cd: *const SiftPreaggCubeDesc,
    pub sketches: *const SiftPreaggSketchSpec,
    pub cols: *const SiftColIn,
    pub ncols: c_int,
    pub nrows: c_int,
    pub dicts: *const *const SiftDictEnc,
    pub selected: *const bool,
    pub plan: *const SiftPreaggPlan,
    pub budget: *mut CPreaggBudget,
    pub cells: *mut SiftPartBuf,
    pub dist: *mut SiftPartBuf,
    pub ncells: *mut u32,
    pub cflags: *mut u8,
}
pub unsafe fn sift_preagg_v2_cube_granule(
    SiftPreaggV2CubeGranuleArgs {
        cd,
        sketches,
        cols,
        ncols,
        nrows,
        dicts,
        selected,
        plan,
        budget,
        cells,
        dist,
        ncells,
        cflags,
    }: SiftPreaggV2CubeGranuleArgs,
) -> bool {
    let (mut probes, mut ok) = (0u64, false);
    unsafe {
        pg_global::result(|| {
            sift_rs_preagg_v2_cube_granule(SiftRsPreaggV2CubeGranuleArgs {
                cd,
                sketches,
                cols,
                ncols,
                nrows,
                dicts,
                selected,
                plan: &*plan,
                budget,
                nan_next: sift_nan_next.as_ptr(),
                cells,
                dist,
                ncells_out: ncells,
                cflags_out: cflags,
                probes_out: &mut probes,
                ok_out: &mut ok,
            })
        });
        #[cfg(feature = "testing")]
        {
            sift_preagg_engine_probes += probes as i64;
        }
    }
    ok
}
unsafe extern "C" fn stream_free_cb(arg: *mut c_void) {
    unsafe {
        let s = &mut *arg.cast::<CPreaggStream>();
        if !s.rs.is_null() {
            sift_rs_preagg_stream_free(s.rs.cast());
            s.rs = ptr::null_mut();
        }
    }
}
pub(crate) unsafe fn sift_preagg_stream_begin(
    plan: &SiftPreaggPlan,
    budget: &mut CPreaggBudget,
    runs: *const CPreaggSectionOpener,
) -> *mut CPreaggStream {
    unsafe {
        let s = host_alloc_bytes(size_of::<CPreaggStream>(), true).cast::<CPreaggStream>();
        let cur_cx = sift_f2c_current_mem_ctx().cast::<u8>();
        (*s).plan = *plan;
        (*s).budget = budget;
        (*s).opener = if (*budget).cap != 0 {
            runs
        } else {
            ptr::null()
        };
        (*s).cx = cur_cx.cast();
        (*s).run_cx =
            sift_mem_allocset_create(cur_cx.cast(), c"sift preagg stream run".as_ptr()).cast();
        (*s).flags = compute_plan_flags(&*plan);
        pg_global::result(|| {
            sift_rs_preagg_stream_new(plan, sift_nan_next.as_ptr(), &raw mut (*s).rs)
        });
        (*s).reset_cb = PgMcxtCallback {
            func: Some(stream_free_cb),
            arg: s.cast(),
            next: ptr::null_mut(),
        };
        register_reset_callback((*s).cx, &raw mut (*s).reset_cb);
        s
    }
}
fn stream_fits(s: &CPreaggStream, bytes: u64) -> bool {
    let nc = s.plan.ncubes.max(0) as u32;
    let all_mask = if nc >= 64 { u64::MAX } else { (1u64 << nc) - 1 };
    let mut elements = false;
    for k in 0..(nc as usize) {
        if (s.plan.cube[k].flags & SIFT_PCUBE_ELEMENTS) != 0 {
            elements = true;
        }
    }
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
    unsafe {
        let sr = &mut *s;
        let b = sift_preagg_v2_begin(&raw const sr.plan, 1, sr.budget);
        let mut ncells = [0u32; SIFT_PREAGG_MAX_CUBES];
        let mut max_groups = 0u64;
        (*b).member_rows = sr.member_rows;
        pg_global::result(|| {
            sift_rs_preagg_stream_emit_run(SiftRsPreaggStreamEmitRunArgs {
                handle: sr.rs.cast(),
                ncubes: sr.plan.ncubes,
                budget: sr.budget,
                cells_bufs: (*b).cells.as_mut_ptr(),
                dist_buf: &raw mut (*b).dist,
                first_ncells_out: ncells.as_mut_ptr(),
                cube_flags_out: (*b).cube_flags.as_mut_ptr(),
                cube_elems_out: sr.cube_elems.as_mut_ptr(),
                reset_after,
            })
        });
        let nc = sr.plan.ncubes.max(0) as usize;
        for k in 0..nc {
            *(*b).first[k].add(1) = ncells[k];
            (*b).cube_elems[k] = sr.cube_elems[k];
            if u64::from(ncells[k]) > max_groups {
                max_groups = u64::from(ncells[k]);
            }
        }
        if !images.is_null() && !sift_preagg_v2_remap_images(&mut *b, 1, images, sr.plan.ncols) {
            return ptr::null_mut();
        }
        let mut bytes = (*b).dist.len;
        for k in 0..nc {
            bytes += build_cube_bytes(&*b, k);
        }
        if !sift_preagg_build_fits(&*b, 1, &raw const (*b).dist, -1, 0, max_groups)
            || !stream_fits(sr, bytes)
        {
            return ptr::null_mut();
        }
        sift_preagg_v2_finish_ng(b, (*b).ng, len)
    }
}
unsafe fn stream_spill_run(s: *mut CPreaggStream) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_PSTREAM_SPILL_RUN);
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
            sr.runs = (sift_spool_budget(((*sr.budget).cap / 2) as usize)).cast();
            MemoryContextSwitchTo(saved);
        }
        sift_spool_write(
            sr.runs.cast(),
            (&raw const hdr).cast(),
            size_of::<StreamRunHdr>(),
        );
        sift_spool_write(sr.runs.cast(), sec.cast(), hdr.len as usize);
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
pub(crate) unsafe fn sift_preagg_stream_add(
    s: *mut CPreaggStream,
    cols: *const SiftColIn,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    bytes: u64,
) -> bool {
    unsafe {
        let sr = &mut *s;
        let (ncols, cap) = (sr.plan.ncols, (*sr.budget).cap);
        let (mut ok, mut row) = (false, 0);
        sift_preagg_budget_add_granule(sr.budget.cast(), bytes, nrows, ncols);
        sr.dicts = dicts;
        pg_global::result(|| {
            sift_rs_preagg_stream_begin_granule(SiftRsPreaggStreamBeginGranuleArgs {
                handle: sr.rs.cast(),
                cols,
                ncols,
                nrows,
                dicts,
                selected,
                member_rows_out: &raw mut sr.member_rows,
                ok_out: &mut ok,
            })
        });
        while ok && row < nrows {
            let mut next_row = nrows;
            let (mut status, mut probes) = (0, 0u64);
            pg_global::result(|| {
                sift_rs_preagg_stream_fold_rows(SiftRsPreaggStreamFoldRowsArgs {
                    handle: sr.rs.cast(),
                    cols,
                    ncols,
                    start_row: row,
                    nrows,
                    dicts,
                    selected,
                    cap,
                    can_spill: !sr.opener.is_null(),
                    rows_out: &raw mut sr.rows,
                    next_row_out: &mut next_row,
                    status_out: &mut status,
                    probes_out: &mut probes,
                })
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
            pg_global::result(|| sift_rs_preagg_stream_end_granule(sr.rs.cast(), &mut ok));
        }
        ok
    }
}
unsafe extern "C" fn stream_read_run(arg: *const c_void, at: c_int) -> CPreaggMergePart {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_PSTREAM_READ_RUN);
    unsafe {
        let s = &*arg.cast::<CPreaggStream>();
        let mut hdr = StreamRunHdr { len: 0, rows: 0 };
        if at == 0 {
            sift_spool_rewind(s.runs.cast());
        }
        sift_spool_read(
            s.runs.cast(),
            (&raw mut hdr).cast(),
            size_of::<StreamRunHdr>(),
        );
        let sec = host_alloc_bytes(hdr.len as usize, false);
        sift_spool_read(s.runs.cast(), sec.cast(), hdr.len as usize);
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
pub(crate) unsafe fn sift_preagg_stream_finish(
    s: *mut CPreaggStream,
    images: *const *const SiftDictEnc,
    len: &mut u64,
) -> *mut c_void {
    unsafe {
        let sr = &mut *s;
        if sr.nruns == 0 {
            return stream_section(s, images, false, len);
        }
        if sr.rows > 0 && !stream_spill_run(s) {
            return ptr::null_mut();
        }
        let dicts = super::super::merge::SiftPreaggMergeDictsC {
            base: sr.dicts,
            derived: ptr::null(),
            ncols: sr.plan.ncols,
            nderived: 0,
        };
        let merged = sift_preagg_merge_inputs(SiftPreaggMergeInputsArgs {
            read: stream_read_run,
            arg: s.cast(),
            n: sr.nruns,
            ng: 1,
            flags: sr.flags,
            granularity: SIFT_PREAGG_PART as i32,
            dicts: &dicts,
            len,
        });
        sift_spool_close(sr.runs.cast());
        merged
    }
}
pub(crate) unsafe fn sift_preagg_stream_cube_elems(s: *const CPreaggStream) -> *const u64 {
    if s.is_null() {
        ptr::null()
    } else {
        unsafe { (*s).cube_elems.as_ptr() }
    }
}
pub(crate) unsafe fn sift_preagg_stream_member_rows(s: *const CPreaggStream) -> u64 {
    if s.is_null() {
        0
    } else {
        unsafe { (*s).member_rows }
    }
}
/* ---- 3. Provisional image dictionary API replacing col/f2/preagg/image.c ---- */
unsafe extern "C" fn images_free_cb(arg: *mut c_void) {
    unsafe {
        let img = &mut *arg.cast::<CPreaggImage>();
        if !img.rs.is_null() {
            sift_rs_preagg_images_free(img.rs.cast());
            img.rs = ptr::null_mut();
        }
    }
}
pub(crate) unsafe fn sift_preagg_images_begin(
    leaves: *const sift_abi::PgBitmapset,
    ncols: c_int,
    dicts: *mut *const SiftDictEnc,
) -> *mut CPreaggImage {
    unsafe {
        let cur_cx = sift_f2c_current_mem_ctx().cast::<u8>();
        let cx =
            sift_mem_allocset_create(cur_cx.cast(), c"sift preagg image dictionaries".as_ptr());
        let images = host_alloc_bytes(size_of::<CPreaggImage>(), true).cast::<CPreaggImage>();
        let ncap = ncols.max(1) as usize;
        let active = host_alloc_bytes(ncap * size_of::<c_int>(), false).cast::<c_int>();
        let mut nactive: c_int = 0;
        let mut bit = -1;
        loop {
            bit = bms_next_member(leaves.cast(), bit);
            if bit < 0 || nactive >= ncols.max(1) {
                break;
            }
            *active.add(nactive as usize) = bit;
            nactive += 1;
        }
        (*images).cx = cx.cast();
        (*images).ncols = ncols;
        (*images).provisional =
            host_alloc_bytes(ncap * size_of::<SiftDictEnc>(), true).cast::<SiftDictEnc>();
        for i in 0..(nactive.max(0) as usize) {
            let c = *active.add(i) as usize;
            *dicts.add(c) = (*images).provisional.add(c);
        }
        pg_global::result(|| {
            sift_rs_preagg_images_new(
                ncols,
                opt_slice(active, nactive.max(0) as usize),
                &raw mut (*images).rs,
            )
        });
        sift_host_free(active);
        (*images).reset_cb = PgMcxtCallback {
            func: Some(images_free_cb),
            arg: images.cast(),
            next: ptr::null_mut(),
        };
        register_reset_callback(cx.cast(), &raw mut (*images).reset_cb);
        images
    }
}
pub(crate) unsafe fn sift_preagg_image_intern(
    images: *mut CPreaggImage,
    leaf: c_int,
    bytes: *const c_char,
    len: u32,
    code_out: &mut u32,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_global::result(|| {
            sift_rs_preagg_image_intern(
                (*images).rs.cast(),
                leaf,
                bytes,
                len,
                code_out,
                &raw mut (*(*images).provisional.add(leaf as usize)).n,
                &mut ok,
            )
        });
    }
    ok
}
pub(crate) unsafe fn sift_preagg_image_add_dict(
    images: *mut CPreaggImage,
    leaf: c_int,
    src: *const SiftDictEnc,
    remap_out: *mut u32,
) -> bool {
    if src.is_null() {
        return true;
    }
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
pub(crate) unsafe fn sift_preagg_image_codes(
    images: *mut CPreaggImage,
    leaf: c_int,
    col: *mut SiftColIn,
    nrows: c_int,
    selected: *const bool,
    strip_header: bool,
    dict: *const SiftDictEnc,
) -> bool {
    unsafe {
        let old = sift_f2c_current_mem_ctx().cast::<u8>();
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
        pg_global::result(|| {
            sift_rs_preagg_image_codes(SiftRsPreaggImageCodesArgs {
                handle: rs.cast(),
                leaf,
                c: &*col,
                nrows,
                selected,
                strip_header,
                dict,
                codes_out: opt_slice_mut(codes, nrows.max(0) as usize),
                prov_out: prov,
                ok_out: &mut ok,
            })
        });
        if !images.is_null() {
            MemoryContextSwitchTo(old.cast());
        }
        if ok {
            (*col).dcode = codes;
        }
        ok
    }
}
pub(crate) unsafe fn sift_preagg_images_finish(
    images: *mut CPreaggImage,
    leaves: *const sift_abi::PgBitmapset,
    dicts: *mut *const SiftDictEnc,
) -> bool {
    unsafe {
        let mut c = -1;
        loop {
            c = bms_next_member(leaves.cast(), c);
            if c < 0 {
                break;
            }
            let prov_n = (*(*images).provisional.add(c as usize)).n;
            if prov_n > 0 {
                sift_stat_add(SIFT_STAT_PREAGG_DICT_SORT_VALUES, i64::from(prov_n));
            }
            let mut ok = false;
            pg_global::result(|| {
                sift_rs_preagg_image_finish_leaf(
                    (*images).rs.cast(),
                    c,
                    dicts.add(c as usize),
                    &mut ok,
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
pub(crate) unsafe fn sift_preagg_remap_prior_image_key(
    arg: *mut c_void,
    leaf: c_int,
    key: *mut i64,
) -> bool {
    unsafe {
        let ctx = &*arg.cast::<CPreaggPriorImageRemap>();
        if leaf < 0 || leaf >= ctx.ncols || !bms_is_member(leaf, ctx.local.cast()) {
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
