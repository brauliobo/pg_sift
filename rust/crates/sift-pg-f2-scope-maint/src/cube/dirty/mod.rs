use crate::f2::cube::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_L1_CELL_REL, SIFT_L1_MONTHS_FROM_DAYS, SIFT_L1_REL_OFF,
    SIFT_L2_CELL_REL, SIFT_L2_PART_LOCAL, SIFT_L2_REL_OFF, SIFT_SCOPE_NO_MONTH, SIFT_SLA_SKIP,
    SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_MULTISET, SIFT_SMETA_NULL_FILTERED, SiftCubeKeyPlanC,
    SiftKeyExclC, SiftKeyNodeRecC, SiftKeySubStateC, SiftMeasMaskC, SiftScopeCubeAccC,
    SiftScopeDayTableC, SiftScopeDimC, SiftScopeDirtyC, SiftScopeGroupExtC, SiftScopeGroupMC,
    SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeLeafAggC, SiftScopeMemberKeyC, SiftScopeMetaC,
    SiftScopeMonthCellC, SiftScopeMonthTableC, SiftScopePairMapC, SiftScopeRowHitC,
    SiftScopeRowHitsC, SiftScopeShapeC, SiftScopeSubLossC, sift_f2a_bytes_read,
    sift_f2a_dayblocks_unpack_key, sift_f2a_l2_month_dir_off, sift_f2a_phase_visit_dirty,
    sift_f2a_scope_excl_merge_key, sift_f2a_scope_key_cube, sift_f2a_scope_node_at,
    sift_f2a_scope_node_part_id, sift_f2a_scope_root_at,
};
use crate::f2::cube::cube::{
    scube_init_inner, scube_merge_inner, shape_equal_ref, sift_rs_f2a_smonth_merge,
    sift_rs_f2a_smonth_merge_cube, sift_scube_dset_append, sift_scube_dset_ids, sift_scube_free,
    sift_smonth_find, sift_smonth_free, sift_smonth_init,
};
use crate::f2::cube::cubewire::sift_rs_f2a_scube_read_bytes;
use crate::f2::cube::dayblock::{
    sift_rs_f2a_l1_days_read, sift_rs_f2a_l1_excl_read, sift_rs_f2a_scube_merge_leaves,
    sift_rs_f2a_sday_merge, sift_rs_f2a_smonth_from_days, sift_sday_free, sift_sday_init,
    sift_syear_free,
};
use crate::f2::cube::delta::need_all_mask;
use crate::f2::cube::dim::{sift_sdim_group_for, sift_sdim_search, sift_sdim_sort};
use crate::f2::cube::object::{sift_rs_f2a_scope_l1_base, sift_rs_f2a_scope_node_has_member};
use crate::f2::cube::pairmap::{spm_key_of_res, spm_next_res, spm_owners_res};
use crate::f2::cube::part_contrib_codec::load_cold;
use crate::f2::cube::route::{sift_rs_f2a_scope_member_keys, sift_rs_f2a_scope_member_keys_exact};
use crate::f2::cube::{palloc, pfree};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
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
    SiftMeasMaskC::from_wire(a.to_wire().or(b.to_wire()))
}
#[inline]
pub(crate) const fn mm_andnot(a: SiftMeasMaskC, b: SiftMeasMaskC) -> SiftMeasMaskC {
    SiftMeasMaskC::from_wire(a.to_wire().andnot(b.to_wire()))
}
#[inline]
pub(crate) const fn mm_any(m: SiftMeasMaskC) -> bool {
    m.to_wire().any()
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
    crate::f2::cube::join::meas_only_shape(s)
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
        let nbin = s.bin_meas.to_wire().popcount() as usize;
        sz += nbin * size_of::<crate::f2::cube::abi::SiftScopeGroupBinsC>();
    }
    sz
}
#[inline]
unsafe fn dim_rec(s: &SiftScopeShapeC, d: &SiftScopeDimC, i: u32) -> *mut c_char {
    unsafe {
        d.groups
            .add((i as usize) * shape_rec_size(s, u32::from(d.nk)))
    }
}
#[inline]
unsafe fn rec_m(rec: *mut c_char, nk: u32) -> *mut SiftScopeGroupMC {
    unsafe { rec.add(((nk as usize) + 1) * size_of::<i64>()) }.cast::<SiftScopeGroupMC>()
}
#[inline]
unsafe fn rec_ext(s: &SiftScopeShapeC, rec: *mut c_char, nk: u32) -> *mut SiftScopeGroupExtC {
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
) -> Result<(), sift_host::SiftError> {
    let max_entries = PG_MAX_ALLOC_SIZE / size_of::<SiftScopeMemberKeyC>();
    if v.len() >= max_entries {
        return Err(crate::err_of_hint(
            SiftStatus::ErrLimit,
            "too many edited scope memberships",
            "Reduce the number of scope keys per member.",
        ));
    }
    v.push(SiftScopeMemberKeyC { member, key });
    Ok(())
}
unsafe fn note_pair_changes(
    old: *const SiftScopeMetaC,
    pm: *const SiftScopePairMapC,
    member: i64,
    exact_mult: bool,
    c: &mut Vec<SiftScopeMemberKeyC>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let oldr = &*old;
        let keys = load_member_keys_vec(old, member)?;
        let keys: &[i64] = &keys;
        let mut it = crate::f2::cube::empty_owners();
        spm_owners_res(pm, member, &mut it)?;
        let (mut ord, mut more) = (0u32, false);
        spm_next_res(&mut it, &mut ord, &mut more)?;
        let (pmr, mut rest) = (&*pm, keys);
        while !rest.is_empty() || more {
            let now = if more {
                let mut kv = 0i64;
                spm_key_of_res(pmr, ord, &mut kv)?;
                kv
            } else {
                0
            };
            match rest.first() {
                None => {
                    note_push(c, now, member)?;
                    spm_next_res(&mut it, &mut ord, &mut more)?;
                }
                Some(&k) if more && now < k => {
                    note_push(c, now, member)?;
                    spm_next_res(&mut it, &mut ord, &mut more)?;
                }
                Some(&k) if !more || k < now => {
                    note_push(c, k, member)?;
                    rest = &rest[1..];
                }
                Some(_) => {
                    if !exact_mult && (oldr.hdr.flags & SIFT_SMETA_MULTISET) != 0 {
                        note_push(c, now, member)?;
                    }
                    rest = &rest[1..];
                    spm_next_res(&mut it, &mut ord, &mut more)?;
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn view_l1_node_span(
    old: *const SiftScopeMetaC,
    nd: *const SiftScopeL1NodeC,
    rel_off: u32,
    len: u32,
) -> Result<(*mut c_char, *const c_char), sift_host::SiftError> {
    unsafe {
        let mut l1b = 0u64;
        sift_rs_f2a_scope_l1_base(old, nd, &mut l1b)?;
        crate::f2::cube::bytes_view(
            ptr::from_ref(&(&*old).l1),
            l1b + u64::from(rel_off),
            u64::from(len),
        )
    }
}
pub(crate) unsafe fn load_member_keys_vec(
    old: *const SiftScopeMetaC,
    member: i64,
) -> Result<Vec<i64>, sift_host::SiftError> {
    unsafe {
        let mut local = [0i64; 16];
        let mut n = 0u32;
        sift_rs_f2a_scope_member_keys(old.cast(), member, local.as_mut_ptr(), 16, &mut n)?;
        if n <= 16 {
            return Ok(local[..n as usize].to_vec());
        }
        let mut big = vec![0i64; n as usize];
        let mut dummy = 0u32;
        sift_rs_f2a_scope_member_keys(old.cast(), member, big.as_mut_ptr(), n, &mut dummy)?;
        Ok(big)
    }
}
unsafe fn note_owners(
    pm: *const SiftScopePairMapC,
    member: i64,
    c: &mut Vec<SiftScopeMemberKeyC>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_dirty(0);
        crate::f2::cube::pairmap::for_each_owner_key(pm, member, |key| note_push(c, key, member))
    }
}
pub unsafe fn sift_scope_member_lower(v: *const c_void, size: usize, n: u32, member: i64) -> u32 {
    sift_f2a_phase_visit_dirty(2);
    let base = v.cast::<u8>();
    sift_host::sort::partition_point_usize(0, n as usize, |mid| {
        let val = unsafe { ptr::read_unaligned(base.add(mid * size).cast::<i64>()) };
        val < member
    }) as u32
}
pub unsafe fn sift_rs_f2a_scope_held_granules(
    held: *const SiftScopeRowHitsC,
    dirty: *const SiftScopeDirtyC,
    n: u32,
    off: &mut *mut u32,
    res_out: &mut *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_dirty(3);
        let hr = &*held;
        let mut kg: Vec<u64> = Vec::new();
        let dirty_s = sift_pg_base::guard::opt_slice(dirty, (n) as usize);
        for k in 0..n {
            let dk = &dirty_s[k as usize];
            for &hm in sift_pg_base::guard::opt_slice(dk.held, dk.nheld as usize) {
                let start =
                    sift_scope_member_lower(hr.v.cast(), size_of::<SiftScopeRowHitC>(), hr.n, hm);
                for hit in sift_pg_base::guard::opt_slice(hr.v, hr.n as usize)[start as usize..]
                    .iter()
                    .take_while(|hit| hit.member == hm)
                {
                    kg.push((u64::from(k) << 32) | u64::from(hit.granule));
                }
            }
        }
        kg.sort_unstable();
        kg.dedup();
        let out = palloc(kg.len().max(1) * size_of::<u32>(), false).cast::<u32>();
        let off_p = palloc(((n as usize) + 1) * size_of::<u32>(), true).cast::<u32>();
        let offsets = sift_pg_base::guard::opt_slice_mut(off_p, n as usize + 1);
        for (w, &val) in kg.iter().enumerate() {
            out.add(w).write(val as u32);
            offsets[(val >> 32) as usize + 1] += 1;
        }
        for k in 0..(n as usize) {
            offsets[k + 1] += offsets[k];
        }
        *off = off_p;
        *res_out = out;
        Ok(())
    }
}
fn take_key(
    v: &[SiftScopeMemberKeyC],
    i: &mut usize,
    key: i64,
    out: &mut [core::mem::MaybeUninit<i64>],
) -> u32 {
    {
        sift_f2a_phase_visit_dirty(4);
        let mut n = 0u32;
        let mut previous = None;
        while *i < v.len() && v[*i].key == key {
            let mem = v[*i].member;
            if previous != Some(mem) {
                out[n as usize].write(mem);
                previous = Some(mem);
                n += 1;
            }
            *i += 1;
        }
        n
    }
}
pub(crate) unsafe fn sift_rs_f2a_scope_dirty_rows(
    old: *const SiftScopeMetaC,
    pm: *mut SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    held: *const SiftScopeRowHitC,
    nh: u32,
    whole: bool,
    out: *mut *mut SiftScopeDirtyC,
    n_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_dirty(6);
        let oldr = &*old;
        let mut sorted = if nm > 0 && !members.is_null() {
            sift_pg_base::guard::opt_slice(members, nm as usize).to_vec()
        } else {
            Vec::new()
        };
        sorted.sort_unstable();
        let mut c: Vec<SiftScopeMemberKeyC> = Vec::with_capacity(64);
        let mut h: Vec<SiftScopeMemberKeyC> = Vec::with_capacity(16);
        sift_f2a_phase_visit_dirty(1);
        if oldr.pair_ckpt_v2.len > 0 || oldr.member_keys.len > 0 {
            let mut exact_mult = false;
            sift_rs_f2a_scope_member_keys_exact(old.cast(), &mut exact_mult)?;
            for &m_id in &sorted {
                note_pair_changes(old, pm, m_id, exact_mult, &mut c)?;
            }
        } else {
            for k in 0..oldr.hdr.nkeys {
                let mut root = SiftScopeL2RootC::default();
                sift_f2a_scope_root_at(old, k, &mut root)?;
                for v in 0..root.l1_count {
                    let nd1 = crate::f2::cube::scope_node_at_val(old, root.l1_first + v)?;
                    let j = sorted.partition_point(|&x| x < nd1.member_lo);
                    for &member in sorted[j..].iter().take_while(|&&x| x <= nd1.member_hi) {
                        let mut has = false;
                        sift_rs_f2a_scope_node_has_member(old, &nd1, member, &mut has)?;
                        if has {
                            note_push(&mut c, root.scope_key, member)?;
                        }
                    }
                }
            }
            for &m_id in &sorted {
                note_owners(pm, m_id, &mut c)?;
            }
        }
        let nedited = c.len();
        for i in 0..(nh as usize) {
            let cur_m = sift_pg_base::guard::opt_slice(held, nh as usize)[i].member;
            let dup = i > 0 && {
                sift_pg_base::guard::opt_slice(held, nh as usize)[i - 1].member == cur_m
            };
            if !dup {
                note_owners(pm, cur_m, &mut h)?;
            }
        }
        if whole {
            for item in &h {
                note_push(&mut c, item.key, item.member)?;
            }
        }
        sift_f2a_phase_visit_dirty(5);
        let total = (c.len() + h.len()).max(1);
        let dd = palloc(total * size_of::<SiftScopeDirtyC>(), false).cast::<SiftScopeDirtyC>();
        let mem = palloc(total * size_of::<i64>(), false).cast::<i64>();
        let slots = mem.cast::<core::mem::MaybeUninit<i64>>();
        let slots = sift_pg_base::guard::opt_slice_mut(slots, total);
        let mut edited: Vec<i64> = c[..nedited].iter().map(|x| x.key).collect();
        edited.sort_unstable();
        sift_host::sort::sort_unstable_by(&mut c[..], &mut |a, b| {
            a.key.cmp(&b.key).then_with(|| a.member.cmp(&b.member))
        });
        sift_host::sort::sort_unstable_by(&mut h[..], &mut |a, b| {
            a.key.cmp(&b.key).then_with(|| a.member.cmp(&b.member))
        });
        let (mut nd, mut i, mut j, mut u) = (0usize, 0usize, 0usize, 0usize);
        loop {
            if i >= c.len() && j >= h.len() {
                break;
            }
            let key = if j == h.len() || (i < c.len() && c[i].key < h[j].key) {
                c[i].key
            } else {
                h[j].key
            };
            let at = edited.partition_point(|&x| x < key);
            let nm_k = take_key(&c, &mut i, key, &mut slots[u..]);
            let m_ptr = mem.add(u);
            u += nm_k as usize;
            let nh_k = take_key(&h, &mut j, key, &mut slots[u..]);
            let h_ptr = mem.add(u);
            u += nh_k as usize;
            dd.add(nd).write(SiftScopeDirtyC {
                key,
                members: m_ptr,
                nmembers: nm_k,
                held: h_ptr,
                nheld: nh_k,
                rows_only: at == edited.len() || edited[at] != key,
            });
            nd += 1;
        }
        *out = dd;
        *n_out = nd as u32;
        Ok(())
    }
}
pub(crate) unsafe fn key_excl_free(e: &mut *mut SiftKeyExclC) {
    if !e.is_null() {
        unsafe {
            let ex = &mut **e;
            sift_scube_free(&mut ex.all);
            sift_syear_free(&mut ex.years);
            sift_smonth_free(&mut ex.months);
            sift_sday_free(&mut ex.days);
            pfree(*e);
        }
        *e = ptr::null_mut();
    }
}
pub(crate) mod repair;
pub(crate) mod state;
pub use repair::*;
pub use state::*;
use state::{load_node_months, project_cube_to_shape};
