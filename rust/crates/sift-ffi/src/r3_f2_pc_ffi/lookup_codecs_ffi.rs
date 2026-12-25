//! Direct Rust orchestration replacing `src/col/f2/lookup/raw_cube.c`,
//! backed by `#![forbid(unsafe_code)]` `sift-f2-part::{lookup_codecs, lookup_raw_cube, lookup_dict}`.
//!
//! Eliminates all 4 `sift_rs_lookup_raw_*` micro-FFI exports.

use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::agg::{SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::SIFT_COLTAG_JNULL;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_f2_part::lookup::{RawCubeShape, SIFT_DERIVED_LEAF_BASE};
use sift_f2_part::lookup_codecs::{
    RawCubeDecodeErr, lookup_raw_decode_validate, order_copied_dims_cells,
};
use sift_f2_part::lookup_dict::{LookupDictBuilder, extract_bypass_column};
use sift_f2_part::lookup_raw_cube::{assemble_raw_cube_section, deduplicate_raw_cubes};
use sift_f2_preagg::wire::{SIFT_PCUBE_PER_FACT, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS};

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListPart;
use crate::f2c_preagg_derived_ffi::lookup_read_api::sift_derived_list_raw_cube;
use crate::f2c_preagg_derived_ffi::preagg_distinct::SiftDictEnc;
use crate::f2c_preagg_derived_ffi::preagg_ops::SiftPartDictC;
use crate::f2c_preagg_derived_ffi::preagg_plan::{SiftColIn, SiftPreaggPlan};
use crate::f2c_preagg_derived_ffi::sift_format_version;
#[cfg(feature = "testing")]
use crate::f2c_preagg_derived_ffi::sift_preagg_refresh_stats;
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::abi_structs::CSiftPart;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;

use super::lookup_raw_map::{
    CDerivedListHdr, CRawCubeMap, sift_raw_cube_map_build, sift_raw_cube_source_view,
};
use super::pg_rs_call;
use super::preagg_v2_add::{
    sift_rs_preagg_v2_add_selected, sift_rs_preagg_v2_grow, sift_rs_preagg_v2_remap_images,
    sift_rs_preagg_v2_skip_granule,
};
use super::preagg_v2_join::sift_rs_preagg_v2_copy_granule;
use super::preagg_v2_stage::{
    CPreaggBudget, CPreaggBuild, sift_preagg_v2_rank_leaves, sift_rs_preagg_v2_finish_ng,
};
use super::preagg_v2_wire::{CPreaggPart, sift_rs_preagg_part_open_embedded};

const SEC_LOOKUP_RAW_CUBE: u16 = 0x021C;
const DERIVED_DICT_BYTES: u64 = 32u64 << 20;
const SIFT_PAG_BUDGET_SLACK: u64 = 64u64 << 10;
const SIFT_DICT_KIND_STR: u8 = 0;

/// Shared helper: copies header `H` and populates `dict[0..n]` from decoded descriptors.
///
/// # Safety
/// `sec`, `h`, and `out[0..n]` must be valid.
pub(crate) unsafe fn copy_hdr_and_dicts<H, T>(
    sec: *const c_void,
    h: *mut H,
    dicts: &[T],
    n: usize,
    extract: fn(&T) -> (u32, usize, usize),
    out: *mut SiftPartDictC,
) {
    let base = sec.cast::<u8>();
    // SAFETY: `sec` holds `size_of::<H>()` readable bytes; `h` is writable.
    unsafe { ptr::copy_nonoverlapping(base, h.cast::<u8>(), size_of::<H>()) };
    for (i, d) in dicts.iter().enumerate().take(n) {
        let (dn, off_pos, bytes_pos) = extract(d);
        // SAFETY: `base` covers `off_pos`/`bytes_pos` and `out.add(i)` is writable.
        unsafe {
            out.add(i).write(SiftPartDictC {
                col: SIFT_DERIVED_LEAF_BASE + (i as u16),
                kind: SIFT_DICT_KIND_STR,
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

/// Shared helper: returns combined `used_bytes()` for up to two `LookupDictBuilder`s.
///
/// # Safety
/// Each non-null pointer in `dicts` must be a live `LookupDictBuilder`.
pub(crate) unsafe fn lookup_dicts_used_bytes(dicts: &[*mut LookupDictBuilder; 2]) -> u64 {
    let mut sum = 0u64;
    for &p in dicts {
        if !p.is_null() {
            // SAFETY: `p` is a live `LookupDictBuilder`.
            sum += unsafe { (*p).used_bytes() };
        }
    }
    sum
}

/// Shared helper: serializes `n` lookup dictionaries into PG-allocated wire & rank buffers.
///
/// # Safety
/// `dicts[0..n]` must be live `LookupDictBuilder`s.
pub(crate) unsafe fn finish_lookup_dicts(
    dicts: &[*mut LookupDictBuilder; 2],
    n: usize,
) -> ([*mut u8; 2], [u64; 2], [*mut u32; 2], [u32; 2]) {
    let mut dwire = [ptr::null_mut::<u8>(); 2];
    let mut dlen = [0u64; 2];
    let mut rank = [ptr::null_mut::<u32>(); 2];
    let mut nrank = [0u32; 2];
    for i in 0..n {
        // SAFETY: `dicts[i]` is live; copies out before dropping Rust `Vec`s.
        let (wire, rvec) = unsafe { (*dicts[i]).finish_wire() };
        // SAFETY: allocates in host memory context.
        let wp = unsafe { host_alloc_bytes(wire.len(), false) };
        if !wire.is_empty() && !wp.is_null() {
            // SAFETY: `wp` holds `wire.len()` writable bytes.
            unsafe { ptr::copy_nonoverlapping(wire.as_ptr(), wp, wire.len()) };
        }
        dwire[i] = wp;
        dlen[i] = wire.len() as u64;
        // SAFETY: allocates in host memory context.
        let rp =
            unsafe { host_alloc_bytes(rvec.len().max(1) * size_of::<u32>(), false) }.cast::<u32>();
        if !rvec.is_empty() && !rp.is_null() {
            // SAFETY: `rp` holds `rvec.len()` writable `u32`s.
            unsafe { ptr::copy_nonoverlapping(rvec.as_ptr(), rp, rvec.len()) };
        }
        rank[i] = rp;
        nrank[i] = rvec.len() as u32;
    }
    (dwire, dlen, rank, nrank)
}

/// C-ABI mirror of `SiftLookupDictKey` (`src/col/f2/lookup/raw_cube.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLookupDictKey {
    pub p: *const u8,
    pub len: u32,
    pub hash: u32,
}

/// C-ABI mirror of `SiftLookupDictEntry` (`src/col/f2/lookup/raw_cube.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLookupDictEntry {
    pub key: CSiftLookupDictKey,
    pub code: u32,
    pub _pad: u32,
}

const _: () = assert!(size_of::<CSiftLookupDictEntry>() == 24);

pub use sift_abi::ffi::CSiftLookupDepsSlot;
const _: () = assert!(size_of::<CSiftLookupDepsSlot>() == 64);

/// C-ABI mirror of `SiftLookupRawHdr` (`src/col/f2/lookup/raw_cube.h`, 40 bytes).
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

/// C-ABI mirror of `SiftLookupRawCubePart` (`src/col/f2/lookup/raw_cube.h`, 144 bytes).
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

/// C-ABI mirror of PostgreSQL `MemoryContextCallback` (24 bytes).
#[repr(C)]
#[derive(Debug)]
struct PgMcxtCallback {
    func: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    next: *mut c_void,
}

/// Opaque PG-context-owned builder replacing `struct SiftLookupRawCubeBuild`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftLookupRawCubeBuild {
    cx: *mut c_void,
    gcx: *mut c_void,
    h: CDerivedListHdr,
    out_plan: SiftPreaggPlan,
    raw_plan: SiftPreaggPlan,
    map: [CRawCubeMap; SIFT_PREAGG_MAX_CUBES],
    base_ncols: c_int,
    n_raw: c_int,
    dict: [*mut LookupDictBuilder; 2],
    dict_cb: PgMcxtCallback,
    budget: CPreaggBudget,
    pa: *mut CPreaggBuild,
    source_view: CPreaggPart,
    skip: bool,
}

use crate::f2c_preagg_derived_ffi::preagg_api::engine_v2::sift_preagg_v2_begin;

unsafe extern "C" {
    fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void;
    fn MemoryContextReset(cx: *mut c_void);
    fn MemoryContextRegisterResetCallback(cx: *mut c_void, cb: *mut PgMcxtCallback);
    fn sift_part_read_section(
        rel: *mut c_void,
        part: *const CSiftPart,
        tag: u16,
        len: *mut u64,
    ) -> *mut c_char;
}

unsafe extern "C" fn raw_dicts_reset_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: `arg` is a `SiftLookupRawCubeBuild` registered in `sift_lookup_raw_begin`.
    let rc = unsafe { &mut *arg.cast::<SiftLookupRawCubeBuild>() };
    for slot in &mut rc.dict {
        if !slot.is_null() {
            // SAFETY: created via `Box::into_raw`.
            unsafe { drop(Box::from_raw(*slot)) };
            *slot = ptr::null_mut();
        }
    }
}

unsafe fn raw_dict_intern(
    rc: *mut SiftLookupRawCubeBuild,
    i: usize,
    p: *const c_char,
    len: u32,
    code_out: &mut u32,
) -> bool {
    // SAFETY: `rc` and `rc.dict[i]` are live; `p` covers `len` readable bytes.
    let dict = unsafe { &mut *(*rc).dict[i] };
    // SAFETY: `p` covers `len` readable bytes when `len > 0`.
    let bytes = unsafe { opt_slice(p.cast::<u8>(), len as usize) };
    match dict.intern(bytes) {
        Some(c) => {
            *code_out = c;
            true
        }
        None => {
            // SAFETY: `rc` is valid.
            unsafe { (*rc).skip = true };
            false
        }
    }
}

/// Checks whether a plan + lookup header are eligible for `SEC_LOOKUP_RAW_CUBE`.
///
/// # Safety
/// `plan` and `h` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_raw_eligible(
    plan: *const SiftPreaggPlan,
    h: *const CDerivedListHdr,
    force_f24: bool,
) -> bool {
    if plan.is_null() || h.is_null() {
        return false;
    }
    // SAFETY: `plan` and `h` are non-null.
    let (pr, hr) = unsafe { (&*plan, &*h) };
    if pr.ncubes <= 0 || hr.raw_key_leaf[0] < 0 {
        return false;
    }
    // SAFETY: reads read-only GUC int.
    let fmt = unsafe { sift_format_version };
    for k in 0..(pr.ncubes as usize) {
        let cd = &pr.cube[k];
        if cd.ndistinct > 0 || cd.nsketches > 0 {
            return false;
        }
        if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 && !force_f24 && fmt < c_int::from(SIFT_F2_FMT_2_4)
        {
            return false;
        }
        let mut tmp = MaybeUninit::<SiftPreaggCubeDesc>::zeroed();
        let mut m = MaybeUninit::<CRawCubeMap>::zeroed();
        // SAFETY: `tmp` and `m` are writable stack slots.
        if !unsafe {
            sift_raw_cube_map_build(cd, h.cast(), pr.ncols, tmp.as_mut_ptr(), m.as_mut_ptr())
        } {
            return false;
        }
    }
    true
}

/// Starts building `SEC_LOOKUP_RAW_CUBE` (`sift_lookup_raw_begin`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_raw_begin(
    cx: *mut c_void,
    out_plan: *const SiftPreaggPlan,
    h: *const CDerivedListHdr,
    ng: u32,
    cap: u64,
    force_f24: bool,
) -> *mut SiftLookupRawCubeBuild {
    // SAFETY: checks eligibility with zero live `Drop` locals.
    if !unsafe { sift_lookup_raw_eligible(out_plan, h, force_f24) } {
        return ptr::null_mut();
    }
    // SAFETY: zero live `Drop` locals while calling PG allocation / context switch.
    unsafe {
        let hr = &*h;
        let opr = &*out_plan;
        let n_raw = if hr.raw_key_leaf[1] >= 0 { 2 } else { 1 };
        let old = MemoryContextSwitchTo(cx);
        let rc = host_alloc_bytes(size_of::<SiftLookupRawCubeBuild>(), true)
            .cast::<SiftLookupRawCubeBuild>();
        (*rc).cx = cx;
        (*rc).gcx = sift_mem_allocset_create(cx, c"sift raw cube granule".as_ptr());
        (*rc).h = *hr;
        (*rc).out_plan = *opr;
        (*rc).base_ncols = opr.ncols;
        (*rc).n_raw = n_raw;
        (*rc).raw_plan = *opr;
        (*rc).raw_plan.ncols = opr.ncols + n_raw;
        (*rc).raw_plan.ncubes = 0;
        (*rc).raw_plan.exempt = 0;

        let mut cands = MaybeUninit::<[SiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES]>::zeroed();
        let cands_ptr = cands.as_mut_ptr().cast::<SiftPreaggCubeDesc>();
        let nc = opr.ncubes as usize;
        for k in 0..nc {
            let _ = sift_raw_cube_map_build(
                &opr.cube[k],
                h.cast(),
                opr.ncols,
                cands_ptr.add(k),
                &raw mut (*rc).map[k],
            );
        }
        // Pure Rust deduplication; `Vec`s dropped before any subsequent PG call.
        {
            let cslice = opt_slice(cands_ptr, nc);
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
                (*rc).raw_plan.cube[j] = cslice[src_idx];
                (*rc).raw_plan.cube[j].max_groups_per_gran = max_g;
                if is_ex && j < 64 {
                    ex_mask |= 1u64 << j;
                }
            }
            (*rc).raw_plan.ncubes = kept.len() as c_int;
            (*rc).raw_plan.exempt = ex_mask;
        }
        (*rc).dict_cb = PgMcxtCallback {
            func: Some(raw_dicts_reset_cb),
            arg: rc.cast(),
            next: ptr::null_mut(),
        };
        MemoryContextRegisterResetCallback(cx, &raw mut (*rc).dict_cb);
        for i in 0..(n_raw as usize) {
            (*rc).dict[i] = Box::into_raw(Box::new(LookupDictBuilder::new(DERIVED_DICT_BYTES)));
        }
        (*rc).budget = CPreaggBudget {
            slack: SIFT_PAG_BUDGET_SLACK,
            cap,
            ..CPreaggBudget::default()
        };
        (*rc).pa = sift_preagg_v2_begin(&raw const (*rc).raw_plan, ng, &raw mut (*rc).budget);
        MemoryContextSwitchTo(old);
        rc
    }
}

