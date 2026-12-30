use crate::abi::consts::SIFT_COL_MAX_COLS;
use crate::abi::ws::{sift_host_current_mcxt, sift_r3_mcxt_delete};
use crate::common::{
    alloc_huge_in, alloc_in_typed, alloc_zero_in_typed, allocset_create, palloc_typed, pg_free,
    pg_realloc,
};
use crate::consts::SIFT_COL_PAD;
use crate::core::{SiftCChunkC, SiftCUnitViewC, SiftColBatchC};
use crate::leaf::scan_visibility::damage_data_try;
use crate::scan::gmem::{
    gkept_find_free_impl, gkept_store_free_impl, gkept_use_impl, gord_mem_make_impl,
    gord_mem_rows_impl,
};
use crate::scan::gorder::gorder_cx_impl;
use crate::scan::source::seg_nsb;
use crate::scan::unit::col_nwords;
use crate::scan::view_mem::sift_rs_scan_load_wbuf;
use crate::scan::{
    CSEG_OFF_ENTRY, CSEG_OFF_SCHEMA, ColCursorC, GFreeTokC, GOrdPairC, SIFT_CPOINT_TID_MAXOFF,
    SIFT_GORD_PIN_MAX, bit_test, cbatch_dead, cchunk_decode_try, cgord_free_cap, cgord_mem_cap,
    collate_is_c, cseg_decode_unit_leaves_try, cseg_gorder_group, cseg_gorder_group_at_try,
    cseg_gorder_has, cseg_gorder_info_try, cseg_gorder_ngroups, cseg_gorder_slot,
    cseg_live_rows_try, cseg_live_try, cseg_unit_fill_try, cseg_unit_view_try, cunit_keys_try,
    gkept_stat_bump, host_fail, status_out,
};
use crate::table::col::api::SiftColSchema;
use crate::wbuf::{SiftSegEntryC, cbatch_create_try};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
const GFREE_HASH: usize = 64;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct GroupSegC {
    slot: c_int,
    ngroups: u32,
    at: i64,
    head: i64,
    ok: bool,
}
/// C-ABI mirror of `SiftColGroups`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColGroupsC {
    src: *mut crate::abi::src::SiftColSourceC,
    desc: bool,
    single: bool,
    only: i64,
    seg: *mut GroupSegC,
    mem: *mut i64,
    memat: i64,
    nmem: u32,
}
#[derive(Copy, Clone)]
struct GOrdSlot {
    pv: *mut GOrdPairC,
    nv: u32,
    capv: u32,
    pn: *mut GOrdPairC,
    nn: u32,
    capn: u32,
}
struct GOrdFree {
    leaf: c_int,
    gleaf: c_int,
    vals: [i64; SIFT_GORD_PIN_MAX],
    hash: [u8; GFREE_HASH],
    slot: [GOrdSlot; SIFT_GORD_PIN_MAX],
}
#[inline]
unsafe fn seg_entry(seg: *const sift_pg_col::host::types::SiftColSegmentC) -> *const SiftSegEntryC {
    unsafe { (seg as *const u8).add(CSEG_OFF_ENTRY) as *const SiftSegEntryC }
}
#[inline]
unsafe fn seg_schema(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
) -> *const SiftColSchema {
    unsafe { ptr::read((seg as *const u8).add(CSEG_OFF_SCHEMA) as *const *const SiftColSchema) }
}
#[inline]
fn gfree_home(g: i64) -> usize {
    (((g as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15u64)) >> 58) as usize
}
unsafe fn unit_leaf(
    v: &SiftCUnitViewC,
    col: c_int,
    c: &mut SiftCChunkC,
) -> Result<*mut i64, SiftError> {
    unsafe {
        if *(*v).chunk_len.add(col as usize) == 0 {
            return Ok(ptr::null_mut());
        }
        let mut ok = false;
        host_result!(crate::core::unit_read::sift_rs_cunit_chunk(
            v, col, c, &mut ok
        ))?;
        if !ok {
            return Ok(ptr::null_mut());
        }
        let vp = palloc_typed::<i64>((*c).n as usize + SIFT_COL_PAD / size_of::<i64>())?;
        host_result!(cchunk_decode_try(c, ptr::null(), (*c).n, vp))?;
        Ok(vp)
    }
}
unsafe fn slot_grow(a: &mut *mut GOrdPairC, cap: &mut u32) -> Result<(), SiftError> {
    unsafe {
        let new_cap = cap
            .checked_mul(2)
            .ok_or_else(|| {
                SiftError::oom(
                    "ordered group slot capacity overflow",
                    "Reduce ordered group cardinality.",
                )
            })?
            .max(256);
        let bytes = sift_pg_base::pg::mem::checked_array_bytes::<GOrdPairC>(new_cap as usize)?;
        *a = pg_realloc((*a).cast(), bytes)?.cast();
        *cap = new_cap;
        Ok(())
    }
}
fn gfree_slot(f: &GOrdFree, g: i64) -> c_int {
    let mut h = gfree_home(g);
    while f.hash[h] != 0 {
        let idx = (f.hash[h] - 1) as usize;
        if f.vals[idx] == g {
            return idx as i32;
        }
        h = (h + 1) % GFREE_HASH;
    }
    -1
}
pub(crate) unsafe fn open_unit_view(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
) -> Result<SiftCUnitViewC, SiftError> {
    unsafe {
        let mut view = <SiftCUnitViewC as FromZeros>::new_zeroed();
        let mut ok_view = false;
        cseg_unit_view_try(seg, u, &mut view, &mut ok_view)?;
        if !ok_view {
            return Err(host_fail(|eb| {
                damage_data_try(c"invalid column unit: unit does not parse".as_ptr(), eb)
            }));
        }
        Ok(view)
    }
}
pub(crate) unsafe fn fill_unit_chunk_if_present(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    view: &SiftCUnitViewC,
    col: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let len = *view.chunk_len.add(col as usize);
        if len > 0 {
            host_result!(cseg_unit_fill_try(
                seg,
                u,
                *view.chunk_off.add(col as usize),
                len
            ))?;
        }
    }
    Ok(())
}
pub(crate) unsafe fn seg_gorder_covers_all(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    check_group: impl FnOnce(c_int) -> bool,
) -> Result<bool, SiftError> {
    unsafe {
        let slot = cseg_gorder_slot(seg, col, true);
        if slot < 0 || !check_group(slot) {
            return Ok(false);
        }
        let (mut entries, mut values, mut has) = (0u32, 0u32, false);
        cseg_gorder_info_try(seg, slot, &mut entries, &mut values, &mut has)?;
        Ok(has && entries == (*seg_entry(seg)).ndocs as u32)
    }
}
unsafe fn gord_load_unit(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    f: &mut GOrdFree,
) -> Result<bool, SiftError> {
    unsafe {
        let ref_u = &*(*seg).sbdir.add(u as usize);
        let view = open_unit_view(seg, u)?;
        let ncols = (*seg_schema(seg)).ncols;
        for col in 0..ncols {
            if col == f.leaf || col == f.gleaf {
                fill_unit_chunk_if_present(seg, u, &view, col)?;
            }
        }
        let mut c = <SiftCChunkC as FromZeros>::new_zeroed();
        let mut gc = <SiftCChunkC as FromZeros>::new_zeroed();
        let keys = palloc_typed::<u64>(ref_u.nrows.max(1) as usize)?;
        let live = match palloc_typed::<u64>(col_nwords(ref_u.nrows).max(1)) {
            Ok(p) => p,
            Err(e) => {
                pg_free(keys);
                return Err(e);
            }
        };
        let (mut val, mut gvals) = (ptr::null_mut(), ptr::null_mut());
        let body = (|| -> Result<bool, SiftError> {
            val = unit_leaf(&view, f.leaf, &mut c)?;
            if f.gleaf >= 0 {
                gvals = unit_leaf(&view, f.gleaf, &mut gc)?;
            }
            host_result!(cunit_keys_try(&view, ref_u.id, keys))?;
            cseg_live_try(seg, u, live)?;
            for r in 0..ref_u.nrows {
                if !bit_test(live, r) {
                    continue;
                }
                let kr = *keys.add(r as usize);
                if bit_test(c.ovf, r)
                    || (kr & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF
                    || bit_test(gc.ovf, r)
                {
                    return Ok(false);
                }
                let si = if f.gleaf >= 0 {
                    if gvals.is_null() || bit_test(gc.nulls, r) {
                        continue;
                    }
                    let at = gfree_slot(f, *gvals.add(r as usize));
                    if at < 0 {
                        continue;
                    }
                    at as usize
                } else {
                    0
                };
                let sl = &mut f.slot[si];
                let p = GOrdPairC {
                    key: if !val.is_null() {
                        *val.add(r as usize)
                    } else {
                        0
                    },
                    tid: kr,
                };
                if val.is_null() || bit_test(c.nulls, r) {
                    if sl.nn == sl.capn {
                        slot_grow(&mut sl.pn, &mut sl.capn)?;
                    }
                    *sl.pn.add(sl.nn as usize) = p;
                    sl.nn += 1;
                } else {
                    if sl.nv == sl.capv {
                        slot_grow(&mut sl.pv, &mut sl.capv)?;
                    }
                    *sl.pv.add(sl.nv as usize) = p;
                    sl.nv += 1;
                }
            }
            Ok(true)
        })();
        pg_free(keys);
        pg_free(live);
        pg_free(val);
        pg_free(gvals);
        body
    }
}
pub(crate) unsafe fn gord_free_group_values_impl(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    gcol: c_int,
    vals: *mut i64,
    n: &mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let nsb = seg_nsb(&*seg);
        for u in 0..nsb {
            let ref_u = &*(*seg).sbdir.add(u as usize);
            let view = open_unit_view(seg, u)?;
            fill_unit_chunk_if_present(seg, u, &view, gcol)?;
            let mut c = <SiftCChunkC as FromZeros>::new_zeroed();
            let live = palloc_typed::<u64>(col_nwords(ref_u.nrows).max(1))?;
            let mut val = ptr::null_mut();
            let body = (|| -> Result<bool, SiftError> {
                val = unit_leaf(&view, gcol, &mut c)?;
                cseg_live_try(seg, u, live)?;
                for r in 0..ref_u.nrows {
                    if bit_test(live, r) {
                        if val.is_null() || bit_test(c.nulls, r) || bit_test(c.ovf, r) {
                            return Ok(false);
                        }
                        *vals.add(*n as usize) = *val.add(r as usize);
                        *n += 1;
                    }
                }
                Ok(true)
            })();
            pg_free(live);
            pg_free(val);
            if !body? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
unsafe fn gfree_loaded(
    src: *const crate::abi::src::SiftColSourceC,
    leaf: c_int,
    gleaf: c_int,
) -> bool {
    unsafe {
        if !(*src).gfsrc || (*src).gf_leaf != leaf || (*src).gf_gleaf != gleaf {
            return false;
        }
        if gleaf < 0 {
            return true;
        }
        let gfn: c_int = (*src).gf_n;
        if gfn != (*src).gpin_n {
            return false;
        }
        let a = crate::guard::opt_slice((*src).gf_vals.as_ptr(), gfn.max(0) as usize);
        let b = crate::guard::opt_slice((*src).gpin_vals.as_ptr(), gfn.max(0) as usize);
        a == b
    }
}
unsafe fn gfree_open(
    src: *mut crate::abi::src::SiftColSourceC,
    leaf: c_int,
    gleaf: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let nseg: c_int = (*src).nseg;
        let segs: *mut ColCursorC = (*src).seg;
        let tok = palloc_typed::<GFreeTokC>(nseg.max(1) as usize)?;
        let mut n = 0;
        for i in 0..nseg as usize {
            let c = segs.add(i);
            if (*c).gfree {
                let mut live = 0u64;
                cseg_live_rows_try((*c).seg, &mut live)?;
                *tok.add(n as usize) = GFreeTokC {
                    seg_gen: (*seg_entry((*c).seg)).r#gen,
                    live,
                };
                n += 1;
            }
        }
        let gpin_n: c_int = (*src).gpin_n;
        let gpin_vals = (*src).gpin_vals.as_ptr();
        let gfmem = (*src).gfmem.as_mut_ptr();
        let mut hit = [false; SIFT_GORD_PIN_MAX];
        let mut all = true;
        for (v, hit_v) in hit.iter_mut().enumerate().take(gpin_n as usize) {
            let gval = if gleaf >= 0 { *gpin_vals.add(v) } else { 0 };
            let k = gkept_find_free_impl(src, leaf, gleaf, gval, tok, n);
            if !k.is_null() {
                *hit_v = true;
                gkept_stat_bump(0);
                *gfmem.add(v) = gkept_use_impl(src, k)?;
            } else {
                all = false;
            }
        }
        let mut tmp = ptr::null_mut();
        let mut f = GOrdFree {
            leaf,
            gleaf,
            vals: [0; SIFT_GORD_PIN_MAX],
            hash: [0; GFREE_HASH],
            slot: [GOrdSlot {
                pv: ptr::null_mut(),
                nv: 0,
                capv: 0,
                pn: ptr::null_mut(),
                nn: 0,
                capn: 0,
            }; SIFT_GORD_PIN_MAX],
        };
        if !all {
            tmp = allocset_create(
                sift_host_current_mcxt(),
                c"sift cache unordered segment rows",
            )?;
            for (i, &pv_val) in sift_pg_base::guard::opt_slice(gpin_vals, gpin_n.max(0) as usize)
                .iter()
                .enumerate()
            {
                f.vals[i] = pv_val;
                let mut h = gfree_home(pv_val);
                while f.hash[h] != 0 {
                    h = (h + 1) % GFREE_HASH;
                }
                f.hash[h] = (i + 1) as u8;
                f.slot[i].pv = alloc_in_typed::<GOrdPairC>(tmp, 1)?;
                f.slot[i].pn = alloc_in_typed::<GOrdPairC>(tmp, 1)?;
                f.slot[i].capv = 1;
                f.slot[i].capn = 1;
            }
            for i in 0..nseg as usize {
                let c = segs.add(i);
                if !(*c).gfree {
                    continue;
                }
                let nsb = seg_nsb(&*(*c).seg);
                for u in 0..nsb {
                    if !gord_load_unit((*c).seg, u, &mut f)? {
                        sift_r3_mcxt_delete(tmp);
                        return Ok(false);
                    }
                }
            }
        }
        for (v, &was_hit) in hit.iter().enumerate().take(gpin_n as usize) {
            if !was_hit {
                let gcx = gorder_cx_impl(src)?;
                let cx = allocset_create(gcx, c"sift cache unordered segment order")?;
                let sl = &f.slot[v];
                let gval = if gleaf >= 0 { *gpin_vals.add(v) } else { 0 };
                let g = gord_mem_make_impl(leaf, gleaf, gval, cx, sl.pv, sl.nv, sl.pn, sl.nn)?;
                gkept_stat_bump(2);
                gkept_store_free_impl(src, cx, g, leaf, gleaf, gval, tok, n, v as i32)?;
            }
        }
        if !tmp.is_null() {
            sift_r3_mcxt_delete(tmp);
        }
        (*src).gfsrc = true;
        (*src).gf_leaf = leaf;
        (*src).gf_gleaf = gleaf;
        (*src).gf_n = gpin_n;
        sift_pg_base::guard::copy_opt(
            gpin_vals,
            (*src).gf_vals.as_mut_ptr(),
            gpin_n.max(0) as usize,
        );
        Ok(true)
    }
}
pub(crate) unsafe fn gord_mem_load_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    leaf: c_int,
    gleaf: c_int,
    rows: u64,
    collid: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let cx = gorder_cx_impl(src)?;
        let schema: *const SiftColSchema = (*src).schema;
        let direct = (*(*schema).cols.add(leaf as usize)).store == SIFT_COLS_INT
            && (gleaf < 0 || (*(*schema).cols.add(gleaf as usize)).store == SIFT_COLS_INT);
        if direct {
            if gfree_loaded(src, leaf, gleaf) {
                return Ok(true);
            }
        } else if (*src).ngb > 0 && (*src).gb_leaf == leaf && (*src).gb_gleaf == gleaf {
            return Ok(true);
        }
        let nseg: c_int = (*src).nseg;
        let segs: *mut ColCursorC = (*src).seg;
        let (mut free_rows, mut units) = (0u64, 0u32);
        for i in 0..nseg as usize {
            let c = segs.add(i);
            if (*c).gfree {
                free_rows += (*seg_entry((*c).seg)).ndocs;
                units += seg_nsb(&*(*c).seg);
            }
        }
        let is_str = (*(*schema).cols.add(leaf as usize)).store != SIFT_COLS_INT;
        let non_c = collid != 0 && !collate_is_c(collid);
        if free_rows > cgord_free_cap(is_str)
            || free_rows + gord_mem_rows_impl(src) > cgord_mem_cap(non_c, rows)
        {
            return Ok(false);
        }
        if direct {
            return gfree_open(src, leaf, gleaf);
        }
        (*src).gb_leaf = leaf;
        (*src).gb_gleaf = gleaf;
        (*src).ngb = 0;
        (*src).gfsrc = false;
        let mut want = [false; SIFT_COL_MAX_COLS];
        want[leaf as usize] = true;
        if gleaf >= 0 {
            want[gleaf as usize] = true;
        }
        let gb = alloc_in_typed::<*mut SiftColBatchC>(cx, units as usize + 1)?;
        (*src).gb = gb;
        let mut ngb = 0usize;
        for i in 0..nseg as usize {
            let c = segs.add(i);
            if !(*c).gfree {
                continue;
            }
            let nsb = seg_nsb(&*(*c).seg);
            for u in 0..nsb {
                let b = cbatch_create_try(cx, seg_schema((*c).seg))?;
                host_result!(cseg_decode_unit_leaves_try((*c).seg, u, want.as_ptr(), b))?;
                *gb.add(ngb) = b;
                ngb += 1;
            }
        }
        (*src).ngb = ngb as i32;
        Ok(true)
    }
}
unsafe fn seg_head(c: &mut SiftColGroupsC, s: *mut GroupSegC, j: usize) -> Result<(), SiftError> {
    unsafe {
        (*s).ok = (*s).at >= 0 && (*s).at < (*s).ngroups as i64;
        if (*s).ok {
            let segs: *mut ColCursorC = (*c.src).seg;
            let (mut vs, mut ve, mut ns, mut ne) = (0u32, 0u32, 0u32, 0u32);
            cseg_gorder_group_at_try(
                (*segs.add(j)).seg,
                (*s).slot,
                (*s).at as u32,
                &mut (*s).head,
                &mut vs,
                &mut ve,
                &mut ns,
                &mut ne,
            )?;
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_col_gorder_groups_open(
    src: *mut crate::abi::src::SiftColSourceC,
    gcol: c_int,
    kcol: c_int,
    only: *const i64,
    desc: bool,
    cxt: *mut HostMemCtx,
    out: *mut *mut SiftColGroupsC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_out(
            (|| -> Result<*mut SiftColGroupsC, SiftError> {
                let nseg: c_int = (*src).nseg;
                let segs: *mut ColCursorC = (*src).seg;
                let (mut freerows, mut nfree) = (0u64, 0);
                for j in 0..nseg as usize {
                    let seg = (*segs.add(j)).seg;
                    if !cseg_gorder_has(seg, kcol) {
                        nfree += 1;
                        freerows += (*seg_entry(seg)).ndocs;
                        continue;
                    }
                    if !seg_gorder_covers_all(seg, kcol, |slot| {
                        cseg_gorder_group(seg, slot) == gcol
                    })? {
                        return Ok(ptr::null_mut());
                    }
                }
                if nfree == nseg || freerows > cgord_free_cap(false) || (*src).mem_partial {
                    return Ok(ptr::null_mut());
                }
                if !(*src).mem_loaded {
                    sift_rs_scan_load_wbuf(src)?;
                }
                let mut memrows = freerows;
                let sv = crate::abi::F1SourceView::from_ref(&*src);
                for cm in sv.mems() {
                    let bv = crate::abi::F1BatchView::from_ref(&*cm.b);
                    let b = bv.raw();
                    let gv = &bv.cols()[gcol as usize];
                    for r in 0..(bv.rows() as u32) {
                        if !cbatch_dead(b, r) && (bit_test(gv.ovf, r) || bit_test(gv.nulls, r)) {
                            return Ok(ptr::null_mut());
                        }
                    }
                    memrows += bv.rows() as u64;
                }
                let c = alloc_zero_in_typed::<SiftColGroupsC>(cxt, 1)?;
                (*c).src = src;
                (*c).desc = desc;
                if !only.is_null() {
                    (*c).single = true;
                    (*c).only = *only;
                    return Ok(c);
                }
                (*c).seg = alloc_zero_in_typed::<GroupSegC>(cxt, nseg.max(1) as usize)?;
                for j in 0..nseg as usize {
                    let seg = (*segs.add(j)).seg;
                    if !cseg_gorder_has(seg, kcol) {
                        continue;
                    }
                    let s = (*c).seg.add(j);
                    (*s).slot = cseg_gorder_slot(seg, kcol, true);
                    (*s).ngroups = cseg_gorder_ngroups(seg, (*s).slot);
                    (*s).at = if desc { (*s).ngroups as i64 - 1 } else { 0 };
                    seg_head(&mut *c, s, j)?;
                }
                if memrows > 0 {
                    let mb = alloc_huge_in(cxt, memrows as usize * size_of::<i64>(), false)?
                        .cast::<i64>();
                    (*c).mem = mb;
                    let mut m = 0u64;
                    for cm in sv.mems() {
                        let bv = crate::abi::F1BatchView::from_ref(&*cm.b);
                        let b = bv.raw();
                        let gv = &bv.cols()[gcol as usize];
                        for r in 0..(bv.rows() as u32) {
                            if !cbatch_dead(b, r) {
                                *mb.add(m as usize) = *gv.key.add(r as usize);
                                m += 1;
                            }
                        }
                    }
                    for cur in sv.segs() {
                        let seg = cur.seg;
                        if !cseg_gorder_has(seg, kcol)
                            && !gord_free_group_values_impl(seg, gcol, mb, &mut m)?
                        {
                            return Ok(ptr::null_mut());
                        }
                    }
                    let members = crate::guard::opt_slice_mut(mb, m as usize);
                    members.sort_unstable();
                    let mut prev = None;
                    let uniq = sift_pg_base::guard::retain_prefix(members, |&v| {
                        prev.replace(v) != Some(v)
                    }) as u32;
                    (*c).nmem = uniq;
                    (*c).memat = if desc { uniq as i64 - 1 } else { 0 };
                }
                Ok(c)
            })(),
            out,
            err,
        )
    }
}
pub unsafe fn sift_rs_col_gorder_groups_next(
    c: *mut SiftColGroupsC,
    group: *mut i64,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*c).single {
            *group = (*c).only;
            (*c).single = false;
            *out = true;
            return SiftStatus::Ok;
        }
        if (*c).seg.is_null() {
            *out = false;
            return SiftStatus::Ok;
        }
        let nseg: c_int = (*(*c).src).nseg;
        let desc = (*c).desc;
        let step = if desc { -1i64 } else { 1i64 };
        let (mut have, mut best) = (false, 0i64);
        for j in 0..nseg as usize {
            let s = &*(*c).seg.add(j);
            if s.ok && (!have || if desc { s.head > best } else { s.head < best }) {
                best = s.head;
                have = true;
            }
        }
        if (*c).memat >= 0 && (*c).memat < (*c).nmem as i64 {
            let mv = *(*c).mem.add((*c).memat as usize);
            if !have || if desc { mv > best } else { mv < best } {
                best = mv;
                have = true;
            }
        }
        if !have {
            *out = false;
            return SiftStatus::Ok;
        }
        for j in 0..nseg as usize {
            let s = (*c).seg.add(j);
            if (*s).ok && (*s).head == best {
                (*s).at += step;
                if let Err(e) = seg_head(&mut *c, s, j) {
                    return crate::guard::write_error(err, &e);
                }
            }
        }
        if (*c).memat >= 0
            && (*c).memat < (*c).nmem as i64
            && *(*c).mem.add((*c).memat as usize) == best
        {
            (*c).memat += step;
        }
        *group = best;
        *out = true;
        SiftStatus::Ok
    }
}
