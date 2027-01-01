use crate::c::{CAbiHost, sift_host_check_interrupts};
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::build::core::bs_allocset_create;
use crate::f2::storage::common::{pg_mcxt_delete, pg_mcxt_reset};
use crate::f2::storage::granule::part::write_abi::{CPartIn, CSecInput, SEC_DICTS, SEC_GRANULE_DIR, SEC_GRANULES};
use crate::f2::storage::part::base::format_abi::*;
use crate::f2::storage::part::base::{CSecDirEntry, SIFT_SEC_FLAG_INLINE};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mem::alloc_slice_current;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::{CSiftPart, CSiftPartParts};
use sift_shred::dyn_jsonb::{DynBuilder, DynConfig};
fn find_sec(secs: &[CSecInput], tag: u16) -> Option<CSecInput> {
    for &s in secs {
        if s.tag == tag {
            return Some(s);
        }
    }
    None
}
/// A part in the current memory context that has only the section of dictionaries `ds`, which it does not own.
unsafe fn dicts_part<'a>(pin: &CPartIn, ds: &CSecInput) -> Result<sift_pg_base::pg::PgBox<'a, CSiftPart>, SiftError> {
    let dir = CSecDirEntry { tag: SEC_DICTS, flags: SIFT_SEC_FLAG_INLINE, crc32c: 0, off: 0, len: ds.len };
    let fields = CSiftPartParts {
        hdr: CPartHeaderData { part_gen: pin.part_gen, ncols: pin.ncols, nsec: 1, ..CPartHeaderData::default() },
        secdir: alloc_slice_current(&[dir])?,
        extents: alloc_slice_current(&[])?,
        inline_payload: ds.data.cast::<c_char>().cast_mut(),
        inline_len: ds.len as u32,
        ..CSiftPartParts::new_zeroed()
    };
    super::store_part(unsafe { CSiftPart::from_parts(fields)? })
}
pub(crate) fn dyn_part_build_sec_impl(
    rel: Option<&HostRel>,
    pin: &CPartIn,
    secs: &mut [CSecInput],
    nsec: &mut c_int,
    hdr_ver: u16,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(rel) = rel else {
            return Ok(false);
        };
        if hdr_ver < SIFT_PARTHDR_VERSION_2_1 {
            return Ok(false);
        }
        if (pin.flags & SIFT_PART_FLAG_SCOPE) != 0 || pin.ngranules == 0 || pin.ncols == 0 || pin.nrows == 0 {
            return Ok(false);
        }
        let sections = &secs[..(*nsec).max(0) as usize];
        if find_sec(sections, SEC_DYN_JSONB).is_some() {
            return Ok(false);
        }
        let Some(gdir_sec) = find_sec(sections, SEC_GRANULE_DIR) else {
            return Ok(false);
        };
        let Some(gran_sec) = find_sec(sections, SEC_GRANULES) else {
            return Ok(false);
        };
        if gdir_sec.fill.is_some()
            || gdir_sec.data.is_null()
            || (gran_sec.fill.is_none() && gran_sec.data.is_null())
            || gdir_sec.len != (pin.ngranules as u64) * core::mem::size_of::<CGranuleDesc>() as u64
        {
            return Ok(false);
        }
        let mut probe = CDynProbe::default();
        sift_r3_dyn_probe_rel_try(rel, pin, sections, &mut probe)?;
        if !probe.ok {
            return Ok(false);
        }
        let dicts_sec = find_sec(sections, SEC_DICTS);
        if let Some(ds) = dicts_sec
            && (ds.fill.is_some() || ds.data.is_null() || ds.len > u32::MAX as u64)
        {
            return Ok(false);
        }
        let gdir = crate::storage::abi::plain::records::<CGranuleDesc>(opt_slice(
            gdir_sec.data.cast::<u8>(),
            gdir_sec.len as usize,
        ))?;
        let old = McxtRef::from_raw(ptr::null_mut());
        let scratch = bs_allocset_create(old.as_ptr(), c"sift dyn part build".as_ptr())?;
        let row_cx = match bs_allocset_create(scratch, c"sift dyn part row".as_ptr()) {
            Ok(c) => c,
            Err(e) => {
                pg_mcxt_delete(scratch);
                return Err(e);
            }
        };
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch);
        let dicts = dicts_sec.filter(|ds| ds.len > 0);
        let tmp_part = match dicts.map(|ds| dicts_part(pin, &ds)).transpose() {
            Ok(part) => part,
            Err(e) => {
                drop(_mcxt);
                pg_mcxt_delete(scratch);
                return Err(e);
            }
        };
        let res = (|| -> Result<Option<&[u8]>, SiftError> {
            let ends = (0..pin.ngranules as usize).scan(0u32, |end, g| {
                *end += u32::from(gdir[g].nrows);
                Some(*end)
            });
            let mut rows = DynBuilder::new(DynConfig {
                jsonb_att: probe.jsonb_att as i16,
                granule_rows: u32::from(gdir[0].nrows.max(1)),
                granule_ends: ends.collect(),
                ..DynConfig::default()
            });
            let (mut record, mut documents) = (Vec::<u8>::new(), 0);
            for g in 0..pin.ngranules as usize {
                sift_pg_base::host_result!(sift_host_check_interrupts())?;
                let desc = &gdir[g];
                let (off, len) = (desc.data_off, desc.data_len);
                let bytes = if gran_sec.fill.is_some() {
                    record.resize(record.len().max(len as usize), 0);
                    old.switch(|| sift_r3_pf_call_fill_try(&gran_sec, off, &mut record[..len as usize]))?;
                    &record[..len as usize]
                } else {
                    opt_slice(gran_sec.data.add(off as usize), len as usize)
                };
                pg_mcxt_reset(row_cx);
                let cx = McxtRef::from_raw(row_cx);
                let added = cx.switch(|| {
                    dyn_add_granule(
                        rel,
                        &probe,
                        tmp_part
                            .as_deref()
                            .map(|part| sift_pg_col::host::types::OpenPart::borrow(part))
                            .transpose()?
                            .map(crate::storage::abi::PartViewRef::from),
                        bytes,
                        desc,
                        cx,
                        &mut rows,
                    )
                })?;
                let Some(added) = added else { return Ok(None) };
                documents += added;
            }
            if documents == 0 {
                return Ok(None);
            }
            let part = rows.finish();
            let wire = if probe.is_index {
                part.serialize_zones_with_host(&CAbiHost)
            } else {
                part.serialize_with_host(&CAbiHost)
            };
            Ok(Some(old.alloc_slice(&wire)?))
        })();
        drop(tmp_part);
        drop(_mcxt);
        pg_mcxt_delete(scratch);
        let Some(wire) = res? else { return Ok(false) };
        let idx = *nsec as usize;
        secs[idx] = CSecInput {
            tag: SEC_DYN_JSONB,
            flags: 0,
            _pad0: 0,
            data: wire.as_ptr().cast(),
            len: wire.len() as u64,
            inline_in_header: false,
            _pad1: [0; 7],
            fill: None,
            fill_arg: ptr::null_mut(),
        };
        *nsec += 1;
        Ok(true)
    }
}