/// Extracts element `e`'s string pointer and length from a `SiftColIn` + optional `SiftDictEnc`.
///
/// # Safety
/// `c`, `p`, and `len` must be valid; `dict` valid when `c.dcode` is non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_elem_str(
    c: *const SiftColIn,
    dict: *const SiftDictEnc,
    e: u32,
    p: *mut *const c_char,
    len: *mut u32,
) -> bool {
    // SAFETY: caller guarantees valid pointers and index `e`.
    unsafe {
        let cr = &*c;
        let idx = e as usize;
        if (!cr.isnull.is_null() && *cr.isnull.add(idx))
            || (!cr.tag.is_null() && *cr.tag.add(idx) == SIFT_COLTAG_JNULL)
        {
            p.write(ptr::null());
            len.write(0);
            return false;
        }
        if !cr.dcode.is_null() {
            let code = *cr.dcode.add(idx) as usize;
            let dr = &*dict;
            p.write(*dr.p.add(code));
            len.write(*dr.len.add(code));
            return true;
        }
        p.write(*cr.s.add(idx));
        len.write(*cr.slen.add(idx));
        true
    }
}

/// Adds one granule to a `SiftLookupRawCubeBuild` (`sift_lookup_raw_add`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_raw_add(
    rc: *mut SiftLookupRawCubeBuild,
    g: u32,
    cols: *const SiftColIn,
    dicts: *const *const SiftDictEnc,
    nrows: c_int,
    selected: *const bool,
    bytes: u64,
) -> bool {
    if rc.is_null() {
        return false;
    }
    // SAFETY: zero live `Drop` locals across PG allocations / context switches.
    unsafe {
        if (*rc).skip {
            return false;
        }
        let old = MemoryContextSwitchTo((*rc).gcx);
        let base_ncols = (*rc).base_ncols as usize;
        let raw_ncols = (*rc).raw_plan.ncols as usize;
        let lg1 = (*rc).h.list_group1;
        let mut list = cols.add((lg1 - 1) as usize);
        for c in 0..base_ncols {
            let cc = cols.add(c);
            if !(*cc).eoff.is_null() && i16::try_from((*cc).group1).unwrap_or(-1) == lg1 {
                list = cc;
                break;
            }
        }
        let base = *(*list).eoff;
        let n = *(*list).eoff.add(nrows as usize) - base;
        let all = host_alloc_bytes(raw_ncols * size_of::<SiftColIn>(), true).cast::<SiftColIn>();
        let adict = host_alloc_bytes(raw_ncols * size_of::<*const SiftDictEnc>(), true)
            .cast::<*const SiftDictEnc>();
        ptr::copy_nonoverlapping(cols, all, base_ncols);
        if !dicts.is_null() {
            ptr::copy_nonoverlapping(dicts, adict, base_ncols);
        }
        let mut ok = true;
        for i in 0..((*rc).n_raw as usize) {
            let rleaf = (*rc).h.raw_key_leaf[i] as usize;
            let alloc_n = (n as usize).max(1);
            let code = host_alloc_bytes(alloc_n * size_of::<u32>(), true).cast::<u32>();
            let null_arr = host_alloc_bytes(alloc_n, false).cast::<bool>();
            let rdict = if dicts.is_null() {
                ptr::null()
            } else {
                *dicts.add(rleaf)
            };
            for e in 0..n {
                let mut p: *const c_char = ptr::null();
                let mut plen: u32 = 0;
                if !sift_lookup_elem_str(cols.add(rleaf), rdict, e, &mut p, &mut plen) {
                    null_arr.add(e as usize).write(true);
                } else {
                    null_arr.add(e as usize).write(false);
                    let mut cval = 0u32;
                    if !raw_dict_intern(rc, i, p, plen, &mut cval) {
                        ok = false;
                        break;
                    }
                    code.add(e as usize).write(cval);
                }
            }
            if !ok {
                break;
            }
            let mut col_in = MaybeUninit::<SiftColIn>::zeroed().assume_init();
            col_in.kind = SIFT_CELL_STR;
            col_in.group1 = lg1 as u16;
            col_in.dcode = code;
            col_in.isnull = null_arr;
            all.add(base_ncols + i).write(col_in);
        }
        if ok && (*rc).h.bypass_leaf >= 0 {
            let bl = (*rc).h.bypass_leaf as usize;
            let flag = &*cols.add(bl);
            let nr = nrows.max(1) as usize;
            let bnull = host_alloc_bytes(nr, false).cast::<bool>();
            let bval = host_alloc_bytes(nr * size_of::<i64>(), true).cast::<i64>();
            let isnull_opt = if flag.isnull.is_null() {
                None
            } else {
                Some(opt_slice(flag.isnull, nrows.max(0) as usize))
            };
            let tags_opt = if flag.tag.is_null() {
                None
            } else {
                Some(opt_slice(flag.tag, nrows.max(0) as usize))
            };
            extract_bypass_column(
                isnull_opt,
                tags_opt,
                nrows.max(0) as usize,
                opt_slice_mut(bnull, nrows.max(0) as usize),
                opt_slice_mut(bval, nrows.max(0) as usize),
            );
            let mut bcol = MaybeUninit::<SiftColIn>::zeroed().assume_init();
            bcol.kind = SIFT_CELL_INT;
            bcol.i = bval;
            bcol.isnull = bnull;
            all.add(bl).write(bcol);
        }
        if ok {
            let pa = (*rc).pa;
            pg_rs_call(ptr::null_mut(), |eb| sift_rs_preagg_v2_grow(pa, g + 1, eb));
            let mut add_ok = false;
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_preagg_v2_add_selected(
                    pa,
                    g,
                    all.cast(),
                    nrows,
                    adict.cast(),
                    selected,
                    bytes,
                    &mut add_ok,
                    eb,
                )
            });
            ok = add_ok;
        }
        if !ok {
            (*rc).skip = true;
        }
        MemoryContextSwitchTo(old);
        MemoryContextReset((*rc).gcx);
        ok
    }
}

