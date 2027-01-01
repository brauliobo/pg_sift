use crate::host::HostBytes;
use sift_pg_base::zero::FromZeros;
pub mod blocks;
pub mod chunks;
mod contents;
pub mod heap;
pub mod prims;
use self::chunks::{ChunkCheckState, check_chunks};
use self::contents::ContentCheck;
pub use crate::abi::SIFT_BUDGET_MAINT_MEM;
use crate::abi::consts::SIFT_KLL_WHOLE_PART;
use crate::c::CAbiHost;
use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::base::{CGranuleDesc, CVariantExcSummary};
use crate::f2::storage::abi::consts::{SIFT_GDESC_ALL_FROZEN, SIFT_PART_F24_COMPACT_VERS};
use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry};
use crate::f2::storage::common::{corrupt_err, pg_alloc_cur, pg_mcxt_delete, pg_mcxt_reset, pg_rs_call};
use crate::f2::storage::compact::hybrid::ops::CSiftZone;
use crate::f2::storage::granule::part::read_exports;
use crate::f2::storage::l0::delvec::sift_r3_dv_read_stream;
use crate::f2::storage::meta::key_marks::HeldKeyMarks;
use crate::f2::storage::part::base::wide::sift_r3_wide_check;
use crate::f2::storage::part::marks::{CKeySpec, sift_f2_part_key_spec};
use crate::f2::storage::part::skip_probe::sift_rs_skip_check;
use crate::f2::storage::part::tid::sift_rs_tid_hash_check;
use crate::f2::storage::root::entry::sift_rs_f2_check_section_sums;
use crate::guard::{opt_slice, run_ffi};
use crate::host::{CSiftAuxPart, CSiftAuxSchema};
use core::ffi::{CStr, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::HostRel;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::xid::{fxid_is_normal, fxid_older};
use sift_f2_part::f2_check::{PartKeyChecker, PartKeyErr};
use sift_host::SiftError;
use sift_shred::dyn_jsonb::DynPart;
use sift_sketches::kll::sec_find;
pub(crate) const HEAP_RECHECK_BATCH: i64 = 8192;
use crate::abi::consts::{SEC_ROW_PACK, SEC_SCHEMA, SEC_TID_HASH};
use crate::f2::consts::{
    SEC_DYN_JSONB, SEC_KEY_MARKS, SEC_SKIP_INDEX, SEC_TID_OFFSETS, SEC_VARIANT_EXC, SEC_VERS, SEC_ZONES,
};
use crate::f2::storage::granule::part::write_abi::CPartColIdentity;
#[derive(Copy, Clone, Default)]
pub(crate) struct KeyCheckCounts {
    pub(crate) parts: u64,
    pub(crate) granules: u64,
    pub(crate) rows: u64,
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct KeyCheckUnit {
    pub(crate) entry: CSiftPartitionEntry,
    pub(crate) desc: CSiftPartDesc,
    pub(crate) l0: bool,
}
pub use self::prims::sift_f2s3_chk_mcxt_create_try;
pub(crate) use self::prims::{
    read_open_granule_inner, sift_f2s3_chk_heap_close, sift_f2s3_chk_heap_open_try, sift_f2s3_chk_heap_range_scan_try,
    sift_f2s3_chk_index_scan_try, sift_f2s3_chk_par_env, sift_f2s3_chk_par_run_try, sift_f2s3_chk_part_open_try,
    sift_f2s3_chk_store_info_try, sift_f2s3_chk_test_bump,
};
pub(crate) struct McxtDeleteGuard(pub(crate) *mut c_void);
impl Drop for McxtDeleteGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { pg_mcxt_delete(self.0.cast()) };
        }
    }
}
pub(crate) struct HeapCloseGuard {
    pub(crate) heap: *mut HostRel,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) moves: *mut c_void,
}
impl Drop for HeapCloseGuard {
    fn drop(&mut self) {
        unsafe { sift_f2s3_chk_heap_close(self.heap, self.snap, self.moves.cast()) };
        (crate::host::bindings().crt.sift_mem_trim_os)();
    }
}
pub(crate) unsafe fn create_mcxt(name: &CStr) -> Result<McxtDeleteGuard, SiftError> {
    let mut cx = ptr::null_mut();
    unsafe { sift_pg_base::host_result!(sift_f2s3_chk_mcxt_create_try(name.as_ptr(), &mut cx)) }?;
    Ok(McxtDeleteGuard(cx.cast()))
}
fn read_section_try(rel: &HostRel, part: PartViewRef<'_>, tag: u16) -> Result<Option<HostBytes>, SiftError> {
    part.section(tag).map(|sec| sec.read(rel)).transpose()
}
fn section_of_size(rel: &HostRel, part: PartViewRef<'_>, tag: u16, size: u64) -> Result<Option<HostBytes>, SiftError> {
    part.section(tag).filter(|sec| sec.entry().len == size).map(|sec| sec.read(rel)).transpose()
}
fn spec_int_keys(spec: &CSiftPartSpec) -> usize {
    unsafe {
        let nsort = usize::try_from(spec.nsort).unwrap_or(0);
        (0..nsort)
            .take_while(|&n| {
                let col = (*spec.sort_cols.add(n)) as usize;
                *spec.kinds.add(col) == SIFT_CELL_INT as i32
            })
            .count()
    }
}
unsafe fn build_part_spec(
    rel: &HostRel,
    spec: &CSiftPartSpec,
    part: PartViewRef<'_>,
    sort_cols: &mut [u16; SIFT_KEY_ORDER_MAX],
) -> Result<CSiftPartSpec, SiftError> {
    unsafe {
        let mut own = *spec;
        let Some(mut schema) = read_section_try(rel, part, SEC_SCHEMA)? else {
            return Err(corrupt_err(format!("Part {}: it has no schema.", part.hdr().part_gen)));
        };
        let ap = CSiftAuxPart {
            ngranules: 0,
            ncols: part.hdr().ncols,
            dir: ptr::null(),
            km_spec: ptr::null(),
            dict_n: ptr::null(),
            nderived: 0,
            derived_n: [0; 2],
            compact_vers: false,
        };
        let mut s: CSiftAuxSchema = FromZeros::new_zeroed();
        let err = (crate::host::bindings().agg.sift_aux_schema)(&ap, schema.as_mut_ptr(), schema.len() as u64, &mut s);
        if !err.is_null() {
            let msg = sift_pg_base::cstr::cstr_lossy(err).into_owned();
            return Err(corrupt_err(format!("Part {}: {msg}.", part.hdr().part_gen)));
        }
        if !s.ids.is_null() {
            let nc = usize::try_from(s.ncols).unwrap_or(0).max(1);
            let kinds = pg_alloc_cur(nc * size_of::<i32>(), false)?.cast::<i32>();
            let hints = pg_alloc_cur(nc, false)?;
            let ids = s.ids.cast::<CPartColIdentity>();
            for c in 0..usize::try_from(s.ncols).unwrap_or(0) {
                let id = *ids.add(c);
                *kinds.add(c) = i32::from(id.phys_kind);
                *hints.add(c) = id.phys_hint;
            }
            own.ncols = s.ncols;
            own.kinds = kinds;
            own.hints = hints;
        }
        if own.ncols != i32::from(part.hdr().ncols) {
            return Err(corrupt_err(format!(
                "Part {}: it has {} columns, and is read with {}.",
                part.hdr().part_gen,
                part.hdr().ncols,
                own.ncols
            )));
        }
        let nsort = usize::try_from(s.nsort).unwrap_or(0);
        for k in 0..nsort {
            if i32::from(s.sort_cols[k]) >= own.ncols {
                return Err(corrupt_err(format!(
                    "Part {}: it sorts by column {}, and the index has {}.",
                    part.hdr().part_gen,
                    s.sort_cols[k],
                    own.ncols
                )));
            }
        }
        own.nsort = s.nsort;
        sort_cols[..nsort].copy_from_slice(&s.sort_cols[..nsort]);
        own.sort_flags[..nsort].copy_from_slice(&s.sort_flags[..nsort]);
        own.sort_cols = sort_cols.as_ptr();
        Ok(own)
    }
}
unsafe fn check_sketches(
    rel: &HostRel,
    spec: &CSiftPartSpec,
    part: PartViewRef<'_>,
    d: &CSiftPartDesc,
) -> Result<(), SiftError> {
    unsafe {
        let Some(section) = crate::host::sift_rs_f2_kll_load(rel, &*part.as_ptr().cast())? else {
            return Ok(());
        };
        let Some(kll) = spec.kll.cast::<crate::host::CSiftF2KllCols>().as_ref() else {
            return Ok(());
        };
        let nk = usize::try_from(kll.n).unwrap_or(0).min(kll.col.len());
        for &col in &kll.col[..nk] {
            let found = sec_find(&section, col, SIFT_KLL_WHOLE_PART).ok().flatten();
            if let Some(n) = found.map(|found| found.n).filter(|&n| n > d.nrows) {
                return Err(corrupt_err(format!(
                    "Part {}: the quantile sketch of leaf {col} holds {n} values and the part has {} rows.",
                    d.part_gen, d.nrows
                )));
            }
        }
        Ok(())
    }
}
fn check_dyn_jsonb(rel: &HostRel, part: PartViewRef<'_>) -> Result<(), SiftError> {
    let bytes = read_section_try(rel, part, SEC_DYN_JSONB)?.ok_or_else(|| corrupt_err("no dynamic JSONB"))?;
    let len = bytes.len();
    let Ok(dynamic) = DynPart::deserialize_with_host(&bytes, &CAbiHost) else {
        return Err(corrupt_err(format!(
            "Part {}: Its dynamic JSONB section of {len} bytes does not decode.",
            part.hdr().part_gen
        )));
    };
    let dst = dynamic.stats();
    if u64::from(dst.nrows) != part.hdr().nrows || dst.ngranules != part.hdr().ngranules {
        return Err(corrupt_err(format!(
            "Part {}: Its dynamic JSONB section holds {} rows in {} granules and the part {} in {}.",
            part.hdr().part_gen,
            dst.nrows,
            dst.ngranules,
            part.hdr().nrows,
            part.hdr().ngranules
        )));
    }
    Ok(())
}
unsafe fn check_sections(
    rel: &HostRel,
    spec: &CSiftPartSpec,
    d: &CSiftPartDesc,
    part: PartViewRef<'_>,
    part_id: u32,
    granule_rows: &[u16],
) -> Result<(), SiftError> {
    unsafe {
        let dir = if part.hdr().ngranules > 0 {
            Some(read_exports::sift_r3_part_granule_dir(sift_pg_col::host::types::PartReader {
                rel,
                part: part.open(),
            })?)
        } else {
            None
        };
        let dict_n = read_exports::part_dict_strings(rel, part)?;
        read_exports::part_dicts_verify(rel, part)?;
        let mut km = CKeySpec::default();
        let has_km = sift_f2_part_key_spec(spec, &mut km);
        let ap = CSiftAuxPart {
            ngranules: part.hdr().ngranules,
            ncols: part.hdr().ncols,
            dir: dir.as_ref().map_or(ptr::null(), |d| d.as_ptr().cast()),
            km_spec: if has_km { (&raw const km).cast() } else { ptr::null() },
            dict_n,
            nderived: 0,
            derived_n: [0; 2],
            compact_vers: (part.hdr().fmt21_flags & SIFT_PART_F24_COMPACT_VERS) != 0,
        };
        for sec_entry in part.secdir() {
            let tag = sec_entry.tag;
            if !(crate::host::bindings().agg.sift_aux_checked)(tag) {
                continue;
            }
            let Some(mut sec) = read_section_try(rel, part, tag)? else { continue };
            let err = (crate::host::bindings().agg.sift_aux_check)(&ap, tag, sec.as_mut_ptr().cast(), sec.len() as u64);
            if !err.is_null() {
                return Err(corrupt_err(format!(
                    "Part {}: section 0x{tag:04x}: {}.",
                    d.part_gen,
                    sift_pg_base::cstr::cstr_lossy(err)
                )));
            }
        }
        let has_sec = |tag: u16| part.has(tag);
        if !has_sec(SEC_VERS) {
            let err = (crate::host::bindings().agg.sift_aux_check_absent)(&ap, SEC_VERS);
            if !err.is_null() {
                return Err(corrupt_err(format!("Part {}: {}.", d.part_gen, sift_pg_base::cstr::cstr_lossy(err))));
            }
        }
        if has_sec(SEC_SKIP_INDEX) {
            sift_rs_skip_check(sift_pg_col::host::types::PartReader::borrow(rel, part.as_ptr())?)?;
        }
        if d.dv_blk != INVALID_BLOCK_NUMBER {
            let (mut dv_len, mut dv_out) = (0u32, ptr::null_mut());
            (|| {
                sift_r3_dv_read_stream(
                    rel,
                    core::ptr::from_ref(d).cast(),
                    granule_rows.as_ptr(),
                    &mut dv_len,
                    &mut dv_out,
                )
            })()?;
        }
        if has_sec(SEC_TID_HASH) {
            sift_rs_tid_hash_check(rel, part, part.hdr().nrows)?;
        }
        if has_sec(SEC_ROW_PACK) {
            crate::host::row_pack_check_rs(rel, &*part.as_ptr().cast(), part.hdr().nrows)?;
        }
        if has_sec(SEC_DYN_JSONB) {
            check_dyn_jsonb(rel, part)?;
        }
        sift_r3_wide_check(rel, part)?;
        let _ = part_id;
        Ok(())
    }
}
pub(crate) unsafe fn check_part_impl(
    rel: &HostRel,
    current: &CSiftPartSpec,
    e: &CSiftPartitionEntry,
    d: &CSiftPartDesc,
    granules: &mut u64,
    rows: &mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let part = sift_f2s3_chk_part_open_try(rel, d, e.part_id as u32)?;
        (*part.as_ptr().cast_mut()).read_uncached = true;
        let mut sort_cols = [0u16; SIFT_KEY_ORDER_MAX];
        let spec = build_part_spec(rel, current, part, &mut sort_cols)?;
        let gran_cx = create_mcxt(c"sift f2 check granule")?;
        let col_cx = create_mcxt(c"sift f2 check column")?;
        let mut read_wide = None;
        if !crate::f2::manifest::core_f2_wrap::sift_f2_pg_rel_is_derived(rel) {
            sift_pg_base::host_result!(sift_f2s3_chk_store_info_try(rel.as_ptr(), ptr::null_mut(), &mut read_wide))?;
        }
        let ng = part.hdr().ngranules;
        let nc = u64::from(part.hdr().ncols);
        let zone_bytes = section_of_size(rel, part, SEC_ZONES, nc * u64::from(ng) * size_of::<CSiftZone>() as u64)?;
        let zones = zone_bytes.as_ref().map_or(ptr::null_mut(), |b| b.as_ptr().cast_mut().cast::<CSiftZone>());
        let end_bytes = section_of_size(rel, part, SEC_TID_OFFSETS, u64::from(ng) * size_of::<u32>() as u64)?;
        let tid_ends = end_bytes.as_ref().map_or(ptr::null_mut(), |b| b.as_ptr().cast_mut().cast::<u32>());
        let mut km_spec = CKeySpec::default();
        let mut marks: HeldKeyMarks = FromZeros::new_zeroed();
        let mark_bytes;
        if part.has(SEC_KEY_MARKS) && sift_f2_part_key_spec(&spec, &mut km_spec) {
            mark_bytes = read_section_try(rel, part, SEC_KEY_MARKS)?;
            if let Some(blob) = &mark_bytes {
                let spec = &*(&raw const km_spec).cast();
                marks = HeldKeyMarks::open(blob.as_ptr(), blob.len() as u64, spec, ng).unwrap_or(marks);
            }
        }
        let mut exc_bytes = None;
        let mut nexc = 0u32;
        if let Some(sec) = part.section(SEC_VARIANT_EXC) {
            let ex_len = sec.entry().len;
            let stride = size_of::<CVariantExcSummary>() as u64;
            if ex_len % stride == 0 {
                exc_bytes = section_of_size(rel, part, SEC_VARIANT_EXC, ex_len)?;
                nexc = (ex_len / stride) as u32;
            }
        }
        let exc = exc_bytes.as_ref().map_or(ptr::null(), |b| b.as_ptr().cast());
        let mut cc = ChunkCheckState {
            rel: rel,
            part_gen: part.hdr().part_gen,
            kinds: spec.kinds,
            ngranules: ng,
            zones,
            tid_ends,
            marks,
            km_spec,
            sort_cols: spec.sort_cols,
            exc,
            nexc,
            exc_at: 0,
            read_wide,
            col_cx: col_cx.0.cast(),
        };
        let mut contents =
            ContentCheck::open(&*rel, &*part.as_ptr(), opt_slice(spec.kinds, spec.ncols.max(0) as usize))?;
        let nint = spec_int_keys(&spec);
        let mut checker = PartKeyChecker::new(d.key_lo, d.key_hi, e.key_lo, e.key_hi);
        let mut granule_rows = Vec::with_capacity(ng as usize);
        let want = vec![true; usize::from(part.hdr().ncols)];
        let mut tids = Vec::new();
        let mut keys = vec![(Vec::new(), Vec::new()); nint];
        let (mut oldest, mut unfrozen) = (0u64, 0u64);
        for g in 0..ng {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gran_cx.0.cast());
            let gres = (|| -> Result<CGranuleDesc, SiftError> {
                sift_pg_base::pg::check_interrupts()?;
                let mut gd = CGranuleDesc::default();
                let mut gv: CGranuleView = FromZeros::new_zeroed();
                read_open_granule_inner(rel, part, g, Some(&want), &mut gd, &mut gv)?;
                let nr = usize::from(gd.nrows);
                tids.resize(nr, 0);
                use crate::f2::storage::granule::core::{sift_rs_granule_ints, sift_rs_granule_tids_head};
                sift_rs_granule_tids_head(&gv, &mut tids)?;
                check_chunks(&mut cc, &gv, g)?;
                contents.check(&gv, g, gd.nrows)?;
                let mut val_slices = [&[][..]; SIFT_KEY_ORDER_MAX];
                let mut null_slices = [&[][..]; SIFT_KEY_ORDER_MAX];
                for (k, (ints, nulls)) in keys.iter_mut().enumerate() {
                    let col = i32::from(*spec.sort_cols.add(k));
                    ints.resize(nr, 0);
                    nulls.resize(nr, false);
                    sift_rs_granule_ints(&gv, col, ints.as_mut_slice(), nulls.as_mut_slice())?;
                    val_slices[k] = ints.as_slice();
                    null_slices[k] = nulls.as_slice();
                }
                let nsort = usize::try_from(spec.nsort).unwrap_or(0);
                match checker.check_granule(
                    nsort,
                    &spec.sort_flags[..nsort],
                    spec.sort_without_tid,
                    &val_slices[..nint],
                    &null_slices[..nint],
                    &tids,
                ) {
                    Ok(()) => Ok(gd),
                    Err(PartKeyErr::NotAscending { row }) => Err(corrupt_err(format!(
                        "Part {}: the keys of its rows do not ascend at granule {g} row {row}.",
                        d.part_gen
                    ))),
                    Err(PartKeyErr::OutOfRange { .. }) => Err(corrupt_err(format!(
                        "Part {}: a row of granule {g} lies outside the key range of its part or of its partition.",
                        d.part_gen
                    ))),
                }
            })();
            drop(_mcxt);
            pg_mcxt_reset(gran_cx.0.cast());
            let gd = gres?;
            let nr = gd.nrows;
            oldest = fxid_older(oldest, gd.min_xid);
            if gd.flags & SIFT_GDESC_ALL_FROZEN == 0 {
                unfrozen = fxid_older(unfrozen, gd.min_xid);
            }
            granule_rows.push(nr);
            *rows += u64::from(nr);
            *granules += 1;
        }
        let bounds_ok = checker.bounds_exact();
        drop(gran_cx);
        drop(col_cx);
        if !bounds_ok {
            return Err(corrupt_err(format!(
                "Part {}: its key range in the manifest is not that of its least and greatest row.",
                d.part_gen
            )));
        }
        if fxid_is_normal(unfrozen) && !(oldest..=unfrozen).contains(&d.min_xid) {
            return Err(corrupt_err(format!(
                "Part {}: its oldest transaction is {} in the manifest and {unfrozen} in its granules.",
                d.part_gen, d.min_xid
            )));
        }
        check_sketches(rel, &spec, part, d)?;
        sift_rs_f2_check_section_sums(rel, part)?;
        check_sections(rel, &spec, d, part, e.part_id as u32, &granule_rows)?;
        Ok(())
    }
}
pub unsafe fn sift_f2_check_part(
    rel: &HostRel,
    current: &CSiftPartSpec,
    e: &CSiftPartitionEntry,
    d: &CSiftPartDesc,
    granules: &mut u64,
    rows: &mut u64,
) {
    unsafe {
        pg_rs_call(rel.as_ptr(), |eb| run_ffi(eb, || check_part_impl(rel, current, e, d, granules, rows)));
    }
}
