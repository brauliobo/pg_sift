//! Live Rust replacement for `src/col/f2/cube/join_coal.c`.
//!
//! Level-1 node encoding, member-filter coalescing (exact / Bloom OR / range),
//! dayblock key unpack, excluded key merge, and L2 source merging.

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_L1_FULL_SHAPE, SIFT_L1_HAS_BLOOM, SIFT_L1_HAS_MONTHS, SIFT_L1_MONTHS_FROM_DAYS,
    SIFT_L1_REL_OFF, SIFT_L2_CELL_REL, SIFT_L2_PART_LOCAL, SIFT_L2_REL_OFF, SIFT_SCOPE_L1_CAP,
    SIFT_SCOPE_NO_MONTH, SIFT_SMETA_DUAL_EXCL, SiftJoinSrcC, SiftKeyExclC, SiftScopeCubeAccC,
    SiftScopeDayBlockEntryC, SiftScopeDayTableC, SiftScopeExclFooterC, SiftScopeExclKeyC,
    SiftScopeExclMonthCellC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMetaC,
    SiftScopeMonthCellC, SiftScopeMonthTableC, SiftScopeSectionC, SiftScopeShapeC, StringInfoDataC,
    sift_f2a_bytes_read, sift_f2a_l2_month_dir_off, sift_f2a_phase_visit_join_coal,
    sift_f2a_put_refs, sift_f2a_scope_key_cube, sift_f2a_scope_node_at,
    sift_f2a_scope_write_months_ex, sift_f2a_spec_join_info,
};
use crate::f2a_cube_ffi::cube::{
    scube_merge_inner, shape_equal_ref, sift_rs_f2a_smonth_merge, sift_rs_f2a_smonth_merge_cube,
    sift_scube_free, sift_smonth_free,
};
use crate::f2a_cube_ffi::cubewire::sift_rs_f2a_scube_write_ex;
use crate::f2a_cube_ffi::dayblock::{
    sift_rs_f2a_dayblock_unpack_to_table, sift_rs_f2a_l1_days_write, sift_rs_f2a_l1_excl_write,
    sift_rs_f2a_sday_merge, sift_sday_free, sift_test_scope_force_dense,
};
use crate::f2a_cube_ffi::delta::need_all_mask;
use crate::f2a_cube_ffi::dirty::mm_any;
use crate::f2a_cube_ffi::native_v3_read::sift_rs_f2a_v3_load_cold;
use crate::f2a_cube_ffi::object::{
    sift_bloom_add, sift_bloom_blocks, sift_rs_f2a_scope_root_ordinal,
};
use crate::f2a_cube_ffi::part_contrib::sift_rs_f2a_scope_node_part_id;
use crate::f2a_cube_ffi::wire::si_append;
use crate::f2a_cube_ffi::{palloc, pfree, repalloc_or_alloc, set_err, set_err_hint};

pub(crate) mod merge_l2;

pub use merge_l2::{
    sift_rs_f2a_join_merge_l2_sources, sift_rs_f2a_scope_dayblocks_unpack_key,
    sift_rs_f2a_scope_excl_merge_key,
};

const SIFT_SCOPE_L1_MIN: u32 = 16;
const SIFT_SCOPE_EXACT_MEMBERS: u32 = 32;
const L1_JOIN_MEMBERS_CAP: u32 = 4096;
const SIFT_COAL_MEM_EXACT: u32 = 0;
const SIFT_COAL_MEM_BLOOM: u32 = 1;
const SIFT_COAL_MEM_RANGE: u32 = 2;

#[inline]
const fn ext_top2_key_min(row_count: u64) -> u32 {
    if row_count >= 4096 { 128 } else { 0 }
}

#[inline]
const fn block_fits(base: u32, blk_len: u32, off: u32, len: u32) -> bool {
    off >= base && (off - base) <= blk_len && len <= blk_len - (off - base)
}

#[inline]
const fn node_mem_mode(nd: &SiftScopeL1NodeC) -> u32 {
    if nd.bloom_len == 0 {
        SIFT_COAL_MEM_RANGE
    } else if (nd.flags & SIFT_L1_HAS_BLOOM) != 0 {
        SIFT_COAL_MEM_BLOOM
    } else {
        SIFT_COAL_MEM_EXACT
    }
}

