//! C-ABI FFI exports backed by `sift-f2-derived`, replacing:
//! - `src/col/f2/proj/fresh.c`
//! - `src/col/f2/proj/overlay.c`
//! - `src/col/f2/lookup/deps_refs.c` (pool parser, pooled/verbatim ref iter, pooled validator)

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_f2_derived::proj::{
    ProjColumn, ProjHostVis, ProjKey, ProjLink, ProjOverlay, ProjServe, ProjServeIn, ProjSpec,
    ProjVisIn, ProjWhy, SIFT_PROJ_MAX_COLS, proj_link_of, proj_spec_uses, proj_vis_class,
};
use sift_f2_derived::rdep::{svarint_get, varint_get};
use sift_f2_derived::record::PartDesc;
use sift_f2_wire::tags::{SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_DV_SETTLED};

use super::{INVALID_BLOCK_NUMBER, SiftPartDesc, read_u32_le, read_u64_le};

// ============================================================================
// 1. proj/fresh.c & proj/overlay.c (`sift_proj_*`)
// ============================================================================

/// C-ABI mirror of `SiftProjParts` in `src/col/f2/proj/proj.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftProjParts {
    pub parts: *mut SiftPartDesc,
    pub nparts: c_int,
    pub links: *mut ProjLink,
    pub nlinks: c_int,
}

const _: () = assert!(core::mem::size_of::<SiftProjParts>() == 32);

/// C-ABI mirror of `SiftProjColumn` in `src/col/f2/proj/proj.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftProjColumn {
    pub name: *const c_char,
    pub kind: u32,
    pub scale: u8,
    pub numeric: bool,
    pub boolean: bool,
    pub usable: bool,
}

const _: () = assert!(core::mem::size_of::<SiftProjColumn>() == 16);

/// C-ABI mirror of `SiftProjColumns` in `src/col/f2/proj/proj.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftProjColumns {
    pub n: c_int,
    pub col: *const SiftProjColumn,
}

const _: () = assert!(core::mem::size_of::<SiftProjColumns>() == 16);

/// C-ABI mirror of `SiftProjKey` in `src/col/f2/proj/proj.h` (6 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftProjKey {
    pub leaf: i16,
    pub desc: bool,
    pub nulls_first: bool,
    pub notnull: bool,
}

const _: () = assert!(core::mem::size_of::<SiftProjKey>() == 6);

/// C-ABI mirror of `SiftProjSpec` in `src/col/f2/proj/proj.h` (268 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftProjSpec {
    pub nkeys: c_int,
    pub key: [SiftProjKey; SIFT_PROJ_MAX_COLS],
    pub all_columns: bool,
    pub ninclude: c_int,
    pub include: [i16; SIFT_PROJ_MAX_COLS],
}

const _: () = assert!(core::mem::size_of::<SiftProjSpec>() == 268);

/// C-ABI mirror of `SiftProjVisIn` in `src/col/f2/proj/overlay.h` (7 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftProjVisIn {
    pub inserts_settled: bool,
    pub has_dv: bool,
    pub dv_settled: bool,
    pub heap_host: bool,
    pub sort_kind: bool,
    pub has_envelope: bool,
    pub dirty_vm: bool,
}

const _: () = assert!(core::mem::size_of::<SiftProjVisIn>() == 7);

/// C-ABI mirror of `SiftProjServeIn` in `src/col/f2/proj/proj.h` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftProjServeIn {
    pub base: *const SiftPartDesc,
    pub link: *const ProjLink,
    pub vis: u32,
    pub part_has_pend: bool,
    pub col_delta_bloom: u64,
    pub proj_att_bloom: u64,
    pub proj_key_bloom: u64,
}

const _: () = assert!(core::mem::size_of::<SiftProjServeIn>() == 48);

/// C-ABI mirror of `SiftProjPartServe` in `src/col/f2/proj/proj.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftProjPartServe {
    pub serve: u8,
    pub why: u8,
    pub proj_gen: u64,
}

const _: () = assert!(core::mem::size_of::<SiftProjPartServe>() == 16);

/// Minimal prefix of `SiftPendDelIndex` (`tid_min` at 0, `tid_max` at 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPendDelHead {
    pub tid_min: u64,
    pub tid_max: u64,
}

