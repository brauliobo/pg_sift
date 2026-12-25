//! Live Rust replacement for `src/col/f2/cube/emit.c`.
//!
//! Scope summary object writer: L0 slices, L1 nodes, TopK rings, MonthMap,
//! L2 roots, year/dayblock/excl sections, dictionary, tail sections, and
//! section directory + trailer.

use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_check_interrupts, sift_host_hash_bytes_ext};
use crate::f2a_cube_ffi::abi::{
    SEC_SCOPE_ABSORBED, SEC_SCOPE_BASE_BINS, SEC_SCOPE_DAYBLOCKS, SEC_SCOPE_DICT,
    SEC_SCOPE_DIMS_META, SEC_SCOPE_DSET_STREAMS, SEC_SCOPE_ENT_ROUTE, SEC_SCOPE_ENTITY_MONTH,
    SEC_SCOPE_EXCL, SEC_SCOPE_HDR, SEC_SCOPE_KEYDIR, SEC_SCOPE_L0_SLICE, SEC_SCOPE_L1,
    SEC_SCOPE_L2, SEC_SCOPE_L2_YEAR, SEC_SCOPE_LAZY_GROUPS, SEC_SCOPE_LIST_CUBE,
    SEC_SCOPE_LIST_MEAS, SEC_SCOPE_MAP_MEAS, SEC_SCOPE_MEMBER_POSTINGS, SEC_SCOPE_MONTHMAP,
    SEC_SCOPE_PAIR_CKPT_V2, SEC_SCOPE_PART_CONTRIB, SEC_SCOPE_TOPK, SIFT_L1_CELL_REL,
    SIFT_L1_REL_OFF, SIFT_L2_CELL_REL, SIFT_L2_HAS_MONTHMAP, SIFT_L2_REL_OFF, SIFT_SCOPE_KEY_BLOCK,
    SIFT_SCOPE_META_VER, SIFT_SCOPE_META_VER_V3, SIFT_SCOPE_SECTIONS_CAP, SIFT_SEC_FOOTER_OFF64,
    SIFT_SMETA_DICT64, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_ENTITY_MONTH, SIFT_SMETA_L0_OFF64,
    SIFT_SMETA_L1_OFF64, SIFT_SMETA_LIST_MEAS, SIFT_SMETA_MAP_MEAS, SIFT_SMETA_META_MAGIC,
    SIFT_SMETA_NATIVE_V3, SIFT_SMETA_OFF64, SIFT_SMETA_PART_ALIGNED, SIFT_SMETA_TOPK_DELTA,
    SIFT_SMETA_TOPK_WIDE, SIFT_SMETA_VAR_TOPK, SIFT_TOPK_COMPACT_GRANS, SiftEmitC, SiftKeyNodeRecC,
    SiftKeyRecC, SiftOptWritersC, SiftScopeCubeAccC, SiftScopeDictC, SiftScopeDimDescC,
    SiftScopeDimsMetaHdrC, SiftScopeGranRefC, SiftScopeL0SliceEntryC, SiftScopeL1NodeC,
    SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMetaHeaderC, SiftScopeMonthCellC,
    SiftScopeMonthTableC, SiftScopePartMapEntryC, SiftScopeRollupDefC, SiftScopeSecEntryC,
    SiftScopeSectionC, SiftScopeTrailerC, SiftScopeWriteC, StringInfoDataC,
    sift_f2a_base_bins_write, sift_f2a_bytes_read, sift_f2a_bytes_view, sift_f2a_l0_dir_debug_log,
    sift_f2a_list_meas_write, sift_f2a_map_meas_write, sift_f2a_opt_writers_emit_v2,
    sift_f2a_part_source_info, sift_f2a_part_source_write, sift_f2a_phase_visit_emit,
    sift_f2a_scope_write, sift_f2a_scope_write_borrow, sift_f2a_scope_write_flat_fn,
    sift_f2a_scope_write_pad,
};
use crate::f2a_cube_ffi::absorbed::sift_rs_f2a_scope_absorbed_write;
use crate::f2a_cube_ffi::cube::sift_smonth_sort;
use crate::f2a_cube_ffi::cubewire::{sift_rs_f2a_scube_write, sift_rs_f2a_scube_write_ex};
use crate::f2a_cube_ffi::dayblock_emit::{
    sift_rs_f2a_emit_dayblocks, sift_rs_f2a_emit_excl, sift_rs_f2a_emit_years,
};
use crate::f2a_cube_ffi::native_v3::{
    sift_rs_f2a_v3_emit_part_cubes, sift_rs_f2a_v3_emit_part_dir,
};
use crate::f2a_cube_ffi::opt_stream::{sift_rs_f2a_opt_rebind_cube, sift_rs_f2a_opt_stream_emit};
use crate::f2a_cube_ffi::pair_ckpt::sift_rs_f2a_pck2_write_pairs;
use crate::f2a_cube_ffi::ring_io::sift_rs_f2a_scope_topk_write;
use crate::f2a_cube_ffi::route_parts::{
    sift_rs_f2a_ent_route_delta_merge, sift_rs_f2a_ent_route_union,
    sift_rs_f2a_ent_route_write_parts,
};
use crate::f2a_cube_ffi::topk::sift_hdr_rings;
use crate::f2a_cube_ffi::wire::{SIFT_EXT_TOP2_MIN_ROWS, put_var, si_append, wire_zig};
use crate::f2a_cube_ffi::{align8_u64, palloc, pfree, set_err, set_err_hint};

