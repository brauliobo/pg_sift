use crate::f2::storage::compact::hybrid::dict::sift_rs_hyb_rebuild_point_dir_full;
use crate::f2::storage::compact::hybrid::ops::sift_rs_hyb_pack_str_dict_flat;
use crate::f2::storage::compact::runner::f2cv_op::sift_f2c_stringinfo_init;
use crate::f2::storage::part::point_dir::candidates::sift_point_dir_open;
use crate::f2::storage::part::point_dir::{CPointCol, CPointDir};
use crate::storage::abi::base::{
    CPartBuf, CPartDict, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset,
};
use crate::storage::abi::granule::CStrCell;
use crate::storage::abi::structs::{CSiftHybridCtx, CSiftHybridOutGran};
use crate::storage::compact::runner::hybrid::dict_api::{
    CSiftPartDicts, SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_STR, SIFT_DICT_KIND_ZSTD,
};
use crate::storage::granule::core::{
    sift_rs_granule_ints, sift_rs_granule_open, sift_rs_granule_open_part, sift_rs_granule_strs_range,
};
use crate::storage::granule::part::read_exports::{sift_r3_part_dict_load, sift_r3_part_read_granule_cols};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::ffi::CStringInfoData;
use sift_f2_part::point_dir::SIFT_POINT_ROW_BITS;
use sift_f2_part::point_dir::{point_hash_bytes, point_hash_combine, point_hash_i64};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::PartReader;
unsafe fn build_point_rew_dicts(
    h: &CSiftHybridCtx<'_>,
    pd: &CPointDir,
    cx: &HostMemCtx,
) -> Result<Vec<CPartDict>, SiftError> {
    unsafe {
        let dp = &h.dp;
        let reader = PartReader::borrow(h.rel, h.in_parts[dp.dominant as usize].part.open().raw().as_ptr())?;
        let mut seen = vec![false; dp.ncols()];
        for col in &pd.cols[..usize::from(pd.hdr.ncols)] {
            for &leaf in &col.leaves[..usize::from(col.nleaves)] {
                if let Some(slot) = seen.get_mut(usize::from(leaf)) {
                    *slot = true
                }
            }
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
        let mut entries = Vec::new();
        for (c, used) in seen.into_iter().enumerate() {
            if !used || *h.spec.kinds.add(c) != sift_abi::agg::SIFT_CELL_STR as i32 {
                continue;
            }
            if let Some(dict) = dp.encoder(c) {
                let mut d = CPartDict::new_zeroed();
                d.col = c as u16;
                d.kind = SIFT_DICT_KIND_STR as u8;
                d.n = dict.n;
                sift_rs_hyb_pack_str_dict_flat(dict, &mut d)?;
                entries.push(d);
            } else if let Some(adopted) = dp.adopted(c) {
                let kind = if adopted.zstd { SIFT_DICT_KIND_ZSTD } else { SIFT_DICT_KIND_FSST };
                if let Some(d) = sift_r3_part_dict_load(reader, c as c_int, kind as u16)? {
                    entries.push(*d)
                }
            }
        }
        Ok(entries)
    }
}

pub(crate) unsafe fn hyb_point_col_collect_try(
    hx: &CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    rew_dicts: Option<&CSiftPartDicts>,
    pcx: &HostMemCtx,
    src: &CPointCol,
    want: &[bool],
    hashes: &mut Vec<u64>,
    refs: &mut Vec<u32>,
) -> Result<(), SiftError> {
    unsafe {
        hashes.clear();
        refs.clear();
        for (g, og) in grans.iter().enumerate() {
            let mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pcx.as_ptr());
            {
                let record;
                let view = if !og.rec.is_null() {
                    let mut view = sift_rs_granule_open(
                        opt_slice(og.rec.cast(), og.gd.data_len as usize),
                        Some(&*ptr::from_ref(&og.gd).cast()),
                    )?;
                    view.dicts = rew_dicts.map_or(ptr::null(), |d| ptr::from_ref(d).cast());
                    view
                } else {
                    let reader =
                        PartReader::borrow(hx.rel, hx.in_parts[usize::from(og.src_part)].part.open().raw().as_ptr())?;
                    let gd;
                    (gd, record) = sift_r3_part_read_granule_cols(reader, og.src_g, Some(want))?;
                    sift_rs_granule_open_part(reader, &record, Some(&gd))?
                };
                let n = usize::from(og.gd.nrows);
                let mut keys = vec![Some(0); n];
                for (i, &leaf) in src.leaves[..usize::from(src.nleaves)].iter().enumerate() {
                    let mut add = |r: usize, value: Option<u64>| {
                        keys[r] = keys[r].zip(value).map(|(h, x)| if i == 0 { x } else { point_hash_combine(h, x) });
                    };
                    if *hx.spec.kinds.add(usize::from(leaf)) == SIFT_CELL_INT as i32 {
                        let mut values = vec![0; n];
                        let mut nulls = vec![false; n];
                        sift_rs_granule_ints(&view, c_int::from(leaf), &mut values, &mut nulls)?;
                        for (r, value) in values.into_iter().enumerate() {
                            add(r, (!nulls[r]).then(|| point_hash_i64(value)));
                        }
                    } else {
                        let mut strings = vec![CStrCell::new_zeroed(); n];
                        sift_rs_granule_strs_range(&view, c_int::from(leaf), 0, n as c_int, false, &mut strings)?;
                        for (r, cell) in strings.iter().enumerate() {
                            add(
                                r,
                                (!cell.isnull).then(|| point_hash_bytes(opt_slice(cell.p.cast(), cell.len as usize))),
                            );
                        }
                    }
                }
                for (r, key) in keys.into_iter().enumerate() {
                    if let Some(hash) = key {
                        hashes.push(hash);
                        refs.push(((g as u32) << SIFT_POINT_ROW_BITS) | r as u32);
                    }
                }
            }
            drop(mcxt);
            sift_f2d_mcxt_reset(pcx.as_ptr());
        }
        Ok(())
    }
}
pub unsafe fn sift_hybrid_rebuild_point_dir(
    h: &CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    nrows: u64,
    part_bytes: u64,
    out: &mut CPartBuf,
) -> bool {
    unsafe {
        let dom_part = h.in_parts[h.dp.dominant as usize].part.open().raw().as_ptr();
        let cur = sift_f2d_current_mcxt();
        let Some(pd) = sift_point_dir_open(h.rel, &*dom_part, cur.as_ref()) else { return false };
        let dcx = sift_mem_allocset_create(sift_pg_base::pg::context(cur), c"sift hybrid point dicts").as_ptr();
        let pcx = sift_mem_allocset_create(sift_pg_base::pg::context(cur), c"sift hybrid point gran").as_ptr();
        let mut body: CStringInfoData = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_f2c_stringinfo_init(&mut body);
        let ok = pg_result_out(h.rel.as_ptr(), false, |ok_out| {
            let mut entries = build_point_rew_dicts(h, &pd, sift_pg_base::pg::context(dcx))?;
            let dicts =
                CSiftPartDicts { n: entries.len() as c_int, _pad: 0, d: entries.as_mut_ptr(), dir: ptr::null_mut() };
            *ok_out = sift_rs_hyb_rebuild_point_dir_full(
                h,
                &pd,
                grans,
                nrows,
                part_bytes,
                (!entries.is_empty()).then_some(&dicts),
                sift_pg_base::pg::context(pcx),
                &mut body,
                out,
            )?;
            Ok(())
        });
        pg_free(body.data);
        sift_f2d_mcxt_delete(pcx);
        sift_f2d_mcxt_delete(dcx);
        ok
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