/// Skips granule `g` in a `SiftLookupRawCubeBuild`.
///
/// # Safety
/// `rc` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_raw_skip_granule(rc: *mut SiftLookupRawCubeBuild, g: u32) {
    if rc.is_null() {
        return;
    }
    // SAFETY: `rc` is valid.
    unsafe {
        if !(*rc).skip && !(*rc).pa.is_null() {
            let pa = (*rc).pa;
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_preagg_v2_skip_granule(pa, g, eb)
            });
        }
    }
}

/// Marks a `SiftLookupRawCubeBuild` skipped.
///
/// # Safety
/// `rc` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_raw_abort(rc: *mut SiftLookupRawCubeBuild) {
    if !rc.is_null() {
        // SAFETY: `rc` is valid.
        unsafe { (*rc).skip = true };
    }
}

/// Returns total bytes used by a `SiftLookupRawCubeBuild`.
///
/// # Safety
/// `rc` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_raw_used(rc: *const SiftLookupRawCubeBuild) -> u64 {
    if rc.is_null() {
        return 0;
    }
    // SAFETY: `rc` is valid.
    unsafe {
        if (*rc).skip {
            return 0;
        }
        (*rc).budget.used_exempt
            + (*rc).budget.used[0]
            + (*rc).budget.used[1]
            + lookup_dicts_used_bytes(&(*rc).dict)
    }
}