#[inline]
fn c_part_to_derived(d: &SiftPartDesc) -> PartDesc {
    PartDesc {
        part_gen: d.part_gen,
        level: d.level,
        ext_flags: d.ext_flags,
        flags: d.flags,
        header_blk: d.header_blk,
        dv_blk: d.dv_blk,
        dv_nblocks: d.dv_nblocks,
        dv_gen: d.dv_gen,
        min_xid: d.min_xid,
        max_xid: d.max_xid,
        dv_max_xid: d.dv_max_xid,
        nrows: d.nrows,
        ndead: d.ndead,
        nbytes: d.nbytes,
        tid_min: d.tid_min,
        tid_max: d.tid_max,
        col_delta_blk: d.col_delta_blk,
        col_delta_nblocks: d.col_delta_nblocks,
        col_delta_gen: d.col_delta_gen,
        ngranules: d.ngranules,
        section_flags: d.section_flags,
        ..PartDesc::default()
    }
}

#[inline]
const fn vis_to_u32(v: ProjHostVis) -> u32 {
    match v {
        ProjHostVis::Unsettled => 0,
        ProjHostVis::Clean => 1,
        ProjHostVis::SettledDv => 2,
        ProjHostVis::LiveDv => 3,
        ProjHostVis::SortInsSettled => 4,
    }
}

#[inline]
const fn u32_to_vis(v: u32) -> ProjHostVis {
    match v {
        1 => ProjHostVis::Clean,
        2 => ProjHostVis::SettledDv,
        3 => ProjHostVis::LiveDv,
        4 => ProjHostVis::SortInsSettled,
        _ => ProjHostVis::Unsettled,
    }
}

#[inline]
const fn serve_to_u8(s: ProjServe) -> u8 {
    match s {
        ProjServe::Base => 0,
        ProjServe::Exact => 1,
        ProjServe::Overlay => 2,
    }
}

#[inline]
const fn why_to_u8(w: ProjWhy) -> u8 {
    match w {
        ProjWhy::Served => 0,
        ProjWhy::NoLink => 1,
        ProjWhy::NotSettled => 2,
        ProjWhy::DvChanged => 3,
        ProjWhy::ColDelta => 4,
        ProjWhy::WhereExc => 5,
    }
}

/// # Safety
/// `p` must point to a valid `SiftProjParts` with `nlinks >= 0` sorted links.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_link_of(
    p: *const SiftProjParts,
    src_gen: u64,
) -> *const ProjLink {
    // SAFETY: caller passes a valid `SiftProjParts` pointer.
    let Some(pr) = (unsafe { p.as_ref() }) else {
        return ptr::null();
    };
    if pr.nlinks <= 0 || pr.links.is_null() {
        return ptr::null();
    }
    // SAFETY: `pr.links` holds `pr.nlinks` readable `ProjLink` entries.
    let links = unsafe { slice::from_raw_parts(pr.links, pr.nlinks as usize) };
    proj_link_of(links, src_gen).map_or(ptr::null(), ptr::from_ref)
}

