//! Live Rust replacement for `src/col/f2/cube/dirty.c`.
//!
//! Dirty key discovery, held granule mapping, cube/L2 repair helpers,
//! `SiftKeySubState` lifecycle, L1/L2 state loading, and cold L1 folding.

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_L1_CELL_REL, SIFT_L1_MONTHS_FROM_DAYS, SIFT_L1_REL_OFF,
    SIFT_L2_CELL_REL, SIFT_L2_PART_LOCAL, SIFT_L2_REL_OFF, SIFT_SCOPE_NO_MONTH, SIFT_SLA_SKIP,
    SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_MULTISET, SIFT_SMETA_NULL_FILTERED, SiftKeyExclC,
    SiftKeyNodeRecC, SiftKeyPlanC, SiftKeySubStateC, SiftMeasMaskC, SiftScopeCubeAccC,
    SiftScopeDayTableC, SiftScopeDimC, SiftScopeDirtyC, SiftScopeGroupExtC, SiftScopeGroupMC,
    SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeLeafAggC, SiftScopeMemberKeyC, SiftScopeMetaC,
    SiftScopeMonthCellC, SiftScopeMonthTableC, SiftScopePairMapC, SiftScopeRowHitC,
    SiftScopeRowHitsC, SiftScopeShapeC, SiftScopeSubLossC, sift_f2a_bytes_read,
    sift_f2a_dayblocks_unpack_key, sift_f2a_l2_month_dir_off, sift_f2a_phase_visit_dirty,
    sift_f2a_scope_excl_merge_key, sift_f2a_scope_key_cube, sift_f2a_scope_node_at,
    sift_f2a_scope_node_part_id, sift_f2a_scope_root_at,
};
use crate::f2a_cube_ffi::cube::{
    scube_init_inner, scube_merge_inner, shape_equal_ref, sift_rs_f2a_smonth_merge,
    sift_rs_f2a_smonth_merge_cube, sift_scube_dset_append, sift_scube_dset_ids, sift_scube_free,
    sift_smonth_find, sift_smonth_free, sift_smonth_init,
};
use crate::f2a_cube_ffi::cubewire::sift_rs_f2a_scube_read_bytes;
use crate::f2a_cube_ffi::dayblock::{
    sift_rs_f2a_l1_days_read, sift_rs_f2a_l1_excl_fold, sift_rs_f2a_l1_excl_read,
    sift_rs_f2a_scube_merge_leaves, sift_rs_f2a_sday_merge, sift_rs_f2a_smonth_from_days,
    sift_sday_free, sift_sday_init, sift_syear_free,
};
use crate::f2a_cube_ffi::delta::need_all_mask;
use crate::f2a_cube_ffi::dim::{sift_sdim_group_for, sift_sdim_search, sift_sdim_sort};
use crate::f2a_cube_ffi::native_v3_read::sift_rs_f2a_v3_load_cold;
use crate::f2a_cube_ffi::object::{sift_rs_f2a_scope_l1_base, sift_rs_f2a_scope_node_has_member};
use crate::f2a_cube_ffi::pairmap::{spm_key_of_res, spm_next_res, spm_owners_res};
use crate::f2a_cube_ffi::route::{
    sift_rs_f2a_scope_member_keys, sift_rs_f2a_scope_member_keys_exact,
};
use crate::f2a_cube_ffi::{palloc, pfree, set_err_hint};

#[inline]
pub(crate) const fn mm_zero() -> SiftMeasMaskC {
    SiftMeasMaskC { w: [0, 0] }
}

#[inline]
pub(crate) const fn mm_test(m: SiftMeasMaskC, i: u32) -> bool {
    let idx = (i >> 6) as usize;
    if idx < 2 {
        ((m.w[idx] >> (i & 63)) & 1) != 0
    } else {
        false
    }
}

#[inline]
pub(crate) fn mm_set(m: &mut SiftMeasMaskC, i: u32) {
    let idx = (i >> 6) as usize;
    if idx < 2 {
        m.w[idx] |= 1u64 << (i & 63);
    }
}