#[repr(C)]
struct RawCopyCtx {
    dst: *mut SiftLookupRawCubeBuild,
    src: *const CLookupRawCubePart,
}

unsafe extern "C" fn raw_copy_key(arg: *mut c_void, leaf: c_int, key: *mut i64) -> bool {
    // SAFETY: `arg` points to stack `RawCopyCtx`, `key` is writable.
    unsafe {
        let c = &*arg.cast::<RawCopyCtx>();
        if leaf < c_int::from(SIFT_DERIVED_LEAF_BASE) {
            return true;
        }
        let slot = leaf - c_int::from(SIFT_DERIVED_LEAF_BASE);
        if slot < 0 || slot >= (*c.dst).n_raw {
            return false;
        }
        let dict = &(*c.src).dict[slot as usize];
        let k = *key as u64;
        if k >= u64::from(dict.n) {
            return false;
        }
        let off = *dict.off.add(k as usize);
        let len = *dict.off.add((k as usize) + 1) - off;
        let mut code = 0u32;
        if !raw_dict_intern(
            c.dst,
            slot as usize,
            dict.bytes.add(off as usize),
            len,
            &mut code,
        ) {
            return false;
        }
        *key = i64::from(code);
        true
    }
}

/// Copies one granule from `src`'s raw cube into `rc` (`sift_lookup_raw_copy_granule`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_raw_copy_granule(
    rc: *mut SiftLookupRawCubeBuild,
    src: *const SiftDerivedListPart,
    g: u32,
    slot: u32,
    gd: *const CGranuleDesc,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_RAW_COPY_GRANULE,
    );
    if rc.is_null() {
        return false;
    }
    // SAFETY: zero live `Drop` locals across PG/FFI calls.
    unsafe {
        if (*rc).skip {
            return false;
        }
        let rcp = sift_derived_list_raw_cube(src);
        if rcp.is_null() {
            (*rc).skip = true;
            return false;
        }
        let mut ctx = RawCopyCtx { dst: rc, src: rcp };
        let mut dim_from = [[0i8; SIFT_PREAGG_MAX_DIMS]; SIFT_PREAGG_MAX_CUBES];
        if !sift_raw_cube_source_view(
            &raw const (*rc).raw_plan,
            (*rc).base_ncols,
            (*rc).n_raw,
            (*rcp).preagg,
            &raw mut (*rc).source_view,
            dim_from.as_mut_ptr(),
        ) {
            (*rc).skip = true;
            return false;
        }
        let mut ok = false;
        let pa = (*rc).pa;
        let rel = (*src).source;
        let sv = &raw const (*rc).source_view;
        let pa_sec = (*rcp).pa_sec;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_v2_copy_granule(
                pa,
                rel,
                sv,
                pa_sec,
                g,
                slot,
                gd,
                Some(raw_copy_key),
                (&raw mut ctx).cast(),
                &mut ok,
                eb,
            )
        });
        if !ok {
            (*rc).skip = true;
            return false;
        }
        // Reorder copied dims in place.
        let nc = (*pa).plan.ncubes as usize;
        for k in 0..nc {
            let cd = &(*pa).plan.cube[k];
            let csize = cd.cell_size() as usize;
            let buf = opt_slice_mut((*pa).cells[k].data, (*pa).cells[k].len as usize);
            let first = *(*pa).first[k].add(slot as usize);
            let last = *(*pa).first[k].add((slot as usize) + 1);
            crate::f2c_preagg_derived_ffi::f2c_phase_visit(
                crate::f2c_preagg_derived_ffi::F2C_PV_RAW_ORDER_DIMS,
            );
            order_copied_dims_cells(buf, first, last, csize, cd.ndims, &dim_from[k]);
        }
        true
    }
}