/// # Safety
/// `base` and `link` must point to valid `SiftPartDesc` and `ProjLink` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_dv_unchanged(
    base: *const SiftPartDesc,
    link: *const ProjLink,
) -> bool {
    // SAFETY: caller passes valid pointers.
    let (Some(b), Some(l)) = (unsafe { base.as_ref() }, unsafe { link.as_ref() }) else {
        return false;
    };
    let dv_gen = if b.dv_blk == INVALID_BLOCK_NUMBER {
        0
    } else {
        b.dv_gen
    };
    let open_to_tail =
        b.dv_blk != INVALID_BLOCK_NUMBER && (u32::from(b.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0;
    l.src_dv_gen == dv_gen && u64::from(l.src_ndead) == b.ndead && !open_to_tail
}

/// # Safety
/// `in_ptr` must point to a valid `SiftProjVisIn`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_vis_class(in_ptr: *const SiftProjVisIn) -> u32 {
    // SAFETY: caller passes a valid `SiftProjVisIn` pointer.
    let Some(i) = (unsafe { in_ptr.as_ref() }) else {
        return 0;
    };
    vis_to_u32(proj_vis_class(&ProjVisIn {
        inserts_settled: i.inserts_settled,
        has_dv: i.has_dv,
        dv_settled: i.dv_settled,
        heap_host: i.heap_host,
        sort_kind: i.sort_kind,
        has_envelope: i.has_envelope,
        dirty_vm: i.dirty_vm,
    }))
}

/// # Safety
/// `in_ptr` must point to a valid `SiftProjServeIn` whose `base` is non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_serve_part(in_ptr: *const SiftProjServeIn) -> SiftProjPartServe {
    // SAFETY: caller passes a valid `SiftProjServeIn` pointer.
    let Some(i) = (unsafe { in_ptr.as_ref() }) else {
        return SiftProjPartServe {
            serve: 0,
            why: 1,
            proj_gen: 0,
        };
    };
    // SAFETY: `i.base` and `i.link` are valid or null.
    let Some(base_ref) = (unsafe { i.base.as_ref() }) else {
        return SiftProjPartServe {
            serve: 0,
            why: 1,
            proj_gen: 0,
        };
    };
    let base_r = c_part_to_derived(base_ref);
    // SAFETY: `i.link` is null or points to a valid `ProjLink`.
    let link_opt = unsafe { i.link.as_ref() };
    let _ = SIFT_PART_FLAG_ALL_VISIBLE;
    let res = ProjOverlay::serve_part(&ProjServeIn {
        base: &base_r,
        link: link_opt,
        vis: u32_to_vis(i.vis),
        part_has_pend: i.part_has_pend,
        col_delta_bloom: i.col_delta_bloom,
        proj_att_bloom: i.proj_att_bloom,
        proj_key_bloom: i.proj_key_bloom,
    });
    SiftProjPartServe {
        serve: serve_to_u8(res.serve),
        why: why_to_u8(res.why),
        proj_gen: res.proj_gen,
    }
}

/// # Safety
/// `s`, `cols`, and `used` (length `cols.n`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_spec_uses(
    s: *const SiftProjSpec,
    cols: *const SiftProjColumns,
    used: *mut bool,
) {
    // SAFETY: caller passes valid pointers.
    let (Some(sr), Some(cr)) = (unsafe { s.as_ref() }, unsafe { cols.as_ref() }) else {
        return;
    };
    if cr.n <= 0 || used.is_null() {
        return;
    }
    let ncols = cr.n as usize;
    let r_cols: Vec<ProjColumn> = if cr.col.is_null() {
        vec![ProjColumn::default(); ncols]
    } else {
        // SAFETY: `cr.col` holds `ncols` readable `SiftProjColumn` entries.
        unsafe { slice::from_raw_parts(cr.col, ncols) }
            .iter()
            .map(|c| ProjColumn {
                name: String::new(),
                kind: c.kind as u8,
                scale: c.scale,
                numeric: c.numeric,
                boolean: c.boolean,
                usable: c.usable,
            })
            .collect()
    };
    let nkeys = (sr.nkeys.max(0) as usize).min(SIFT_PROJ_MAX_COLS);
    let ninc = (sr.ninclude.max(0) as usize).min(SIFT_PROJ_MAX_COLS);
    let r_spec = ProjSpec {
        keys: sr.key[..nkeys]
            .iter()
            .map(|k| ProjKey {
                leaf: k.leaf,
                desc: k.desc,
                nulls_first: k.nulls_first,
                notnull: k.notnull,
            })
            .collect(),
        all_columns: sr.all_columns,
        include: sr.include[..ninc].to_vec(),
    };
    let bits = proj_spec_uses(&r_spec, &r_cols);
    // SAFETY: `used` holds `ncols` writable bools.
    let dst = unsafe { slice::from_raw_parts_mut(used, ncols) };
    dst.copy_from_slice(&bits);
}

/// # Safety
/// `base` must point to a valid `SiftPartDesc`; `px` is null or points to a valid `SiftPendDelIndex`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_part_meets_pend(
    base: *const SiftPartDesc,
    px: *const SiftPendDelHead,
) -> bool {
    // SAFETY: caller passes valid `base` and optional `px`.
    let (Some(b), Some(p)) = (unsafe { base.as_ref() }, unsafe { px.as_ref() }) else {
        return false;
    };
    !(b.tid_max != 0 && (b.tid_max < p.tid_min || b.tid_min > p.tid_max))
}