#[inline]
pub(crate) const fn mm_or(a: SiftMeasMaskC, b: SiftMeasMaskC) -> SiftMeasMaskC {
    SiftMeasMaskC {
        w: [a.w[0] | b.w[0], a.w[1] | b.w[1]],
    }
}

#[inline]
pub(crate) const fn mm_andnot(a: SiftMeasMaskC, b: SiftMeasMaskC) -> SiftMeasMaskC {
    SiftMeasMaskC {
        w: [a.w[0] & !b.w[0], a.w[1] & !b.w[1]],
    }
}

#[inline]
pub(crate) const fn mm_any(m: SiftMeasMaskC) -> bool {
    (m.w[0] | m.w[1]) != 0
}

#[inline]
pub(crate) const fn sub_loss_any_leaf(l: &SiftScopeSubLossC) -> bool {
    mm_any(mm_or(l.leaves, l.float_leaves))
}

#[inline]
pub(crate) const fn sub_loss_any_group(l: &SiftScopeSubLossC) -> bool {
    mm_any(mm_or(l.groups, l.float_groups)) || l.dsets != 0
}

#[inline]
pub(crate) const fn sub_loss_any(l: &SiftScopeSubLossC) -> bool {
    sub_loss_any_leaf(l) || sub_loss_any_group(l)
}

#[inline]
pub(crate) const fn meas_only_shape(s: SiftScopeShapeC) -> SiftScopeShapeC {
    crate::f2a_cube_ffi::join::meas_only_shape(s)
}

#[inline]
pub(crate) const fn block_end(n: &SiftScopeL1NodeC) -> u64 {
    if n.excl_len > 0 {
        n.excl_off as u64 + n.excl_len as u64
    } else if n.day_len > 0 {
        n.day_off as u64 + n.day_len as u64
    } else if n.nmonths > 0 {
        n.month_dir_off as u64 + (n.nmonths as u64) * (size_of::<SiftScopeMonthCellC>() as u64)
    } else {
        n.all_cube_off as u64 + n.all_cube_len as u64
    }
}

#[inline]
fn f8_signaling(x: f64) -> bool {
    x.is_nan() && ((x.to_bits() & (1u64 << 51)) == 0)
}

#[inline]
pub(crate) fn scube_leaf_add_f(l: &mut SiftScopeLeafAggC, x: f64) {
    let prev = l.sum_f;
    let sum = prev + x;
    l.sum_f = sum;
    if sum.is_nan() {
        let kept = !f8_signaling(prev)
            && !f8_signaling(x)
            && !(prev.is_nan() && x.is_infinite())
            && !(prev.is_infinite() && x.is_nan())
            && (!prev.is_nan() || sum.to_bits() == prev.to_bits())
            && (!x.is_nan() || sum.to_bits() == x.to_bits());
        if !kept {
            l.zflags |= SIFT_SLA_SKIP;
        }
    }
}

#[inline]
fn shape_rec_size(s: &SiftScopeShapeC, nk: u32) -> usize {
    let mut sz =
        ((nk as usize) + 1) * size_of::<i64>() + (s.nmeas as usize) * size_of::<SiftScopeGroupMC>();
    if s.minmax {
        sz += (s.nmeas as usize) * size_of::<SiftScopeGroupExtC>();
    }
    if s.dim_bins && mm_any(s.bin_meas) {
        let nbin = (s.bin_meas.w[0].count_ones() + s.bin_meas.w[1].count_ones()) as usize;
        sz += nbin * size_of::<crate::f2a_cube_ffi::abi::SiftScopeGroupBinsC>();
    }
    sz
}

#[inline]
unsafe fn dim_rec(s: &SiftScopeShapeC, d: &SiftScopeDimC, i: u32) -> *mut c_char {
    // SAFETY: `i < d.ngroups`.
    unsafe {
        d.groups
            .add((i as usize) * shape_rec_size(s, u32::from(d.nk)))
    }
}

#[inline]
unsafe fn rec_m(rec: *mut c_char, nk: u32) -> *mut SiftScopeGroupMC {
    // SAFETY: group measures start after `(nk + 1) * 8` bytes.
    unsafe { rec.add(((nk as usize) + 1) * size_of::<i64>()) }.cast::<SiftScopeGroupMC>()
}

