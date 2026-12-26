//! Live C-ABI cutover replacing `src/col/granule/part/write_stream.c`.

pub(crate) mod finish;
pub(crate) use self::finish::{add_nonnull_sec, part_rows_writer_finish_impl};
pub use self::finish::{
    sift_r3_part_rows_writer_append, sift_r3_part_rows_writer_finish, sift_r3_part_rows_writer_open,
};

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{CColIn, CGranuleDesc, CPartBuf, CPartDesc};
use crate::f2d_storage_ffi::granule_abi::{CGranuleIn, CStringInfoData};
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_switch;
use crate::r3_f2_gp_ffi::granule_part_ffi::write::{
    granule_summarize_impl, part_add_tstride_section_impl, part_encode_schema_impl,
    rows_granule_len_impl, sift_granule_xid_bounds, sift_part_add_section,
    sift_part_compressible_bytes,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::*;
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_alloc;
use crate::r3_f2_gp_ffi::{err_from_buf, invalid_err, scope_alloc, scope_free, status_from_eb};

/// Private writer state allocated in `w.cx` (matches `struct SiftPartRowsWriter`).
#[repr(C)]
#[derive(Debug)]
pub struct CPartRowsWriter {
    pub rel: *mut c_void,
    pub part_id: u32,
    pub part_gen: u64,
    pub level: u16,
    pub tier: c_int,
    pub cx: *mut c_void,
    pub granule_cx: *mut c_void,
    pub inited: bool,
    pub nc: c_int,
    pub nrows: c_int,
    pub ng: c_int,
    pub gcap: c_int,

    pub col_tmpl: *mut CColIn,
    pub sort_cols: [u16; SIFT_KEY_ORDER_MAX],
    pub sort_flags: [u8; SIFT_KEY_ORDER_MAX],
    pub nsort: c_int,
    pub time_cols: [c_int; SIFT_MANIFEST_TIME_COLS],
    pub time_col: c_int,
    pub part_flags: u32,
    pub bulk_tail: bool,
    pub compress_alg: u8,
    pub admission: CPartAdmission,
    pub has_admission: bool,
    pub range_types: *const u32,

    pub gdata: CPartBuf,
    pub granule: CPartBuf,
    pub range_zones: CPartBuf,
    pub tstride: CPartBuf,
    pub excs: CPartBuf,
    pub vers: CPartBuf,

    pub dir_buf: CPartBuf,
    pub tix_buf: CPartBuf,
    pub tid_end_buf: CPartBuf,
    pub tstride_off_buf: CPartBuf,
    pub zones_rm_buf: CPartBuf,
    pub gstart_buf: CPartBuf,

    pub dir: *mut CGranuleDesc,
    pub tix: *mut CTidIndexEntry,
    pub tid_end: *mut u32,
    pub tstride_off: *mut u32,
    pub zones_rm: *mut CZone,

    pub kmin: [u8; SIFT_BOUND_BYTES],
    pub kmax: [u8; SIFT_BOUND_BYTES],
    pub sum: CGranuleSummaryState,
    pub marks: *mut c_void,
    pub daymask: *mut c_void,

    pub single_rows: *const c_void,
    pub single_memory: *mut *mut c_void,
    pub gstart: *mut c_int,
    pub dicts: *mut *mut c_void,
    pub promos: *mut CColPromo,
    pub npromo: c_int,
    pub codecs: *mut CPartCodecs,
    pub dictsec: CPartBuf,
    pub pa: *mut c_void,
    pub dl: *mut c_void,
}

#[inline]
fn inline_sec_bytes(secs: &[CSecInput], nsec: usize) -> u64 {
    let mut b = 0u64;
    for s in &secs[..nsec] {
        if s.tag != SEC_GRANULES && s.tag != SEC_DICTS {
            b += s.len;
        }
    }
    b
}

fn source_granules_match(rows: *const c_void, start: *const c_int, ng: c_int) -> bool {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_gpw_phase_visit(1) };
    if !rows_source_order(rows) {
        return false;
    }
    let mut g: c_int = 0;
    let nsrc = rows_nsource_gens(rows) as usize;
    let srcs = rows_sources(rows);
    for i in 0..nsrc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { &*srcs.add(i) };
        for j in 0..s.count as usize {
            if g >= ng
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                || (unsafe { *start.add(g as usize + 1) - *start.add(g as usize) })
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    != unsafe { *s.rows.add(j) as c_int }
            {
                return false;
            }
            g += 1;
        }
    }
    g == ng
}