// ============================================================================
// 2. lookup/deps_refs.c (LDEP v2 string pool & pooled/verbatim ref iteration)
// ============================================================================

/// C-ABI mirror of `SiftDepsRefRec` in `src/col/f2/lookup/deps.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDepsRefRec {
    pub fk: i64,
    pub key: [*const c_char; 2],
    pub key_len: [u32; 2],
    pub out: [*const c_char; 2],
    pub out_len: [u32; 2],
}

const _: () = assert!(core::mem::size_of::<SiftDepsRefRec>() == 56);

/// C-ABI mirror of `SiftDepsRefIter` in `src/col/f2/lookup/deps.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDepsRefIter {
    pub ptr: *const u8,
    pub end: *const u8,
    pub pooled: bool,
    pub n_out: u16,
    pub prev_fk: i64,
    pub pool_nstrings: u32,
    pub pool_offs: *const u32,
    pub pool_bytes: *const c_char,
}

const _: () = assert!(core::mem::size_of::<SiftDepsRefIter>() == 56);

/// # Safety
/// `sec` must point to a valid `LDEP` buffer of at least `dir_end + data_bytes` bytes.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_deps_pool_parse(
    sec: *const c_void,
    dir_end: u64,
    data_bytes: u64,
    check_monotonic: bool,
    pool_off_out: *mut u64,
    nstrings_out: *mut u32,
    offs_out: *mut *const u32,
    bytes_out: *mut *const c_char,
) -> *const c_char {
    if sec.is_null() || data_bytes < 16 {
        return c"the lookup dependencies string pool trailer is truncated".as_ptr();
    }
    let Some(trailer_off) = dir_end.checked_add(data_bytes - 16) else {
        return c"the lookup dependencies string pool bounds are invalid".as_ptr();
    };
    let total = trailer_off.saturating_add(16);
    // SAFETY: caller guarantees `sec` covers `dir_end + data_bytes` readable bytes.
    let buf = unsafe { slice::from_raw_parts(sec.cast::<u8>(), total as usize) };
    let toff = trailer_off as usize;
    let pool_off = read_u64_le(buf, toff);
    let pool_len = read_u64_le(buf, toff + 8);
    if pool_off < dir_end
        || (pool_off & 3) != 0
        || pool_len < 8
        || pool_off > trailer_off
        || pool_len > trailer_off - pool_off
        || pool_off + pool_len != trailer_off
    {
        return c"the lookup dependencies string pool bounds are invalid".as_ptr();
    }
    let poff = pool_off as usize;
    let nstrings = read_u32_le(buf, poff);
    if u64::from(nstrings) > (pool_len - 4) / 4 - 1 {
        return c"the lookup dependencies string pool offset table is truncated".as_ptr();
    }
    let hdr_bytes = 4u64 + (u64::from(nstrings) + 1) * 4;
    let str_bytes = pool_len - hdr_bytes;
    let offs_start = poff + 4;
    let read_off = |idx: u32| -> u32 {
        let o = offs_start + (idx as usize) * 4;
        u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]])
    };
    if read_off(0) != 0 || u64::from(read_off(nstrings)) != str_bytes {
        return c"the lookup dependencies string pool offsets are inconsistent".as_ptr();
    }
    if check_monotonic {
        let mut prev = 0u32;
        for i in 0..nstrings {
            let next = read_off(i + 1);
            if prev > next {
                return c"the lookup dependencies string pool offsets are not monotonic".as_ptr();
            }
            prev = next;
        }
    }
    // SAFETY: optional output pointers are checked non-null; derived pointers stay inside `sec`.
    unsafe {
        if !pool_off_out.is_null() {
            *pool_off_out = pool_off;
        }
        if !nstrings_out.is_null() {
            *nstrings_out = nstrings;
        }
        if !offs_out.is_null() {
            *offs_out = sec.cast::<u8>().add(offs_start).cast::<u32>();
        }
        if !bytes_out.is_null() {
            *bytes_out = sec
                .cast::<u8>()
                .add(poff + (hdr_bytes as usize))
                .cast::<c_char>();
        }
    }
    ptr::null()
}

