//! Direct C-ABI entrypoints replacing `src/col/f2/compact/hybrid_encode.c` (200 C LOC).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::format::SIFT_F2_FMT_2_4;

use crate::f2_storage::key_enc::{SiftKeyValC, sift_key_enc_tuple};
use crate::f2d_storage_ffi::abi::{
    CColIn, CGranuleDesc, CPartBuf, CVariantExcSummary, SIFT_GDESC_SINGLE_XACT, pg_alloc, pg_free,
    sift_f2d_meta_read_f2, sift_f2d_part_buf_append_try,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftHybridCtx, CSiftHybridOutGran, CSiftRowBuf, CSiftRows,
};
use crate::f2d_storage_ffi::compact_digest_ffi::{
    sift_col_digest_cols, sift_col_lineage_write_allowed,
};
use crate::f2d_storage_ffi::granule_core_ffi::{sift_colin_slice, sift_xid_to_fxid};
use crate::f2d_storage_ffi::hybrid_ops_ffi::{
    CHybXidOut, sift_rs_hyb_classify_xids, sift_rs_hyb_encode_zones_and_strides,
};
use crate::f2d_storage_ffi::trampolines_api::sift_skip_build;
use crate::r3_f2_gp_ffi::granule_part_ffi::sift_exc_classify_col;
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_rowbuf_rows;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2_pc_ffi::preagg_v2_add::sift_preagg_v2_finish;

use super::hybrid_dict_api::{CSiftPartCodecs, sift_hybrid_encode_col_dcodes};
use super::plan_api::sift_hybrid_lookup_encode;

use crate::f2::storage::abi::consts::PG_FROZEN_XID;
use crate::f2::storage::abi::consts::SIFT_AUX_SKIP_AGG_CAP;
use crate::f2::storage::abi::consts::SIFT_FRAME_ROWS;
use crate::f2::storage::abi::consts::SIFT_GDESC_HAS_PREAGG;
use crate::f2::storage::abi::consts::SIFT_GDESC_PREAGG_SKIP;
use crate::f2::storage::abi::consts::SIFT_KEY_COLS_MAX;
use crate::f2::storage::abi::consts::SIFT_TIER_COLD_L2;
const SIFT_AUX_SKIP_MIN_ROWS: c_int = 16384;
const SIFT_MAX_PART_LEVEL: c_int = 2;

/// C-ABI mirror of `SiftGranuleIn` (`src/col/granule/granule.h`, 96 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftGranuleIn {
    nrows: c_int,
    ncols: c_int,
    tid: *const u64,
    cols: *const CColIn,
    min_xid: u64,
    max_xid: u64,
    row_base: u64,
    all_frozen: bool,
    _pad0: [u8; 3],
    compress_alg: c_int,
    tier: c_int,
    _pad1: u32,
    dicts: *const *const c_void,
    part_fsst: *const *const c_void,
    part_cdict: *const *mut c_void,
    framed: bool,
    framed_large: bool,
    _pad2: [u8; 6],
}

/// C-ABI mirror of `SiftPreaggBudget` (`src/col/f2/preagg/v2.h`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftPreaggBudget {
    _head: [u8; 48],
    slack: u64,
    _tail: [u8; 8],
}

/// C-ABI mirror of `SiftAuxBudget` (`src/col/f2/aux_budget.h`, 48 bytes).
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

const _: () = assert!(size_of::<CSiftGranuleIn>() == 96);
const _: () = assert!(size_of::<CSiftPreaggBudget>() == 64);
const _: () = assert!(size_of::<CSiftAuxBudget>() == 48);

#[inline]
unsafe fn sift_granule_encode_buf(buf: *mut CPartBuf, gi: *const CSiftGranuleIn) -> CGranuleDesc {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_granule_encode_buf(buf.cast(), gi.cast()) }
}

#[inline]
unsafe fn sift_range_zone_build(
    buf: *mut CPartBuf,
    g: u32,
    nrows: c_int,
    cols: *const CColIn,
    ncols: c_int,
    types: *const u32,
) {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_range_zone_build(
            buf.cast(),
            g,
            nrows,
            cols.cast(),
            ncols,
            types,
        )
    };
}

