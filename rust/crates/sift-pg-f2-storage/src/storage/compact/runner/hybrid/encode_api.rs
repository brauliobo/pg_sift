use crate::f2::consts::{SIFT_AUX_SKIP_MIN_ROWS, SIFT_MAX_PART_LEVEL};
use crate::f2::storage::abi::base::{
    CColIn, CPartBuf, CVariantExcSummary, SIFT_GDESC_SINGLE_XACT, pg_alloc, pg_free, sift_f2d_meta_read_f2,
    sift_f2d_part_buf_append_try,
};
use crate::f2::storage::abi::consts::{
    GRANULE_FRAME_ROWS, PG_FROZEN_XID, SIFT_AUX_SKIP_AGG_CAP, SIFT_GDESC_HAS_PREAGG, SIFT_GDESC_PREAGG_SKIP,
    SIFT_KEY_COLS_MAX, SIFT_TIER_COLD_L2,
};
use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftHybridOutGran, CSiftRowBuf, CSiftRows};
use crate::f2::storage::compact::digest::{sift_col_digest_cols, sift_col_lineage_write_allowed};
use crate::f2::storage::compact::hybrid::ops::{sift_rs_hyb_classify_xids, sift_rs_hyb_encode_zones_and_strides};
use crate::f2::storage::granule::core::{sift_colin_slice, sift_xid_to_fxid};
use crate::f2::storage::granule::part::sift_exc_classify_col;
use crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_rows;
use crate::f2::storage::meta::key_enc::{SiftKeyValC, sift_key_enc_tuple};
use crate::f2::storage::preagg::v2_add::sift_preagg_v2_finish;
use crate::f2::storage::root::trampolines::sift_skip_build;
use crate::storage::compact::runner::hybrid::dict_api::sift_hybrid_encode_col_dcodes;
use crate::storage::compact::runner::plan_api::sift_hybrid_lookup_encode;
use crate::storage::preagg::v2_stage::CPreaggBudget;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};