#[inline]
const fn bloom_fits_density(members: u64, bloom_len: u32) -> bool {
    bloom_len >= 32 && bloom_len.is_multiple_of(32) && members * 5 <= (bloom_len as u64) * 8
}

#[inline]
const fn bloom_pop_fits(set_bits: u64, bloom_len: u32) -> bool {
    bloom_len >= 32 && bloom_len.is_multiple_of(32) && set_bits * 5 <= (bloom_len as u64) * 8 * 4
}

unsafe fn bloom_popcount(a: *const c_char, b: *const c_char, bloom_len: u32) -> u64 {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_join_coal(0) };
    let mut bits = 0u64;
    let mut off = 0usize;
    let bl = bloom_len as usize;
    while off + 8 <= bl {
        // SAFETY: reads 8 unaligned bytes from `a` (and `b` if non-null).
        let wa = unsafe { ptr::read_unaligned(a.add(off).cast::<u64>()) };
        let wb = if !b.is_null() {
            // SAFETY: reads 8 unaligned bytes from `b`.
            unsafe { ptr::read_unaligned(b.add(off).cast::<u64>()) }
        } else {
            0
        };
        bits += u64::from((wa | wb).count_ones());
        off += 8;
    }
    bits
}

fn bloom_est_members(set_bits: u64, bloom_len: u32) -> u64 {
    let total = u64::from(bloom_len) * 8;
    if set_bits == 0 {
        return 0;
    }
    if set_bits >= total {
        return total;
    }
    (-((total as f64) / 8.0) * (1.0 - (set_bits as f64) / (total as f64)).ln() + 0.5) as u64
}