#[inline]
unsafe fn sift_preagg_v2_begin(
    plan: *const c_void,
    ngranules: u32,
    budget: *const CSiftPreaggBudget,
) -> *mut c_void {
    (unsafe {
        crate::f2::preagg::api::stream_img::sift_preagg_v2_begin(
            plan.cast(),
            ngranules,
            budget.cast_mut().cast(),
        )
    })
    .cast()
}

#[inline]
unsafe fn sift_preagg_v2_add_granule(
    pa: *mut c_void,
    g: u32,
    cols: *const CColIn,
    nrows: c_int,
    dicts: *const *const c_void,
    data_len: u64,
) -> bool {
    unsafe {
        crate::f2::preagg::api::engine_v2::sift_preagg_v2_add_granule(
            pa.cast(),
            g,
            cols.cast(),
            nrows,
            dicts.cast(),
            data_len,
        )
    }
}

#[inline]
pub(crate) fn tid_block_bit(tid: u64) -> u64 {
    1u64 << (((tid >> 16).wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 58)
}

#[inline]
pub(crate) unsafe fn granule_tid_end(rec: *const c_char) -> u32 {
    // SAFETY: `SiftGranuleHeader` is 16 bytes followed by `chunks[0]` (`off: u32, len: u32`).
    unsafe {
        let p = rec.cast::<u8>().add(16).cast::<u32>();
        (*p).wrapping_add(*p.add(1))
    }
}

/// # Safety
/// `hx`, `rb`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_row_key_bytes(
    hx: *const CSiftHybridCtx,
    rb: *const CSiftRowBuf,
    r: c_int,
    out: *mut u8,
    cut_out: *mut bool,
) {
    // SAFETY: encodes sort key columns of row `r` via `sift_key_enc_tuple`.
    unsafe {
        let h = &*hx;
        let rbr = &*rb;
        let km_ncols = usize::from(h.km_spec_ncols);
        let mut vals: [SiftKeyValC; SIFT_KEY_COLS_MAX] = zeroed();
        let ru = r as usize;
        for (k, v) in vals.iter_mut().enumerate().take(km_ncols) {
            let col = usize::from(*(*h.spec).sort_cols.add(k));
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
            (&raw const h.km_spec_ncols).cast(),
            vals.as_ptr(),
            km_ncols as i32,
            out,
            &mut cut,
        );
        if !cut_out.is_null() && cut {
            *cut_out = true;
        }
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_hybrid_encode_slice`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_encode_slice(
    hx: *mut CSiftHybridCtx,
    rb: *mut CSiftRowBuf,
    from: c_int,
    to: c_int,
    epoch_id: i64,
    og: *mut CSiftHybridOutGran,
) {
    // SAFETY: zero live `Drop` locals across `pg_rs_call` and PG C calls.
    unsafe {
        let h = &mut *hx;
        let sp = &*h.spec;
        let nc = sp.ncols;
        let nc_u = nc.max(1) as usize;
        let cnt = to - from;
        let cols = pg_alloc(ptr::null_mut(), nc_u * size_of::<CColIn>(), false).cast::<CColIn>();
        let gcols = pg_alloc(ptr::null_mut(), nc_u * size_of::<CColIn>(), false).cast::<CColIn>();
        let mut rows: CSiftRows = zeroed();
        let r_tmp = sift_rowbuf_rows(rb.cast(), cols.cast(), h.spec.cast());
        ptr::copy_nonoverlapping(
            (&raw const r_tmp).cast::<u8>(),
            (&raw mut rows).cast::<u8>(),
            size_of::<CSiftRows>(),
        );
        let dcodes =
            pg_alloc(ptr::null_mut(), nc_u * size_of::<*mut u32>(), true).cast::<*mut u32>();
        let encs = pg_alloc(ptr::null_mut(), nc_u * size_of::<u16>(), true).cast::<u16>();

        for c in 0..nc.max(0) as usize {
            let rc = &*rows.cols.add(c).cast::<CColIn>();
            let sl_from = if rc.group1 > 0 {
                let gcol = &*rows.cols.add(usize::from(rc.group1) - 1).cast::<CColIn>();
                *gcol.eoff.add(from as usize) as c_int
            } else {
                from
            };
            let mut sl = sift_colin_slice(rc, sl_from);
            let ddict = *h.dp.dicts.add(c);
            if !ddict.is_null() && sl.dcode.is_null() {
                let nv = if sl.group1 > 0 {
                    let gcol = &*rows.cols.add(usize::from(sl.group1) - 1).cast::<CColIn>();
                    (*gcol.eoff.add(to as usize) - *gcol.eoff.add(from as usize)) as c_int
                } else {
                    cnt
                };
                let dc = sift_hybrid_encode_col_dcodes(ddict, &sl, nv);
                if !dc.is_null() {
                    *dcodes.add(c) = dc;
                    sl.dcode = dc;
                    sl.pdict = ddict;
                }
            }
            *gcols.add(c) = sl;
        }

        *og = zeroed();
        let ogr = &mut *og;
        ogr.epoch_id = epoch_id;
        let mut xinfo = CHybXidOut::default();
        pg_rs_call(h.rel, |eb| {
            sift_rs_hyb_classify_xids(
                rows.xmin.add(from as usize),
                rows.cmin.add(from as usize),
                cnt,
                &mut xinfo,
                (&raw mut ogr.vers).cast(),
                eb,
            )
        });
        let mut is_f2 = false;
        let mut fmt_minor = 0u16;
        let mut compat = 0u64;
        let mut f25 = false;
        let mut meta_eb = sift_abi::SiftErrBuf::default();
        let meta_ok = !h.rel.is_null()
            && sift_f2d_meta_read_f2(
                h.rel,
                &mut is_f2,
                &mut fmt_minor,
                &mut compat,
                &mut f25,
                &mut meta_eb,
            ) == sift_abi::SiftStatus::Ok;
        let codecs = h.dp.codecs.cast::<CSiftPartCodecs>();
        let gi = CSiftGranuleIn {
            nrows: cnt,
            ncols: nc,
            tid: rows.tid.add(from as usize),
            cols: gcols,
            min_xid: sift_xid_to_fxid(if xinfo.all_frozen {
                PG_FROZEN_XID
            } else {
                xinfo.lo_xid
            }),
            max_xid: sift_xid_to_fxid(if xinfo.all_frozen {
                PG_FROZEN_XID
            } else {
                xinfo.hi_xid
            }),
            row_base: 0,
            all_frozen: xinfo.all_frozen,
            _pad0: [0; 3],
            compress_alg: sp.compress_alg,
            tier: SIFT_TIER_COLD_L2,
            _pad1: 0,
            dicts: h.dp.dicts.cast(),
            part_fsst: if codecs.is_null() {
                ptr::null()
            } else {
                (*codecs).fsst.cast()
            },
            part_cdict: if codecs.is_null() {
                ptr::null()
            } else {
                (*codecs).cdict.cast()
            },
            framed: rows.ncol_ids > 0,
            framed_large: rows.ncol_ids == 0
                && meta_ok
                && fmt_minor >= SIFT_F2_FMT_2_4
                && cnt >= SIFT_FRAME_ROWS * 2,
            _pad2: [0; 6],
        };
        if !h.draft.is_null() && sift_col_lineage_write_allowed(h.rel) {
            ogr.out_col_digests = sift_col_digest_cols(h.rel, gcols.cast(), nc, cnt).cast();
        }
        let mut gbuf: CPartBuf = zeroed();
        ogr.gd = sift_granule_encode_buf(&mut gbuf, &gi);
        if xinfo.single_xact {
            ogr.gd.flags |= SIFT_GDESC_SINGLE_XACT;
            ogr.gd.single_cmin = xinfo.single_cmin;
        }
        ogr.rec = gbuf.data.cast();
        let tids_p = pg_alloc(
            ptr::null_mut(),
            (cnt.max(1) as usize) * size_of::<u64>(),
            false,
        )
        .cast::<u64>();
        ptr::copy_nonoverlapping(rows.tid.add(from as usize), tids_p, cnt.max(0) as usize);
        ogr.tids = tids_p;
        ogr.tix[0] = ogr.gd.tid_min;
        ogr.tix[1] = ogr.gd.tid_max;
        ogr.tid_end = granule_tid_end(ogr.rec);
        for r in 0..cnt.max(0) as usize {
            ogr.tix[2] |= tid_block_bit(*tids_p.add(r));
        }
        let chunks_base = gbuf.data.add(16);
        for c in 0..nc.max(0) as usize {
            *encs.add(c) = *chunks_base.add((c + 1) * 16 + 8).cast::<u16>();
        }
        let km_ncols = c_int::from(h.km_spec_ncols);
        pg_rs_call(h.rel, |eb| {
            sift_rs_hyb_encode_zones_and_strides(
                gcols,
                nc,
                cnt,
                encs,
                sp.sort_cols,
                km_ncols,
                sp.time_col,
                (&raw mut ogr.zones).cast(),
                &mut ogr.km_broken,
                (&raw mut ogr.tstrides).cast(),
                &mut ogr.ntstrides,
                eb,
            )
        });
        pg_free(encs.cast());
        sift_hybrid_row_key_bytes(hx, rb, from, ogr.key_lo.as_mut_ptr(), &mut ogr.key_cut);
        sift_hybrid_row_key_bytes(hx, rb, to - 1, ogr.key_hi.as_mut_ptr(), &mut ogr.key_cut);
        if !h.range_types.is_null() {
            let mut rzb: CPartBuf = zeroed();
            sift_range_zone_build(&mut rzb, 0, cnt, gcols, nc, h.range_types);
            ogr.rz = rzb.data.cast();
            ogr.nrz = (rzb.len as usize / 48) as c_int;
        }
        let mut exb: CPartBuf = zeroed();
        for c in 0..nc.max(0) as usize {
            let gc = &*gcols.add(c);
            if !gc.tag.is_null() {
                let mut es = CVariantExcSummary {
                    granule: 0,
                    col: c as u16,
                    class_flags: 0,
                    n_entries: 0,
                    _pad: 0,
                };
                let nv = if gc.group1 > 0 {
                    let parent = &*gcols.add(usize::from(gc.group1) - 1);
                    (*parent.eoff.add(cnt as usize) - *parent.eoff) as c_int
                } else {
                    cnt
                };
                es.class_flags = sift_exc_classify_col(gc, nv, &mut es.n_entries);
                if es.n_entries > 0 {
                    pg_rs_call(h.rel, |eb| {
                        sift_f2d_part_buf_append_try(
                            &mut exb,
                            (&raw const es).cast(),
                            size_of::<CVariantExcSummary>() as u64,
                            eb,
                        )
                    });
                }
            }
        }
        ogr.excs = exb.data.cast();
        ogr.nexcs = (exb.len as usize / size_of::<CVariantExcSummary>()) as c_int;
        if h.has_preagg {
            let mut pab: CSiftPreaggBudget = zeroed();
            pab.slack = h.slack;
            let pa = sift_preagg_v2_begin(h.pa_plan.as_ptr().cast(), 1, &pab);
            if !sift_preagg_v2_add_granule(
                pa,
                0,
                gcols,
                cnt,
                h.dp.dicts.cast(),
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
        if !want_skip {
            for p in 0..h.ngens.max(0) as usize {
                if !(*h.in_parts.add(p)).skip_blob.is_null() {
                    want_skip = true;
                    break;
                }
            }
        }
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
                nrows: cnt.max(SIFT_AUX_SKIP_MIN_ROWS) as u32,
                ng: 2,
                level: SIFT_MAX_PART_LEVEL,
                _pad: 0,
            };
            let mut sbuf: CPartBuf = zeroed();
            if sift_skip_build(
                (&raw const grows).cast(),
                gstart.as_ptr(),
                1,
                h.dp.dicts.cast(),
                ptr::null(),
                (&raw const saux).cast(),
                &mut sbuf,
            ) {
                ogr.rew_skip_sec = sbuf.data.cast();
                ogr.rew_skip_len = sbuf.len;
            }
        }
        if !h.derived.is_null() {
            sift_hybrid_lookup_encode(hx, gcols, og);
        }
        for c in 0..nc.max(0) as usize {
            if !(*dcodes.add(c)).is_null() {
                pg_free((*dcodes.add(c)).cast());
            }
        }
        pg_free(dcodes.cast());
        pg_free(cols.cast());
        pg_free(gcols.cast());
    }
}