fn stream_grow(w: &mut CPartRowsWriter, need: c_int) -> Result<(), SiftError> {
    if need <= w.gcap {
        return Ok(());
    }
    let mut ncap = if w.gcap == 0 { 16 } else { w.gcap };
    while ncap < need {
        ncap *= 2;
    }
    let mut eb = SiftErrBuf::zeroed();
    let reserve = |buf: &mut CPartBuf, bytes: u64, eb: &mut SiftErrBuf| -> Result<(), SiftError> {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_gpw_buf_reserve_try(buf, bytes, eb) };
        if rc != SiftStatus::Ok {
            Err(err_from_buf(rc, eb))
        } else {
            Ok(())
        }
    };
    reserve(
        &mut w.dir_buf,
        (ncap as u64) * core::mem::size_of::<CGranuleDesc>() as u64,
        &mut eb,
    )?;
    reserve(
        &mut w.tix_buf,
        (ncap as u64) * core::mem::size_of::<CTidIndexEntry>() as u64,
        &mut eb,
    )?;
    reserve(&mut w.tid_end_buf, (ncap as u64) * 4, &mut eb)?;
    reserve(&mut w.tstride_off_buf, (ncap as u64 + 1) * 4, &mut eb)?;
    if w.nc > 0 {
        reserve(
            &mut w.zones_rm_buf,
            (ncap as u64) * (w.nc as u64) * core::mem::size_of::<CZone>() as u64,
            &mut eb,
        )?;
    }
    w.dir = w.dir_buf.data.cast();
    w.tix = w.tix_buf.data.cast();
    w.tid_end = w.tid_end_buf.data.cast();
    w.tstride_off = w.tstride_off_buf.data.cast();
    w.zones_rm = w.zones_rm_buf.data.cast();
    let add = (ncap - w.gcap) as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::write_bytes(w.tix.add(w.gcap as usize), 0, add);
        if w.nc > 0 {
            ptr::write_bytes(
                w.zones_rm.add((w.gcap as usize) * (w.nc as usize)),
                0,
                add * (w.nc as usize),
            );
        }
    }
    w.gcap = ncap;
    Ok(())
}

fn stream_init(w: &mut CPartRowsWriter, rows: *const c_void) -> Result<(), SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old = unsafe { sift_r3_mcxt_switch(w.cx) };
    let res = (|| -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        w.nc = rows_ncols(rows);
        w.col_tmpl = scope_alloc(
            (w.nc.max(1) as usize) * core::mem::size_of::<CColIn>(),
            true,
        )?
        .cast();
        let cols = rows_cols(rows);
        for c in 0..w.nc as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                let s = &*cols.add(c);
                let d = &mut *w.col_tmpl.add(c);
                d.kind = s.kind;
                d.hint = s.hint;
                col_set_key_leaf(d, col_key_leaf(s));
                d.scale = s.scale;
                d.group1 = s.group1;
                d.astext = s.astext;
            }
        }
        w.nsort = rows_nsort(rows);
        let sc = rows_sort_cols(rows);
        let sf = rows_sort_flags(rows);
        for i in 0..w.nsort as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            w.sort_cols[i] = unsafe { *sc.add(i) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            w.sort_flags[i] = unsafe { *sf.add(i) };
        }
        w.time_cols = rows_time_cols(rows);
        w.time_col = rows_time_col(rows);
        w.part_flags = rows_part_flags(rows);
        w.bulk_tail = rows_bulk_tail(rows);
        w.compress_alg = rows_compress_alg(rows) as u8;
        let adm = rows_admission(rows);
        if !adm.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            w.admission = unsafe { *adm };
            w.has_admission = true;
        }
        let rc =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_gpw_range_zone_types_try(w.rel, rows, &mut w.range_types, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        w.kmin = [0xFF; SIFT_BOUND_BYTES];
        w.kmax = [0; SIFT_BOUND_BYTES];
        w.sum = CGranuleSummaryState {
            pmin: 0,
            pmax: 0,
            unfrozen: false,
            _pad0: [0; 7],
            range_zones: &raw mut w.range_zones,
            tstride: &raw mut w.tstride,
            excs: &raw mut w.excs,
            vers: &raw mut w.vers,
            col_stats: ptr::null_mut(),
            mstats: ptr::null_mut(),
            agg_totals: ptr::null_mut(),
            comp_bytes: 0,
        };
        let rc =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_gpw_col_stats_begin_try(w.nc as u16, &mut w.sum.col_stats, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_gpw_key_marks_begin_try(
                cols,
                w.sort_cols.as_ptr(),
                w.sort_flags.as_ptr(),
                w.nsort,
                w.rel,
                !w.single_memory.is_null(),
                w.time_cols[0],
                &mut w.marks,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        let mut minor = 0u16;
        if !w.rel.is_null() && w.single_memory.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_gpw_meta_minor_try(w.rel, &mut minor, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        if !w.single_rows.is_null()
            && !w.rel.is_null()
            && w.single_memory.is_null()
            && minor >= SIFT_F2_FMT_2_4
            && rows_nrows(rows) >= 64
        {
            let rc =
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_gpw_mstats_begin_try(w.nc as u16, &mut w.sum.mstats, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        if !w.rel.is_null()
            && w.single_memory.is_null()
            && minor >= SIFT_F2_FMT_2_4
            && w.time_cols[0] > 0
        {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_gpw_daymask_begin_try(w.rel, w.time_cols[0], &mut w.daymask, &mut eb)
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        let mut wver = SIFT_PARTHDR_VERSION_2_3;
        if !w.rel.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_gpw_write_version_try(w.rel, &mut wver, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        if w.rel.is_null() || wver >= SIFT_PARTHDR_VERSION_2_3 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_gpw_agg_totals_begin_try(w.nc, cols, &mut w.sum.agg_totals, &mut eb)
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        w.inited = true;
        Ok(())
    })();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_mcxt_switch(old) };
    res
}

pub(crate) fn part_rows_writer_open_impl(
    rel: *mut c_void,
    part_id: u32,
    part_gen: u64,
    level: u16,
    tier: c_int,
) -> Result<*mut CPartRowsWriter, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let create_ctx =
        |parent: *mut c_void, name: &core::ffi::CStr| -> Result<*mut c_void, SiftError> {
            let mut out = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: creates allocset context under `parent`.
                unsafe {
                    crate::r3_f2_gp_ffi::build_ffi::sift_r3_bs_allocset_create_try(
                        parent,
                        name.as_ptr(),
                        &mut out,
                        eb,
                    )
                }
            })?;
            Ok(out)
        };
    // SAFETY: reads `CurrentMemoryContext`.
    let cx = create_ctx(
        unsafe { crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current() },
        c"sift part stream write",
    )?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let w_raw = unsafe {
        sift_r3_rb_alloc(
            cx,
            core::mem::size_of::<CPartRowsWriter>(),
            true,
            false,
            &mut eb,
        )
    };
    if w_raw.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_ctx_delete(cx) };
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    let w = w_raw.cast::<CPartRowsWriter>();
    let granule_cx = match create_ctx(cx, c"sift part stream granule encode") {
        Ok(g) => g,
        Err(e) => {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_ctx_delete(cx) };
            return Err(e);
        }
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        (*w).rel = rel;
        (*w).part_id = part_id;
        (*w).part_gen = part_gen;
        (*w).level = level;
        (*w).tier = tier;
        (*w).cx = cx;
        (*w).granule_cx = granule_cx;
    }
    Ok(w)
}

