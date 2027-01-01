use crate::cube::object::node_at;
use crate::f2::cube::abi::{
    SIFT_L1_FULL_SHAPE, SIFT_L1_HAS_BLOOM, SIFT_L1_HAS_MONTHS, SIFT_L1_MONTHS_FROM_DAYS, SIFT_L1_REL_OFF,
    SIFT_L2_CELL_REL, SIFT_L2_PART_LOCAL, SIFT_L2_REL_OFF, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_NO_MONTH,
    SIFT_SMETA_DUAL_EXCL, SiftJoinSrcC, SiftKeyExclC, SiftScopeCubeAccC, SiftScopeDayBlockEntryC, SiftScopeDayTableC,
    SiftScopeExclFooterC, SiftScopeExclKeyC, SiftScopeExclMonthCellC, SiftScopeGranRefC, SiftScopeL1NodeC,
    SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthCellC, SiftScopeMonthTableC, SiftScopeShapeC,
    sift_f2a_l2_month_dir_off, sift_f2a_phase_visit_join_coal, sift_f2a_put_refs, sift_f2a_scope_key_cube,
    sift_f2a_scope_write_months_ex, sift_f2a_spec_join_info,
};
use crate::f2::cube::cube::{
    scube_merge_inner, shape_equal_ref, sift_rs_f2a_smonth_merge, sift_rs_f2a_smonth_merge_cube, sift_scube_free,
};
use crate::f2::cube::cubewire::sift_rs_f2a_scube_write_ex;
use crate::f2::cube::dayblock::{
    sift_rs_f2a_dayblock_unpack_to_table, sift_rs_f2a_l1_days_write, sift_rs_f2a_l1_excl_write, sift_rs_f2a_sday_merge,
    sift_test_scope_force_dense,
};
use crate::f2::cube::delta::need_all_mask;
use crate::f2::cube::dirty::mm_any;
use crate::f2::cube::object::{sift_bloom_add, sift_bloom_blocks, sift_rs_f2a_scope_root_ordinal};
use crate::f2::cube::part_contrib::sift_rs_f2a_scope_node_part_id;
use crate::f2::cube::part_contrib_codec::load_cold_opts;

use core::mem::size_of;

use sift_abi::SiftStatus;