/// Finalizes and serializes `SEC_LOOKUP_RAW_CUBE` (`sift_lookup_raw_finish`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_raw_finish(
    rc: *mut SiftLookupRawCubeBuild,
    ng: u32,
    images: *const *const SiftDictEnc,
    len_out: *mut u64,
) -> *mut c_void {
    // SAFETY: `len_out` is writable.
    unsafe { len_out.write(0) };
    if rc.is_null() || ng == 0 {
        return ptr::null_mut();
    }
    // SAFETY: zero live `Drop` locals across PG/FFI calls.
    unsafe {
        if (*rc).skip || (*rc).pa.is_null() {
            return ptr::null_mut();
        }
        let pa = (*rc).pa;
        if !images.is_null() {
            let mut remap_ok = false;
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_preagg_v2_remap_images(
                    pa,
                    ng,
                    images.cast(),
                    (*rc).base_ncols,
                    &mut remap_ok,
                    eb,
                )
            });
            if !remap_ok {
                return ptr::null_mut();
            }
        }
        let (dwire, dlen, mut rank, nrank) = finish_lookup_dicts(&(*rc).dict, (*rc).n_raw as usize);
        sift_preagg_v2_rank_leaves(
            pa,
            (*rc).base_ncols,
            (*rc).n_raw,
            rank.as_mut_ptr(),
            nrank.as_ptr(),
        );
        let mut pa_ptr: *mut c_void = ptr::null_mut();
        let mut pa_len: u64 = 0;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_v2_finish_ng(pa, ng, &mut pa_len, &mut pa_ptr, eb)
        });
        for r in rank {
            if !r.is_null() {
                sift_host_free(r.cast());
            }
        }
        let mut sec_ptr: *mut u8 = ptr::null_mut();
        if !pa_ptr.is_null() {
            let (raw_sec, slen) = {
                let d0 = opt_slice(dwire[0], dlen[0] as usize);
                let d1 = opt_slice(dwire[1], dlen[1] as usize);
                let pa_sl = opt_slice(pa_ptr.cast::<u8>(), pa_len as usize);
                let wires: Vec<&[u8]> = if (*rc).n_raw >= 2 {
                    vec![d0, d1]
                } else {
                    vec![d0]
                };
                let sec =
                    assemble_raw_cube_section(ng, (*rc).raw_plan.ncubes as u16, &wires, pa_sl);
                let p = host_alloc_bytes(sec.len(), false);
                if !sec.is_empty() && !p.is_null() {
                    ptr::copy_nonoverlapping(sec.as_ptr(), p, sec.len());
                }
                (p, sec.len() as u64)
            };
            sec_ptr = raw_sec;
            len_out.write(slen);
            sift_host_free(pa_ptr);
        }
        for d in dwire {
            if !d.is_null() {
                sift_host_free(d.cast());
            }
        }
        sec_ptr.cast()
    }
}