/// # Safety
/// `it` must point to a valid `SiftDepsRefIter`; `refs_ptr` must be valid for `refs_len` bytes.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_deps_ref_iter_init(
    it: *mut SiftDepsRefIter,
    refs_ptr: *const c_char,
    refs_len: u32,
    pooled: bool,
    n_out: u16,
    pool_nstrings: u32,
    pool_offs: *const u32,
    pool_bytes: *const c_char,
) {
    if it.is_null() {
        return;
    }
    let start = refs_ptr.cast::<u8>();
    let end = if start.is_null() || refs_len == 0 {
        start
    } else {
        // SAFETY: caller guarantees `refs_ptr` is valid for `refs_len` bytes.
        unsafe { start.add(refs_len as usize) }
    };
    // SAFETY: `it` is non-null.
    unsafe {
        *it = SiftDepsRefIter {
            ptr: start,
            end,
            pooled,
            n_out,
            prev_fk: 0,
            pool_nstrings,
            pool_offs,
            pool_bytes,
        };
    }
}

unsafe fn deps_pool_lookup(
    code: u64,
    nstrings: u32,
    offs: *const u32,
    bytes: *const c_char,
    p_out: &mut *const c_char,
    len_out: &mut u32,
) -> bool {
    if code == 0 {
        *p_out = ptr::null();
        *len_out = u32::MAX;
        return true;
    }
    if code > u64::from(nstrings) || offs.is_null() || bytes.is_null() {
        return false;
    }
    let id = (code - 1) as usize;
    // SAFETY: `id < nstrings`, so `offs[id]` and `offs[id + 1]` are within the validated offset table.
    let (start, end) = unsafe { (*offs.add(id), *offs.add(id + 1)) };
    if end < start {
        return false;
    }
    // SAFETY: `start` is within the validated string pool byte slice.
    *p_out = unsafe { bytes.add(start as usize) };
    *len_out = end - start;
    true
}