pub(crate) fn part_rows_writer_append_impl(
    w_ptr: *mut CPartRowsWriter,
    rows: *const c_void,
) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let w = unsafe { &mut *w_ptr };
    let n = rows_nrows(rows);
    if n < 1 {
        return Ok(());
    }
    if !w.inited {
        stream_init(w, rows)?;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old = unsafe { sift_r3_mcxt_switch(w.cx) };
    let res = (|| -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        let gcols = scope_alloc(
            (w.nc.max(1) as usize) * core::mem::size_of::<CColIn>(),
            false,
        )?
        .cast::<CColIn>();
        let rcols = rows_cols(rows);
        let ncol_ids = rows_ncol_ids(rows);
        let cold = w.tier >= SIFT_TIER_WARM_L1;
        let mut minor = 0u16;
        if ncol_ids == 0 && cold && !w.rel.is_null() && w.single_memory.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_gpw_meta_minor_try(w.rel, &mut minor, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        let mut from = 0;
        while from < n {
            let cnt = rows_granule_len_impl(rows, from)?;
            let g = w.ng;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { crate::c_host::sift_host_check_interrupts(&mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            stream_grow(w, g + 1)?;
            for c in 0..w.nc as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let mut col = unsafe { *rcols.add(c) };
                if col.dcode.is_null() && col.pdict.is_null() && !w.dicts.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let dc = unsafe { *w.dicts.add(c) };
                    if !dc.is_null() {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let rc_ptr = unsafe { *dict_enc_row_codes_slot(dc) };
                        if !rc_ptr.is_null() {
                            col.dcode = rc_ptr;
                        }
                    }
                }
                let slice_from = if col.group1 > 0 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        *(*rcols.add(col.group1 as usize - 1))
                            .eoff
                            .add(from as usize) as c_int
                    }
                } else {
                    from
                };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    let mut gc = sift_colin_slice(&col, slice_from);
                    col_set_promo(
                        &mut gc,
                        if !w.promos.is_null() && (*w.promos.add(c)).kind != SIFT_PROMO_NONE {
                            w.promos.add(c)
                        } else {
                            ptr::null()
                        },
                    );
                    *gcols.add(c) = gc;
                }
            }
            let mut gi = CGranuleIn {
                nrows: cnt,
                ncols: w.nc,
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                tid: unsafe { rows_tid(rows).add(from as usize) },
                cols: gcols,
                min_xid: 0,
                max_xid: 0,
                row_base: w.nrows as u64,
                all_frozen: false,
                _pad0: [0; 3],
                compress_alg: w.compress_alg as c_int,
                tier: w.tier,
                _pad1: 0,
                dicts: w.dicts.cast(),
                part_fsst: if !w.codecs.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { (*w.codecs).fsst.cast() }
                } else {
                    ptr::null()
                },
                part_cdict: if !w.codecs.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { (*w.codecs).cdict.cast() }
                } else {
                    ptr::null()
                },
                framed: ncol_ids > 0 && cold,
                framed_large: ncol_ids == 0
                    && cold
                    && !w.rel.is_null()
                    && w.single_memory.is_null()
                    && minor >= SIFT_F2_FMT_2_4
                    && cnt >= SIFT_FRAME_ROWS * 2,
                _pad2: [0; 6],
            };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_granule_xid_bounds(rows_xmin(rows).add(from as usize), cnt, &mut gi) };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let gold = unsafe { sift_r3_mcxt_switch(w.granule_cx) };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_gpw_buf_reset(&mut w.granule) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_gpw_granule_encode_buf_try(
                    &mut w.granule,
                    &gi,
                    w.dir.add(g as usize),
                    &mut eb,
                )
            };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_mcxt_switch(gold) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            let gran_len = w.granule.len;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *gd_data_off_mut(w.dir.add(g as usize)) = w.gdata.len };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_gpw_buf_append_try(&mut w.gdata, w.granule.data.cast(), gran_len, &mut eb)
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            if !w.pa.is_null() {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_maint_stage(SIFT_PHASE_PREAGG as u32, g as u64, w.ng as u64) };
                let mut ok = false;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_gpw_preagg_add_try(
                        w.pa,
                        g,
                        gcols,
                        cnt,
                        w.dicts.cast(),
                        gran_len,
                        &mut ok,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *gd_flags_mut(w.dir.add(g as usize)) |=
                        SIFT_GDESC_HAS_PREAGG | if ok { 0 } else { SIFT_GDESC_PREAGG_SKIP };
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_ctx_reset(w.granule_cx);
                w.granule = CPartBuf {
                    data: ptr::null_mut(),
                    len: 0,
                    cap: 0,
                };
            }
            if !w.dl.is_null() {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_maint_stage(SIFT_PHASE_LOOKUP as u32, g as u64, w.ng as u64) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_gpw_derived_add_try(
                        w.dl,
                        g,
                        gcols,
                        cnt,
                        w.dicts.cast(),
                        gran_len,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_gpw_key_marks_add_try(w.marks, gcols, cnt, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            if !w.daymask.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_gpw_daymask_add_try(
                        w.daymask,
                        gcols.add(w.time_cols[0] as usize - 1),
                        cnt,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rec = unsafe {
                w.gdata
                    .data
                    .add(*gd_data_off_mut(w.dir.add(g as usize)) as usize)
            };
            granule_summarize_impl(
                g as u32,
                cnt,
                w.nc,
                &gi,
                gcols,
                rec.cast(),
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { w.dir.add(g as usize) },
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { w.tix.add(g as usize) },
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { w.tid_end.add(g as usize) },
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { w.zones_rm.add((g as usize) * (w.nc as usize)) },
                1,
                w.range_types,
                w.time_col,
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { w.tstride_off.add(g as usize) },
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { rows_xmin(rows).add(from as usize) },
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { rows_cmin(rows).add(from as usize) },
                w.dicts.cast(),
                &mut w.sum,
            )?;
            w.ng += 1;
            w.nrows += cnt;
            from += cnt;
        }
        let keys = rows_keys(rows);
        if keys.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(rows_key_lo(rows), w.kmin.as_mut_ptr(), SIFT_BOUND_BYTES);
                ptr::copy_nonoverlapping(rows_key_hi(rows), w.kmax.as_mut_ptr(), SIFT_BOUND_BYTES);
            }
        } else {
            for r in 0..n as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let kr: &[u8] = unsafe { &*keys.add(r) };
                if kr < &w.kmin {
                    w.kmin.copy_from_slice(kr);
                }
                if kr > &w.kmax {
                    w.kmax.copy_from_slice(kr);
                }
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(gcols.cast()) };
        Ok(())
    })();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_mcxt_switch(old) };
    res
}
