use crate::cube::abi::Section;
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::{
    SEC_SCOPE_ABSORBED, SEC_SCOPE_BASE_BINS, SEC_SCOPE_DAYBLOCKS, SEC_SCOPE_DICT, SEC_SCOPE_DIMS_META,
    SEC_SCOPE_ENT_ROUTE, SEC_SCOPE_ENTITY_MONTH, SEC_SCOPE_EXCL, SEC_SCOPE_HDR, SEC_SCOPE_KEYDIR, SEC_SCOPE_L0_SLICE,
    SEC_SCOPE_L1, SEC_SCOPE_L2, SEC_SCOPE_L2_YEAR, SEC_SCOPE_LIST_CUBE, SEC_SCOPE_LIST_MEAS, SEC_SCOPE_MAP_MEAS,
    SEC_SCOPE_MEMBER_LIST_CUBE, SEC_SCOPE_MEMBER_POSTINGS, SEC_SCOPE_MONTHMAP, SEC_SCOPE_PAIR_CKPT_V2,
    SEC_SCOPE_PART_CONTRIB, SEC_SCOPE_TOPK, SIFT_L1_CELL_REL, SIFT_L1_REL_OFF, SIFT_L2_CELL_REL, SIFT_L2_HAS_MONTHMAP,
    SIFT_L2_REL_OFF, SIFT_SCOPE_KEY_BLOCK, SIFT_SCOPE_META_VER, SIFT_SCOPE_META_VER_V3, SIFT_SCOPE_SECTIONS_CAP,
    SIFT_SEC_FOOTER_OFF64, SIFT_SMETA_DICT64, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_ENTITY_MONTH, SIFT_SMETA_L0_OFF64,
    SIFT_SMETA_L1_OFF64, SIFT_SMETA_LIST_MEAS, SIFT_SMETA_MAP_MEAS, SIFT_SMETA_META_MAGIC, SIFT_SMETA_NATIVE_V3,
    SIFT_SMETA_OFF64, SIFT_SMETA_PART_ALIGNED, SIFT_SMETA_TOPK_DELTA, SIFT_SMETA_TOPK_WIDE, SIFT_SMETA_VAR_TOPK,
    SIFT_TOPK_COMPACT_GRANS, SiftEmitC, SiftKeyNodeRecC, SiftKeyRecC, SiftOptWritersC, SiftScopeCubeAccC,
    SiftScopeDictC, SiftScopeDimDescC, SiftScopeDimsMetaHdrC, SiftScopeGranRefC, SiftScopeL0SliceEntryC,
    SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMetaHeaderC, SiftScopeMonthCellC,
    SiftScopeMonthTableC, SiftScopePartMapEntryC, SiftScopeRollupDefC, SiftScopeSecEntryC, SiftScopeSectionC,
    SiftScopeTrailerC, sift_f2a_base_bins_write, sift_f2a_list_meas_write, sift_f2a_map_meas_write,
    sift_f2a_part_source_info, sift_f2a_part_source_write, sift_f2a_phase_visit_emit,
};
use crate::f2::cube::absorbed::sift_rs_f2a_scope_absorbed_write;
use crate::f2::cube::cube::sift_smonth_sort;
use crate::f2::cube::cubewire::{sift_rs_f2a_scube_write, sift_rs_f2a_scube_write_ex};
use crate::f2::cube::dayblock_emit::{sift_rs_f2a_emit_dayblocks, sift_rs_f2a_emit_excl, sift_rs_f2a_emit_years};
use crate::f2::cube::native_v3::{sift_rs_f2a_v3_emit_part_cubes, sift_rs_f2a_v3_emit_part_dir};
use crate::f2::cube::opt_stream::{emit_opt_streams, sift_rs_f2a_opt_rebind_cube};
use crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_write_pairs;
use crate::f2::cube::ring_io::sift_rs_f2a_scope_topk_write;
use crate::f2::cube::route_parts::{
    sift_rs_f2a_ent_route_delta_merge, sift_rs_f2a_ent_route_union, sift_rs_f2a_ent_route_write_parts,
};
use crate::f2::cube::topk::sift_hdr_rings;
use crate::f2::cube::wire::{put_var, wire_zig};
use crate::f2::cube::{align8_u64, pfree};
use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::PgBytes;
use sift_pg_f2_storage::host::record_bytes;
pub(crate) mod object_out;
pub mod sections;
pub(crate) mod tail;
pub(crate) use object_out::sift_rs_f2a_emit_l2_root;
pub(crate) use sections::{
    compute_l1_dayindex_entry, sift_emit_end_section, sift_emit_parts, sift_emit_relocate_l1_node,
    sift_rs_f2a_emit_begin_section, sift_rs_f2a_emit_block, sift_rs_f2a_emit_l0_section, sift_rs_f2a_emit_l1_node,
    sift_rs_f2a_scope_stream_range,
};
pub(crate) use tail::sift_rs_f2a_emit_tail_sections;
const L0_EMIT_BATCH: usize = 64;
const L0_UNTIMED_BYTES: usize = 16;
#[inline]
pub(crate) const fn scope_l0_entry_bytes(untimed: bool) -> usize {
    if untimed { L0_UNTIMED_BYTES } else { size_of::<SiftScopeL0SliceEntryC>() }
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
pub(crate) const fn bytes_fit(s: Section<'_>, off: u64, len: u64) -> bool {
    off <= s.len() && len <= s.len() - off
}
pub(crate) fn sift_block_end(nr: &SiftScopeL1NodeC) -> u64 {
    if nr.excl_len > 0 {
        return u64::from(nr.excl_off) + u64::from(nr.excl_len);
    }
    if nr.day_len > 0 {
        return u64::from(nr.day_off) + u64::from(nr.day_len);
    }
    if nr.nmonths > 0 {
        u64::from(nr.month_dir_off) + u64::from(nr.nmonths) * (size_of::<SiftScopeMonthCellC>() as u64)
    } else {
        u64::from(nr.all_cube_off) + u64::from(nr.all_cube_len)
    }
}
pub(crate) fn shift_u32_checked(off: u32, delta: i64, what: &str) -> Result<u32, sift_host::SiftError> {
    let v = i64::from(off) + delta;
    if v < 0 || v > i64::from(u32::MAX) {
        let msg = format!("{what} offset exceeds 4 GiB limit");
        return Err(crate::err_of_hint(SiftStatus::ErrLimit, &msg, "Use fewer scope keys or granules per summary."));
    }
    Ok(v as u32)
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub unsafe fn sift_rs_f2a_scope_shift_u32(
    off: u32,
    delta: i64,
    what: *const c_char,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let w = if what.is_null() { "scope" } else { unsafe { CStr::from_ptr(what) }.to_str().unwrap_or("scope") };
    match shift_u32_checked(off, delta, w) {
        Ok(v) => {
            *out = v;
            Ok(())
        }
        Err(st) => Err(st),
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub unsafe fn sift_rs_f2a_sdict_write(dr: &SiftScopeDictC, out: &mut dyn ScopeOut) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut off = 0u64;
        let len_s = opt_slice(dr.len, (dr.n) as usize);
        for i in 0..dr.n {
            let l = u64::from(len_s[i as usize]);
            if l > u64::from(u32::MAX) - off {
                return Err(crate::err_of_hint(
                    SiftStatus::ErrLimit,
                    "scope summary dictionary exceeds 4 GiB offset limit",
                    "Reduce distinct dictionary strings in scope dimensions.",
                ));
            }
            off += l;
        }
        let mut hdr = Vec::with_capacity(((dr.n as usize) + 2) * 4);
        hdr.extend_from_slice(&dr.n.to_ne_bytes());
        off = 0;
        let len_s = opt_slice(dr.len, (dr.n) as usize);
        for i in 0..dr.n {
            hdr.extend_from_slice(&(off as u32).to_ne_bytes());
            off += u64::from(len_s[i as usize]);
        }
        hdr.extend_from_slice(&(off as u32).to_ne_bytes());
        out.append(&hdr)?;
        let str_arr_s = sift_pg_base::guard::opt_slice(dr.str_arr, (dr.n) as usize);
        let len_s = sift_pg_base::guard::opt_slice(dr.len, (dr.n) as usize);
        for i in 0..dr.n {
            let (sp, sl) = (str_arr_s[i as usize], len_s[i as usize] as usize);
            if sl > 0 {
                let slice = sift_pg_base::guard::opt_slice(sp.cast::<u8>(), sl);
                out.append(slice)?;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sdict_write_stream(
    out: &mut dyn ScopeOut,
    d: *const SiftScopeDictC,
    wide: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (dr, mut total) = (&*d, 0u64);
        let len_s = opt_slice(dr.len, (dr.n) as usize);
        for i in 0..dr.n {
            total += u64::from(len_s[i as usize]);
        }
        let is_wide = total > u64::from(u32::MAX);
        *wide = is_wide;
        out.put(&dr.n)?;
        let mut off = 0u64;
        let len_s = opt_slice(dr.len, dr.n as usize);
        for i in 0..=dr.n {
            let st = if is_wide {
                out.put(&off)
            } else {
                let o32 = off as u32;
                out.put(&o32)
            };
            st?;
            if i < dr.n {
                off += u64::from(len_s[i as usize]);
            }
        }
        let str_arr_s = opt_slice(dr.str_arr, (dr.n) as usize);
        let len_s = opt_slice(dr.len, (dr.n) as usize);
        for i in 0..dr.n {
            let (sp, sl) = (str_arr_s[i as usize], u64::from(len_s[i as usize]));
            if sl > 0 {
                out.append(opt_slice(sp.cast(), sl as usize))?;
            }
        }
        Ok(())
    }
}
fn rebase_cells(cells: &mut [u8], nmonths: u32, delta: i64) -> Result<(), sift_host::SiftError> {
    unsafe {
        let csz = size_of::<SiftScopeMonthCellC>();
        for i in 0..(nmonths as usize) {
            let mut c = SiftScopeMonthCellC::default();
            sift_pg_base::guard::copy_opt(cells.as_ptr().add(i * csz), ptr::from_mut(&mut c).cast::<u8>(), csz);
            c.cube_off = (shift_u32_checked(c.cube_off, delta, "scope month cell"))?;
            sift_pg_base::guard::copy_opt(ptr::from_ref(&c).cast::<u8>(), cells.as_mut_ptr().add(i * csz), csz);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_put_refs(
    out: &mut dyn ScopeOut,
    refs: *const SiftScopeGranRefC,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut buf = Vec::with_capacity((n as usize) * 8);
        let mut prev = 0i64;
        let refs_s = opt_slice(refs, (n) as usize);
        for i in 0..n {
            let rf = refs_s[i as usize];
            let g = i64::from(rf.global_granule_idx);
            let d = if i == 0 { g } else { g - prev };
            put_var(&mut buf, wire_zig(d));
            put_var(&mut buf, u64::from(rf.slice_id.wrapping_add(1)));
            prev = g;
        }
        out.append(&buf)
    }
}
pub unsafe fn sift_scope_months_cover(months: &SiftScopeMonthTableC, rows: u64) -> bool {
    unsafe {
        let (mt, mut in_months) = (months, 0u64);
        let e_s = opt_slice(mt.e, (mt.n) as usize);
        for i in 0..mt.n {
            in_months += e_s[i as usize].cube.row_count;
        }
        in_months == rows
    }
}
pub(crate) unsafe fn sift_rs_f2a_scope_write_months_ex(
    blk: &mut PgBytes<'_>,
    months: *const SiftScopeMonthTableC,
    all_off: u32,
    all_len: u32,
    mut opt: Option<&mut SiftOptWritersC>,
    top2_min_rows: u32,
    dir_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_emit(0);
        let mt = &*months;
        let mut cells = Vec::with_capacity(mt.n as usize);
        let e_s = opt_slice(mt.e, (mt.n) as usize);
        for i in 0..mt.n {
            let mut at = blk.len() as u32;
            let me = &e_s[i as usize];
            sift_rs_f2a_scube_write_ex(blk, &me.cube, opt.as_deref_mut(), top2_min_rows)?;
            let len = blk.len() as u32 - at;
            if opt.is_none() && mt.n == 1 && len == all_len {
                let bytes = blk.as_slice();
                if bytes[all_off as usize..][..len as usize] == bytes[at as usize..] {
                    blk.truncate(at as usize);
                    at = all_off;
                }
            }
            cells.push(SiftScopeMonthCellC { month_id: me.month_id, cube_off: at, cube_len: len });
        }
        *dir_out = blk.len() as u32;
        blk.append(record_bytes(&cells))
    }
}
fn same_cube_inline(
    a: crate::f2::cube::views::CubeAccView<'_>,
    b: crate::f2::cube::views::CubeAccView<'_>,
    eq_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *eq_out = false;
    let (ar, br) = (a.raw(), b.raw());
    if ar.row_count != br.row_count || ar.has_time != br.has_time {
        return Ok(());
    }
    unsafe {
        let (mut sa, mut sb) = (Vec::new(), Vec::new());
        sift_rs_f2a_scube_write(&mut sa, ar)?;
        sift_rs_f2a_scube_write(&mut sb, br)?;
        *eq_out = sa == sb;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_l2_block_ex(
    blk: &mut PgBytes<'_>,
    root: &mut SiftScopeL2RootC,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    mut opt: Option<&mut SiftOptWritersC>,
    top2_min_rows: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (rr, mt) = (&mut *root, &*months);
        rr.all_cube_off = blk.len() as u32;
        sift_rs_f2a_scube_write_ex(blk, &*all, opt.as_deref_mut(), top2_min_rows)?;
        rr.all_cube_len = blk.len() as u32 - rr.all_cube_off;
        sift_smonth_sort(months);
        if mt.n > u32::from(u16::MAX) {
            let msg = format!("scope summary month count {} exceeds {} limit", mt.n, u16::MAX);
            return Err(crate::err_of_hint(SiftStatus::ErrLimit, &msg, "Narrow the timestamp range per scope key."));
        }
        rr.nmonths = mt.n as u16;
        if mt.n > 0 {
            let mut reuse_all = false;
            if opt.is_some() && mt.n == 1 {
                same_cube_inline(
                    crate::f2::cube::views::CubeAccView::new(&*all),
                    crate::f2::cube::views::CubeAccView::new(&(&*mt.e).cube),
                    &mut reuse_all,
                )?;
            }
            if reuse_all {
                let mid = (&*mt.e).month_id;
                let cell = SiftScopeMonthCellC { month_id: mid, cube_off: rr.all_cube_off, cube_len: rr.all_cube_len };
                rr.month_dir_off = blk.len() as u32;
                return blk.append(record_bytes(core::slice::from_ref(&cell)));
            }
            return sift_rs_f2a_scope_write_months_ex(
                blk,
                months,
                rr.all_cube_off,
                rr.all_cube_len,
                opt,
                top2_min_rows,
                &mut rr.month_dir_off,
            );
        }
        Ok(())
    }
}
