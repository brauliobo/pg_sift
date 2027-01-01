use crate::f2::consts::SEC_DICTS;
pub use crate::f2::consts::SIFT_DICT_KIND_STR;
pub(crate) use crate::f2::consts::{SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_ZSTD};
use crate::f2::storage::abi::base::{CGranuleDesc, sift_f2d_alloc_huge, sift_f2d_current_mcxt, sift_f2d_part_section};
use crate::f2::storage::abi::consts::SIFT_FSST_SIZE;
use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::compact::hybrid::dict::{AdoptedDict, HybridDicts};
use crate::f2::storage::granule::dec::exports::sift_chunk_close;
use crate::f2::storage::part::base::api::sift_part_read_section_bytes;
use crate::host::sift_colz_zstd_create_cdict;
use crate::storage::abi::PartViewRef;
pub use crate::storage::compact::hybrid::splice::sift_hybrid_encode_col_dcodes;
use crate::storage::compact::runner::pg_try::pg_try;
use core::ffi::c_int;
use sift_pg_base::pg::mem::alloc_typed;

use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::PgSlice;

pub(crate) use sift_pg_col::host::types::part::CPartDicts as CSiftPartDicts;
pub(crate) fn read_granule<'a>(
    rel: &HostRel,
    part: PartViewRef<'_>,
    g: u32,
    gd: &CGranuleDesc,
) -> Result<PgSlice<'a, u8>, SiftError> {
    let reader = sift_pg_col::host::types::PartReader { rel, part: part.open() };
    let len = gd.data_len as usize;
    unsafe {
        let data = sift_f2d_alloc_huge(None, len, false)?.into_raw().cast::<core::ffi::c_void>();
        let mut record = PgSlice::from_raw(ptr::slice_from_raw_parts_mut(data.cast(), len))
            .ok_or_else(crate::storage::common::oom_err)?;
        crate::storage::granule::part::read_exports::sift_r3_part_read_granule_into(
            reader,
            g,
            None,
            &*ptr::from_ref(gd).cast(),
            &mut record,
        )?;
        Ok(record)
    }
}
use crate::f2::storage::compact::runner::f2cv_op::sift_f2c_hyb_put_cc_ints;
use sift_pg_base::pg::{McxtOps, McxtRef};
unsafe extern "C" fn hyb_cdict_free(arg: *mut core::ffi::c_void) {
    unsafe {
        crate::host::sift_colz_zstd_free_cdict(arg.cast());
    }
}

/// Takes over the trained compression tables of the dominant part for the columns without a union dictionary.
pub(crate) unsafe fn hyb_adopt_codecs(
    rel: &HostRel,
    part: PartViewRef<'_>,
    dicts: &mut HybridDicts,
) -> Result<(), SiftError> {
    unsafe {
        let dom_part = part.open().raw().as_ptr();
        let Some(ds) = crate::storage::granule::part::read_exports::part_codec_dicts(rel, part)? else {
            return Ok(());
        };
        let nc = dicts.ncols();
        let cx = pg_try(|| {
            sift_mem_allocset_create(sift_pg_base::pg::context(sift_f2d_current_mcxt()), c"sift hybrid codecs")
        })?;
        dicts.fsst.resize(nc, None);
        dicts.cdict.resize(nc, None);
        let sec = sift_f2d_part_section(dom_part, SEC_DICTS);
        for (i, e) in ds.entries().iter().enumerate() {
            let di = ds.get(i);
            let c = usize::from(e.col);
            if c >= nc {
                return Err(corrupt_err(format!("A dictionary names column {c} of {nc}.")));
            }
            let (fsst, zstd) = (di.kind == SIFT_DICT_KIND_FSST as u8, di.kind == SIFT_DICT_KIND_ZSTD as u8);
            if dicts.encoder(c).is_some() || !(fsst || zstd) {
                continue;
            }
            let mut raw = vec![0u8; e.len as usize];
            let dst = raw.as_mut_ptr();
            pg_try(move || sift_part_read_section_bytes(rel.as_ptr(), dom_part, sec, e.off, e.len, dst))?;
            if fsst && !di.fsst.is_null() {
                dicts.fsst[c] = {
                    let copy = alloc_typed::<u8>(SIFT_FSST_SIZE, false)?;
                    sift_pg_base::guard::copy_opt(di.fsst.cast::<u8>(), copy, SIFT_FSST_SIZE);
                    ptr::NonNull::new(copy.cast())
                };
            } else if zstd && !di.bytes.is_null() {
                let cdict = sift_colz_zstd_create_cdict(di.bytes.cast(), e.len as usize);
                if let Some(cdict) = ptr::NonNull::new(cdict) {
                    let data = cdict.as_ptr().cast();
                    McxtRef::from_raw(cx.as_ptr())
                        .on_reset(hyb_cdict_free, data)
                        .inspect_err(|_| hyb_cdict_free(data))?;
                    dicts.cdict[c] = Some(cdict);
                }
            }
            dicts.adopt(c, AdoptedDict { raw, zstd });
        }
        Ok(())
    }
}

pub unsafe fn remap_dict_chunk<'a>(
    v: &CGranuleView,
    k: c_int,
    compress_alg: c_int,
    head: &mut Vec<u8>,
    map: impl FnOnce(&mut [i64]) -> Result<(), SiftError>,
) -> Result<PgSlice<'a, u8>, SiftError> {
    use crate::storage::granule::dec::{cc_blob_ints_impl, chunk_open_impl};
    let mut ch = crate::storage::abi::granule::CChunk::default();
    chunk_open_impl(v, k, &mut ch)?;
    unsafe {
        let mut codes = vec![0; ch.nnonnull as usize];
        let result = cc_blob_ints_impl(
            opt_slice(ch.body.cast(), ch.body_len as usize),
            ch.nnonnull as u32,
            0,
            ch.nnonnull,
            &mut codes,
        );
        if result.is_ok() {
            head.extend_from_slice(opt_slice(ch._raw.cast(), ch.body.offset_from_unsigned(ch._raw.cast())));
        }
        sift_chunk_close(&mut ch);
        result?;
        map(&mut codes)?;
        sift_f2c_hyb_put_cc_ints(&codes, compress_alg)
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