pub(crate) use sift_abi::hash::tid_block_bit;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::CGranuleIn;
/// C-ABI mirror of `SiftAuxBudget` (`src/col/f2/portable.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftAuxBudget {
    cap: u64,
    rem: u64,
    d_total: u64,
    d_comp: u64,
    nrows: u32,
    ng: c_int,
    level: c_int,
    _pad: u32,
}
const _: () = assert!(size_of::<CGranuleIn>() == 96);
const _: () = assert!(size_of::<CSiftAuxBudget>() == 48);
use crate::host::sift_granule_encode_buf;
pub unsafe fn sift_hybrid_row_key_bytes(h: &CSiftHybridCtx<'_>, rbr: &CSiftRowBuf, r: c_int, out: &mut [u8]) -> bool {
    unsafe {
        let km_ncols = usize::from(h.km.ncols);
        let mut vals: [SiftKeyValC; SIFT_KEY_COLS_MAX] = FromZeros::new_zeroed();
        let ru = r as usize;
        for (k, v) in vals.iter_mut().enumerate().take(km_ncols) {
            let col = usize::from(*h.spec.sort_cols.add(k));
            if *(*rbr.isnull.add(col)).add(ru) {
                v.isnull = true;
            } else if *rbr.kinds.add(col) == (SIFT_CELL_INT as i32) {
                v.i = *(*rbr.i.add(col)).add(ru);
            } else if *rbr.kinds.add(col) == (SIFT_CELL_F8 as i32) {
                v.f = *(*rbr.f.add(col)).add(ru);
            } else {
                v.p = (*(*rbr.s.add(col)).add(ru)).cast();
                v.len = *(*rbr.slen.add(col)).add(ru);
            }
        }
        let mut cut = false;
        let _ = sift_key_enc_tuple(
            &*(&raw const h.km).cast(),
            &vals[..km_ncols],
            sift_pg_base::guard::opt_slice_mut(
                out[..h.km.key_bytes as usize].as_mut_ptr().cast(),
                h.km.key_bytes as usize,
            ),
            &mut cut,
        );
        cut
    }
}
pub unsafe fn sift_hybrid_encode_slice(
    h: &CSiftHybridCtx<'_>,
    rb: &mut CSiftRowBuf,
    from: c_int,
    to: c_int,
    epoch_id: i64,
) -> CSiftHybridOutGran {
    unsafe {
        let sp = h.spec;
        let encoders = h.dp.encoders();
        let nc = sp.ncols;
        let nc_u = nc.max(1) as usize;
        let cnt = to - from;
        let cols = pg_alloc(None, nc_u * size_of::<CColIn>(), false).cast::<CColIn>();
        let gcols = pg_alloc(None, nc_u * size_of::<CColIn>(), false).cast::<CColIn>();
        let mut rows: CSiftRows = FromZeros::new_zeroed();
        let r_tmp = sift_rowbuf_rows(&*ptr::from_ref(rb).cast(), cols, core::ptr::from_ref(h.spec).cast());
        sift_pg_base::guard::copy_opt(
            (&raw const r_tmp).cast::<u8>(),
            (&raw mut rows).cast::<u8>(),
            size_of::<CSiftRows>(),
        );
        let dcodes = pg_alloc(None, nc_u * size_of::<*mut u32>(), true).cast::<*mut u32>();
        let encs = pg_alloc(None, nc_u * size_of::<u16>(), true).cast::<u16>();
        for c in 0..nc.max(0) as usize {
            let rc = &*rows.cols.add(c).cast::<CColIn>();
            let sl_from = if rc.group1 > 0 {
                let gcol = &*rows.cols.add(usize::from(rc.group1) - 1).cast::<CColIn>();
                *gcol.eoff.add(from as usize) as i32
            } else {
                from
            };
            let mut sl = sift_colin_slice(rc, sl_from);
            if let Some(ddict) = encoders[c]
                && sl.dcode.is_null()
            {
                let nv = if sl.group1 > 0 {
                    let gcol = &*rows.cols.add(usize::from(sl.group1) - 1).cast::<CColIn>();
                    (*gcol.eoff.add(to as usize) - *gcol.eoff.add(from as usize)) as i32
                } else {
                    cnt
                };
                if let Some(codes) = sift_pg_base::pg::entry::run(h.rel.as_ptr(), || {
                    Ok(sift_hybrid_encode_col_dcodes(&*ddict, &sl, nv as usize)?)
                }) {
                    let dc = codes.into_raw().cast();
                    *dcodes.add(c) = dc;
                    sl.dcode = dc;
                    sl.pdict = ddict;
                }
            }
            *gcols.add(c) = sl;
        }
        let mut ogr: CSiftHybridOutGran = FromZeros::new_zeroed();
        ogr.epoch_id = epoch_id;
        let (xinfo, format_24) = sift_pg_base::pg::entry::run(h.rel.as_ptr(), || {
            let xinfo = sift_rs_hyb_classify_xids(
                opt_slice(rows.xmin.add(from as usize), cnt as usize),
                opt_slice(rows.cmin.add(from as usize), cnt as usize),
                &mut ogr,
            )?;
            Ok((xinfo, sift_f2_compact::hybrid::supports_format_24(sift_f2d_meta_read_f2(Some(h.rel)))?))
        });

        let gi = CGranuleIn {
            nrows: cnt,
            ncols: nc,
            tid: rows.tid.add(from as usize),
            cols: gcols,
            min_xid: sift_xid_to_fxid(if xinfo.all_frozen { PG_FROZEN_XID } else { xinfo.lo_xid }),
            max_xid: sift_xid_to_fxid(if xinfo.all_frozen { PG_FROZEN_XID } else { xinfo.hi_xid }),
            row_base: 0,
            all_frozen: xinfo.all_frozen,
            _pad0: [0; 3],
            compress_alg: sp.compress_alg,
            tier: SIFT_TIER_COLD_L2,
            _pad1: 0,
            dicts: encoders.as_ptr().cast(),
            part_fsst: if h.dp.fsst.is_empty() { ptr::null() } else { h.dp.fsst.as_ptr().cast() },
            part_cdict: if h.dp.cdict.is_empty() { ptr::null() } else { h.dp.cdict.as_ptr().cast() },
            framed: rows.ncol_ids > 0,
            framed_large: rows.ncol_ids == 0 && format_24 && cnt >= GRANULE_FRAME_ROWS as i32 * 2,
            _pad2: [0; 6],
        };
        if h.has_draft && sift_col_lineage_write_allowed(h.rel) {
            sift_pg_base::pg::frame::global::result(|| {
                if let Some(digests) = sift_col_digest_cols(h.rel, opt_slice(gcols, nc_u), cnt)? {
                    ogr.out_col_digests = crate::storage::compact::xform::ops::pg_dup_slice(&digests)?
                        .map_or(core::ptr::null_mut(), |data| data.into_raw().cast());
                }
                Ok(())
            });
        }
        let mut gbuf: CPartBuf = FromZeros::new_zeroed();
        ogr.gd = sift_granule_encode_buf(&mut gbuf, &gi);
        if xinfo.single_xact {
            ogr.gd.flags |= SIFT_GDESC_SINGLE_XACT;
            ogr.gd.single_cmin = xinfo.single_cmin;
        }
        ogr.rec = gbuf.data.cast();
        let tids_p = pg_alloc(None, (cnt.max(1) as usize) * size_of::<u64>(), false).cast::<u64>();
        sift_pg_base::guard::copy_opt(rows.tid.add(from as usize), tids_p, cnt.max(0) as usize);
        ogr.tids = tids_p;
        ogr.tix[0] = ogr.gd.tid_min;
        ogr.tix[1] = ogr.gd.tid_max;
        let tid_chunk = &*gbuf.data.add(16).cast::<crate::storage::abi::granule::CChunkRef>();
        ogr.tid_end = tid_chunk.off.wrapping_add(tid_chunk.len);
        for r in 0..cnt.max(0) as usize {
            ogr.tix[2] |= tid_block_bit(*tids_p.add(r));
        }
        let chunks_base = gbuf.data.add(16);
        for c in 0..nc.max(0) as usize {
            *encs.add(c) = chunks_base.add((c + 1) * 16 + 8).cast::<u16>().read_unaligned();
        }
        pg_result(h.rel.as_ptr(), || {
            sift_rs_hyb_encode_zones_and_strides(
                opt_slice(gcols, nc.max(0) as usize),
                cnt,
                opt_slice(encs, nc.max(0) as usize),
                opt_slice(sp.sort_cols, usize::from(h.km.ncols)),
                sp.time_col,
                &mut ogr,
            )
        });
        pg_free(encs);
        ogr.key_cut |= sift_hybrid_row_key_bytes(h, rb, from, &mut ogr.key_lo);
        ogr.key_cut |= sift_hybrid_row_key_bytes(h, rb, to - 1, &mut ogr.key_hi);
        if !h.range_types.is_null() {
            let mut rzb: CPartBuf = FromZeros::new_zeroed();
            sift_pg_col::gran::tramps::gran_result(None, || {
                crate::storage::granule::put::sift_rs_range_zone_build(
                    &mut *ptr::from_mut(&mut rzb).cast(),
                    0,
                    cnt,
                    sift_pg_base::guard::opt_slice(gcols.cast(), nc.max(0) as usize),
                    sift_pg_base::guard::opt_slice(h.range_types, nc.max(0) as usize),
                )
            });
            ogr.rz = rzb.data.cast();
            ogr.nrz = (rzb.len as usize / 48) as i32;
        }
        let mut exb: CPartBuf = FromZeros::new_zeroed();
        for c in 0..nc.max(0) as usize {
            let gc = &*gcols.add(c);
            if !gc.tag.is_null() {
                let mut es = CVariantExcSummary { granule: 0, col: c as u16, class_flags: 0, n_entries: 0, _pad: 0 };
                let nv = if gc.group1 > 0 {
                    let parent = &*gcols.add(usize::from(gc.group1) - 1);
                    (*parent.eoff.add(cnt as usize) - *parent.eoff) as i32
                } else {
                    cnt
                };
                es.class_flags = sift_exc_classify_col(&*gc, nv, &mut es.n_entries);
                if es.n_entries > 0 {
                    pg_result(h.rel.as_ptr(), || {
                        sift_f2d_part_buf_append_try(
                            &mut exb,
                            (&raw const es).cast(),
                            size_of::<CVariantExcSummary>() as u64,
                        )
                    });
                }
            }
        }
        ogr.excs = exb.data.cast();
        ogr.nexcs = (exb.len as usize / size_of::<CVariantExcSummary>()) as i32;
        if h.has_preagg {
            let mut pab: CPreaggBudget = FromZeros::new_zeroed();
            pab.slack = h.slack;
            let pa = (crate::host::bindings().preagg.sift_preagg_v2_begin)(
                ptr::from_ref(&h.pa_plan).cast(),
                1,
                ptr::from_mut(&mut pab).cast(),
            );
            if !(crate::host::bindings().preagg.sift_preagg_v2_add_granule)(
                pa.cast(),
                0,
                gcols.cast(),
                cnt,
                encoders.as_ptr().cast(),
                u64::from(ogr.gd.data_len),
            ) {
                ogr.gd.flags |= SIFT_GDESC_PREAGG_SKIP;
            }
            ogr.gd.flags |= SIFT_GDESC_HAS_PREAGG;
            ogr.rew_pa_sec = sift_preagg_v2_finish(pa.cast(), &mut ogr.rew_pa_len);
        }
        let mut want_skip = false;
        if !sp.skip_decl.is_null() {
            for c in 0..nc.max(0) as usize {
                if *sp.skip_decl.add(c) != 0 {
                    want_skip = true;
                    break;
                }
            }
        }
        want_skip |= h.in_parts.iter().any(|input| !input.skip_blob.is_empty());
        if want_skip {
            let mut grows = rows;
            grows.cols = gcols.cast();
            grows.nrows = cnt;
            grows.skip_decl = sp.skip_decl;
            let gstart = [0, cnt];
            let saux = CSiftAuxBudget {
                cap: SIFT_AUX_SKIP_AGG_CAP,
                rem: SIFT_AUX_SKIP_AGG_CAP,
                d_total: u64::from(ogr.gd.data_len),
                d_comp: u64::from(ogr.gd.data_len),
                nrows: cnt.max(SIFT_AUX_SKIP_MIN_ROWS as i32) as u32,
                ng: 2,
                level: SIFT_MAX_PART_LEVEL as i32,
                _pad: 0,
            };
            let mut sbuf: CPartBuf = FromZeros::new_zeroed();
            if sift_skip_build(
                (&raw const grows).cast(),
                gstart.as_ptr(),
                1,
                encoders.as_ptr().cast(),
                ptr::null(),
                (&raw const saux).cast(),
                &mut sbuf,
            ) {
                ogr.rew_skip_sec = sbuf.data.cast();
                ogr.rew_skip_len = sbuf.len;
            }
        }
        sift_hybrid_lookup_encode(h, opt_slice(gcols, nc as usize), &mut ogr);
        for c in 0..nc.max(0) as usize {
            if !(*dcodes.add(c)).is_null() {
                pg_free(*dcodes.add(c));
            }
        }
        pg_free(dcodes);
        pg_free(cols);
        pg_free(gcols);
        ogr
    }
}