/// FFI entrypoint for `sift_l1_encode_full_ex`.
///
/// # Safety
/// All non-null pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_l1_encode_full_ex(
    blk: *mut StringInfoDataC,
    d: *mut SiftScopeL1NodeC,
    refs: *const SiftScopeGranRefC,
    nrefs: u32,
    members: *const i64,
    nmembers: u32,
    raw_bloom: *const c_char,
    raw_bloom_len: u32,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    excl_all: *const SiftScopeCubeAccC,
    excl_months: *const SiftScopeMonthTableC,
    excl_days: *const SiftScopeDayTableC,
    top2_min_rows: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_join_coal(1) };
    // SAFETY: `blk`, `d`, `all`, `months` are valid.
    let (blkr, dr, ar, mr) = unsafe { (&mut *blk, &mut *d, &*all, &*months) };
    dr.nrefs = nrefs as u16;
    dr.row_count = ar.row_count;
    dr.time_min = if ar.has_time { ar.time_min } else { 0 };
    dr.time_max = if ar.has_time { ar.time_max } else { 0 };
    dr.ref_off = blkr.len as u32;
    // SAFETY: writes varint-encoded refs.
    crate::try_status!(unsafe { sift_f2a_put_refs(blk, refs, nrefs, err) });
    dr.ref_len = (blkr.len as u32) - dr.ref_off;

    if !members.is_null() && nmembers > 0 {
        dr.member_count = nmembers;
        if nmembers <= SIFT_SCOPE_EXACT_MEMBERS {
            dr.bloom_off = blkr.len as u32;
            let bytes_len = (nmembers as usize) * size_of::<i64>();
            // SAFETY: `members` spans `bytes_len` bytes.
            let slice = unsafe { core::slice::from_raw_parts(members.cast::<u8>(), bytes_len) };
            // SAFETY: appends exact member list to `blk`.
            crate::try_status!(unsafe { si_append(blk.cast::<c_void>(), slice, err) });
            dr.bloom_len = bytes_len as u32;
        } else if nmembers <= L1_JOIN_MEMBERS_CAP {
            let nb = sift_bloom_blocks(nmembers);
            let blen = (nb as usize) * 32;
            let mut bits = vec![0u8; blen];
            dr.bloom_off = blkr.len as u32;
            for i in 0..(nmembers as usize) {
                // SAFETY: `i < nmembers`.
                let mem = unsafe { *members.add(i) };
                // SAFETY: `bits` has `nb * 32` bytes.
                unsafe { sift_bloom_add(bits.as_mut_ptr().cast::<c_char>(), nb, mem) };
            }
            // SAFETY: appends bloom filter bytes.
            crate::try_status!(unsafe { si_append(blk.cast::<c_void>(), &bits, err) });
            dr.bloom_len = blen as u32;
            dr.flags |= SIFT_L1_HAS_BLOOM;
        }
    } else if !raw_bloom.is_null() && raw_bloom_len > 0 {
        if !raw_bloom_len.is_multiple_of(32) {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope join: invalid coalesced bloom length",
            );
        }
        dr.bloom_off = blkr.len as u32;
        // SAFETY: `raw_bloom` has `raw_bloom_len` bytes.
        let slice =
            unsafe { core::slice::from_raw_parts(raw_bloom.cast::<u8>(), raw_bloom_len as usize) };
        // SAFETY: appends raw bloom bytes.
        crate::try_status!(unsafe { si_append(blk.cast::<c_void>(), slice, err) });
        dr.bloom_len = raw_bloom_len;
        dr.flags |= SIFT_L1_HAS_BLOOM;
    }

    dr.all_cube_off = blkr.len as u32;
    // SAFETY: serializes `all` cube.
    crate::try_status!(unsafe {
        sift_rs_f2a_scube_write_ex(
            blk.cast::<c_void>(),
            all,
            ptr::null_mut(),
            top2_min_rows,
            err,
        )
    });
    dr.all_cube_len = (blkr.len as u32) - dr.all_cube_off;

    if mr.n > u32::from(u16::MAX) {
        return set_err_hint(
            err,
            SiftStatus::ErrLimit,
            "scope level-1 month count exceeds 65535 limit",
            "Narrow the timestamp range per scope key.",
        );
    }

    let mut months_from_days = false;
    let force_dense = sift_test_scope_force_dense.load(core::sync::atomic::Ordering::Relaxed);
    if !force_dense
        && !days.is_null()
        && mr.n > 0
        && ar.shape.ndims == 0
        && ar.shape.nrollups == 0
        && ar.shape.ndsets == 0
        && ar.row_count <= u64::from(u32::MAX)
    {
        // SAFETY: `days` is non-null.
        let dyr = unsafe { &*days };
        // SAFETY: `mr.n > 0`, so `mr.e` is valid.
        let m0_sh = unsafe { &(*mr.e).cube.shape };
        if dyr.n > 0 && !mm_any(dyr.shape.float_meas) && shape_equal_ref(&dyr.shape, m0_sh) {
            let mut drows = 0u64;
            let mut mrows = 0u64;
            let mut shape_ok = true;
            for i in 0..(dyr.n as usize) {
                // SAFETY: `i < dyr.n`.
                drows += unsafe { (*dyr.e.add(i)).row_count };
            }
            for i in 0..(mr.n as usize) {
                // SAFETY: `i < mr.n`.
                let mc = unsafe { &(*mr.e.add(i)).cube };
                if !shape_equal_ref(&dyr.shape, &mc.shape) {
                    shape_ok = false;
                    break;
                }
                mrows += mc.row_count;
            }
            months_from_days = shape_ok && drows == mrows;
        }
    }

    if months_from_days {
        dr.nmonths = 0;
        dr.month_dir_off = 0;
        dr.flags |= SIFT_L1_MONTHS_FROM_DAYS;
    } else {
        dr.nmonths = mr.n as u16;
        if dr.nmonths > 0 {
            dr.flags |= SIFT_L1_HAS_MONTHS;
            let mut mdoff = 0u32;
            // SAFETY: writes month cubes and directory.
            crate::try_status!(unsafe {
                sift_f2a_scope_write_months_ex(
                    blk,
                    months,
                    dr.all_cube_off,
                    dr.all_cube_len,
                    ptr::null_mut(),
                    top2_min_rows,
                    &mut mdoff,
                    err,
                )
            });
            dr.month_dir_off = mdoff;
        }
    }

    if !days.is_null() {
        // SAFETY: `days` is non-null.
        if unsafe { (*days).n } > 0 {
            dr.day_off = blkr.len as u32;
            // SAFETY: serializes L1 days.
            crate::try_status!(unsafe {
                sift_rs_f2a_l1_days_write(days, blk.cast::<c_void>(), err)
            });
            dr.day_len = (blkr.len as u32) - dr.day_off;
        }
    }
    if !excl_all.is_null() {
        dr.excl_off = blkr.len as u32;
        // SAFETY: serializes L1 excl block.
        crate::try_status!(unsafe {
            sift_rs_f2a_l1_excl_write(excl_all, excl_months, excl_days, blk.cast::<c_void>(), err)
        });
        dr.excl_len = (blkr.len as u32) - dr.excl_off;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_l1_encode_full`.
///
/// # Safety
/// All non-null pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_l1_encode_full(
    blk: *mut StringInfoDataC,
    d: *mut SiftScopeL1NodeC,
    refs: *const SiftScopeGranRefC,
    nrefs: u32,
    members: *const i64,
    nmembers: u32,
    raw_bloom: *const c_char,
    raw_bloom_len: u32,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    excl_all: *const SiftScopeCubeAccC,
    excl_months: *const SiftScopeMonthTableC,
    excl_days: *const SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `all` is valid.
    let rc = unsafe { (*all).row_count };
    // SAFETY: forwards to `sift_rs_f2a_l1_encode_full_ex`.
    unsafe {
        sift_rs_f2a_l1_encode_full_ex(
            blk,
            d,
            refs,
            nrefs,
            members,
            nmembers,
            raw_bloom,
            raw_bloom_len,
            all,
            months,
            days,
            excl_all,
            excl_months,
            excl_days,
            ext_top2_key_min(rc),
            err,
        )
    }
}

/// C-ABI export for `sift_join_coalescible_state`.
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_join_coalescible_state(
    amode: u32,
    arefs: u32,
    abloom_len: u32,
    amembers: u64,
    b: *const SiftScopeL1NodeC,
) -> bool {
    // SAFETY: `b` is valid.
    let br = unsafe { &*b };
    let bmode = node_mem_mode(br);
    if (br.flags & SIFT_L1_FULL_SHAPE) != 0 {
        return false;
    }
    if arefs + u32::from(br.nrefs) > SIFT_SCOPE_L1_CAP as u32 {
        return false;
    }
    if arefs >= SIFT_SCOPE_L1_MIN && u32::from(br.nrefs) >= SIFT_SCOPE_L1_MIN {
        return false;
    }
    if arefs < SIFT_SCOPE_L1_MIN && u32::from(br.nrefs) < SIFT_SCOPE_L1_MIN {
        return true;
    }
    if amode == SIFT_COAL_MEM_RANGE {
        return if arefs >= SIFT_SCOPE_L1_MIN {
            true
        } else {
            bmode == SIFT_COAL_MEM_RANGE
        };
    }
    if amode == SIFT_COAL_MEM_EXACT && bmode == SIFT_COAL_MEM_EXACT {
        return true;
    }
    if amode == SIFT_COAL_MEM_BLOOM && bmode == SIFT_COAL_MEM_BLOOM {
        return abloom_len == br.bloom_len
            && bloom_fits_density(amembers + u64::from(br.member_count), abloom_len);
    }
    if amode == SIFT_COAL_MEM_BLOOM && bmode == SIFT_COAL_MEM_EXACT {
        return bloom_fits_density(amembers + u64::from(br.bloom_len / 8), abloom_len);
    }
    if amode == SIFT_COAL_MEM_EXACT && bmode == SIFT_COAL_MEM_BLOOM {
        return bloom_fits_density(amembers + u64::from(br.member_count), br.bloom_len);
    }
    false
}

/// C-ABI export for `sift_join_coalescible_pair`.
///
/// # Safety
/// `a` and `b` must be valid.
pub unsafe extern "C" fn sift_join_coalescible_pair(
    a: *const SiftScopeL1NodeC,
    b: *const SiftScopeL1NodeC,
) -> bool {
    // SAFETY: `a` and `b` are valid.
    let (ar, br) = unsafe { (&*a, &*b) };
    if ((ar.flags | br.flags) & SIFT_L1_FULL_SHAPE) != 0 {
        return false;
    }
    let amode = node_mem_mode(ar);
    let amem = if amode == SIFT_COAL_MEM_EXACT {
        u64::from(ar.bloom_len / 8)
    } else {
        u64::from(ar.member_count)
    };
    // SAFETY: forwards to `sift_join_coalescible_state`.
    unsafe { sift_join_coalescible_state(amode, u32::from(ar.nrefs), ar.bloom_len, amem, b) }
}

/// C-ABI export for `sift_join_bloom_pair_candidate`.
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_join_bloom_pair_candidate(
    amode: u32,
    arefs: u32,
    abloom_len: u32,
    b: *const SiftScopeL1NodeC,
) -> bool {
    // SAFETY: `b` is valid.
    let br = unsafe { &*b };
    if (br.flags & SIFT_L1_FULL_SHAPE) != 0 {
        return false;
    }
    if arefs + u32::from(br.nrefs) > SIFT_SCOPE_L1_CAP as u32 {
        return false;
    }
    if arefs >= SIFT_SCOPE_L1_MIN && u32::from(br.nrefs) >= SIFT_SCOPE_L1_MIN {
        return false;
    }
    amode == SIFT_COAL_MEM_BLOOM
        && node_mem_mode(br) == SIFT_COAL_MEM_BLOOM
        && abloom_len >= 32
        && abloom_len.is_multiple_of(32)
        && abloom_len == br.bloom_len
}

/// FFI entrypoint for `sift_join_bloom_union_fits`.
///
/// # Safety
/// `nd`, `blk`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_join_bloom_union_fits(
    cbloom: *const c_char,
    cbloom_len: u32,
    nd: *const SiftScopeL1NodeC,
    blk: *const c_char,
    blk_len: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `nd` is valid.
    let ndr = unsafe { &*nd };
    let base = if (ndr.flags & SIFT_L1_REL_OFF) != 0 {
        0
    } else {
        ndr.ref_off
    };
    if cbloom.is_null() || ndr.bloom_len != cbloom_len || node_mem_mode(ndr) != SIFT_COAL_MEM_BLOOM
    {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    if !block_fits(base, blk_len, ndr.bloom_off, ndr.bloom_len) {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope join: level-1 member filter outside block",
        );
    }
    // SAFETY: bloom slice is within `blk`.
    let pop =
        unsafe { bloom_popcount(cbloom, blk.add((ndr.bloom_off - base) as usize), cbloom_len) };
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = bloom_pop_fits(pop, cbloom_len) };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_join_bloom_nodes_fit`.
///
/// # Safety
/// `a`, `ablk`, `b`, `bblk`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_join_bloom_nodes_fit(
    a: *const SiftScopeL1NodeC,
    ablk: *const c_char,
    ablk_len: u32,
    b: *const SiftScopeL1NodeC,
    bblk: *const c_char,
    bblk_len: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` is valid.
    let ar = unsafe { &*a };
    let abase = if (ar.flags & SIFT_L1_REL_OFF) != 0 {
        0
    } else {
        ar.ref_off
    };
    if node_mem_mode(ar) != SIFT_COAL_MEM_BLOOM {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    if !block_fits(abase, ablk_len, ar.bloom_off, ar.bloom_len) {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope join: level-1 member filter outside block",
        );
    }
    // SAFETY: bloom slice is within `ablk`.
    unsafe {
        sift_rs_f2a_join_bloom_union_fits(
            ablk.add((ar.bloom_off - abase) as usize),
            ar.bloom_len,
            b,
            bblk,
            bblk_len,
            ok_out,
            err,
        )
    }
}

/// FFI entrypoint for `sift_join_key_has_coalescible`.
///
/// # Safety
/// `m`, `root` (or null), and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_join_key_has_coalescible(
    m: *const SiftScopeMetaC,
    root: *const SiftScopeL2RootC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = false };
    if root.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `root` is non-null.
    let rr = unsafe { &*root };
    if rr.l1_count <= 1 {
        return SiftStatus::Ok;
    }
    let mut prev = SiftScopeL1NodeC::default();
    // SAFETY: reads first L1 node.
    crate::try_status!(unsafe {
        sift_f2a_scope_node_at(m.cast::<c_void>(), rr.l1_first, &mut prev, err)
    });
    for i in 1..rr.l1_count {
        let mut cur = SiftScopeL1NodeC::default();
        // SAFETY: reads L1 node `i`.
        crate::try_status!(unsafe {
            sift_f2a_scope_node_at(m.cast::<c_void>(), rr.l1_first + i, &mut cur, err)
        });
        // SAFETY: checks coalescibility.
        if unsafe { sift_join_coalescible_pair(&prev, &cur) } {
            let mut p0 = 0u64;
            let mut p1 = 0u64;
            // SAFETY: checks partition alignment.
            crate::try_status!(unsafe { sift_rs_f2a_scope_node_part_id(m, &prev, &mut p0, err) });
            // SAFETY: checks partition alignment.
            crate::try_status!(unsafe { sift_rs_f2a_scope_node_part_id(m, &cur, &mut p1, err) });
            if p0 == p1 {
                // SAFETY: `ok_out` is valid.
                unsafe { *ok_out = true };
                return SiftStatus::Ok;
            }
        }
        prev = cur;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_join_coal_fold_members`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_join_coal_fold_members(
    nd: *const SiftScopeL1NodeC,
    blk: *const c_char,
    blk_len: u32,
    first: bool,
    mode: *mut u32,
    cmembers: *mut *mut i64,
    ncmembers: *mut u32,
    cmembers_cap: *mut u32,
    cbloom: *mut *mut c_char,
    cbloom_len: *mut u32,
    cbloom_members: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: all pointers are valid.
    let (ndr, mr) = unsafe { (&*nd, &mut *mode) };
    let nmode = node_mem_mode(ndr);
    let old_base = if (ndr.flags & SIFT_L1_REL_OFF) != 0 {
        0
    } else {
        ndr.ref_off
    };
    if nmode == SIFT_COAL_MEM_RANGE {
        *mr = SIFT_COAL_MEM_RANGE;
        return SiftStatus::Ok;
    }
    if !block_fits(old_base, blk_len, ndr.bloom_off, ndr.bloom_len) {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope join: level-1 member filter outside block",
        );
    }
    // SAFETY: bloom/member slice is within `blk`.
    let src_ptr = unsafe { blk.add((ndr.bloom_off - old_base) as usize) };
    if first {
        *mr = nmode;
        if nmode == SIFT_COAL_MEM_EXACT {
            let nm = ndr.bloom_len / 8;
            let cap = nm.max(SIFT_SCOPE_EXACT_MEMBERS * 2);
            // SAFETY: allocates member array and copies entries.
            unsafe {
                let p = palloc((cap as usize) * size_of::<i64>(), false).cast::<i64>();
                ptr::copy_nonoverlapping(
                    src_ptr.cast::<u8>(),
                    p.cast::<u8>(),
                    ndr.bloom_len as usize,
                );
                *cmembers_cap = cap;
                *cmembers = p;
                *ncmembers = nm;
            }
        } else {
            // SAFETY: allocates bloom copy and estimates member count.
            unsafe {
                let p = palloc(ndr.bloom_len as usize, false).cast::<c_char>();
                ptr::copy_nonoverlapping(
                    src_ptr.cast::<u8>(),
                    p.cast::<u8>(),
                    ndr.bloom_len as usize,
                );
                let pop = bloom_popcount(p, ptr::null(), ndr.bloom_len);
                *cbloom_len = ndr.bloom_len;
                *cbloom = p;
                *cbloom_members =
                    u64::from(ndr.member_count).min(bloom_est_members(pop, ndr.bloom_len));
            }
        }
        return SiftStatus::Ok;
    }
    if *mr == SIFT_COAL_MEM_RANGE {
        return SiftStatus::Ok;
    }
    if *mr == SIFT_COAL_MEM_EXACT && nmode == SIFT_COAL_MEM_EXACT {
        let nm = ndr.bloom_len / 8;
        // SAFETY: grows `*cmembers` and appends exact members.
        unsafe {
            let need = *ncmembers + nm;
            if need > *cmembers_cap {
                while *cmembers_cap < need {
                    *cmembers_cap *= 2;
                }
                *cmembers = repalloc_or_alloc(
                    (*cmembers).cast::<c_void>(),
                    (*cmembers_cap as usize) * size_of::<i64>(),
                )
                .cast::<i64>();
            }
            ptr::copy_nonoverlapping(
                src_ptr.cast::<u8>(),
                (*cmembers).add(*ncmembers as usize).cast::<u8>(),
                ndr.bloom_len as usize,
            );
            *ncmembers = need;
        }
    } else if *mr == SIFT_COAL_MEM_EXACT && nmode == SIFT_COAL_MEM_BLOOM {
        let nb = ndr.bloom_len / 32;
        // SAFETY: copies bloom and adds exact members.
        unsafe {
            let tmp = palloc(ndr.bloom_len as usize, false).cast::<c_char>();
            ptr::copy_nonoverlapping(
                src_ptr.cast::<u8>(),
                tmp.cast::<u8>(),
                ndr.bloom_len as usize,
            );
            for j in 0..(*ncmembers as usize) {
                sift_bloom_add(tmp, nb, *(*cmembers).add(j));
            }
            let pop = bloom_popcount(tmp, ptr::null(), ndr.bloom_len);
            if bloom_pop_fits(pop, ndr.bloom_len) {
                *cbloom_len = ndr.bloom_len;
                *cbloom = tmp;
                *cbloom_members = (u64::from(*ncmembers) + u64::from(ndr.member_count))
                    .min(bloom_est_members(pop, ndr.bloom_len));
                *mr = SIFT_COAL_MEM_BLOOM;
            } else {
                pfree(tmp.cast::<c_void>());
                *mr = SIFT_COAL_MEM_RANGE;
            }
        }
    } else if *mr == SIFT_COAL_MEM_BLOOM && nmode == SIFT_COAL_MEM_BLOOM {
        // SAFETY: ORs blooms if lengths match and density fits.
        unsafe {
            let cbl = *cbloom_len;
            let pop = if ndr.bloom_len == cbl {
                bloom_popcount(*cbloom, src_ptr, cbl)
            } else {
                u64::MAX
            };
            if ndr.bloom_len == cbl && bloom_pop_fits(pop, cbl) {
                let dst_b = core::slice::from_raw_parts_mut((*cbloom).cast::<u8>(), cbl as usize);
                let src_b = core::slice::from_raw_parts(src_ptr.cast::<u8>(), cbl as usize);
                for (db, &sb) in dst_b.iter_mut().zip(src_b.iter()) {
                    *db |= sb;
                }
                *cbloom_members = (*cbloom_members + u64::from(ndr.member_count))
                    .min(bloom_est_members(pop, cbl));
            } else {
                *mr = SIFT_COAL_MEM_RANGE;
            }
        }
    } else if *mr == SIFT_COAL_MEM_BLOOM && nmode == SIFT_COAL_MEM_EXACT {
        let nm = ndr.bloom_len / 8;
        // SAFETY: adds exact members into `*cbloom`.
        unsafe {
            let cbl = *cbloom_len;
            let nb = cbl / 32;
            for j in 0..(nm as usize) {
                let v = ptr::read_unaligned(src_ptr.add(j * 8).cast::<i64>());
                sift_bloom_add(*cbloom, nb, v);
            }
            let pop = bloom_popcount(*cbloom, ptr::null(), cbl);
            if bloom_pop_fits(pop, cbl) {
                *cbloom_members =
                    (*cbloom_members + u64::from(nm)).min(bloom_est_members(pop, cbl));
            } else {
                *mr = SIFT_COAL_MEM_RANGE;
            }
        }
    }
    SiftStatus::Ok
}