#[inline]
unsafe fn rec_ext(s: &SiftScopeShapeC, rec: *mut c_char, nk: u32) -> *mut SiftScopeGroupExtC {
    // SAFETY: group extrema start after `GroupM[nmeas]`.
    unsafe {
        rec.add(
            ((nk as usize) + 1) * size_of::<i64>()
                + (s.nmeas as usize) * size_of::<SiftScopeGroupMC>(),
        )
    }
    .cast::<SiftScopeGroupExtC>()
}

#[inline]
fn repair_dim(cube: &mut SiftScopeCubeAccC, d: u32) -> *mut SiftScopeDimC {
    if d < u32::from(cube.shape.ndims) {
        &mut cube.dim[d as usize]
    } else {
        &mut cube.rollup[(d - u32::from(cube.shape.ndims)) as usize]
    }
}

fn note_push(
    v: &mut Vec<SiftScopeMemberKeyC>,
    key: i64,
    member: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let max_entries = PG_MAX_ALLOC_SIZE / size_of::<SiftScopeMemberKeyC>();
    if v.len() >= max_entries {
        return set_err_hint(
            err,
            SiftStatus::ErrLimit,
            "too many edited scope memberships",
            "Reduce the number of scope keys per member.",
        );
    }
    v.push(SiftScopeMemberKeyC { member, key });
    SiftStatus::Ok
}