/// # Safety
/// `it`, `rec`, and `corrupt` must be valid pointers; `it` was initialized by `sift_deps_ref_iter_init`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_ref_iter_next(
    it: *mut SiftDepsRefIter,
    rec: *mut SiftDepsRefRec,
    corrupt: *mut bool,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(34);
    if it.is_null() || rec.is_null() || corrupt.is_null() {
        return false;
    }
    // SAFETY: caller passes valid mutable pointers.
    let (it_r, rec_r, cor_r) = unsafe { (&mut *it, &mut *rec, &mut *corrupt) };
    *cor_r = false;
    if it_r.ptr.is_null() || it_r.end.is_null() || it_r.ptr >= it_r.end {
        return false;
    }
    *rec_r = SiftDepsRefRec {
        fk: 0,
        key: [ptr::null(); 2],
        key_len: [u32::MAX; 2],
        out: [ptr::null(); 2],
        out_len: [u32::MAX; 2],
    };
    let rem_len = (it_r.end as usize) - (it_r.ptr as usize);
    // SAFETY: `it_r.ptr <= it_r.end` within the caller's refs buffer.
    let rem = unsafe { slice::from_raw_parts(it_r.ptr, rem_len) };

    if it_r.pooled {
        let mut pos = 0usize;
        crate::f2c_preagg_derived_ffi::f2c_phase_visit(36);
        let Some(delta) = svarint_get(rem, &mut pos) else {
            *cor_r = true;
            return false;
        };
        rec_r.fk = (it_r.prev_fk as u64).wrapping_add(delta as u64) as i64;
        it_r.prev_fk = rec_r.fk;
        let mut codes = [0u64; 4];
        for slot in &mut codes {
            crate::f2c_preagg_derived_ffi::f2c_phase_visit(36);
            let Some(c) = varint_get(rem, &mut pos) else {
                *cor_r = true;
                return false;
            };
            *slot = c;
        }
        // SAFETY: `pos <= rem.len()`.
        it_r.ptr = unsafe { it_r.ptr.add(pos) };
        for (i, &code) in codes.iter().enumerate().take(2) {
            // SAFETY: pool pointers validated by caller via `sift_deps_pool_parse`.
            if !unsafe {
                deps_pool_lookup(
                    code,
                    it_r.pool_nstrings,
                    it_r.pool_offs,
                    it_r.pool_bytes,
                    &mut rec_r.key[i],
                    &mut rec_r.key_len[i],
                )
            } {
                *cor_r = true;
                return false;
            }
        }
        for i in 0..2 {
            // SAFETY: pool pointers validated by caller via `sift_deps_pool_parse`.
            if !unsafe {
                deps_pool_lookup(
                    codes[2 + i],
                    it_r.pool_nstrings,
                    it_r.pool_offs,
                    it_r.pool_bytes,
                    &mut rec_r.out[i],
                    &mut rec_r.out_len[i],
                )
            } {
                *cor_r = true;
                return false;
            }
        }
        return true;
    }

    // Verbatim `SiftDerivedListRef` (24 bytes): fk (i64), key_len[2] (u32), out_len[2] (u32).
    if rem.len() < 24 {
        *cor_r = true;
        return false;
    }
    rec_r.fk = i64::from_le_bytes([
        rem[0], rem[1], rem[2], rem[3], rem[4], rem[5], rem[6], rem[7],
    ]);
    let klen = [
        u32::from_le_bytes([rem[8], rem[9], rem[10], rem[11]]),
        u32::from_le_bytes([rem[12], rem[13], rem[14], rem[15]]),
    ];
    let olen = [
        u32::from_le_bytes([rem[16], rem[17], rem[18], rem[19]]),
        u32::from_le_bytes([rem[20], rem[21], rem[22], rem[23]]),
    ];
    let mut pos = 24usize;
    for (i, &kl) in klen.iter().enumerate() {
        if kl != u32::MAX {
            let l = kl as usize;
            if rem.len() - pos < l {
                *cor_r = true;
                return false;
            }
            // SAFETY: `pos + l <= rem.len()`.
            rec_r.key[i] = unsafe { it_r.ptr.add(pos).cast::<c_char>() };
            rec_r.key_len[i] = kl;
            pos += l;
        }
    }
    let n_out = usize::from(it_r.n_out).min(2);
    for (i, &ol) in olen.iter().enumerate().take(n_out) {
        if ol != u32::MAX {
            let l = ol as usize;
            if rem.len() - pos < l {
                *cor_r = true;
                return false;
            }
            // SAFETY: `pos + l <= rem.len()`.
            rec_r.out[i] = unsafe { it_r.ptr.add(pos).cast::<c_char>() };
            rec_r.out_len[i] = ol;
            pos += l;
        }
    }
    // SAFETY: `pos <= rem.len()`.
    it_r.ptr = unsafe { it_r.ptr.add(pos) };
    true
}

/// # Safety
/// `refs_ptr` must be valid for `refs_len` readable bytes when `refs_len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_pooled_refs_validate(
    refs_ptr: *const c_char,
    refs_len: u32,
    pool_nstrings: u32,
) -> *const c_char {
    let len = refs_len as usize;
    if len == 0 {
        return ptr::null();
    }
    if refs_ptr.is_null() {
        return c"a pooled lookup dependencies ref record is truncated".as_ptr();
    }
    // SAFETY: caller guarantees `refs_ptr` holds `len` readable bytes.
    let buf = unsafe { slice::from_raw_parts(refs_ptr.cast::<u8>(), len) };
    let mut pos = 0usize;
    while pos < buf.len() {
        crate::f2c_preagg_derived_ffi::f2c_phase_visit(36);
        if svarint_get(buf, &mut pos).is_none() {
            return c"a pooled lookup dependencies ref record is truncated".as_ptr();
        }
        for _ in 0..4 {
            crate::f2c_preagg_derived_ffi::f2c_phase_visit(36);
            let Some(code) = varint_get(buf, &mut pos) else {
                return c"a pooled lookup dependencies ref record is truncated".as_ptr();
            };
            if code > u64::from(pool_nstrings) {
                return c"a pooled lookup dependencies ref string id is out of range".as_ptr();
            }
        }
    }
    ptr::null()
}