/// Validates and decodes `SEC_LOOKUP_RAW_CUBE` header & dictionaries (called via C wrapper `sift_lookup_raw_decode`).
///
/// # Safety
/// `sec[..len]`, `h`, and `dict[..2]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lookup_raw_decode_api(
    sec: *const c_void,
    len: u64,
    _ncols: c_int,
    h: *mut CLookupRawHdr,
    dict: *mut SiftPartDictC,
) -> *const c_char {
    // SAFETY: `sec` covers `len` readable bytes.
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
    // SAFETY: `sec` has at least `size_of::<CLookupRawHdr>()` bytes and `h`/`dict` are writable.
    unsafe {
        copy_hdr_and_dicts(
            sec,
            h,
            &dec.dicts,
            usize::from(dec.n_raw),
            |d| (d.n, d.off_pos, d.bytes_pos),
            dict,
        );
    }
    ptr::null()
}

/// Opens `SEC_LOOKUP_RAW_CUBE` for a part (`sift_lookup_raw_open`).
///
/// # Safety
/// `rel`, `part`, and `cx` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_raw_open(
    rel: *mut c_void,
    part: *const CSiftPart,
    cx: *mut c_void,
) -> *mut CLookupRawCubePart {
    // SAFETY: zero live `Drop` locals across PG/FFI calls.
    unsafe {
        let sec = sift_part_section(part.cast(), SEC_LOOKUP_RAW_CUBE);
        if sec.is_null() {
            return ptr::null_mut();
        }
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.raw_cube_reads += 1;
        }
        let old = MemoryContextSwitchTo(cx);
        let mut len: u64 = 0;
        let data = sift_part_read_section(rel, part, SEC_LOOKUP_RAW_CUBE, &mut len);
        let rcp =
            host_alloc_bytes(size_of::<CLookupRawCubePart>(), true).cast::<CLookupRawCubePart>();
        let err = sift_rs_lookup_raw_decode_api(
            data.cast(),
            len,
            (*part).hdr.ncols as c_int,
            &raw mut (*rcp).hdr,
            (*rcp).dict.as_mut_ptr(),
        );
        if !err.is_null() {
            MemoryContextSwitchTo(old);
            return ptr::null_mut();
        }
        let mut preagg_out: *mut CPreaggPart = ptr::null_mut();
        let pa_off = u64::from((*rcp).hdr.preagg_off);
        let pa_len = u64::from((*rcp).hdr.preagg_len);
        let n_raw = c_int::from((*rcp).hdr.n_raw);
        pg_rs_call(rel, |eb| {
            sift_rs_preagg_part_open_embedded(
                rel,
                part.cast(),
                SEC_LOOKUP_RAW_CUBE,
                pa_off,
                pa_len,
                n_raw,
                &mut preagg_out,
                eb,
            )
        });
        (*rcp).preagg = preagg_out;
        (*rcp).pa_sec = data.add((*rcp).hdr.preagg_off as usize);
        (*rcp).pa_len = pa_len;
        MemoryContextSwitchTo(old);
        rcp
    }
}