unsafe fn note_pair_changes(
    old: *const SiftScopeMetaC,
    pm: *const SiftScopePairMapC,
    member: i64,
    exact_mult: bool,
    c: &mut Vec<SiftScopeMemberKeyC>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `old` is valid.
    let oldr = unsafe { &*old };
    // SAFETY: reads old keys for `member`.
    let keys = match unsafe { load_member_keys_vec(old, member, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let keys: &[i64] = &keys;

    let mut it = crate::f2a_cube_ffi::empty_owners();
    // SAFETY: gets current owners iterator.
    crate::try_status!(unsafe { spm_owners_res(pm, member, &mut it, err) });
    let mut ord = 0u32;
    let mut more = false;
    // SAFETY: advances iterator.
    crate::try_status!(unsafe { spm_next_res(&mut it, &mut ord, &mut more, err) });
    // SAFETY: `pm` is valid.
    let pmr = unsafe { &*pm };
    let mut i = 0usize;
    while i < keys.len() || more {
        let now = if more {
            let mut kv = 0i64;
            // SAFETY: reads key of `ord`.
            crate::try_status!(unsafe { spm_key_of_res(pmr, ord, &mut kv, err) });
            kv
        } else {
            0
        };
        if i == keys.len() || (more && now < keys[i]) {
            crate::try_status!(note_push(c, now, member, err));
            // SAFETY: advances iterator.
            crate::try_status!(unsafe { spm_next_res(&mut it, &mut ord, &mut more, err) });
        } else if !more || keys[i] < now {
            crate::try_status!(note_push(c, keys[i], member, err));
            i += 1;
        } else {
            if !exact_mult && (oldr.hdr.flags & SIFT_SMETA_MULTISET) != 0 {
                crate::try_status!(note_push(c, now, member, err));
            }
            i += 1;
            // SAFETY: advances iterator.
            crate::try_status!(unsafe { spm_next_res(&mut it, &mut ord, &mut more, err) });
        }
    }
    SiftStatus::Ok
}

/// Resolves `nd`'s L1 base offset and opens a byte view over `old.l1[blk_off + rel_off .. + len]`.
///
/// # Safety
/// `old`, `nd`, and `err` must be valid.
pub(crate) unsafe fn view_l1_node_span(
    old: *const SiftScopeMetaC,
    nd: *const SiftScopeL1NodeC,
    rel_off: u32,
    len: u32,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_char, *const c_char), SiftStatus> {
    let mut l1b = 0u64;
    // SAFETY: computes L1 base.
    let st = unsafe { sift_rs_f2a_scope_l1_base(old, nd, &mut l1b, err) };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: `old` is valid; views L1 bytes.
    unsafe {
        crate::f2a_cube_ffi::bytes_view(
            ptr::from_ref(&(*old).l1).cast::<c_void>(),
            l1b + u64::from(rel_off),
            u64::from(len),
            err,
        )
    }
}

/// Loads all scope keys owning `member` in `old` into a `Vec<i64>`.
///
/// # Safety
/// `old` and `err` must be valid.
pub(crate) unsafe fn load_member_keys_vec(
    old: *const SiftScopeMetaC,
    member: i64,
    err: *mut SiftErrBuf,
) -> Result<Vec<i64>, SiftStatus> {
    let mut local = [0i64; 16];
    let mut n = 0u32;
    // SAFETY: looks up member keys.
    let st = unsafe {
        sift_rs_f2a_scope_member_keys(
            old.cast::<c_void>(),
            member,
            local.as_mut_ptr(),
            16,
            &mut n,
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    if n <= 16 {
        return Ok(local[..n as usize].to_vec());
    }
    let mut big = vec![0i64; n as usize];
    let mut dummy = 0u32;
    // SAFETY: reads all member keys.
    let st = unsafe {
        sift_rs_f2a_scope_member_keys(
            old.cast::<c_void>(),
            member,
            big.as_mut_ptr(),
            n,
            &mut dummy,
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(big)
}

unsafe fn note_owners(
    pm: *const SiftScopePairMapC,
    member: i64,
    c: &mut Vec<SiftScopeMemberKeyC>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_dirty(0) };
    // SAFETY: iterates owner keys of `member` in `pm`.
    unsafe {
        crate::f2a_cube_ffi::pairmap::for_each_owner_key(pm, member, err, |key| {
            note_push(c, key, member, err)
        })
    }
}

/// C-ABI export for `sift_scope_row_hit_cmp`.
///
/// # Safety
/// `a` and `b` must point to valid `SiftScopeRowHitC`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_row_hit_cmp(a: *const c_void, b: *const c_void) -> i32 {
    // SAFETY: valid pointers.
    unsafe {
        crate::f2a_cube_ffi::cmp_c_ptrs::<SiftScopeRowHitC>(a, b, |x, y| {
            x.member
                .cmp(&y.member)
                .then_with(|| x.granule.cmp(&y.granule))
        })
    }
}

/// C-ABI export for `sift_scope_member_lower`.
///
/// # Safety
/// `v` must point to `n` elements of `size` bytes each, each starting with `i64`.
pub unsafe extern "C" fn sift_scope_member_lower(
    v: *const c_void,
    size: usize,
    mut n: u32,
    member: i64,
) -> u32 {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_dirty(2) };
    let mut lo = 0u32;
    let base = v.cast::<u8>();
    while lo < n {
        let mid = lo + (n - lo) / 2;
        // SAFETY: reads leading `i64` of element `mid`.
        let val = unsafe { ptr::read_unaligned(base.add((mid as usize) * size).cast::<i64>()) };
        if val < member {
            lo = mid + 1;
        } else {
            n = mid;
        }
    }
    lo
}

/// FFI entrypoint for `sift_scope_held_granules`.
///
/// # Safety
/// `held`, `dirty`, `off`, and `res_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_held_granules(
    held: *const SiftScopeRowHitsC,
    dirty: *const SiftScopeDirtyC,
    n: u32,
    off: *mut *mut u32,
    res_out: *mut *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_dirty(3) };
    // SAFETY: `held` is valid.
    let hr = unsafe { &*held };
    let mut kg: Vec<u64> = Vec::new();
    for k in 0..n {
        // SAFETY: `k < n`.
        let dk = unsafe { &*dirty.add(k as usize) };
        for i in 0..(dk.nheld as usize) {
            // SAFETY: `i < dk.nheld`.
            let hm = unsafe { *dk.held.add(i) };
            // SAFETY: binary search over `hr.v`.
            let mut j = unsafe {
                sift_scope_member_lower(
                    hr.v.cast::<c_void>(),
                    size_of::<SiftScopeRowHitC>(),
                    hr.n,
                    hm,
                )
            };
            while j < hr.n {
                // SAFETY: `j < hr.n`.
                let hit = unsafe { &*hr.v.add(j as usize) };
                if hit.member != hm {
                    break;
                }
                kg.push((u64::from(k) << 32) | u64::from(hit.granule));
                j += 1;
            }
        }
    }
    kg.sort_unstable();
    kg.dedup();
    // SAFETY: allocates output arrays in PG context.
    let out = unsafe { palloc(kg.len().max(1) * size_of::<u32>(), false) }.cast::<u32>();
    // SAFETY: allocates zeroed offset array.
    let off_p = unsafe { palloc(((n as usize) + 1) * size_of::<u32>(), true) }.cast::<u32>();
    for (w, &val) in kg.iter().enumerate() {
        // SAFETY: `w < kg.len()`.
        unsafe {
            *out.add(w) = val as u32;
            *off_p.add(((val >> 32) as usize) + 1) += 1;
        }
    }
    for k in 0..(n as usize) {
        // SAFETY: prefix sum over `off_p[0..=n]`.
        unsafe { *off_p.add(k + 1) += *off_p.add(k) };
    }
    // SAFETY: writes outputs.
    unsafe {
        *off = off_p;
        *res_out = out;
    }
    SiftStatus::Ok
}

fn take_key(v: &[SiftScopeMemberKeyC], i: &mut usize, key: i64, out: *mut i64) -> u32 {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_dirty(4) };
    let mut n = 0u32;
    while *i < v.len() && v[*i].key == key {
        let mem = v[*i].member;
        let dup = n > 0 && {
            // SAFETY: `n - 1` is initialized.
            unsafe { *out.add((n - 1) as usize) == mem }
        };
        if !dup {
            // SAFETY: caller allocated space for all entries.
            unsafe { *out.add(n as usize) = mem };
            n += 1;
        }
        *i += 1;
    }
    n
}

