use crate::abi::consts::SEC_GRANULES;
use crate::f2::consts::SEC_DICTS;
use crate::f2::storage::abi::base::{
    CCrcSecInput, CGranuleDesc, SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_SINGLE_XACT, pg_alloc, pg_free, sift_f2d_alloc_huge,
    sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset,
};
use crate::f2::storage::abi::consts::{PG_FROZEN_XID, SIFT_KEY_BYTES_MAX};
use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftHybridOutGran, CSiftPart, CSiftPartSpec, CSiftRowBuf};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::hybrid::emit::CSiftHybridIn;
use crate::f2::storage::compact::hybrid::ops::sift_rs_hyb_fill_plan;
use crate::f2::storage::compact::sink::CSiftGranuleView;
use crate::f2::storage::granule::core::sift_xid_to_fxid;
use crate::f2::storage::l0::rowbuf::CGranuleKeyRange;
use crate::f2::storage::l0::rowbuf::api::sift_rowbuf_new;
use crate::f2::storage::l0::rowbuf::buf_granule::sift_r3_rowbuf_add_granule_ex;
use crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_free;
use crate::f2::storage::l0::rowbuf::cluster_run::sift_r3_granule_key_range;
use crate::host::{sift_f2_kll_add_granule, sift_f2_kll_add_section};
use crate::storage::compact::runner::hybrid::dict_api::sift_hybrid_remap_pass_granule;
use crate::storage::compact::runner::hybrid::encode_api::sift_hybrid_row_key_bytes;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
/// C-ABI mirror of `SiftPartIn` (`src/col/f2/meta.h`, 112 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftPartIn {
    pub(crate) part_id: u32,
    pub(crate) _pad0: u32,
    pub(crate) part_gen: u64,
    pub(crate) level: u16,
    pub(crate) ncols: u16,
    pub(crate) flags: u32,
    pub(crate) nrows: u64,
    pub(crate) ngranules: u32,
    pub(crate) granule_rows: u32,
    pub(crate) min_xid: u64,
    pub(crate) max_xid: u64,
    pub(crate) sections: *const CCrcSecInput,
    pub(crate) nsections: c_int,
    pub(crate) inline_extent_cap: c_int,
    pub(crate) _pad1: u32,
    pub(crate) bulk_tail: bool,
    pub(crate) _pad2: [u8; 3],
    pub(crate) fmt21_flags: u32,
    pub(crate) _tail: [u8; 28],
}
const _: () = assert!(size_of::<CSiftPartIn>() == 112);
pub(crate) struct HybFill<'a> {
    pub(crate) hx: &'a CSiftHybridCtx<'a>,
    pub(crate) grans: &'a [CSiftHybridOutGran],
    pub(crate) dir: *const CGranuleDesc,
    pub(crate) res: *mut CSiftCompactResult,
    pub(crate) at: u32,
    pub(crate) loaded_g: u32,
    pub(crate) rec: *mut c_char,
    pub(crate) own_rec: bool,
    pub(crate) held_max: u64,
}
use crate::f2::storage::compact::runner::hybrid::dict_api::sift_part_read_granule_into;
use crate::f2::storage::compact::runner::hybrid::point_api::sift_part_read_granule_cols;
use crate::host::sift_part_read_granule;
#[inline]
unsafe fn sift_granule_open(
    rel: *mut HostRel,
    rec: *const c_char,
    len: u32,
    gd: *const CGranuleDesc,
) -> CSiftGranuleView {
    unsafe {
        {
            let _r = crate::host::sift_granule_open(rel, rec, len, gd.cast());
            core::ptr::read((&raw const _r))
        }
    }
}
use crate::f2::storage::compact::sink::sift_granule_open_part;
use crate::storage::compact::runner::rust_deps::sift_f2_kll_begin;
#[inline]
pub(crate) unsafe fn spec_int_keys(spec: &CSiftPartSpec) -> c_int {
    unsafe {
        let sp = &*spec;
        (0..sp.nsort)
            .take_while(|&n| *sp.kinds.add(usize::from(*sp.sort_cols.add(n as usize))) == (SIFT_CELL_INT as i32))
            .count() as c_int
    }
}
#[inline]
pub(crate) fn part_inline_sec_bytes(secs: &[CCrcSecInput]) -> u64 {
    secs.iter().map(|s| if s.tag == SEC_GRANULES || s.tag == SEC_DICTS { 0 } else { s.len }).sum()
}
pub(crate) unsafe fn hyb_fill_drop_rec(fr: &mut HybFill<'_>) {
    unsafe {
        if fr.own_rec && !fr.rec.is_null() {
            pg_free(fr.rec);
        }
        fr.rec = ptr::null_mut();
        fr.own_rec = false;
        fr.loaded_g = u32::MAX;
    }
}
pub(crate) unsafe extern "C" fn hyb_fill_cb(arg: *mut c_void, off: u64, n: u64, out: *mut c_void) {
    unsafe {
        let fr = &mut *arg.cast::<HybFill<'_>>();
        let hx = &*fr.hx;
        let dir = sift_pg_base::guard::opt_slice(fr.dir, fr.grans.len());
        let (reset, steps) = sift_pg_base::pg::entry::run(hx.rel.as_ptr(), || {
            let (reset, steps) = sift_rs_hyb_fill_plan(dir, &mut fr.at, off, n);
            let cx = McxtRef::from_raw(sift_f2d_current_mcxt());
            Ok((reset, cx.copy_slice(&steps)?))
        });
        if reset {
            hyb_fill_drop_rec(fr);
        }
        let out_b = out.cast::<u8>();
        for st in steps.iter() {
            if st.copy_len > 0 {
                if fr.rec.is_null() || fr.loaded_g != st.gran_idx {
                    let og = &fr.grans[st.gran_idx as usize];
                    hyb_fill_drop_rec(fr);
                    if !og.rec.is_null() {
                        fr.rec = og.rec;
                        fr.own_rec = false;
                    } else if og.spilled && !hx.spill_file.is_null() {
                        let data_len = og.gd.data_len as usize;
                        let buf = sift_f2d_alloc_huge(None, data_len.max(1), false)
                            .unwrap_or(ptr::null_mut())
                            .cast::<c_char>();
                        if data_len > 0 {
                            let (fileno, foff) = sift_f2_compact::hybrid_ops::HybridSpillCursor::seek_pos(og.spill_off);
                            pg_result(hx.rel.as_ptr(), || {
                                sift_pg_base::c::buffile_seek(hx.spill_file, fileno, foff, 0)?;
                                sift_pg_base::c::buffile_read_exact(hx.spill_file, buf.cast(), data_len)
                            });
                        }
                        fr.rec = buf;
                        fr.own_rec = true;
                    } else if og.remapped {
                        let mut gd: CGranuleDesc = FromZeros::new_zeroed();
                        let _ = sift_hybrid_remap_pass_granule(
                            fr.hx,
                            c_int::from(og.src_part),
                            og.src_g,
                            &mut gd,
                            ptr::null_mut(),
                            &mut fr.rec,
                            fr.res,
                        );
                        fr.own_rec = true;
                    } else {
                        let mut gd: CGranuleDesc = FromZeros::new_zeroed();
                        fr.rec = sift_part_read_granule(
                            hx.rel.as_ptr(),
                            hx.in_parts[usize::from(og.src_part)].part.cast(),
                            og.src_g,
                            (&raw mut gd).cast(),
                        );
                        fr.own_rec = true;
                    }
                    fr.loaded_g = st.gran_idx;
                    fr.held_max = fr.held_max.max(u64::from(dir[st.gran_idx as usize].data_len));
                }
                sift_pg_base::guard::copy_opt(
                    fr.rec.cast::<u8>().add(st.in_rec_off),
                    out_b.add(st.out_off),
                    st.copy_len,
                );
            }
            if st.zero_len > 0 {
                sift_pg_base::guard::opt_slice_mut(out_b.add(st.out_off + st.copy_len), st.zero_len)
                    .fill(sift_pg_base::zero::FromZeros::new_zeroed());
            }
        }
    }
}
pub unsafe fn sift_hybrid_pass_freeze_gd(
    hc: &mut crate::host::CXidHorizonCache,
    g: &mut CGranuleDesc,
    res: &mut CSiftCompactResult,
) {
    unsafe {
        let mut st = 0;
        if (g.flags & SIFT_GDESC_ALL_FROZEN) == 0 && (g.flags & SIFT_GDESC_SINGLE_XACT) != 0 {
            st = (crate::host::bindings().crt.sift_xid_horizon_status)(hc, g.min_xid as u32);
        }
        if sift_f2_compact::hybrid_ops::hybrid_pass_should_freeze(u32::from(g.flags), true, st) {
            let orig = g.max_xid;
            g.flags = (g.flags & !SIFT_GDESC_SINGLE_XACT) | SIFT_GDESC_ALL_FROZEN;
            g.single_cmin = 0;
            let fx = sift_xid_to_fxid(PG_FROZEN_XID);
            g.min_xid = fx;
            g.max_xid = fx;
            res.frozen += u64::from(g.nrows);
            res.stripped = res.stripped.max(orig);
        }
    }
}
unsafe fn granule_range(h: &CSiftHybridCtx<'_>, ogr: &CSiftHybridOutGran) -> CGranuleKeyRange {
    unsafe {
        let sp = h.spec;
        let nint = spec_int_keys(h.spec);
        let want = pg_alloc(None, sp.ncols.max(1) as usize, true).cast::<bool>();
        for k in 0..nint as usize {
            *want.add(usize::from(*sp.sort_cols.add(k))) = true;
        }
        let mut kr = CGranuleKeyRange {
            lo: [0; SIFT_BOUND_BYTES],
            hi: [0; SIFT_BOUND_BYTES],
            plo: [0; SIFT_BOUND_BYTES],
            phi: [0; SIFT_BOUND_BYTES],
        };
        let mut gd = ogr.gd;
        let rec = if !ogr.rec.is_null() {
            ogr.rec
        } else {
            sift_part_read_granule_cols(
                h.rel.as_ptr(),
                h.in_parts[usize::from(ogr.src_part)].part.cast(),
                ogr.src_g,
                want,
                (&raw mut gd).cast(),
            )
        };
        let v = sift_granule_open(h.rel.as_ptr(), rec, gd.data_len, &gd);
        sift_pg_base::pg::frame::global::result(|| sift_r3_granule_key_range(h.spec, &v, &mut kr));
        if rec != ogr.rec {
            pg_free(rec);
        }
        pg_free(want);
        kr
    }
}
pub(crate) unsafe fn part_key_bounds(
    hx: &CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
) -> ([u8; SIFT_BOUND_BYTES], [u8; SIFT_BOUND_BYTES]) {
    unsafe {
        if spec_int_keys(hx.spec) == 0 || grans.is_empty() {
            return ([0; SIFT_BOUND_BYTES], [0; SIFT_BOUND_BYTES]);
        }
        let first = granule_range(hx, &grans[0]);
        let mut lo = first.lo;
        let mut kr = first;
        for g in grans.iter().skip(1) {
            if kr.phi != first.plo {
                break;
            }
            kr = granule_range(hx, g);
            lo = lo.min(kr.lo);
        }
        let last = granule_range(hx, &grans[grans.len() - 1]);
        let mut hi = last.hi;
        kr = last;
        for g in grans.iter().rev().skip(1) {
            if kr.plo != last.phi {
                break;
            }
            kr = granule_range(hx, g);
            hi = hi.max(kr.hi);
        }
        (lo, hi)
    }
}
pub unsafe fn sift_hybrid_granule_key_bounds(
    h: &CSiftHybridCtx<'_>,
    inp: &CSiftHybridIn,
    g: u32,
) -> ([u8; SIFT_KEY_BYTES_MAX], [u8; SIFT_KEY_BYTES_MAX]) {
    unsafe {
        let gd = &*inp.dir.add(g as usize);
        let rec = sift_f2d_alloc_huge(None, gd.data_len as usize, false).unwrap_or(ptr::null_mut()).cast::<c_char>();
        let rb = sift_rowbuf_new(core::ptr::from_ref(h.spec).cast()).cast::<CSiftRowBuf>();
        let sp = h.spec;
        let want = pg_alloc(None, sp.ncols.max(1) as usize, true).cast::<bool>();
        for k in 0..sp.nsort.max(0) as usize {
            *want.add(usize::from(*sp.sort_cols.add(k))) = true;
        }
        sift_part_read_granule_into(h.rel.as_ptr(), inp.part, g, ptr::null(), gd, rec);
        let v = sift_granule_open_part(h.rel, inp.part, rec, gd.data_len, gd);
        sift_pg_base::pg::frame::global::result(|| {
            sift_r3_rowbuf_add_granule_ex(
                &mut *rb,
                &v,
                ptr::null(),
                core::ptr::from_ref(h.spec).cast(),
                &[],
                ptr::null(),
                0,
                c_int::from(gd.nrows),
                want,
            )
        });
        let key = |r| {
            let mut key = [0u8; SIFT_KEY_BYTES_MAX];
            sift_hybrid_row_key_bytes(h, rb, r, key.as_mut_ptr(), ptr::null_mut());
            key
        };
        let (mut lo, mut hi) = ([0u8; SIFT_KEY_BYTES_MAX], [0u8; SIFT_KEY_BYTES_MAX]);
        if (&*rb).n > 0 {
            lo = key(0);
            hi = lo;
        } else {
            hi[..usize::from(h.km.key_bytes)].fill(0xFF);
        }
        for r in 1..(&*rb).n {
            let key = key(r);
            lo = lo.min(key);
            hi = hi.max(key);
        }
        sift_rowbuf_free(rb.cast());
        pg_free(want);
        pg_free(rec);
        (lo, hi)
    }
}
pub(crate) unsafe fn add_kll_section(
    h: &CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    part_gen: u64,
    secs: *mut CCrcSecInput,
    nsec: &mut c_int,
) {
    unsafe {
        let sp = h.spec;
        let cur = sift_f2d_current_mcxt();
        let Some(mut kll) = sift_pg_base::pg::PgBox::from_raw(sift_f2_kll_begin(cur, sp.kll.cast(), part_gen)) else {
            return;
        };
        let want = pg_alloc(None, sp.ncols.max(1) as usize, true).cast::<bool>();
        let scratch = sift_mem_allocset_create(cur, c"sift hybrid quantiles".as_ptr());
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch);
        let ncols = sp.ncols as usize;
        let kinds = sift_pg_base::guard::opt_slice(sp.kinds, ncols);
        let scales = sift_pg_base::guard::opt_slice(sp.scales, ncols);
        let wanted = sift_pg_base::guard::opt_slice_mut(want, ncols);
        for &col in kll.columns() {
            wanted[usize::from(col)] = true;
        }
        for og in grans {
            let part =
                if og.is_pass { h.in_parts[usize::from(og.src_part)].part.cast::<CSiftPart>() } else { ptr::null() };
            let mut gd = og.gd;
            let rec = if !part.is_null() {
                sift_part_read_granule_cols(h.rel.as_ptr(), part.cast(), og.src_g, want, (&raw mut gd).cast())
            } else {
                og.rec
            };
            let v = sift_granule_open_part(h.rel, part, rec, gd.data_len, &gd);
            sift_f2_kll_add_granule(&mut kll, &*ptr::from_ref(&v).cast(), kinds, scales);
            sift_f2d_mcxt_reset(scratch);
        }
        drop(_mcxt);
        sift_f2d_mcxt_delete(scratch);
        pg_free(want);
        sift_f2_kll_add_section(&mut *kll, secs.cast(), nsec);
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
