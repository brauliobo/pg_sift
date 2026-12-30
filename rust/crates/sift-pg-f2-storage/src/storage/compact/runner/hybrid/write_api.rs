use crate::abi::consts::SEC_GRANULES;
use crate::f2::consts::SEC_DICTS;
use crate::f2::storage::abi::base::{
    CCrcSecInput, CGranuleDesc, SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_SINGLE_XACT, pg_alloc, pg_free,
    sift_f2d_alloc_huge, sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset,
    sift_f2d_mcxt_switch, sift_f2d_xid_horizon_status,
};
use crate::f2::storage::abi::consts::{PG_FROZEN_XID, SIFT_KEY_BYTES_MAX};
use crate::f2::storage::abi::structs::{
    CSiftHybridCtx, CSiftHybridOutGran, CSiftPart, CSiftPartSpec, CSiftRowBuf,
};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::hybrid::emit::CSiftHybridIn;
use crate::f2::storage::compact::hybrid::ops::sift_rs_hyb_fill_plan;
use crate::f2::storage::compact::sink::CSiftGranuleView;
use crate::f2::storage::granule::core::sift_xid_to_fxid;
use crate::f2::storage::l0::rowbuf::api::{
    sift_granule_key_range, sift_rowbuf_add_granule_rows, sift_rowbuf_new,
};
use crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_free;
use crate::host::{CSiftF2KllBuild, sift_f2_kll_free};
use crate::storage::compact::runner::hybrid::dict_api::sift_hybrid_remap_pass_granule;
use crate::storage::compact::runner::hybrid::encode_api::sift_hybrid_row_key_bytes;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::zero::FromZeros;
/// C-ABI mirror of `SiftGranuleKeyRange` (`src/col/f2/preagg/v2.h`, 160 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftGranuleKeyRange {
    lo: [u8; SIFT_BOUND_BYTES],
    hi: [u8; SIFT_BOUND_BYTES],
    plo: [u8; SIFT_BOUND_BYTES],
    phi: [u8; SIFT_BOUND_BYTES],
}
sift_pg_base::from_zeros!(CSiftGranuleKeyRange);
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
const _: () = assert!(size_of::<CSiftGranuleKeyRange>() == 160);
const _: () = assert!(size_of::<CSiftPartIn>() == 112);
pub(crate) struct HybFill {
    pub(crate) hx: *const CSiftHybridCtx,
    pub(crate) grans: *const CSiftHybridOutGran,
    pub(crate) dir: *const CGranuleDesc,
    pub(crate) res: *mut CSiftCompactResult,
    pub(crate) ng: u32,
    pub(crate) at: u32,
    pub(crate) loaded_g: u32,
    pub(crate) rec: *mut c_char,
    pub(crate) own_rec: bool,
    pub(crate) held_max: u64,
}
#[inline]
unsafe fn sift_part_read_granule(
    rel: *mut HostRel,
    part: *const CSiftPart,
    g: u32,
    gd_out: *mut CGranuleDesc,
) -> *mut c_char {
    unsafe { crate::host::sift_part_read_granule(rel, part.cast(), g, gd_out.cast()) }
}
use crate::f2::storage::compact::runner::hybrid::dict_api::sift_part_read_granule_into;
use crate::f2::storage::compact::runner::hybrid::point_api::sift_part_read_granule_cols;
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
unsafe fn sift_f2_kll_add_granule(
    kll: *mut CSiftF2KllBuild,
    v: *const CSiftGranuleView,
    kinds: *const i32,
    scales: *const u8,
) {
    unsafe {
        crate::storage::compact::runner::rust_deps::sift_f2_kll_add_granule(
            kll,
            v.cast(),
            kinds,
            scales,
        )
    };
}
#[inline]
unsafe fn sift_f2_kll_add_section(
    kll: *mut CSiftF2KllBuild,
    secs: *mut CCrcSecInput,
    nsec: *mut c_int,
) {
    unsafe {
        crate::storage::compact::runner::rust_deps::sift_f2_kll_add_section(kll, secs.cast(), nsec)
    };
}
#[inline]
pub(crate) unsafe fn spec_int_keys(spec: *const CSiftPartSpec) -> c_int {
    unsafe {
        let sp = &*spec;
        let mut n = 0;
        while n < sp.nsort
            && *sp.kinds.add(usize::from(*sp.sort_cols.add(n as usize))) == (SIFT_CELL_INT as i32)
        {
            n += 1;
        }
        n
    }
}
#[inline]
pub(crate) fn part_inline_sec_bytes(secs: &[CCrcSecInput]) -> u64 {
    secs.iter()
        .map(|s| {
            if s.tag == SEC_GRANULES || s.tag == SEC_DICTS {
                0
            } else {
                s.len
            }
        })
        .sum()
}
pub(crate) unsafe fn hyb_fill_drop_rec(fr: &mut HybFill) {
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
        let f = arg.cast::<HybFill>();
        let fr = &mut *f;
        let hx = &*fr.hx;
        let mut reset = false;
        let mut steps = ptr::null_mut();
        let mut nsteps = 0u32;
        pg_result(hx.rel, || {
            sift_rs_hyb_fill_plan(
                fr.dir,
                fr.ng,
                &mut fr.at,
                off,
                n,
                &mut reset,
                &mut steps,
                &mut nsteps,
            )
        });
        if reset {
            hyb_fill_drop_rec(&mut *f);
        }
        let out_b = out.cast::<u8>();
        for st in sift_pg_base::guard::opt_slice(steps, nsteps as usize) {
            if st.copy_len > 0 {
                if fr.rec.is_null() || fr.loaded_g != st.gran_idx {
                    let og = &*fr.grans.add(st.gran_idx as usize);
                    hyb_fill_drop_rec(&mut *f);
                    if !og.rec.is_null() {
                        fr.rec = og.rec;
                        fr.own_rec = false;
                    } else if og.spilled && !hx.spill_file.is_null() {
                        let data_len = og.gd.data_len as usize;
                        let mut eb = sift_abi::SiftErrBuf::default();
                        let buf =
                            sift_f2d_alloc_huge(ptr::null_mut(), data_len.max(1), false, &mut eb)
                                .cast::<c_char>();
                        if data_len > 0 {
                            let (fileno, foff) =
                                sift_f2_compact::hybrid_ops::HybridSpillCursor::seek_pos(
                                    og.spill_off,
                                );
                            pg_result(hx.rel, || {
                                sift_pg_base::c::buffile_seek(hx.spill_file, fileno, foff, 0)?;
                                sift_pg_base::c::buffile_read_exact(
                                    hx.spill_file,
                                    buf.cast(),
                                    data_len,
                                )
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
                            hx.rel,
                            (*hx.in_parts.add(usize::from(og.src_part))).part,
                            og.src_g,
                            &mut gd,
                        );
                        fr.own_rec = true;
                    }
                    fr.loaded_g = st.gran_idx;
                    fr.held_max = fr
                        .held_max
                        .max(u64::from((*fr.dir.add(st.gran_idx as usize)).data_len));
                }
                sift_pg_base::guard::copy_opt(
                    fr.rec.cast::<u8>().add(st.in_rec_off),
                    out_b.add(st.out_off),
                    st.copy_len,
                );
            }
            if st.zero_len > 0 {
                sift_pg_base::guard::opt_slice_mut(
                    out_b.add(st.out_off + st.copy_len),
                    st.zero_len,
                )
                .fill(sift_pg_base::zero::FromZeros::new_zeroed());
            }
        }
        if !steps.is_null() {
            pg_free(steps);
        }
    }
}
pub unsafe fn sift_hybrid_pass_freeze_gd(
    h: &CSiftHybridCtx,
    gd: &mut CGranuleDesc,
    res: *mut CSiftCompactResult,
) {
    unsafe {
        let g = &mut *gd;
        let mut st = 0;
        if (g.flags & SIFT_GDESC_ALL_FROZEN) == 0
            && (g.flags & SIFT_GDESC_SINGLE_XACT) != 0
            && !h.hc.is_null()
        {
            st = sift_f2d_xid_horizon_status(h.hc, g.min_xid as u32);
        }
        if sift_f2_compact::hybrid_ops::hybrid_pass_should_freeze(
            u32::from(g.flags),
            !h.hc.is_null(),
            st,
        ) {
            let orig = g.max_xid;
            g.flags = (g.flags & !SIFT_GDESC_SINGLE_XACT) | SIFT_GDESC_ALL_FROZEN;
            g.single_cmin = 0;
            let fx = sift_xid_to_fxid(PG_FROZEN_XID);
            g.min_xid = fx;
            g.max_xid = fx;
            (*res).frozen += u64::from(g.nrows);
            (*res).stripped = (*res).stripped.max(orig);
        }
    }
}
unsafe fn granule_range(
    hx: *const CSiftHybridCtx,
    og: *const CSiftHybridOutGran,
    kr: *mut CSiftGranuleKeyRange,
) {
    unsafe {
        let h = &*hx;
        let sp = &*h.spec;
        let nint = spec_int_keys(h.spec);
        let want = pg_alloc(ptr::null_mut(), sp.ncols.max(1) as usize, true).cast::<bool>();
        for k in 0..nint as usize {
            *want.add(usize::from(*sp.sort_cols.add(k))) = true;
        }
        let ogr = &*og;
        let mut gd = ogr.gd;
        let rec = if !ogr.rec.is_null() {
            ogr.rec
        } else {
            sift_part_read_granule_cols(
                h.rel,
                (*h.in_parts.add(usize::from(ogr.src_part))).part,
                ogr.src_g,
                want,
                &mut gd,
            )
        };
        let v = sift_granule_open(h.rel, rec, gd.data_len, &gd);
        sift_granule_key_range(h.spec.cast(), (&raw const v), kr.cast());
        if rec != ogr.rec {
            pg_free(rec);
        }
        pg_free(want);
    }
}
pub(crate) unsafe fn part_key_bounds(
    hx: *const CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    lo: *mut u8,
    hi: *mut u8,
) {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(lo, SIFT_BOUND_BYTES)
            .fill(sift_pg_base::zero::FromZeros::new_zeroed());
        sift_pg_base::guard::opt_slice_mut(hi, SIFT_BOUND_BYTES)
            .fill(sift_pg_base::zero::FromZeros::new_zeroed());
        if spec_int_keys((*hx).spec) == 0 || ng == 0 {
            return;
        }
        let mut first: CSiftGranuleKeyRange = FromZeros::new_zeroed();
        granule_range(hx, grans, &mut first);
        sift_pg_base::guard::copy_opt(first.lo.as_ptr(), lo, SIFT_BOUND_BYTES);
        let mut kr = first;
        let mut g = 1u32;
        while g < ng && kr.phi == first.plo {
            granule_range(hx, grans.add(g as usize), &mut kr);
            let lo_sl = sift_pg_base::guard::opt_slice(lo, SIFT_BOUND_BYTES);
            if kr.lo.as_slice() < lo_sl {
                sift_pg_base::guard::copy_opt(kr.lo.as_ptr(), lo, SIFT_BOUND_BYTES);
            }
            g += 1;
        }
        let mut last: CSiftGranuleKeyRange = FromZeros::new_zeroed();
        granule_range(hx, grans.add((ng - 1) as usize), &mut last);
        sift_pg_base::guard::copy_opt(last.hi.as_ptr(), hi, SIFT_BOUND_BYTES);
        kr = last;
        let mut g2 = ng - 1;
        while g2 > 0 && kr.plo == last.phi {
            granule_range(hx, grans.add((g2 - 1) as usize), &mut kr);
            let hi_sl = sift_pg_base::guard::opt_slice(hi, SIFT_BOUND_BYTES);
            if kr.hi.as_slice() > hi_sl {
                sift_pg_base::guard::copy_opt(kr.hi.as_ptr(), hi, SIFT_BOUND_BYTES);
            }
            g2 -= 1;
        }
    }
}
pub unsafe fn sift_hybrid_granule_key_bounds(
    hx: *const CSiftHybridCtx,
    in_part: *const CSiftHybridIn,
    g: u32,
    lo: *mut u8,
    hi: *mut u8,
) {
    unsafe {
        let (h, inp) = (&*hx, &*in_part);
        let gd = &*inp.dir.add(g as usize);
        let mut eb = sift_abi::SiftErrBuf::default();
        let rec = sift_f2d_alloc_huge(ptr::null_mut(), gd.data_len as usize, false, &mut eb)
            .cast::<c_char>();
        let rb = sift_rowbuf_new(h.spec.cast()).cast::<CSiftRowBuf>();
        let sp = &*h.spec;
        let want = pg_alloc(ptr::null_mut(), sp.ncols.max(1) as usize, true).cast::<bool>();
        for k in 0..sp.nsort.max(0) as usize {
            *want.add(usize::from(*sp.sort_cols.add(k))) = true;
        }
        sift_part_read_granule_into(h.rel, inp.part, g, ptr::null(), gd, rec);
        let v = sift_granule_open_part(h.rel, inp.part, rec, gd.data_len, gd);
        sift_rowbuf_add_granule_rows(
            rb.cast(),
            (&raw const v),
            h.spec.cast(),
            0,
            c_int::from(gd.nrows),
            want,
        );
        let kb = usize::from(h.km_spec_key_bytes);
        if (*rb).n > 0 {
            sift_hybrid_row_key_bytes(hx, rb, 0, lo, ptr::null_mut());
            sift_pg_base::guard::copy_opt(lo, hi, kb);
            let mut tmp = [0u8; SIFT_KEY_BYTES_MAX];
            for r in 1..(*rb).n {
                sift_hybrid_row_key_bytes(hx, rb, r, tmp.as_mut_ptr(), ptr::null_mut());
                let lo_sl = sift_pg_base::guard::opt_slice(lo, kb);
                let hi_sl = sift_pg_base::guard::opt_slice(hi, kb);
                if &tmp[..kb] < lo_sl {
                    sift_pg_base::guard::copy_opt(tmp.as_ptr(), lo, kb);
                }
                if &tmp[..kb] > hi_sl {
                    sift_pg_base::guard::copy_opt(tmp.as_ptr(), hi, kb);
                }
            }
        } else {
            sift_pg_base::guard::opt_slice_mut(hi, kb).fill(0xFF);
        }
        sift_rowbuf_free(rb.cast());
        pg_free(want);
        pg_free(rec);
    }
}
pub(crate) unsafe fn add_kll_section(
    h: &CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    part_gen: u64,
    secs: *mut CCrcSecInput,
    nsec: &mut c_int,
) {
    unsafe {
        let sp = &*h.spec;
        let cur = sift_f2d_current_mcxt();
        let kll = sift_f2_kll_begin(cur, sp.kll.cast(), part_gen);
        let want = pg_alloc(ptr::null_mut(), sp.ncols.max(1) as usize, true).cast::<bool>();
        let scratch = sift_mem_allocset_create(cur, c"sift hybrid quantiles".as_ptr());
        let old = sift_f2d_mcxt_switch(scratch);
        for slot in 0..(*kll).n.max(0) as usize {
            *want.add(usize::from(*(*kll).col.add(slot))) = true;
        }
        for og in sift_pg_base::guard::opt_slice(grans, ng as usize) {
            let part = if og.is_pass {
                (*h.in_parts.add(usize::from(og.src_part)))
                    .part
                    .cast::<CSiftPart>()
            } else {
                ptr::null()
            };
            let mut gd = og.gd;
            let rec = if !part.is_null() {
                sift_part_read_granule_cols(h.rel, part, og.src_g, want, &mut gd)
            } else {
                og.rec
            };
            let v = sift_granule_open_part(h.rel, part, rec, gd.data_len, &gd);
            sift_f2_kll_add_granule(kll, &v, sp.kinds, sp.scales);
            sift_f2d_mcxt_reset(scratch);
        }
        sift_f2d_mcxt_switch(old);
        sift_f2d_mcxt_delete(scratch);
        pg_free(want);
        sift_f2_kll_add_section(kll, secs, nsec);
        sift_f2_kll_free(kll);
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