/// FFI entrypoint for `sift_scope_dirty_rows`.
///
/// # Safety
/// `old`, `pm`, `members`, `held`, `out`, and `n_out` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_dirty_rows(
    old: *const SiftScopeMetaC,
    pm: *mut SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    held: *const SiftScopeRowHitC,
    nh: u32,
    whole: bool,
    out: *mut *mut SiftScopeDirtyC,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_dirty(6) };
    // SAFETY: `old` is valid.
    let oldr = unsafe { &*old };
    let mut sorted = if nm > 0 && !members.is_null() {
        // SAFETY: `members` has `nm` elements.
        unsafe { core::slice::from_raw_parts(members, nm as usize) }.to_vec()
    } else {
        Vec::new()
    };
    sorted.sort_unstable();

    let mut c: Vec<SiftScopeMemberKeyC> = Vec::with_capacity(64);
    let mut h: Vec<SiftScopeMemberKeyC> = Vec::with_capacity(16);

    // SAFETY: records phase visit for `note_edited`.
    unsafe { sift_f2a_phase_visit_dirty(1) };
    if oldr.pair_ckpt_v2.len > 0 || oldr.member_keys.len > 0 {
        let mut exact_mult = false;
        // SAFETY: checks exactness.
        crate::try_status!(unsafe {
            sift_rs_f2a_scope_member_keys_exact(old.cast::<c_void>(), &mut exact_mult, err)
        });
        for &m_id in &sorted {
            // SAFETY: records pair changes for `m_id`.
            crate::try_status!(unsafe {
                note_pair_changes(old, pm, m_id, exact_mult, &mut c, err)
            });
        }
    } else {
        for k in 0..oldr.hdr.nkeys {
            let mut root = SiftScopeL2RootC::default();
            // SAFETY: reads root `k`.
            crate::try_status!(unsafe {
                sift_f2a_scope_root_at(old.cast::<c_void>(), k, &mut root, err)
            });
            for v in 0..root.l1_count {
                // SAFETY: reads L1 node.
                let nd1 = match unsafe {
                    crate::f2a_cube_ffi::scope_node_at_val(
                        old.cast::<c_void>(),
                        root.l1_first + v,
                        err,
                    )
                } {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                let mut j = sorted.partition_point(|&x| x < nd1.member_lo);
                while j < sorted.len() && sorted[j] <= nd1.member_hi {
                    let mut has = false;
                    // SAFETY: checks member presence.
                    crate::try_status!(unsafe {
                        sift_rs_f2a_scope_node_has_member(old, &nd1, sorted[j], &mut has, err)
                    });
                    if has {
                        crate::try_status!(note_push(&mut c, root.scope_key, sorted[j], err));
                    }
                    j += 1;
                }
            }
        }
        for &m_id in &sorted {
            // SAFETY: records current owners.
            crate::try_status!(unsafe { note_owners(pm, m_id, &mut c, err) });
        }
    }

    let nedited = c.len();
    for i in 0..(nh as usize) {
        // SAFETY: `i < nh`.
        let cur_m = unsafe { (*held.add(i)).member };
        let dup = i > 0 && {
            // SAFETY: `i - 1 < nh`.
            unsafe { (*held.add(i - 1)).member == cur_m }
        };
        if !dup {
            // SAFETY: records current owners of held member.
            crate::try_status!(unsafe { note_owners(pm, cur_m, &mut h, err) });
        }
    }
    if whole {
        for item in &h {
            crate::try_status!(note_push(&mut c, item.key, item.member, err));
        }
    }

    // SAFETY: records phase visit for `noted_dirty`.
    unsafe { sift_f2a_phase_visit_dirty(5) };
    let total = (c.len() + h.len()).max(1);
    // SAFETY: allocates PG-owned result arrays.
    let dd =
        unsafe { palloc(total * size_of::<SiftScopeDirtyC>(), false) }.cast::<SiftScopeDirtyC>();
    // SAFETY: allocates PG-owned member backing array.
    let mem = unsafe { palloc(total * size_of::<i64>(), false) }.cast::<i64>();
    let mut edited: Vec<i64> = c[..nedited].iter().map(|x| x.key).collect();
    edited.sort_unstable();
    c.sort_unstable_by(|a, b| a.key.cmp(&b.key).then_with(|| a.member.cmp(&b.member)));
    h.sort_unstable_by(|a, b| a.key.cmp(&b.key).then_with(|| a.member.cmp(&b.member)));

    let mut nd = 0usize;
    let mut i = 0usize;
    let mut j = 0usize;
    let mut u = 0usize;
    while i < c.len() || j < h.len() {
        let key = if j == h.len() || (i < c.len() && c[i].key < h[j].key) {
            c[i].key
        } else {
            h[j].key
        };
        let at = edited.partition_point(|&x| x < key);
        // SAFETY: writes member slices into `mem`.
        let nm_k = unsafe { take_key(&c, &mut i, key, mem.add(u)) };
        // SAFETY: computes pointer into `mem`.
        let m_ptr = unsafe { mem.add(u) };
        u += nm_k as usize;
        // SAFETY: writes held slices into `mem`.
        let nh_k = unsafe { take_key(&h, &mut j, key, mem.add(u)) };
        // SAFETY: computes pointer into `mem`.
        let h_ptr = unsafe { mem.add(u) };
        u += nh_k as usize;
        // SAFETY: `nd < total`.
        unsafe {
            *dd.add(nd) = SiftScopeDirtyC {
                key,
                members: m_ptr,
                nmembers: nm_k,
                held: h_ptr,
                nheld: nh_k,
                rows_only: at == edited.len() || edited[at] != key,
            };
        }
        nd += 1;
    }
    // SAFETY: writes outputs.
    unsafe {
        *out = dd;
        *n_out = nd as u32;
    }
    SiftStatus::Ok
}

/// Frees a heap-allocated `SiftKeyExclC` and nulls `*e`.
///
/// # Safety
/// `*e` must be null or a valid PG-allocated `SiftKeyExclC`.
pub(crate) unsafe fn key_excl_free(e: &mut *mut SiftKeyExclC) {
    if !(*e).is_null() {
        // SAFETY: `*e` is non-null and owned.
        unsafe {
            let ex = &mut **e;
            sift_scube_free(&mut ex.all);
            sift_syear_free(&mut ex.years);
            sift_smonth_free(&mut ex.months);
            sift_sday_free(&mut ex.days);
            pfree((*e).cast::<c_void>());
        }
        *e = ptr::null_mut();
    }
}

pub(crate) mod repair;
pub(crate) mod state;

pub use repair::*;
pub use state::*;

use state::{load_node_months, project_cube_to_shape};
