use crate::f2::storage::abi::OFF_DLPART_PREAGG;
use crate::f2::storage::common::sift_f2c_current_mem_ctx;
use crate::f2::storage::lookup::build_read::{CDerivedLookupEntry, sift_derived_cache_probe};
use crate::host::sift_derived_str_hash;
use sift_pg_base::pg::frame::global as pg_global;
#[inline]
unsafe fn sift_derived_cache_prefetch_fks(
    cache: *mut HostLookupCache,
    fks: *mut i64,
    nfks: c_int,
    cx: *mut sift_abi::HostMemCtx,
) {
    unsafe { crate::host::sift_derived_cache_prefetch_fks(cache.cast(), fks, nfks, cx) }
}
use crate::c::sift_host_free;
use crate::f2::storage::abi::SiftPartBuf;
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::common::part_buf_free;
use crate::f2::storage::preagg::rollup::{SiftPreaggSecGranCellsArgs, sift_preagg_sec_gran_cells};
use crate::f2::storage::preagg::types::SiftPreaggGroupHdr;
use crate::f2::storage::preagg::v2_stage::CPreaggBuild;
use crate::f2::storage::preagg::v2_wire::{CPreaggGran, CPreaggPart};
use crate::host::sift_derived_cache_entity;
#[cfg(feature = "testing")]
use crate::host::sift_preagg_refresh_stats;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostLookupCache, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_preagg::wire::{SIFT_PCUBE_NULL_GROUPS, SIFT_PCUBE_PER_FACT, SIFT_PREAGG_MAX_DIMS};
use std::collections::HashMap;
const OFF_DLHDR_N_OUT: usize = 110;
const OFF_DLHDR_LK_KEY_ATTNUM: usize = 126;
const OFF_DLPART_SOURCE: usize = 8;
const OFF_DLPART_HDR: usize = 24;
const OFF_RAWPART_HDR: usize = 0;
const OFF_RAWPART_DICT: usize = 40;
const OFF_RAWPART_PREAGG: usize = 120;
const OFF_RAWPART_PA_SEC: usize = 128;
const OFF_RAWHDR_N_RAW: usize = 14;
const OFF_RAWHDR_PREAGG_LEN: usize = 36;
const OFF_PARTDICT_N: usize = 4;
const OFF_PARTDICT_OFF: usize = 8;
const OFF_PARTDICT_BYTES: usize = 16;
const SIZEOF_PARTDICT: usize = 40;
const OFF_DSTR_LEN: usize = 0;
const OFF_DSTR_HASH: usize = 4;
const OFF_DSTR_DATA: usize = 8;
const OFF_CACHE_ENTITY_IDX: usize = 400;
use crate::f2::storage::lookup::raw_map::{
    CRawCubeMap, cube_has_lookup_out_dim, match_raw_cube, same_payload_impl, sort_cells_vec,
};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDerivedLookupKey {
    pub attribute: *const c_char,
    pub keys: [*const c_char; 2],
    pub attribute_len: u32,
    pub lengths: [u32; 2],
    pub _pad: u32,
}
impl CDerivedLookupKey {
    pub fn components(&self) -> impl Iterator<Item = (*const c_char, u32)> {
        core::iter::once((self.attribute, self.attribute_len))
            .chain(self.keys.into_iter().zip(self.lengths))
            .take_while(|(data, _)| !data.is_null())
    }
    pub fn has_keys(&self, second: bool) -> bool {
        !self.keys[0].is_null() && (!second || !self.keys[1].is_null())
    }
}
const _: () = assert!(size_of::<CDerivedLookupKey>() == 40);
pub type RawInternFn = unsafe fn(
    arg: *mut c_void,
    out_idx: c_int,
    p: *const c_char,
    len: u32,
    hash: u32,
    code_out: *mut u32,
) -> bool;
pub type RawNoteRefFn = unsafe fn(
    arg: *mut c_void,
    slot: u32,
    fk: i64,
    attr: *const c_char,
    attr_len: u32,
    k0: *const c_char,
    k0_len: u32,
    k1: *const c_char,
    k1_len: u32,
    o0: *const c_char,
    o0_len: u32,
    o1: *const c_char,
    o1_len: u32,
);
use crate::host::{host_try_unit, sift_preagg_cell_merge, sift_preagg_gran_read};
const _: () = assert!(size_of::<CDerivedLookupEntry>() == 80);
#[inline]
unsafe fn sift_r3_raw_gran_read_try(
    rel: *mut HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    out: *mut CPreaggGran,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_unit(err, || {
            sift_preagg_gran_read(rel, pp, cube, g, out);
        })
    }
}
#[inline]
unsafe fn sift_r3_raw_prefetch_fks_try(
    cache: *mut HostLookupCache,
    fks: *mut i64,
    nfks: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_unit(err, || {
            sift_derived_cache_prefetch_fks(cache, fks, nfks, sift_f2c_current_mem_ctx());
        })
    }
}
#[inline]
unsafe fn sift_r3_raw_cache_entity_try(
    cache: *mut HostLookupCache,
    fk: i64,
    attr_out: *mut *const c_void,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *attr_out = ptr::null();
        *ok_out = false;
        host_try_unit(err, || {
            *ok_out = sift_derived_cache_entity(cache, fk, attr_out);
        })
    }
}
#[inline]
unsafe fn sift_r3_raw_cache_probe_try(
    cache: *mut HostLookupCache,
    lkey: *const CDerivedLookupKey,
    invalid_out: *mut bool,
    out0: *mut *const c_void,
    out1: *mut *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *invalid_out = false;
        *out0 = ptr::null();
        *out1 = ptr::null();
        host_try_unit(err, || {
            let mut scratch = CDerivedLookupEntry::default();
            let entry = sift_derived_cache_probe(cache, lkey, &mut scratch);
            if !entry.is_null() {
                *invalid_out = (*entry).invalid;
                *out0 = (*entry).out[0].cast();
                *out1 = (*entry).out[1].cast();
            }
        })
    }
}
struct SiftR3RawInternTryArgs<'a0> {
    cb: RawInternFn,
    arg: *mut c_void,
    oi: c_int,
    p: *const c_char,
    len: u32,
    hash: u32,
    code_out: *mut u32,
    ok_out: *mut bool,
    err: &'a0 mut SiftErrBuf,
}
#[inline]
unsafe fn sift_r3_raw_intern_try(
    SiftR3RawInternTryArgs {
        cb,
        arg,
        oi,
        p,
        len,
        hash,
        code_out,
        ok_out,
        err,
    }: SiftR3RawInternTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_unit(err, || {
            *ok_out = cb(arg, oi, p, len, hash, code_out);
        })
    }
}
struct SiftR3RawNoteRefTryArgs<'a0> {
    cb: RawNoteRefFn,
    arg: *mut c_void,
    slot: u32,
    fk: i64,
    attr: *const c_char,
    attr_len: u32,
    k0: *const c_char,
    k0_len: u32,
    k1: *const c_char,
    k1_len: u32,
    o0: *const c_char,
    o0_len: u32,
    o1: *const c_char,
    o1_len: u32,
    err: &'a0 mut SiftErrBuf,
}
#[inline]
unsafe fn sift_r3_raw_note_ref_try(
    SiftR3RawNoteRefTryArgs {
        cb,
        arg,
        slot,
        fk,
        attr,
        attr_len,
        k0,
        k0_len,
        k1,
        k1_len,
        o0,
        o0_len,
        o1,
        o1_len,
        err,
    }: SiftR3RawNoteRefTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        host_try_unit(err, || {
            cb(
                arg, slot, fk, attr, attr_len, k0, k0_len, k1, k1_len, o0, o0_len, o1, o1_len,
            );
        })
    }
}
#[derive(Copy, Clone, Eq, PartialEq, Hash)]
struct RemapGroupKey {
    null_mask: u16,
    keys: [i64; SIFT_PREAGG_MAX_DIMS],
}
/* ---- Direct C-ABI Entrypoint ---- */
pub(crate) struct SiftLookupRawRemapGranuleArgs<'a0> {
    pub(crate) out_pa: *mut CPreaggBuild,
    pub(crate) dst_raw: *mut c_void,
    pub(crate) src: *const u8,
    pub(crate) g: u32,
    pub(crate) slot: u32,
    pub(crate) gd: *const CGranuleDesc,
    pub(crate) cache: *mut HostLookupCache,
    pub(crate) intern_fn: RawInternFn,
    pub(crate) intern_arg: *mut c_void,
    pub(crate) note_ref: Option<RawNoteRefFn>,
    pub(crate) ref_arg: *mut c_void,
    pub(crate) dependent_out: &'a0 mut bool,
}
pub(crate) unsafe fn sift_lookup_raw_remap_granule(
    SiftLookupRawRemapGranuleArgs {
        out_pa,
        dst_raw,
        src,
        g,
        slot,
        gd,
        cache,
        intern_fn,
        intern_arg,
        note_ref,
        ref_arg,
        dependent_out,
    }: SiftLookupRawRemapGranuleArgs<'_>,
) -> bool {
    if out_pa.is_null() || src.is_null() || cache.is_null() {
        return false;
    }
    unsafe {
        let rcp = crate::host::sift_derived_list_raw_cube(src.cast::<u8>().cast()).cast::<u8>();
        if rcp.is_null() {
            return false;
        }
        let rp = rcp.cast::<u8>();
        let rpa_ptr = rp
            .add(OFF_RAWPART_PREAGG)
            .cast::<*const CPreaggPart>()
            .read();
        let Some(rpa) = rpa_ptr.as_ref() else {
            return false;
        };
        if rpa.hdr.ncubes == 0 || g >= rpa.hdr.ngranules {
            return false;
        }
        if !dst_raw.is_null() {
            let _ = crate::f2::storage::lookup::codecs::sift_lookup_raw_copy_granule(
                dst_raw.cast(),
                src.cast(),
                g,
                slot,
                gd,
            );
        }
        let mut ok = false;
        pg_global::result(|| {
            lookup_raw_remap_inner(LookupRawRemapInnerArgs {
                out_pa,
                rcp: rcp.cast(),
                src,
                g,
                slot,
                gd,
                cache,
                intern_fn,
                intern_arg,
                note_ref,
                ref_arg,
                dependent_out,
                out_ok: &mut ok,
            })
        });
        ok
    }
}
struct LookupRawRemapInnerArgs {
    out_pa: *mut CPreaggBuild,
    rcp: *const c_void,
    src: *const u8,
    g: u32,
    slot: u32,
    gd: *const CGranuleDesc,
    cache: *mut HostLookupCache,
    intern_fn: RawInternFn,
    intern_arg: *mut c_void,
    note_ref: Option<RawNoteRefFn>,
    ref_arg: *mut c_void,
    dependent_out: *mut bool,
    out_ok: *mut bool,
}
unsafe fn lookup_raw_remap_inner(
    LookupRawRemapInnerArgs {
        out_pa,
        rcp,
        src,
        g,
        slot,
        gd,
        cache,
        intern_fn,
        intern_arg,
        note_ref,
        ref_arg,
        dependent_out,
        out_ok,
    }: LookupRawRemapInnerArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        {
            out_ok.write(false)
        };
        let (rpa_ptr, pa_sec, n_raw, pa_len) = {
            let rp = rcp.cast::<u8>();
            (
                rp.add(OFF_RAWPART_PREAGG)
                    .cast::<*const CPreaggPart>()
                    .read(),
                rp.add(OFF_RAWPART_PA_SEC).cast::<*const u8>().read(),
                rp.add(OFF_RAWPART_HDR + OFF_RAWHDR_N_RAW)
                    .cast::<u16>()
                    .read(),
                rp.add(OFF_RAWPART_HDR + OFF_RAWHDR_PREAGG_LEN)
                    .cast::<u32>()
                    .read(),
            )
        };
        let (rpa, opa) = { (&*rpa_ptr, &mut *out_pa) };
        let ncubes = opa.plan.ncubes.max(0) as usize;
        let nrcubes = usize::from(rpa.hdr.ncubes);
        let (src_hdr_ptr, n_out, lk_key1, src_source, src_preagg) = {
            let sp = src.cast::<u8>();
            let hp = sp.add(OFF_DLPART_HDR);
            (
                hp.cast::<u8>(),
                hp.add(OFF_DLHDR_N_OUT).cast::<u16>().read(),
                hp.add(OFF_DLHDR_LK_KEY_ATTNUM + 2).cast::<i16>().read(),
                sp.add(OFF_DLPART_SOURCE).cast::<*mut c_void>().read(),
                sp.add(OFF_DLPART_PREAGG)
                    .cast::<*const CPreaggPart>()
                    .read(),
            )
        };
        let base_ncols = opa.plan.ncols - c_int::from(n_out);
        let mut out_cells: Vec<Vec<u8>> = vec![Vec::new(); ncubes];
        let mut out_ncells: Vec<u32> = vec![0; ncubes];
        let mut out_flags: Vec<u8> = vec![0; ncubes];
        let mut cached_cells: Vec<Option<(Vec<u8>, u32)>> = vec![None; nrcubes];
        let mut any_dep = false;
        let mut ok = true;
        for k in 0..ncubes {
            if !ok {
                break;
            }
            let out_cd = opa.plan.cube[k];
            let csize = out_cd.cell_size();
            if out_cd.ndistinct > 0 || out_cd.nsketches > 0 {
                ok = false;
                break;
            }
            if !cube_has_lookup_out_dim(&out_cd, base_ncols, n_out) {
                let Some(spa) = ({ src_preagg.as_ref() }) else {
                    ok = false;
                    break;
                };
                if src_source.is_null()
                    || k >= usize::from(spa.hdr.ncubes)
                    || g >= spa.hdr.ngranules
                {
                    ok = false;
                    break;
                }
                let scd = &spa.cube[k];
                if scd.ndims != out_cd.ndims
                    || scd.cell_size() != out_cd.cell_size()
                    || !same_payload_impl(&out_cd, scd)
                {
                    ok = false;
                    break;
                }
                for d in 0..usize::from(out_cd.ndims) {
                    if scd.dim_kind[d] != out_cd.dim_kind[d]
                        || scd.dim_leaf[d] != out_cd.dim_leaf[d]
                    {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    break;
                }
                let mut gran = crate::f2::storage::preagg::v2_read::empty_preagg_gran(
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null_mut(),
                    0,
                );
                crate::guard::call_host(|eb| {
                    {
                        sift_r3_raw_gran_read_try(
                            src_source.cast(),
                            spa,
                            k as c_int,
                            g,
                            &mut gran,
                            eb,
                        )
                    }
                })?;
                let nbytes = (gran.ncells as usize) * csize;
                if nbytes > 0 && !gran.cells.is_null() {
                    let cs = { slice::from_raw_parts(gran.cells.cast::<u8>(), nbytes) };
                    out_cells[k] = cs.to_vec();
                }
                if !gran.cells.is_null() {
                    {
                        sift_host_free(gran.cells)
                    };
                }
                out_ncells[k] = gran.ncells;
                out_flags[k] = scd.flags & SIFT_PCUBE_NULL_GROUPS;
                continue;
            }
            let mut m = CRawCubeMap {
                fk_dim: -1,
                raw_dim: [-1, -1],
                bypass_dim: -1,
                out_to_raw: [-1; SIFT_PREAGG_MAX_DIMS],
            };
            let Some(rk) =
                ({ match_raw_cube(&out_cd, src_hdr_ptr.cast(), base_ncols, rpa, &mut m) })
            else {
                ok = false;
                break;
            };
            let raw_cd = &rpa.cube[rk];
            let rsize = raw_cd.cell_size();
            if cached_cells[rk].is_none() {
                let mut rbuf = SiftPartBuf {
                    data: ptr::null_mut(),
                    len: 0,
                    cap: 0,
                };
                let mut rnc = 0u32;
                let ok_sec = {
                    sift_preagg_sec_gran_cells(SiftPreaggSecGranCellsArgs {
                        sec: pa_sec,
                        slen: u64::from(pa_len),
                        layout: rpa.wire_layout,
                        cubes: rpa.cube.as_ptr(),
                        k: rk as c_int,
                        g,
                        cells: &mut rbuf,
                        ncells_ref: &mut rnc,
                    })
                };
                if !ok_sec {
                    {
                        part_buf_free(&mut rbuf)
                    };
                    ok = false;
                    break;
                }
                let vec = if rbuf.len > 0 && !rbuf.data.is_null() {
                    { slice::from_raw_parts(rbuf.data, rbuf.len as usize) }.to_vec()
                } else {
                    Vec::new()
                };
                {
                    part_buf_free(&mut rbuf)
                };
                cached_cells[rk] = Some((vec, rnc));
            }
            let Some((ref raw_bytes, raw_ncells)) = cached_cells[rk] else {
                ok = false;
                break;
            };
            if raw_ncells == 0 {
                continue;
            }
            let has_eidx = !{
                cache
                    .byte_add(OFF_CACHE_ENTITY_IDX)
                    .cast::<*const c_void>()
                    .read()
            }
            .is_null();
            if has_eidx {
                let mut fks = Vec::with_capacity(raw_ncells as usize);
                for ci in 0..(raw_ncells as usize) {
                    let in_cell = {
                        &*raw_bytes
                            .as_ptr()
                            .add(ci * rsize)
                            .cast::<SiftPreaggGroupHdr>()
                    };
                    let fk_null = (in_cell.dim_null_mask & (1u16 << m.fk_dim)) != 0;
                    let bypass = m.bypass_dim >= 0
                        && (in_cell.dim_null_mask & (1u16 << m.bypass_dim)) == 0
                        && in_cell.keys[m.bypass_dim as usize] != 0;
                    if !bypass && !fk_null {
                        fks.push(in_cell.keys[m.fk_dim as usize]);
                    }
                }
                crate::guard::call_host(|eb| {
                    {
                        sift_r3_raw_prefetch_fks_try(
                            cache,
                            fks.as_mut_ptr(),
                            fks.len() as c_int,
                            eb,
                        )
                    }
                })?;
            }
            let mut ht: HashMap<RemapGroupKey, u32> = HashMap::with_capacity(raw_ncells as usize);
            let mut cells = vec![0u8; (raw_ncells as usize) * csize];
            let mut nc = 0u32;
            for ci in 0..(raw_ncells as usize) {
                let in_slice = &raw_bytes[ci * rsize..(ci + 1) * rsize];
                let in_cell = { &*in_slice.as_ptr().cast::<SiftPreaggGroupHdr>() };
                let fk = in_cell.keys[m.fk_dim as usize];
                let fk_null = (in_cell.dim_null_mask & (1u16 << m.fk_dim)) != 0;
                let bypass = m.bypass_dim >= 0
                    && (in_cell.dim_null_mask & (1u16 << m.bypass_dim)) == 0
                    && in_cell.keys[m.bypass_dim as usize] != 0;
                let mut raw_p = [ptr::null::<c_char>(); 2];
                let mut raw_len = [0u32; 2];
                let mut out_p = [ptr::null::<c_char>(); 2];
                let mut out_len = [0u32; 2];
                let mut out_hash = [0u32; 2];
                for i in 0..usize::from(n_raw).min(2) {
                    let rd = m.raw_dim[i];
                    if rd >= 0 && (in_cell.dim_null_mask & (1u16 << rd)) == 0 {
                        let code = in_cell.keys[rd as usize] as u32;
                        let (dn, doff, dbytes) = {
                            let dp = rcp.cast::<u8>().add(OFF_RAWPART_DICT + i * SIZEOF_PARTDICT);
                            (
                                dp.add(OFF_PARTDICT_N).cast::<u32>().read(),
                                dp.add(OFF_PARTDICT_OFF).cast::<*const u32>().read(),
                                dp.add(OFF_PARTDICT_BYTES).cast::<*const c_char>().read(),
                            )
                        };
                        if code >= dn {
                            ok = false;
                            break;
                        }
                        {
                            let o0 = *doff.add(code as usize);
                            let o1 = *doff.add((code + 1) as usize);
                            raw_p[i] = dbytes.add(o0 as usize);
                            raw_len[i] = o1 - o0;
                        }
                    }
                }
                if !ok {
                    break;
                }
                if bypass {
                    for i in 0..usize::from(n_out).min(2) {
                        out_p[i] = raw_p[i];
                        out_len[i] = raw_len[i];
                        if !out_p[i].is_null() {
                            out_hash[i] = sift_derived_str_hash(out_p[i], out_len[i]);
                        }
                    }
                } else {
                    any_dep = true;
                    let mut attr_ptr = ptr::null();
                    if !fk_null {
                        let ent_ok = sift_pg_base::guard::host_out(false, |output, eb| {
                            sift_r3_raw_cache_entity_try(cache, fk, &mut attr_ptr, output, eb)
                        })?;
                        if !ent_ok {
                            ok = false;
                            break;
                        }
                    }
                    let mut lkey = CDerivedLookupKey {
                        attribute: ptr::null(),
                        keys: [raw_p[0], raw_p[1]],
                        attribute_len: 0,
                        lengths: [raw_len[0], raw_len[1]],
                        _pad: 0,
                    };
                    if !attr_ptr.is_null() {
                        {
                            let ap = attr_ptr.cast::<u8>();
                            lkey.attribute_len = ap.add(OFF_DSTR_LEN).cast::<u32>().read();
                            lkey.attribute = ap.add(OFF_DSTR_DATA).cast::<c_char>();
                        }
                    }
                    let mut invalid = false;
                    let mut entry_out = [ptr::null(); 2];
                    if !lkey.attribute.is_null() && lkey.has_keys(lk_key1 != 0) {
                        crate::guard::call_host(|eb| {
                            {
                                sift_r3_raw_cache_probe_try(
                                    cache,
                                    &lkey,
                                    &mut invalid,
                                    &mut entry_out[0],
                                    &mut entry_out[1],
                                    eb,
                                )
                            }
                        })?;
                    }
                    if invalid {
                        ok = false;
                        break;
                    }
                    for i in 0..usize::from(n_out).min(2) {
                        if !entry_out[i].is_null() {
                            {
                                let ep = entry_out[i].cast::<u8>();
                                out_len[i] = ep.add(OFF_DSTR_LEN).cast::<u32>().read();
                                out_hash[i] = ep.add(OFF_DSTR_HASH).cast::<u32>().read();
                                out_p[i] = ep.add(OFF_DSTR_DATA).cast::<c_char>();
                            }
                        }
                    }
                    if let Some(nr_cb) = note_ref
                        && !fk_null
                        && lkey.has_keys(lk_key1 != 0)
                    {
                        crate::guard::call_host(|eb| {
                            {
                                sift_r3_raw_note_ref_try(SiftR3RawNoteRefTryArgs {
                                    cb: nr_cb,
                                    arg: ref_arg,
                                    slot,
                                    fk,
                                    attr: lkey.attribute,
                                    attr_len: lkey.attribute_len,
                                    k0: lkey.keys[0],
                                    k0_len: lkey.lengths[0],
                                    k1: lkey.keys[1],
                                    k1_len: lkey.lengths[1],
                                    o0: out_p[0],
                                    o0_len: out_len[0],
                                    o1: out_p[1],
                                    o1_len: out_len[1],
                                    err: eb,
                                })
                            }
                        })?;
                    }
                }
                let mut gkey = RemapGroupKey {
                    null_mask: 0,
                    keys: [0; SIFT_PREAGG_MAX_DIMS],
                };
                for d in 0..usize::from(out_cd.ndims) {
                    let src_d = m.out_to_raw[d];
                    if src_d >= 0 {
                        if (in_cell.dim_null_mask & (1u16 << src_d)) != 0 {
                            gkey.null_mask |= 1u16 << d;
                        } else {
                            gkey.keys[d] = in_cell.keys[src_d as usize];
                        }
                    } else {
                        let oi = (-1 - i32::from(src_d)) as usize;
                        if out_p[oi].is_null() {
                            gkey.null_mask |= 1u16 << d;
                        } else {
                            let mut code = 0u32;
                            let iok = sift_pg_base::guard::host_out(false, |output, eb| {
                                {
                                    sift_r3_raw_intern_try(SiftR3RawInternTryArgs {
                                        cb: intern_fn,
                                        arg: intern_arg,
                                        oi: oi as c_int,
                                        p: out_p[oi],
                                        len: out_len[oi],
                                        hash: out_hash[oi],
                                        code_out: &mut code,
                                        ok_out: output,
                                        err: eb,
                                    })
                                }
                            })?;
                            if !iok {
                                ok = false;
                                break;
                            }
                            gkey.keys[d] = i64::from(code);
                        }
                    }
                }
                if !ok {
                    break;
                }
                if gkey.null_mask != 0 {
                    out_flags[k] |= SIFT_PCUBE_NULL_GROUPS;
                }
                if let Some(&existing_idx) = ht.get(&gkey) {
                    let dst = {
                        cells
                            .as_mut_ptr()
                            .add((existing_idx as usize) * csize)
                            .cast::<SiftPreaggGroupHdr>()
                    };
                    if (out_cd.flags & SIFT_PCUBE_PER_FACT) != 0
                        || !{
                            sift_preagg_cell_merge(
                                &out_cd,
                                dst.cast(),
                                core::ptr::from_ref(in_cell).cast(),
                            )
                        }
                    {
                        ok = false;
                        break;
                    }
                } else {
                    let pos = (nc as usize) * csize;
                    cells[pos..(pos + csize)].copy_from_slice(&in_slice[..csize]);
                    let dst = { &mut *cells.as_mut_ptr().add(pos).cast::<SiftPreaggGroupHdr>() };
                    dst.dim_null_mask = gkey.null_mask;
                    dst.keys = gkey.keys;
                    ht.insert(gkey, nc);
                    nc += 1;
                }
            }
            if ok {
                sort_cells_vec(&mut cells, nc as usize, csize);
            }
            out_cells[k] = cells;
            out_ncells[k] = nc;
        }
        if ok {
            for k in 0..ncubes {
                if !ok {
                    break;
                }
                let mut put_ok = false;
                {
                    crate::f2::storage::preagg::v2_join::sift_rs_preagg_v2_put_granule_cells(
                        crate::f2::storage::preagg::v2_join::SiftRsPreaggV2PutGranuleCellsArgs {
                            b: out_pa,
                            cube: k as c_int,
                            to: slot,
                            cells: out_cells[k].as_ptr().cast(),
                            ncells: out_ncells[k],
                            extra_flags: out_flags[k],
                            gd,
                            out_fits: &mut put_ok,
                        },
                    )
                }?;
                ok &= put_ok;
            }
        }
        if ok {
            if !dependent_out.is_null() {
                {
                    dependent_out.write(any_dep)
                };
            }
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.intermediate_cube_remaps += 1;
            }
        }
        {
            out_ok.write(ok)
        };
        Ok(())
    }
}
