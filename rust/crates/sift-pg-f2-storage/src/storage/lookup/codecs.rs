use crate::c::sift_host_free;
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::structs::CSiftPart;
use crate::f2::storage::abi::{
    DERIVED_DICT_BYTES, SEC_LOOKUP_RAW_CUBE, SIFT_DICT_KIND_STR, mcxt_reset_raw as MemoryContextReset,
};
use crate::f2::storage::lookup::raw_map::{
    CDerivedListHdr, CRawCubeMap, sift_raw_cube_map_build, sift_raw_cube_source_view,
};
use crate::f2::storage::part::base::api::part_section;
use crate::f2::storage::preagg::types::SiftPreaggCubeDesc;
use crate::f2::storage::preagg::v2_add::{
    SiftRsPreaggV2AddSelectedArgs, sift_rs_preagg_v2_add_selected, sift_rs_preagg_v2_grow,
    sift_rs_preagg_v2_remap_images, sift_rs_preagg_v2_skip_granule,
};
use crate::f2::storage::preagg::v2_join::sift_preagg_v2_copy_granule;
use crate::f2::storage::preagg::v2_stage::{
    CPreaggBudget, CPreaggBuild, sift_preagg_v2_rank_leaves, sift_rs_preagg_v2_finish_ng,
};
use crate::f2::storage::preagg::v2_wire::{CPreaggPart, open_embedded};
use crate::guard::{opt_slice, opt_slice_mut};
#[cfg(feature = "testing")]
use crate::host::sift_preagg_refresh_stats;
use crate::host::{SiftColIn, SiftPreaggPlan};
use crate::host::{SiftDerivedListPart, SiftDictEnc, SiftPartDictC, sift_format_version};
use core::ffi::{c_char, c_int};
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
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_base::zero::FromZeros;
pub fn copy_hdr_and_dicts<H, T>(
    bytes: &[u8],
    dicts: &[T],
    n: usize,
    extract: fn(&T) -> (u32, usize, usize),
    out: &mut [core::mem::MaybeUninit<SiftPartDictC>],
) -> H {
    unsafe {
        for (i, d) in dicts.iter().enumerate().take(n) {
            let (dn, off_pos, bytes_pos) = extract(d);
            out[i].write(SiftPartDictC {
                col: SIFT_DERIVED_LEAF_BASE + (i as u16),
                kind: SIFT_DICT_KIND_STR as u8,
                _pad: 0,
                n: dn,
                off: bytes[off_pos..].as_ptr().cast::<u32>().cast_mut(),
                bytes: bytes[bytes_pos..].as_ptr().cast::<c_char>().cast_mut(),
                fsst: ptr::null_mut(),
                zstd_ddict: ptr::null_mut(),
            });
        }
        bytes.as_ptr().cast::<H>().read_unaligned()
    }
}
pub(crate) fn lookup_dicts_used_bytes(dicts: [Option<&LookupDictBuilder>; 2]) -> u64 {
    dicts.into_iter().flatten().map(LookupDictBuilder::used_bytes).sum()
}
#[derive(Default)]
pub(crate) struct LookupImages<'a> {
    pub wires: [&'a [u8]; 2],
    pub ranks: [&'a [u32]; 2],
}
pub(crate) fn finish_lookup_dicts<'a>(cx: McxtRef<'a>, dicts: [Option<&LookupDictBuilder>; 2]) -> LookupImages<'a> {
    // SAFETY: `cx` is a live memory context; `LookupImages` holds only slices in `cx`.
    pg_global::result_out(LookupImages::default(), |images| {
        for (i, dict) in dicts.into_iter().enumerate() {
            if let Some(dict) = dict {
                let (wire, rank) = dict.finish_wire();
                images.wires[i] = cx.alloc_slice(&wire)?;
                images.ranks[i] = cx.alloc_slice(&rank)?;
            }
        }
        Ok(())
    })
}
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
#[derive(Copy, Clone, Debug, Default)]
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
sift_pg_base::from_zeros!(SiftLookupRawCubeBuild);
pub(crate) fn sift_lookup_raw_begin<'a>(
    cx: McxtRef<'a>,
    opr: &SiftPreaggPlan,
    hr: &CDerivedListHdr,
    ng: u32,
    cap: u64,
    force_f24: bool,
) -> Option<&'a mut SiftLookupRawCubeBuild> {
    if !sift_lookup_raw_eligible(opr, hr, force_f24) {
        return None;
    }
    unsafe {
        let cx_ptr = cx.as_ptr();
        let n_raw = if hr.raw_key_leaf[1] >= 0 { 2 } else { 1 };
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx_ptr);
        let rc = sift_pg_base::pg::entry::run(ptr::null_mut(), || Ok(cx.zeroed::<SiftLookupRawCubeBuild>()?)).leak();
        rc.cx = cx_ptr;
        rc.gcx =
            (crate::host::bindings().crt.sift_mem_allocset_create)(cx_ptr, c"sift raw cube granule".as_ptr()).cast();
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
            let d = match sift_pg_base::pg::mcxt::pg_own_box(cx_ptr, LookupDictBuilder::new(DERIVED_DICT_BYTES as u64))
            {
                Ok((d, _)) => d,
                Err(e) => {
                    drop(_mcxt);
                    crate::storage::common::raise_sift_err(e)
                }
            };
            rc.dict[i] = d;
        }
        rc.budget = CPreaggBudget::capped(cap);
        rc.pa = (crate::host::bindings().preagg.sift_preagg_v2_begin)(&rc.raw_plan, ng, Some(&mut rc.budget));
        drop(_mcxt);
        Some(rc)
    }
}
pub(crate) fn sift_lookup_elem_str<'a>(cr: &'a SiftColIn, dict: Option<&'a SiftDictEnc>, e: u32) -> Option<&'a [u8]> {
    use sift_pg_base::guard::some_slice;
    unsafe {
        let idx = e as usize;
        if some_slice(cr.isnull, idx + 1).is_some_and(|s| s[idx])
            || some_slice(cr.tag, idx + 1).is_some_and(|s| s[idx] == SIFT_COLTAG_JNULL)
        {
            return None;
        }
        if let Some(dcodes) = some_slice(cr.dcode, idx + 1) {
            let code = dcodes[idx] as usize;
            let dr = dict?;
            let p = some_slice(dr.p, code + 1)?[code];
            let len = some_slice(dr.len, code + 1)?[code] as usize;
            return some_slice(p.cast(), len);
        }
        let p = some_slice(cr.s, idx + 1)?[idx];
        let len = some_slice(cr.slen, idx + 1)?[idx] as usize;
        some_slice(p.cast(), len)
    }
}
pub(crate) fn sift_lookup_raw_add(
    rc: Option<&mut SiftLookupRawCubeBuild>,
    g: u32,
    cols_s: &[SiftColIn],
    dicts: &[Option<&SiftDictEnc>],
    nrows: c_int,
    selected: Option<&[bool]>,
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
        let all = callback_result(alloc_typed::<SiftColIn>(raw_ncols, true));
        let all_sl = opt_slice_mut(all, raw_ncols);
        let adict = callback_result(alloc_typed::<*const SiftDictEnc>(raw_ncols, true));
        all_sl[..base_ncols].copy_from_slice(&cols_s[..base_ncols]);
        sift_pg_base::guard::copy_opt(dicts.as_ptr().cast(), adict, base_ncols);
        let mut ok = true;
        for i in 0..(rc.n_raw as usize) {
            let rleaf = rc.h.raw_key_leaf[i] as usize;
            let alloc_n = (n as usize).max(1);
            let code = callback_result(alloc_typed::<u32>(alloc_n, true));
            let null_arr = callback_result(alloc_typed::<bool>(alloc_n, false));
            let rdict = dicts[rleaf];
            let code_s = opt_slice_mut(code, n as usize);
            let null_s = opt_slice_mut(null_arr, n as usize);
            for e in 0..n {
                let Some(bytes) = sift_lookup_elem_str(&cols_s[rleaf], rdict, e) else {
                    null_s[e as usize] = true;
                    continue;
                };
                null_s[e as usize] = false;
                let Some(cval) = raw_dict_intern(rc, i, bytes) else {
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
            all_sl[base_ncols + i] = col_in;
        }
        if ok && rc.h.bypass_leaf >= 0 {
            let bl = rc.h.bypass_leaf as usize;
            let flag = &cols_s[bl];
            let nr = nrows.max(1) as usize;
            let bnull = callback_result(alloc_typed::<bool>(nr, false));
            let bval = callback_result(alloc_typed::<i64>(nr, true));
            let isnull_opt = sift_pg_base::guard::some_slice(flag.isnull, nrows.max(0) as usize);
            let tags_opt = sift_pg_base::guard::some_slice(flag.tag, nrows.max(0) as usize);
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
            all_sl[bl] = bcol;
        }
        if ok {
            let pa = rc.pa;
            pg_global::result(|| sift_rs_preagg_v2_grow(&mut *pa, g + 1));
            let mut add_ok = false;
            pg_global::result(|| {
                sift_rs_preagg_v2_add_selected(SiftRsPreaggV2AddSelectedArgs {
                    b: pa,
                    g,
                    cols: all,
                    nrows,
                    dicts: adict,
                    selected: selected.map_or(ptr::null(), <[bool]>::as_ptr),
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
pub(crate) fn sift_lookup_raw_skip_granule(rc: Option<&SiftLookupRawCubeBuild>, g: u32) {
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
    if rc.skip {
        return 0;
    }
    rc.budget.used_bytes() + unsafe { lookup_dicts_used_bytes(rc.dict.map(|p| p.as_ref())) }
}
/// Maps a code of a stored cube of lookup rows to the dictionaries of the one that is built.
fn map_raw_key(
    dicts: &mut [Option<&mut LookupDictBuilder>],
    source: &CLookupRawCubePart,
    leaf: c_int,
    key: i64,
) -> Option<i64> {
    let slot = leaf - c_int::from(SIFT_DERIVED_LEAF_BASE);
    if slot < 0 {
        return Some(key);
    }
    let dict = source.dict.get(slot as usize).filter(|dict| (key as u64) < u64::from(dict.n))?;
    // SAFETY: the caller has both cubes open, and the dictionary has the string of each of its codes.
    unsafe {
        let builder = dicts.get_mut(slot as usize)?.as_deref_mut()?;
        let offs = sift_pg_base::guard::some_slice(dict.off, dict.n as usize + 1)?;
        let (off, end) = (offs[key as usize] as usize, offs[key as usize + 1] as usize);
        builder.intern(&opt_slice(dict.bytes.cast::<u8>(), end)[off..]).map(i64::from)
    }
}
pub(crate) fn sift_lookup_raw_copy_granule(
    rc: Option<&mut SiftLookupRawCubeBuild>,
    src: &SiftDerivedListPart,
    g: u32,
    slot: u32,
    gd: &CGranuleDesc,
) -> bool {
    (crate::host::bindings().preagg.f2c_phase_visit)(crate::f2::consts::F2C_PV_RAW_COPY_GRANULE);
    let Some(rc) = rc else {
        return false;
    };
    unsafe {
        if rc.skip {
            return false;
        }
        let rcp_ptr = (crate::host::bindings().preagg.sift_derived_list_raw_cube)(src);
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
        let mut dicts = rc.dict.map(|p| p.as_mut());
        let cells = &rc.source_view;
        let ok = pg_global::result_out(false, |complete| {
            let mut map_key = |leaf, key| Ok(map_raw_key(&mut dicts, rcp, leaf, key));
            *complete = sift_preagg_v2_copy_granule(
                &mut *pa_ptr,
                cells,
                opt_slice(rcp.pa_sec.cast(), rcp.pa_len as usize),
                g,
                slot,
                gd,
                Some(&mut map_key),
            )?;
            Ok(())
        });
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
            let firsts = sift_pg_base::guard::some_slice(pa.first[k], slot as usize + 2).unwrap_or(&[]);
            let (first, last) = (firsts[slot as usize], firsts[slot as usize + 1]);
            (crate::host::bindings().preagg.f2c_phase_visit)(crate::f2::consts::F2C_PV_RAW_ORDER_DIMS);
            order_copied_dims_cells(buf, first, last, csize, cd.ndims, dmap);
        }
        true
    }
}
pub(crate) fn sift_lookup_raw_finish(
    rc: &SiftLookupRawCubeBuild,
    ng: u32,
    images: Option<&[Option<&SiftDictEnc>]>,
) -> Option<crate::host::HostBytes> {
    if rc.skip || ng == 0 {
        return None;
    }
    unsafe {
        let pa = rc.pa.as_mut()?;
        if let Some(images) = images {
            let mut remap_ok = false;
            pg_global::result(|| sift_rs_preagg_v2_remap_images(pa, ng, images, &mut remap_ok));
            if !remap_ok {
                return None;
            }
        }
        let n = rc.n_raw as usize;
        let dicts = finish_lookup_dicts(&*sift_pg_base::pg::mcxt_current(), rc.dict.map(|p| p.as_ref()));
        sift_preagg_v2_rank_leaves(pa, rc.base_ncols, rc.n_raw);
        let section = pg_global::result_out(None, |out| {
            *out = sift_rs_preagg_v2_finish_ng(pa, ng, &dicts.ranks[..n])?;
            Ok(())
        })?;
        let raw = assemble_raw_cube_section(ng, rc.raw_plan.ncubes as u16, &dicts.wires[..n], section);
        sift_host_free(section.as_mut_ptr());
        let result = crate::host::HostBytes::copy(&raw);
        drop(raw);
        pg_global::result_out(None, |out| {
            *out = Some(result?);
            Ok(())
        })
    }
}
pub fn decode_raw_cube(
    bytes: &[u8],
    dict: &mut [core::mem::MaybeUninit<SiftPartDictC>],
) -> Result<CLookupRawHdr, &'static core::ffi::CStr> {
    let dec = match lookup_raw_decode_validate(bytes) {
        Ok(d) => d,
        Err(RawCubeDecodeErr::Truncated) => {
            return Err(c"the lookup raw cube header is truncated");
        }
        Err(RawCubeDecodeErr::InvalidHeader) => {
            return Err(c"the lookup raw cube header has invalid fields");
        }
        Err(RawCubeDecodeErr::PreaggOutOfBounds) => {
            return Err(c"the lookup raw cube embedded pre-aggregate lies outside the section");
        }
        Err(RawCubeDecodeErr::InvalidDict) => {
            return Err(c"a lookup raw cube dictionary is invalid");
        }
    };
    Ok(copy_hdr_and_dicts(bytes, &dec.dicts, usize::from(dec.n_raw), |d| (d.n, d.off_pos, d.bytes_pos), dict))
}
pub fn sift_lookup_raw_open<'a>(
    rel: &sift_abi::HostRel,
    part: &CSiftPart,
    cx: McxtRef<'a>,
) -> Option<&'a mut CLookupRawCubePart> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch_to(cx);
        sift_pg_base::pg::frame::pg_result_out_on(Some(rel), None, |out| {
            let Some(data) = part_section(rel, part, SEC_LOOKUP_RAW_CUBE)? else { return Ok(()) };
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.raw_cube_reads += 1;
            }
            let mut rcp = CLookupRawCubePart::default();
            let Ok(hdr) = decode_raw_cube(data, crate::storage::granule::slots(&mut rcp.dict)) else {
                return Ok(());
            };
            rcp.hdr = hdr;
            let pa_off = u64::from(rcp.hdr.preagg_off);
            rcp.pa_len = u64::from(rcp.hdr.preagg_len);
            rcp.preagg = open_embedded(rel, part, SEC_LOOKUP_RAW_CUBE, pa_off, rcp.pa_len, c_int::from(rcp.hdr.n_raw))?;
            rcp.pa_sec = data[pa_off as usize..].as_ptr().cast();
            *out = Some(cx.alloc(rcp)?);
            Ok(())
        })
    }
}