pub(crate) mod object_out;
pub(crate) mod sections;
pub(crate) mod tail;

pub use object_out::{sift_rs_f2a_emit_l2_root, sift_rs_f2a_emit_object};
pub use sections::{
    sift_emit_end_section, sift_emit_parts, sift_emit_relocate_l1_node,
    sift_rs_f2a_emit_begin_section, sift_rs_f2a_emit_block, sift_rs_f2a_emit_l0_section,
    sift_rs_f2a_emit_l1_node, sift_rs_f2a_scope_stream_range,
};
pub use tail::sift_rs_f2a_emit_tail_sections;

const L0_EMIT_BATCH: usize = 64;
const L0_UNTIMED_BYTES: usize = 16;

#[inline]
pub(crate) const fn scope_l0_entry_bytes(untimed: bool) -> usize {
    if untimed {
        L0_UNTIMED_BYTES
    } else {
        size_of::<SiftScopeL0SliceEntryC>()
    }
}

#[inline]
pub(crate) const fn scope_l2_base(r: &SiftScopeL2RootC) -> u64 {
    if (r.flags & SIFT_L2_REL_OFF) != 0 {
        ((r.reserved1[1] >> 32) << 32) | (r.all_cube_off as u64)
    } else {
        r.all_cube_off as u64
    }
}

#[inline]
pub(crate) const fn scope_monthmap_offset(m: &SiftScopeMetaC, r: &SiftScopeL2RootC) -> u64 {
    if (m.hdr.flags & SIFT_SMETA_OFF64) != 0 {
        (((r.reserved1[1] as u32) as u64) << 32) | (r.monthmap_off as u64)
    } else {
        r.monthmap_off as u64
    }
}

#[inline]
const fn bytes_fit(s: &SiftScopeSectionC, off: u64, len: u64) -> bool {
    off <= s.len && len <= s.len - off
}

/// C-ABI export for `sift_block_end`.
///
/// # Safety
/// `n` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_block_end(n: *const SiftScopeL1NodeC) -> u64 {
    // SAFETY: `n` is valid.
    let nr = unsafe { &*n };
    if nr.excl_len > 0 {
        return u64::from(nr.excl_off) + u64::from(nr.excl_len);
    }
    if nr.day_len > 0 {
        return u64::from(nr.day_off) + u64::from(nr.day_len);
    }
    if nr.nmonths > 0 {
        u64::from(nr.month_dir_off)
            + u64::from(nr.nmonths) * (size_of::<SiftScopeMonthCellC>() as u64)
    } else {
        u64::from(nr.all_cube_off) + u64::from(nr.all_cube_len)
    }
}