use sift_pg_base::pg::PgBytes;
pub(crate) mod merge_l2;
use crate::f2::consts::SIFT_SCOPE_L1_MIN;
pub(crate) use merge_l2::sift_rs_f2a_join_merge_l2_sources;
const SIFT_SCOPE_EXACT_MEMBERS: u32 = 32;
const L1_JOIN_MEMBERS_CAP: u32 = 4096;
use crate::f2::cube::common::{SIFT_COAL_MEM_BLOOM, SIFT_COAL_MEM_EXACT, SIFT_COAL_MEM_RANGE};
use crate::f2::cube::join::block_fits;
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
fn bloom_popcount(bits: &[u8]) -> u64 {
    sift_f2a_phase_visit_join_coal(0);
    bits.iter().map(|b| u64::from(b.count_ones())).sum()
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
pub(crate) unsafe fn sift_rs_f2a_l1_encode_full_ex(
    blk: &mut PgBytes<'_>,
    d: &mut SiftScopeL1NodeC,
    refs: &[SiftScopeGranRefC],
    members: &[i64],
    raw_bloom: &[u8],
    all: &SiftScopeCubeAccC,
    months: &SiftScopeMonthTableC,
    days: &mut SiftScopeDayTableC,
    excl: Option<(&SiftScopeCubeAccC, &mut SiftScopeMonthTableC, &mut SiftScopeDayTableC)>,
    top2_min_rows: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_join_coal(1);
        let (dr, ar, mr) = (&mut *d, &*all, &*months);
        let nrefs = refs.len() as u32;
        let nmembers = members.len() as u32;
        let raw_bloom_len = raw_bloom.len() as u32;
        dr.nrefs = nrefs as u16;
        dr.row_count = ar.row_count;
        dr.time_min = if ar.has_time { ar.time_min } else { 0 };
        dr.time_max = if ar.has_time { ar.time_max } else { 0 };
        dr.ref_off = blk.len() as u32;
        sift_f2a_put_refs(blk, refs.as_ptr(), nrefs)?;
        dr.ref_len = blk.len() as u32 - dr.ref_off;
        if !members.is_empty() {
            dr.member_count = nmembers;
            if nmembers <= SIFT_SCOPE_EXACT_MEMBERS {
                dr.bloom_off = blk.len() as u32;
                let bytes_len = (nmembers as usize) * size_of::<i64>();
                let slice = sift_pg_base::guard::opt_slice(members.as_ptr().cast::<u8>(), bytes_len);
                blk.append(slice)?;
                dr.bloom_len = bytes_len as u32;
            } else if nmembers <= L1_JOIN_MEMBERS_CAP {
                let nb = sift_bloom_blocks(nmembers);
                let blen = (nb as usize) * 32;
                let mut bits = vec![0u8; blen];
                dr.bloom_off = blk.len() as u32;
                for &mem in members {
                    sift_bloom_add(&mut bits, mem);
                }
                blk.append(&bits)?;
                dr.bloom_len = blen as u32;
                dr.flags |= SIFT_L1_HAS_BLOOM;
            }
        } else if !raw_bloom.is_empty() {
            if !raw_bloom_len.is_multiple_of(32) {
                return Err(crate::err_of(SiftStatus::ErrInvariant, "scope join: invalid coalesced bloom length"));
            }
            dr.bloom_off = blk.len() as u32;
            blk.append(raw_bloom)?;
            dr.bloom_len = raw_bloom_len;
            dr.flags |= SIFT_L1_HAS_BLOOM;
        }
        dr.all_cube_off = blk.len() as u32;
        sift_rs_f2a_scube_write_ex(blk, ar, None, top2_min_rows)?;
        dr.all_cube_len = blk.len() as u32 - dr.all_cube_off;
        if mr.n > u32::from(u16::MAX) {
            return Err(crate::err_of_hint(
                SiftStatus::ErrLimit,
                "scope level-1 month count exceeds 65535 limit",
                "Narrow the timestamp range per scope key.",
            ));
        }
        let mut months_from_days = false;
        let force_dense = sift_test_scope_force_dense.load(core::sync::atomic::Ordering::Relaxed);
        if !force_dense
            && mr.n > 0
            && ar.shape.ndims == 0
            && ar.shape.nrollups == 0
            && ar.shape.ndsets == 0
            && ar.row_count <= u64::from(u32::MAX)
        {
            let dyr = &*days;
            let m0_sh = &(&*mr.e).cube.shape;
            if dyr.n > 0 && !mm_any(dyr.shape.float_meas) && shape_equal_ref(&dyr.shape, m0_sh) {
                let mut drows = 0u64;
                let mut mrows = 0u64;
                let mut shape_ok = true;
                for de in dyr.entries() {
                    drows += de.row_count;
                }
                let e_s = sift_pg_base::guard::opt_slice(mr.e, mr.n as usize);
                for i in 0..(mr.n as usize) {
                    let mc = &e_s[i].cube;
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
                sift_f2a_scope_write_months_ex(
                    blk,
                    &*months,
                    dr.all_cube_off,
                    dr.all_cube_len,
                    None,
                    top2_min_rows,
                    &mut mdoff,
                )?;
                dr.month_dir_off = mdoff;
            }
        }
        if days.n > 0 {
            dr.day_off = blk.len() as u32;
            sift_rs_f2a_l1_days_write(days, blk)?;
            dr.day_len = blk.len() as u32 - dr.day_off;
        }
        if let Some((excl_all, excl_months, excl_days)) = excl {
            dr.excl_off = blk.len() as u32;
            sift_rs_f2a_l1_excl_write(excl_all, excl_months, excl_days, blk)?;
            dr.excl_len = blk.len() as u32 - dr.excl_off;
        }
        Ok(())
    }
}
pub fn sift_join_coalescible_state(
    amode: u32,
    arefs: u32,
    abloom_len: u32,
    amembers: u64,
    br: &SiftScopeL1NodeC,
) -> bool {
    let bmode = node_mem_mode(br);
    if (br.flags & SIFT_L1_FULL_SHAPE) != 0 {
        return false;
    }
    if arefs + u32::from(br.nrefs) > SIFT_SCOPE_L1_CAP as u32 {
        return false;
    }
    if arefs >= SIFT_SCOPE_L1_MIN as u32 && u32::from(br.nrefs) >= SIFT_SCOPE_L1_MIN as u32 {
        return false;
    }
    if arefs < SIFT_SCOPE_L1_MIN as u32 && u32::from(br.nrefs) < SIFT_SCOPE_L1_MIN as u32 {
        return true;
    }
    if amode == SIFT_COAL_MEM_RANGE {
        return if arefs >= SIFT_SCOPE_L1_MIN as u32 { true } else { bmode == SIFT_COAL_MEM_RANGE };
    }
    if amode == SIFT_COAL_MEM_EXACT && bmode == SIFT_COAL_MEM_EXACT {
        return true;
    }
    if amode == SIFT_COAL_MEM_BLOOM && bmode == SIFT_COAL_MEM_BLOOM {
        return abloom_len == br.bloom_len && bloom_fits_density(amembers + u64::from(br.member_count), abloom_len);
    }
    if amode == SIFT_COAL_MEM_BLOOM && bmode == SIFT_COAL_MEM_EXACT {
        return bloom_fits_density(amembers + u64::from(br.bloom_len / 8), abloom_len);
    }
    if amode == SIFT_COAL_MEM_EXACT && bmode == SIFT_COAL_MEM_BLOOM {
        return bloom_fits_density(amembers + u64::from(br.member_count), br.bloom_len);
    }
    false
}
pub fn sift_join_coalescible_pair(a: &SiftScopeL1NodeC, b: &SiftScopeL1NodeC) -> bool {
    let (ar, br) = (&*a, &*b);
    if ((ar.flags | br.flags) & SIFT_L1_FULL_SHAPE) != 0 {
        return false;
    }
    let amode = node_mem_mode(ar);
    let amem = if amode == SIFT_COAL_MEM_EXACT { u64::from(ar.bloom_len / 8) } else { u64::from(ar.member_count) };
    sift_join_coalescible_state(amode, u32::from(ar.nrefs), ar.bloom_len, amem, b)
}
pub fn sift_join_bloom_pair_candidate(amode: u32, arefs: u32, abloom_len: u32, b: &SiftScopeL1NodeC) -> bool {
    let br = &*b;
    if (br.flags & SIFT_L1_FULL_SHAPE) != 0 {
        return false;
    }
    if arefs + u32::from(br.nrefs) > SIFT_SCOPE_L1_CAP as u32 {
        return false;
    }
    if arefs >= SIFT_SCOPE_L1_MIN as u32 && u32::from(br.nrefs) >= SIFT_SCOPE_L1_MIN as u32 {
        return false;
    }
    amode == SIFT_COAL_MEM_BLOOM
        && node_mem_mode(br) == SIFT_COAL_MEM_BLOOM
        && abloom_len >= 32
        && abloom_len.is_multiple_of(32)
        && abloom_len == br.bloom_len
}
pub(crate) fn filter_bytes<'a>(nd: &SiftScopeL1NodeC, blk: &'a [u8]) -> Result<&'a [u8], sift_host::SiftError> {
    let base = if nd.flags & SIFT_L1_REL_OFF != 0 { 0 } else { nd.ref_off };
    if !block_fits(base, blk.len() as u32, nd.bloom_off, nd.bloom_len) {
        return Err(crate::err_of(SiftStatus::ErrInvariant, "scope join: level-1 member filter outside block"));
    }
    let start = (nd.bloom_off - base) as usize;
    Ok(&blk[start..start + nd.bloom_len as usize])
}
pub(crate) fn sift_rs_f2a_join_bloom_union_fits(
    a: &[u8],
    nd: &SiftScopeL1NodeC,
    blk: &[u8],
    ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *ok = false;
    if !a.is_empty() && nd.bloom_len as usize == a.len() && node_mem_mode(nd) == SIFT_COAL_MEM_BLOOM {
        let b = filter_bytes(nd, blk)?;
        sift_f2a_phase_visit_join_coal(0);
        let pop = a.iter().zip(b).map(|(x, y)| u64::from((x | y).count_ones())).sum();
        *ok = bloom_pop_fits(pop, nd.bloom_len);
    }
    Ok(())
}
pub(crate) fn sift_rs_f2a_join_bloom_nodes_fit(
    a: &SiftScopeL1NodeC,
    ablk: &[u8],
    b: &SiftScopeL1NodeC,
    bblk: &[u8],
    ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    if node_mem_mode(a) != SIFT_COAL_MEM_BLOOM {
        *ok = false;
        return Ok(());
    }
    sift_rs_f2a_join_bloom_union_fits(filter_bytes(a, ablk)?, b, bblk, ok)
}
pub unsafe fn sift_rs_f2a_join_key_has_coalescible(
    m: &SiftScopeMetaC,
    root: Option<&SiftScopeL2RootC>,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        let Some(root) = root else {
            return Ok(());
        };
        let rr = &*root;
        if rr.l1_count <= 1 {
            return Ok(());
        }
        let mut prev = node_at(m, rr.l1_first)?;
        for i in 1..rr.l1_count {
            let cur = node_at(m, rr.l1_first + i)?;
            if sift_join_coalescible_pair(&prev, &cur) {
                let mut p0 = 0u64;
                let mut p1 = 0u64;
                sift_rs_f2a_scope_node_part_id(m, Some(&prev), &mut p0)?;
                sift_rs_f2a_scope_node_part_id(m, Some(&cur), &mut p1)?;
                if p0 == p1 {
                    *ok_out = true;
                    return Ok(());
                }
            }
            prev = cur;
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
pub(crate) enum Members {
    #[default]
    Empty,
    Exact(Vec<i64>),
    Bloom(Vec<u8>, u64),
    Range,
}
impl Members {
    pub(crate) fn summary(&self) -> (u32, &[u8], u64) {
        match self {
            Self::Exact(ids) => (SIFT_COAL_MEM_EXACT, &[], ids.len() as u64),
            Self::Bloom(bits, count) => (SIFT_COAL_MEM_BLOOM, bits, *count),
            _ => (SIFT_COAL_MEM_RANGE, &[], 0),
        }
    }
    pub(crate) fn encoded(&mut self) -> (&[i64], &[u8]) {
        match self {
            Self::Exact(ids) => {
                ids.sort_unstable();
                ids.dedup();
                (ids, &[])
            }
            Self::Bloom(bits, _) => (&[], bits),
            _ => (&[], &[]),
        }
    }
    pub(crate) fn fold(&mut self, nd: &SiftScopeL1NodeC, blk: &[u8]) -> Result<(), sift_host::SiftError> {
        let mode = node_mem_mode(nd);
        if mode == SIFT_COAL_MEM_RANGE {
            *self = Self::Range;
            return Ok(());
        }
        let src = filter_bytes(nd, blk)?;
        let count = u64::from(nd.member_count);
        let (words, tail) = src.as_chunks::<8>();
        if (mode == SIFT_COAL_MEM_EXACT && !tail.is_empty())
            || (mode == SIFT_COAL_MEM_BLOOM && !src.len().is_multiple_of(32))
        {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope join: invalid member filter length"));
        }
        let exact = words.iter().copied().map(i64::from_ne_bytes);
        let mut first = false;
        match self {
            Self::Range => return Ok(()),
            Self::Empty if mode == SIFT_COAL_MEM_EXACT => {
                *self = Self::Exact(exact.collect());
                return Ok(());
            }
            Self::Empty => {
                *self = Self::Bloom(src.to_vec(), count);
                first = true;
            }
            Self::Exact(ids) if mode == SIFT_COAL_MEM_EXACT => {
                ids.extend(exact);
                return Ok(());
            }
            Self::Exact(ids) => {
                let mut bits = src.to_vec();
                for &id in ids.iter() {
                    unsafe { sift_bloom_add(&mut bits, id) }
                }
                *self = Self::Bloom(bits, ids.len() as u64 + count);
            }
            Self::Bloom(bits, n) if mode == SIFT_COAL_MEM_EXACT => {
                for id in exact {
                    unsafe { sift_bloom_add(bits, id) }
                }
                *n += words.len() as u64;
            }
            Self::Bloom(bits, n) if bits.len() == src.len() => {
                for (dst, b) in bits.iter_mut().zip(src) {
                    *dst |= b;
                }
                *n += count;
            }
            Self::Bloom(..) => {
                *self = Self::Range;
                return Ok(());
            }
        }
        if let Self::Bloom(bits, n) = self {
            let pop = bloom_popcount(bits);
            let len = bits.len() as u32;
            if first || bloom_pop_fits(pop, len) {
                *n = (*n).min(bloom_est_members(pop, len));
            } else {
                *self = Self::Range;
            }
        }
        Ok(())
    }
}
