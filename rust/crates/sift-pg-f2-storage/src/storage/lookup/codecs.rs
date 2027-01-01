use crate::c::sift_host_free;
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::structs::CSiftPart;
use crate::f2::storage::abi::{
    DERIVED_DICT_BYTES, SEC_LOOKUP_RAW_CUBE, SIFT_DICT_KIND_STR, SIFT_PAG_BUDGET_SLACK,
    mcxt_reset_raw as MemoryContextReset,
};
use crate::f2::storage::common::host_alloc_bytes;
use crate::f2::storage::common::part_read_section;
use crate::f2::storage::lookup::raw_map::{
    CDerivedListHdr, CRawCubeMap, sift_raw_cube_map_build, sift_raw_cube_source_view,
};
use crate::f2::storage::part::base::api::sift_part_section;
use crate::f2::storage::preagg::types::SiftPreaggCubeDesc;
use crate::f2::storage::preagg::v2_add::{
    SiftRsPreaggV2AddSelectedArgs, sift_rs_preagg_v2_add_selected, sift_rs_preagg_v2_grow,
    sift_rs_preagg_v2_remap_images, sift_rs_preagg_v2_skip_granule,
};
use crate::f2::storage::preagg::v2_stage::{
    CPreaggBudget, CPreaggBuild, sift_preagg_v2_rank_leaves, sift_rs_preagg_v2_finish_ng,
};
use crate::f2::storage::preagg::v2_wire::{CPreaggPart, sift_rs_preagg_part_open_embedded};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::sift_mem_allocset_create;
#[cfg(feature = "testing")]
use crate::host::sift_preagg_refresh_stats;
use crate::host::{SiftColIn, SiftPreaggPlan};
use crate::host::{SiftDerivedListPart, SiftDictEnc, SiftPartDictC, sift_derived_list_raw_cube, sift_format_version};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::SIFT_COLTAG_JNULL;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_f2_part::lookup::codecs::{RawCubeDecodeErr, lookup_raw_decode_validate, order_copied_dims_cells};
use sift_f2_part::lookup::dict::{LookupDictBuilder, extract_bypass_column};
use sift_f2_part::lookup::raw_cube::{assemble_raw_cube_section, deduplicate_raw_cubes};
use sift_f2_part::lookup::{RawCubeShape, SIFT_DERIVED_LEAF_BASE};
use sift_f2_preagg::wire::{SIFT_PCUBE_PER_FACT, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS};
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
pub unsafe fn copy_hdr_and_dicts<H, T>(
    sec: *const c_void,
    h: *mut H,
    dicts: &[T],
    n: usize,
    extract: fn(&T) -> (u32, usize, usize),
    out: *mut SiftPartDictC,
) {
    unsafe {
        let base = sec.cast::<u8>();
        sift_pg_base::guard::copy_opt(base, h.cast::<u8>(), size_of::<H>());
        for (i, d) in dicts.iter().enumerate().take(n) {
            let (dn, off_pos, bytes_pos) = extract(d);
            out.add(i).write(SiftPartDictC {
                col: SIFT_DERIVED_LEAF_BASE + (i as u16),
                kind: SIFT_DICT_KIND_STR as u8,
                _pad0: 0,
                n: dn,
                off: base.add(off_pos).cast::<u32>().cast_mut(),
                bytes: base.add(bytes_pos).cast::<c_char>().cast_mut(),
                fsst: ptr::null_mut(),
                zstd_ddict: ptr::null(),
            });
        }
    }
}
pub(crate) unsafe fn lookup_dicts_used_bytes(dicts: &[*mut LookupDictBuilder; 2]) -> u64 {
    let mut sum = 0u64;
    for &p in dicts {
        if !p.is_null() {
            sum += unsafe { (*p).used_bytes() };
        }
    }
    sum
}
pub(crate) unsafe fn finish_lookup_dicts(
    dicts: &[*mut LookupDictBuilder; 2],
    n: usize,
) -> ([*mut u8; 2], [u64; 2], [*mut u32; 2], [u32; 2]) {
    unsafe {
        let mut dwire = [ptr::null_mut::<u8>(); 2];
        let mut dlen = [0u64; 2];
        let mut rank = [ptr::null_mut::<u32>(); 2];
        let mut nrank = [0u32; 2];
        for i in 0..n {
            let (wire, rvec) = (*dicts[i]).finish_wire();
            let wp = host_alloc_bytes(wire.len(), false);
            if !wire.is_empty() && !wp.is_null() {
                sift_pg_base::guard::write_slice(wp, wire.as_ref());
            }
            dwire[i] = wp;
            dlen[i] = wire.len() as u64;
            let rp = host_alloc_bytes(rvec.len().max(1) * size_of::<u32>(), false).cast::<u32>();
            if !rvec.is_empty() && !rp.is_null() {
                sift_pg_base::guard::write_slice(rp, rvec.as_ref());
            }
            rank[i] = rp;
            nrank[i] = rvec.len() as u32;
        }
        (dwire, dlen, rank, nrank)
    }
}
pub use sift_abi::ffi::CSiftLookupDepsSlot;
const _: () = assert!(size_of::<CSiftLookupDepsSlot>() == 64);
/// C-ABI mirror of `SiftLookupRawHdr` (`src/col/f2/journal.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLookupRawHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub ngranules: u32,
    pub ncubes: u16,
    pub n_raw: u16,
    pub dict_off: [u32; 2],
    pub dict_len: [u32; 2],
    pub preagg_off: u32,
    pub preagg_len: u32,
}
const _: () = assert!(size_of::<CLookupRawHdr>() == 40);
/// C-ABI mirror of `SiftLookupRawCubePart` (`src/col/f2/journal.h`, 144 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLookupRawCubePart {
    pub hdr: CLookupRawHdr,
    pub dict: [SiftPartDictC; 2],
    pub preagg: *mut CPreaggPart,
    pub pa_sec: *const c_char,
    pub pa_len: u64,
}
const _: () = assert!(size_of::<CLookupRawCubePart>() == 144);
#[repr(C)]
#[derive(Debug)]
pub struct SiftLookupRawCubeBuild {
    cx: *mut sift_abi::HostMemCtx,
    gcx: *mut sift_abi::HostMemCtx,
    h: CDerivedListHdr,
    out_plan: SiftPreaggPlan,
    raw_plan: SiftPreaggPlan,
    map: [CRawCubeMap; SIFT_PREAGG_MAX_CUBES],
    base_ncols: c_int,
    n_raw: c_int,
    dict: [*mut LookupDictBuilder; 2],
    budget: CPreaggBudget,
    pa: *mut CPreaggBuild,
    source_view: CPreaggPart,
    skip: bool,
}
use crate::host::sift_preagg_v2_begin;
fn raw_dict_intern(rc: &mut SiftLookupRawCubeBuild, i: usize, bytes: &[u8]) -> Option<u32> {
    match unsafe { &mut *rc.dict[i] }.intern(bytes) {
        Some(c) => Some(c),
        None => {
            rc.skip = true;
            None
        }
    }
}
pub(crate) fn sift_lookup_raw_eligible(pr: &SiftPreaggPlan, hr: &CDerivedListHdr, force_f24: bool) -> bool {
    if pr.ncubes <= 0 || hr.raw_key_leaf[0] < 0 {
        return false;
    }
    let fmt = unsafe { sift_format_version };
    for k in 0..(pr.ncubes as usize) {
        let cd = &pr.cube[k];
        if cd.ndistinct > 0 || cd.nsketches > 0 {
            return false;
        }
        if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 && !force_f24 && fmt < c_int::from(SIFT_F2_FMT_2_4) {
            return false;
        }
        let mut tmp: SiftPreaggCubeDesc = FromZeros::new_zeroed();
        let mut m: CRawCubeMap = FromZeros::new_zeroed();
        if !sift_raw_cube_map_build(cd, hr, pr.ncols, &mut tmp, &mut m) {
            return false;
        }
    }
    true
}
pub(crate) unsafe fn sift_lookup_raw_begin(
    cx: McxtRef<'_>,
    opr: &SiftPreaggPlan,
    hr: &CDerivedListHdr,
    ng: u32,
    cap: u64,
    force_f24: bool,
) -> *mut SiftLookupRawCubeBuild {
    if !sift_lookup_raw_eligible(opr, hr, force_f24) {
        return ptr::null_mut();
    }
    unsafe {
        let cx_ptr = cx.as_ptr();
        let n_raw = if hr.raw_key_leaf[1] >= 0 { 2 } else { 1 };
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx_ptr);
        let rc_ptr = host_alloc_bytes(size_of::<SiftLookupRawCubeBuild>(), true).cast::<SiftLookupRawCubeBuild>();
        let rc = &mut *rc_ptr;
        rc.cx = cx_ptr;
        rc.gcx = sift_mem_allocset_create(cx_ptr, c"sift raw cube granule".as_ptr()).cast();
        rc.h = *hr;
        rc.out_plan = *opr;
        rc.base_ncols = opr.ncols;
        rc.n_raw = n_raw;
        rc.raw_plan = *opr;
        rc.raw_plan.ncols = opr.ncols + n_raw;
        rc.raw_plan.ncubes = 0;
        rc.raw_plan.exempt = 0;
        let mut cands: [SiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES] = FromZeros::new_zeroed();
        let nc = opr.ncubes as usize;
        for k in 0..nc {
            let _ = sift_raw_cube_map_build(&opr.cube[k], hr, opr.ncols, &mut cands[k], &mut rc.map[k]);
        }
        {
            let cslice = &cands[..nc];
            let shapes: Vec<(RawCubeShape, u32, bool)> = cslice
                .iter()
                .enumerate()
                .map(|(k, c)| {
                    let s = RawCubeShape {
                        ndims: c.ndims,
                        nmeasures: c.nmeasures,
                        ndistinct: c.ndistinct,
                        nsketches: c.nsketches,
                        flags: c.flags,
                        bin_meas: c.bin_meas,
                        enum_leaf: c.enum_leaf,
                        bin_cut: c.bin_cut,
                        dim_leaf: c.dim_leaf,
                        dim_kind: c.dim_kind,
                        meas_kind: c.meas_kind,
                        meas_leaf: c.meas_leaf,
                    };
                    let is_ex = k < 64 && ((opr.exempt >> k) & 1) != 0;
                    (s, c.max_groups_per_gran, is_ex)
                })
                .collect();
            let (kept, _) = deduplicate_raw_cubes(&shapes);
            let mut ex_mask = 0u64;
            for (j, &(src_idx, max_g, is_ex)) in kept.iter().enumerate() {
                rc.raw_plan.cube[j] = cslice[src_idx];
                rc.raw_plan.cube[j].max_groups_per_gran = max_g;
                if is_ex && j < 64 {
                    ex_mask |= 1u64 << j;
                }
            }
            rc.raw_plan.ncubes = kept.len() as i32;
            rc.raw_plan.exempt = ex_mask;
        }
        for i in 0..(n_raw as usize) {
            let Ok((d, _)) =
                sift_pg_base::pg::mcxt::pg_own_box(cx_ptr, LookupDictBuilder::new(DERIVED_DICT_BYTES as u64))
            else {
                drop(_mcxt);
                return ptr::null_mut();
            };
            rc.dict[i] = d;
        }
        rc.budget = CPreaggBudget { slack: SIFT_PAG_BUDGET_SLACK, cap, ..CPreaggBudget::default() };
        rc.pa = sift_preagg_v2_begin(&raw const rc.raw_plan, ng, &raw mut rc.budget);
        drop(_mcxt);
        rc_ptr
    }
}
pub(crate) unsafe fn sift_lookup_elem_str(
    cr: &SiftColIn,
    dict: Option<&SiftDictEnc>,
    e: u32,
) -> Option<(*const c_char, u32)> {
    unsafe {
        let idx = e as usize;
        if (!cr.isnull.is_null() && *cr.isnull.add(idx)) || (!cr.tag.is_null() && *cr.tag.add(idx) == SIFT_COLTAG_JNULL)
        {
            return None;
        }
        if !cr.dcode.is_null() {
            let code = *cr.dcode.add(idx) as usize;
            let dr = dict?;
            return Some((*dr.p.add(code), *dr.len.add(code)));
        }
        Some((*cr.s.add(idx), *cr.slen.add(idx)))
    }
}
pub(crate) unsafe fn sift_lookup_raw_add(
    rc: Option<&mut SiftLookupRawCubeBuild>,
    g: u32,
    cols_s: &[SiftColIn],
    dicts: Option<&[*const SiftDictEnc]>,
    nrows: c_int,
    selected: *const bool,
    bytes: u64,
) -> bool {
    let Some(rc) = rc else {
        return false;
    };
    unsafe {
        if rc.skip {
            return false;
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(rc.gcx);
        let base_ncols = rc.base_ncols as usize;
        let raw_ncols = rc.raw_plan.ncols as usize;
        let lg1 = rc.h.list_group1;
        let list = cols_s
            .iter()
            .find(|cc| !cc.eoff.is_null() && i16::try_from(cc.group1).unwrap_or(-1) == lg1)
            .unwrap_or(&cols_s[(lg1 - 1) as usize]);
        let eoff = opt_slice(list.eoff, nrows.max(0) as usize + 1);
        let n = eoff[nrows as usize] - eoff[0];
        let all = host_alloc_bytes(raw_ncols * size_of::<SiftColIn>(), true).cast::<SiftColIn>();
        let adict = host_alloc_bytes(raw_ncols * size_of::<*const SiftDictEnc>(), true).cast::<*const SiftDictEnc>();
        sift_pg_base::guard::copy_opt(cols_s.as_ptr(), all, base_ncols);
        if let Some(ds) = dicts {
            sift_pg_base::guard::copy_opt(ds.as_ptr(), adict, base_ncols.min(ds.len()));
        }
        let mut ok = true;
        for i in 0..(rc.n_raw as usize) {
            let rleaf = rc.h.raw_key_leaf[i] as usize;
            let alloc_n = (n as usize).max(1);
            let code = host_alloc_bytes(alloc_n * size_of::<u32>(), true).cast::<u32>();
            let null_arr = host_alloc_bytes(alloc_n, false).cast::<bool>();
            let rdict = dicts.and_then(|ds| ds.get(rleaf).copied()).and_then(|p| p.as_ref());
            let code_s = opt_slice_mut(code, n as usize);
            let null_s = opt_slice_mut(null_arr, n as usize);
            for e in 0..n {
                let Some((p, plen)) = sift_lookup_elem_str(&cols_s[rleaf], rdict, e) else {
                    null_s[e as usize] = true;
                    continue;
                };
                null_s[e as usize] = false;
                let Some(cval) = raw_dict_intern(rc, i, opt_slice(p.cast::<u8>(), plen as usize)) else {
                    ok = false;
                    break;
                };
                code_s[e as usize] = cval;
            }
            if !ok {
                break;
            }
            let mut col_in = SiftColIn::default();
            col_in.kind = SIFT_CELL_STR;
            col_in.group1 = lg1 as u16;
            col_in.dcode = code;
            col_in.isnull = null_arr;
            all.add(base_ncols + i).write(col_in);
        }
        if ok && rc.h.bypass_leaf >= 0 {
            let bl = rc.h.bypass_leaf as usize;
            let flag = &cols_s[bl];
            let nr = nrows.max(1) as usize;
            let bnull = host_alloc_bytes(nr, false).cast::<bool>();
            let bval = host_alloc_bytes(nr * size_of::<i64>(), true).cast::<i64>();
            let isnull_opt = (!flag.isnull.is_null()).then(|| opt_slice(flag.isnull, nrows.max(0) as usize));
            let tags_opt = (!flag.tag.is_null()).then(|| opt_slice(flag.tag, nrows.max(0) as usize));
            extract_bypass_column(
                isnull_opt,
                tags_opt,
                nrows.max(0) as usize,
                opt_slice_mut(bnull, nrows.max(0) as usize),
                opt_slice_mut(bval, nrows.max(0) as usize),
            );
            let mut bcol = SiftColIn::default();
            bcol.kind = SIFT_CELL_INT;
            bcol.i = bval;
            bcol.isnull = bnull;
            all.add(bl).write(bcol);
        }
        if ok {
            let pa = rc.pa;
            pg_global::result(|| sift_rs_preagg_v2_grow(pa, g + 1));
            let mut add_ok = false;
            pg_global::result(|| {
                sift_rs_preagg_v2_add_selected(SiftRsPreaggV2AddSelectedArgs {
                    b: pa,
                    g,
                    cols: all,
                    nrows,
                    dicts: adict,
                    selected,
                    granule_bytes: bytes,
                    out_all: &mut add_ok,
                })
            });
            ok = add_ok;
        }
        if !ok {
            rc.skip = true;
        }
        drop(_mcxt);
        MemoryContextReset(rc.gcx);
        ok
    }
}
pub(crate) unsafe fn sift_lookup_raw_skip_granule(rc: Option<&SiftLookupRawCubeBuild>, g: u32) {
    let Some(rc) = rc else {
        return;
    };
    if !rc.skip && !rc.pa.is_null() {
        let pa = rc.pa;
        unsafe { pg_global::result(|| sift_rs_preagg_v2_skip_granule(&mut *pa, g)) };
    }
}
pub(crate) fn sift_lookup_raw_abort(rc: Option<&mut SiftLookupRawCubeBuild>) {
    if let Some(rc) = rc {
        rc.skip = true;
    }
}
pub(crate) fn sift_lookup_raw_used(rc: Option<&SiftLookupRawCubeBuild>) -> u64 {
    let Some(rc) = rc.filter(|rc| !rc.skip) else {
        return 0;
    };
    rc.budget.used_exempt + rc.budget.used[0] + rc.budget.used[1] + unsafe { lookup_dicts_used_bytes(&rc.dict) }
}
#[repr(C)]
struct RawCopyCtx {
    dst: *mut SiftLookupRawCubeBuild,
    src: *const CLookupRawCubePart,
}
unsafe fn raw_copy_key(arg: *mut c_void, leaf: c_int, key: *mut i64) -> bool {
    unsafe {
        let c = &*arg.cast::<RawCopyCtx>();
        if leaf < c_int::from(SIFT_DERIVED_LEAF_BASE) {
            return true;
        }
        let slot = leaf - c_int::from(SIFT_DERIVED_LEAF_BASE);
        let dst = &mut *c.dst;
        if slot < 0 || slot >= dst.n_raw {
            return false;
        }
        let dict = &(*c.src).dict[slot as usize];
        let k = *key as u64;
        if k >= u64::from(dict.n) {
            return false;
        }
        let off = *dict.off.add(k as usize);
        let len = *dict.off.add((k as usize) + 1) - off;
        let bytes = opt_slice(dict.bytes.add(off as usize).cast::<u8>(), len as usize);
        let Some(code) = raw_dict_intern(dst, slot as usize, bytes) else {
            return false;
        };
        *key = i64::from(code);
        true
    }
}
pub(crate) unsafe fn sift_lookup_raw_copy_granule(
    rc: Option<&mut SiftLookupRawCubeBuild>,
    src: &SiftDerivedListPart,
    g: u32,
    slot: u32,
    gd: *const CGranuleDesc,
) -> bool {
    crate::host::f2c_phase_visit(crate::f2::consts::F2C_PV_RAW_COPY_GRANULE);
    let Some(rc) = rc else {
        return false;
    };
    unsafe {
        if rc.skip {
            return false;
        }
        let rcp_ptr = sift_derived_list_raw_cube(src);
        let Some(rcp) = rcp_ptr.as_ref() else {
            rc.skip = true;
            return false;
        };
        let mut dim_from = [[0i8; SIFT_PREAGG_MAX_DIMS]; SIFT_PREAGG_MAX_CUBES];
        if !sift_raw_cube_source_view(
            &rc.raw_plan,
            rc.base_ncols,
            rc.n_raw,
            &*rcp.preagg,
            &mut rc.source_view,
            &mut dim_from,
        ) {
            rc.skip = true;
            return false;
        }
        let pa_ptr = rc.pa;
        let rel = src.source;
        let sv = &raw const rc.source_view;
        let pa_sec = rcp.pa_sec;
        let mut ctx = RawCopyCtx { dst: core::ptr::from_mut(rc), src: rcp_ptr };
        let ok = crate::storage::lookup::build_read::copy_granule_with_key(
            (pa_ptr, rel, sv, pa_sec),
            (g, slot, gd),
            (Some(raw_copy_key), (&raw mut ctx).cast()),
        );
        if !ok {
            rc.skip = true;
            return false;
        }
        let pa = &*pa_ptr;
        let nc = pa.plan.ncubes as usize;
        for (k, dmap) in dim_from.iter().enumerate().take(nc) {
            let cd = &pa.plan.cube[k];
            let csize = cd.cell_size();
            let buf = opt_slice_mut(pa.cells[k].data, pa.cells[k].len as usize);
            let first = *pa.first[k].add(slot as usize);
            let last = *pa.first[k].add((slot as usize) + 1);
            crate::host::f2c_phase_visit(crate::f2::consts::F2C_PV_RAW_ORDER_DIMS);
            order_copied_dims_cells(buf, first, last, csize, cd.ndims, dmap);
        }
        true
    }
}
pub(crate) unsafe fn sift_lookup_raw_finish(
    rc: Option<&SiftLookupRawCubeBuild>,
    ng: u32,
    images: *const *const SiftDictEnc,
    len_out: &mut u64,
) -> *mut c_void {
    *len_out = 0;
    let Some(rc) = rc.filter(|_| ng > 0) else {
        return ptr::null_mut();
    };
    unsafe {
        if rc.skip || rc.pa.is_null() {
            return ptr::null_mut();
        }
        let pa = rc.pa;
        if !images.is_null() {
            let mut remap_ok = false;
            pg_global::result(|| sift_rs_preagg_v2_remap_images(&mut *pa, ng, images, rc.base_ncols, &mut remap_ok));
            if !remap_ok {
                return ptr::null_mut();
            }
        }
        let (dwire, dlen, mut rank, nrank) = finish_lookup_dicts(&rc.dict, rc.n_raw as usize);
        sift_preagg_v2_rank_leaves(&mut *pa, rc.base_ncols, rc.n_raw, rank.as_mut_ptr(), nrank.as_ptr());
        let mut pa_ptr = ptr::null_mut();
        let mut pa_len: u64 = 0;
        pg_global::result(|| sift_rs_preagg_v2_finish_ng(pa, ng, &mut pa_len, &mut pa_ptr));
        for r in rank {
            sift_pg_base::guard::free_opt(r);
        }
        let mut sec_ptr: *mut u8 = ptr::null_mut();
        if !pa_ptr.is_null() {
            let (raw_sec, slen) = {
                let d0 = opt_slice(dwire[0], dlen[0] as usize);
                let d1 = opt_slice(dwire[1], dlen[1] as usize);
                let pa_sl = opt_slice(pa_ptr.cast::<u8>(), pa_len as usize);
                let wires: &[&[u8]] = if rc.n_raw >= 2 { &[d0, d1] } else { &[d0] };
                let sec = assemble_raw_cube_section(ng, rc.raw_plan.ncubes as u16, wires, pa_sl);
                let p = host_alloc_bytes(sec.len(), false);
                if !sec.is_empty() && !p.is_null() {
                    sift_pg_base::guard::write_slice(p, sec.as_ref());
                }
                (p, sec.len() as u64)
            };
            sec_ptr = raw_sec;
            *len_out = slen;
            sift_host_free(pa_ptr);
        }
        for d in dwire {
            sift_pg_base::guard::free_opt(d);
        }
        sec_ptr.cast()
    }
}
pub unsafe fn sift_rs_lookup_raw_decode_api(
    sec: *const c_void,
    len: u64,
    _ncols: c_int,
    h: *mut CLookupRawHdr,
    dict: *mut SiftPartDictC,
) -> *const c_char {
    let bytes = unsafe { opt_slice(sec.cast::<u8>(), len as usize) };
    let dec = match lookup_raw_decode_validate(bytes) {
        Ok(d) => d,
        Err(RawCubeDecodeErr::Truncated) => {
            return c"the lookup raw cube header is truncated".as_ptr();
        }
        Err(RawCubeDecodeErr::InvalidHeader) => {
            return c"the lookup raw cube header has invalid fields".as_ptr();
        }
        Err(RawCubeDecodeErr::PreaggOutOfBounds) => {
            return c"the lookup raw cube embedded pre-aggregate lies outside the section".as_ptr();
        }
        Err(RawCubeDecodeErr::InvalidDict) => {
            return c"a lookup raw cube dictionary is invalid".as_ptr();
        }
    };
    unsafe {
        copy_hdr_and_dicts(sec, h, &dec.dicts, usize::from(dec.n_raw), |d| (d.n, d.off_pos, d.bytes_pos), dict);
    }
    ptr::null()
}
pub unsafe fn sift_lookup_raw_open(
    rel: &sift_abi::HostRel,
    part: *const CSiftPart,
    cx: *mut sift_abi::HostMemCtx,
) -> *mut CLookupRawCubePart {
    unsafe {
        let sec = sift_part_section(part, SEC_LOOKUP_RAW_CUBE);
        if sec.is_null() {
            return ptr::null_mut();
        }
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.raw_cube_reads += 1;
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let mut len: u64 = 0;
        let data: *mut c_char = part_read_section(rel.as_ptr(), part, SEC_LOOKUP_RAW_CUBE, &mut len);
        let rcp_ptr = host_alloc_bytes(size_of::<CLookupRawCubePart>(), true).cast::<CLookupRawCubePart>();
        let rcp = &mut *rcp_ptr;
        let err = sift_rs_lookup_raw_decode_api(
            data.cast(),
            len,
            i32::from((*part).hdr().ncols),
            &raw mut rcp.hdr,
            rcp.dict.as_mut_ptr(),
        );
        if !err.is_null() {
            drop(_mcxt);
            return ptr::null_mut();
        }
        let mut preagg_out = ptr::null_mut();
        let pa_off = u64::from(rcp.hdr.preagg_off);
        let pa_len = u64::from(rcp.hdr.preagg_len);
        let n_raw = c_int::from(rcp.hdr.n_raw);
        sift_pg_base::pg::frame::pg_result(rel.as_ptr(), || {
            sift_rs_preagg_part_open_embedded(rel, part, SEC_LOOKUP_RAW_CUBE, pa_off, pa_len, n_raw, &mut preagg_out)
        });
        rcp.preagg = preagg_out;
        rcp.pa_sec = data.add(rcp.hdr.preagg_off as usize);
        rcp.pa_len = pa_len;
        drop(_mcxt);
        rcp_ptr
    }
}