pub(crate) fn shift_u32_checked(
    off: u32,
    delta: i64,
    what: &str,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let v = i64::from(off) + delta;
    if v < 0 || v > i64::from(u32::MAX) {
        let msg = format!("{what} offset exceeds 4 GiB limit");
        return Err(set_err_hint(
            err,
            SiftStatus::ErrLimit,
            &msg,
            "Use fewer scope keys or granules per summary.",
        ));
    }
    Ok(v as u32)
}

/// FFI entrypoint for `sift_scope_shift_u32`.
///
/// # Safety
/// `what` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_shift_u32(
    off: u32,
    delta: i64,
    what: *const c_char,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let w = if what.is_null() {
        "scope"
    } else {
        // SAFETY: `what` is a NUL-terminated C string.
        unsafe { CStr::from_ptr(what) }.to_str().unwrap_or("scope")
    };
    match shift_u32_checked(off, delta, w, err) {
        Ok(v) => {
            // SAFETY: `out` is valid.
            unsafe { *out = v };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// FFI entrypoint for `sift_sdict_write`.
///
/// # Safety
/// `d` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sdict_write(
    d: *const SiftScopeDictC,
    out: *mut StringInfoDataC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `d` is valid.
    let dr = unsafe { &*d };
    let mut off = 0u64;
    for i in 0..dr.n {
        // SAFETY: `i < dr.n`.
        let l = u64::from(unsafe { *dr.len.add(i as usize) });
        if l > u64::from(u32::MAX) - off {
            return set_err_hint(
                err,
                SiftStatus::ErrLimit,
                "scope summary dictionary exceeds 4 GiB offset limit",
                "Reduce distinct dictionary strings in scope dimensions.",
            );
        }
        off += l;
    }
    let mut hdr = Vec::with_capacity(((dr.n as usize) + 2) * 4);
    hdr.extend_from_slice(&dr.n.to_ne_bytes());
    off = 0;
    for i in 0..dr.n {
        hdr.extend_from_slice(&(off as u32).to_ne_bytes());
        // SAFETY: `i < dr.n`.
        off += u64::from(unsafe { *dr.len.add(i as usize) });
    }
    hdr.extend_from_slice(&(off as u32).to_ne_bytes());
    // SAFETY: appends header and offset table to `out`.
    crate::try_status!(unsafe { si_append(out.cast::<c_void>(), &hdr, err) });
    for i in 0..dr.n {
        // SAFETY: `i < dr.n`.
        let (sp, sl) = unsafe {
            (
                *dr.str_arr.add(i as usize),
                *dr.len.add(i as usize) as usize,
            )
        };
        if sl > 0 {
            // SAFETY: `sp` spans `sl` bytes.
            let slice = unsafe { core::slice::from_raw_parts(sp.cast::<u8>(), sl) };
            // SAFETY: appends string bytes.
            crate::try_status!(unsafe { si_append(out.cast::<c_void>(), slice, err) });
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sdict_write_stream`.
///
/// # Safety
/// `out`, `d`, and `wide` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sdict_write_stream(
    out: *mut SiftScopeWriteC,
    d: *const SiftScopeDictC,
    wide: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `d` is valid.
    let dr = unsafe { &*d };
    let mut total = 0u64;
    for i in 0..dr.n {
        // SAFETY: `i < dr.n`.
        total += u64::from(unsafe { *dr.len.add(i as usize) });
    }
    let is_wide = total > u64::from(u32::MAX);
    // SAFETY: `wide` is valid.
    unsafe { *wide = is_wide };
    // SAFETY: writes dictionary count.
    crate::try_status!(unsafe {
        sift_f2a_scope_write(
            out.cast::<c_void>(),
            ptr::from_ref(&dr.n).cast::<c_void>(),
            4,
            err,
        )
    });
    let mut off = 0u64;
    for i in 0..=dr.n {
        let st = if is_wide {
            // SAFETY: writes 64-bit offset.
            unsafe {
                sift_f2a_scope_write(
                    out.cast::<c_void>(),
                    ptr::from_ref(&off).cast::<c_void>(),
                    8,
                    err,
                )
            }
        } else {
            let o32 = off as u32;
            // SAFETY: writes 32-bit offset.
            unsafe {
                sift_f2a_scope_write(
                    out.cast::<c_void>(),
                    ptr::from_ref(&o32).cast::<c_void>(),
                    4,
                    err,
                )
            }
        };
        crate::try_status!(st);
        if i < dr.n {
            // SAFETY: `i < dr.n`.
            off += u64::from(unsafe { *dr.len.add(i as usize) });
        }
    }
    for i in 0..dr.n {
        // SAFETY: `i < dr.n`.
        let (sp, sl) = unsafe {
            (
                *dr.str_arr.add(i as usize),
                u64::from(*dr.len.add(i as usize)),
            )
        };
        if sl > 0 {
            // SAFETY: writes string payload.
            crate::try_status!(unsafe {
                sift_f2a_scope_write(out.cast::<c_void>(), sp.cast::<c_void>(), sl, err)
            });
        }
    }
    SiftStatus::Ok
}

fn rebase_cells(cells: &mut [u8], nmonths: u32, delta: i64, err: *mut SiftErrBuf) -> SiftStatus {
    let csz = size_of::<SiftScopeMonthCellC>();
    for i in 0..(nmonths as usize) {
        let mut c = SiftScopeMonthCellC::default();
        // SAFETY: `cells` has `nmonths * csz` bytes.
        unsafe {
            ptr::copy_nonoverlapping(
                cells.as_ptr().add(i * csz),
                ptr::from_mut(&mut c).cast::<u8>(),
                csz,
            );
        }
        c.cube_off = match shift_u32_checked(c.cube_off, delta, "scope month cell", err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        // SAFETY: writes rebased cell back.
        unsafe {
            ptr::copy_nonoverlapping(
                ptr::from_ref(&c).cast::<u8>(),
                cells.as_mut_ptr().add(i * csz),
                csz,
            );
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_put_refs`.
///
/// # Safety
/// `out` and `refs` (for `n` entries) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_put_refs(
    out: *mut StringInfoDataC,
    refs: *const SiftScopeGranRefC,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = Vec::with_capacity((n as usize) * 8);
    let mut prev = 0i64;
    for i in 0..n {
        // SAFETY: `i < n`.
        let rf = unsafe { *refs.add(i as usize) };
        let g = i64::from(rf.global_granule_idx);
        let d = if i == 0 { g } else { g - prev };
        put_var(&mut buf, wire_zig(d));
        put_var(&mut buf, u64::from(rf.slice_id.wrapping_add(1)));
        prev = g;
    }
    // SAFETY: appends encoded refs to `out`.
    unsafe { si_append(out.cast::<c_void>(), &buf, err) }
}

/// C-ABI export for `sift_scope_months_cover`.
///
/// # Safety
/// `months` must be valid.
pub unsafe extern "C" fn sift_scope_months_cover(
    months: *const SiftScopeMonthTableC,
    rows: u64,
) -> bool {
    // SAFETY: `months` is valid.
    let mt = unsafe { &*months };
    let mut in_months = 0u64;
    for i in 0..mt.n {
        // SAFETY: `i < mt.n`.
        in_months += unsafe { (*mt.e.add(i as usize)).cube.row_count };
    }
    in_months == rows
}

/// FFI entrypoint for `sift_scope_write_months_ex`.
///
/// # Safety
/// `blk`, `months`, and `dir_out` must be valid; `opt` may be null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_write_months_ex(
    blk: *mut StringInfoDataC,
    months: *const SiftScopeMonthTableC,
    all_off: u32,
    all_len: u32,
    opt: *mut SiftOptWritersC,
    top2_min_rows: u32,
    dir_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows `blk`, `months`.
    let (br, mt) = unsafe {
        sift_f2a_phase_visit_emit(0);
        (&mut *blk, &*months)
    };
    let mut cells = Vec::with_capacity(mt.n as usize);
    for i in 0..mt.n {
        let mut at = br.len as u32;
        // SAFETY: `i < mt.n`.
        let me = unsafe { &*mt.e.add(i as usize) };
        // SAFETY: encodes month cube into `blk`.
        crate::try_status!(unsafe {
            sift_rs_f2a_scube_write_ex(blk.cast::<c_void>(), &me.cube, opt, top2_min_rows, err)
        });
        let len = (br.len as u32) - at;
        if opt.is_null() && mt.n == 1 && len == all_len {
            // SAFETY: compares bytes of `all` and single month cube.
            let same = unsafe {
                core::slice::from_raw_parts(
                    br.data.add(all_off as usize).cast::<u8>(),
                    len as usize,
                ) == core::slice::from_raw_parts(
                    br.data.add(at as usize).cast::<u8>(),
                    len as usize,
                )
            };
            if same {
                br.len = at as i32;
                at = all_off;
            }
        }
        cells.push(SiftScopeMonthCellC {
            month_id: me.month_id,
            cube_off: at,
            cube_len: len,
        });
    }
    let dir = br.len as u32;
    if !cells.is_empty() {
        // SAFETY: `cells` is contiguous POD.
        let bytes = unsafe {
            core::slice::from_raw_parts(
                cells.as_ptr().cast::<u8>(),
                cells.len() * size_of::<SiftScopeMonthCellC>(),
            )
        };
        // SAFETY: appends month directory cells.
        crate::try_status!(unsafe { si_append(blk.cast::<c_void>(), bytes, err) });
    }
    // SAFETY: `dir_out` is valid.
    unsafe { *dir_out = dir };
    SiftStatus::Ok
}

unsafe fn same_cube_inline(
    a: *const SiftScopeCubeAccC,
    b: *const SiftScopeCubeAccC,
    eq_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *eq_out = false;
    // SAFETY: `a` and `b` are valid.
    let (ar, br) = unsafe { (&*a, &*b) };
    if ar.row_count != br.row_count || ar.has_time != br.has_time {
        return SiftStatus::Ok;
    }
    // SAFETY: allocates temporary StringInfo buffers.
    let sa_d = unsafe { palloc(1024, false) }.cast::<c_char>();
    // SAFETY: allocates second temporary StringInfo buffer.
    let sb_d = unsafe { palloc(1024, false) }.cast::<c_char>();
    let mut sa = StringInfoDataC {
        data: sa_d,
        len: 0,
        maxlen: 1024,
        cursor: 0,
    };
    let mut sb = StringInfoDataC {
        data: sb_d,
        len: 0,
        maxlen: 1024,
        cursor: 0,
    };
    // SAFETY: encodes `a` and `b`.
    let mut st =
        unsafe { sift_rs_f2a_scube_write(ptr::from_mut(&mut sa).cast::<c_void>(), a, err) };
    if st.is_ok() {
        // SAFETY: encodes `b`.
        st = unsafe { sift_rs_f2a_scube_write(ptr::from_mut(&mut sb).cast::<c_void>(), b, err) };
    }
    if st.is_ok() && sa.len == sb.len {
        // SAFETY: compares encoded bytes.
        *eq_out = unsafe {
            core::slice::from_raw_parts(sa.data.cast::<u8>(), sa.len as usize)
                == core::slice::from_raw_parts(sb.data.cast::<u8>(), sb.len as usize)
        };
    }
    // SAFETY: frees temporary buffers.
    unsafe {
        pfree(sa.data.cast::<c_void>());
        pfree(sb.data.cast::<c_void>());
    }
    st
}

/// FFI entrypoint for `sift_l2_block_ex`.
///
/// # Safety
/// `blk`, `root`, `all`, and `months` must be valid; `opt` may be null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_l2_block_ex(
    blk: *mut StringInfoDataC,
    root: *mut SiftScopeL2RootC,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    opt: *mut SiftOptWritersC,
    top2_min_rows: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `blk`, `root`, `months` are valid.
    let (br, rr, mt) = unsafe { (&mut *blk, &mut *root, &*months) };
    rr.all_cube_off = br.len as u32;
    // SAFETY: encodes all-time cube.
    crate::try_status!(unsafe {
        sift_rs_f2a_scube_write_ex(blk.cast::<c_void>(), all, opt, top2_min_rows, err)
    });
    rr.all_cube_len = (br.len as u32) - rr.all_cube_off;
    // SAFETY: sorts month table in place.
    unsafe { sift_smonth_sort(months) };
    if mt.n > u32::from(u16::MAX) {
        let msg = format!(
            "scope summary month count {} exceeds {} limit",
            mt.n,
            u16::MAX
        );
        return set_err_hint(
            err,
            SiftStatus::ErrLimit,
            &msg,
            "Narrow the timestamp range per scope key.",
        );
    }
    rr.nmonths = mt.n as u16;
    if mt.n > 0 {
        let mut reuse_all = false;
        if !opt.is_null() && mt.n == 1 {
            // SAFETY: checks if single month equals all-time cube.
            crate::try_status!(unsafe {
                same_cube_inline(all, &(*mt.e).cube, &mut reuse_all, err)
            });
        }
        if reuse_all {
            // SAFETY: `mt.n == 1`.
            let mid = unsafe { (*mt.e).month_id };
            let cell = SiftScopeMonthCellC {
                month_id: mid,
                cube_off: rr.all_cube_off,
                cube_len: rr.all_cube_len,
            };
            rr.month_dir_off = br.len as u32;
            // SAFETY: `cell` is POD.
            let bytes = unsafe {
                core::slice::from_raw_parts(
                    ptr::from_ref(&cell).cast::<u8>(),
                    size_of::<SiftScopeMonthCellC>(),
                )
            };
            // SAFETY: appends single reused month cell.
            return unsafe { si_append(blk.cast::<c_void>(), bytes, err) };
        }
        // SAFETY: writes month cubes and directory.
        return unsafe {
            sift_rs_f2a_scope_write_months_ex(
                blk,
                months,
                rr.all_cube_off,
                rr.all_cube_len,
                opt,
                top2_min_rows,
                &mut rr.month_dir_off,
                err,
            )
        };
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_l2_block_opt`.
///
/// # Safety
/// Same as `sift_rs_f2a_l2_block_ex`.
pub unsafe extern "C" fn sift_rs_f2a_l2_block_opt(
    blk: *mut StringInfoDataC,
    root: *mut SiftScopeL2RootC,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_f2a_l2_block_ex`.
    unsafe { sift_rs_f2a_l2_block_ex(blk, root, all, months, opt, SIFT_EXT_TOP2_MIN_ROWS, err) }
}

/// FFI entrypoint for `sift_l2_block`.
///
/// # Safety
/// Same as `sift_rs_f2a_l2_block_ex`.
pub unsafe extern "C" fn sift_rs_f2a_l2_block(
    blk: *mut StringInfoDataC,
    root: *mut SiftScopeL2RootC,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_f2a_l2_block_opt`.
    unsafe { sift_rs_f2a_l2_block_opt(blk, root, all, months, ptr::null_mut(), err) }
}

/// FFI entrypoint for `sift_scope_write_flat`.
///
/// # Safety
/// `arg` and `bytes` (for `n` bytes) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_write_flat(
    arg: *mut c_void,
    bytes: *const c_void,
    n: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_emit(1) };
    if n == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `bytes` spans `n` bytes.
    let sl = unsafe { core::slice::from_raw_parts(bytes.cast::<u8>(), n as usize) };
    // SAFETY: appends bytes to `StringInfo`.
    unsafe { si_append(arg, sl, err) }
}
