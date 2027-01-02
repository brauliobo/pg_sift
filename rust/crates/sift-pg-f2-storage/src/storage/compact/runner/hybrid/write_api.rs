use crate::abi::consts::SEC_GRANULES;
use crate::f2::consts::SEC_DICTS;
use crate::f2::storage::abi::base::{
    CCrcSecInput, CGranuleDesc, SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_SINGLE_XACT, pg_free, sift_f2d_alloc_huge,
    sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset,
};
use crate::f2::storage::abi::consts::{PG_FROZEN_XID, SIFT_KEY_BYTES_MAX};
use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftHybridOutGran, CSiftPartSpec, CSiftRowBuf};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::hybrid::emit::HybridInput;
use crate::f2::storage::compact::hybrid::ops::sift_rs_hyb_fill_plan;
use crate::f2::storage::granule::core::sift_xid_to_fxid;
use crate::f2::storage::l0::rowbuf::CGranuleKeyRange;
use crate::f2::storage::l0::rowbuf::api::sift_rowbuf_new;
use crate::f2::storage::l0::rowbuf::buf_granule::sift_r3_rowbuf_add_granule_ex;
use crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_free;
use crate::f2::storage::l0::rowbuf::cluster_run::sift_r3_granule_key_range;
use crate::host::{sift_f2_kll_add_granule, sift_f2_kll_add_section};
use crate::storage::compact::hybrid::exec::sift_hybrid_remap_pass_granule;
use crate::storage::compact::runner::hybrid::encode_api::sift_hybrid_row_key_bytes;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_pg_base::pg::PgSlice;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_base::pg::{McxtOps, McxtRef};

pub(crate) struct HybFill<'a> {
    pub(crate) hx: &'a CSiftHybridCtx<'a>,
    pub(crate) grans: &'a [CSiftHybridOutGran],
    pub(crate) dir: &'a [CGranuleDesc],
    pub(crate) res: &'a mut CSiftCompactResult,
    pub(crate) at: u32,
    pub(crate) loaded: Option<(u32, PgSlice<'a, u8>)>,
    pub(crate) held_max: u64,
}
use crate::f2::storage::compact::runner::hybrid::dict_api::read_granule;
use crate::f2::storage::compact::sink::sift_granule_open_part;

use crate::host::sift_part_read_granule_cols;
use crate::storage::compact::runner::rust_deps::sift_f2_kll_begin;
#[inline]
pub(crate) fn spec_int_keys(spec: &CSiftPartSpec) -> c_int {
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
impl<'a> HybFill<'a> {
    fn load(&mut self, og: &CSiftHybridOutGran) -> Result<PgSlice<'a, u8>, sift_host::SiftError> {
        let hx = self.hx;
        unsafe {
            if og.spilled {
                let len = og.gd.data_len as usize;
                let buf = sift_f2d_alloc_huge(None, len.max(1), false)?.into_raw().cast::<core::ffi::c_void>();
                let mut record = PgSlice::from_raw(ptr::slice_from_raw_parts_mut(buf.cast::<u8>(), len))
                    .ok_or_else(crate::storage::common::oom_err)?;
                if len > 0 {
                    let (fileno, foff) = sift_f2_compact::hybrid_ops::HybridSpillCursor::seek_pos(og.spill_off);
                    let fnn = core::ptr::NonNull::new(hx.spill_file)
                        .ok_or_else(|| sift_host::SiftError::invariant("missing hybrid spill file"))?;
                    sift_pg_base::c::buffile_seek_pos(fnn, fileno, foff, 0)?;
                    sift_pg_base::c::buffile_read_bytes(
                        fnn,
                        sift_pg_base::guard::opt_slice_mut(record.as_mut_ptr().cast(), len),
                    )?;
                }
                Ok(record)
            } else if og.remapped {
                let (_, _, record) = sift_hybrid_remap_pass_granule(hx, usize::from(og.src_part), og.src_g, self.res)?
                    .ok_or_else(|| sift_host::SiftError::invariant("missing remapped granule"))?;
                Ok(record)
            } else {
                let input = &hx.in_parts[usize::from(og.src_part)];
                read_granule(hx.rel, input.part, og.src_g, &input.dir[og.src_g as usize])
            }
        }
    }
}
pub(crate) unsafe extern "C" fn hyb_fill_cb(arg: *mut c_void, off: u64, n: u64, out: *mut c_void) {
    unsafe {
        let fr = &mut *arg.cast::<HybFill<'_>>();
        let hx = &*fr.hx;
        let dir = fr.dir;
        let (reset, steps) = sift_pg_base::pg::entry::run(hx.rel.as_ptr(), || {
            let (reset, steps) = sift_rs_hyb_fill_plan(dir, &mut fr.at, off, n);
            let cx = McxtRef::from_raw(sift_f2d_current_mcxt());
            Ok((reset, cx.copy_slice(&steps)?))
        });
        if reset {
            fr.loaded = None;
        }
        let out_b = out.cast::<u8>();
        for st in steps.iter() {
            if st.copy_len > 0 {
                let og = &fr.grans[st.gran_idx as usize];
                let data = if og.rec.is_null() {
                    if let Some((_, record)) = fr.loaded.as_ref().filter(|(g, _)| *g == st.gran_idx) {
                        record.as_ptr()
                    } else {
                        fr.loaded = None;
                        let record = sift_pg_base::pg::entry::run(hx.rel.as_ptr(), || Ok(fr.load(og)?));
                        fr.loaded.insert((st.gran_idx, record)).1.as_ptr()
                    }
                } else {
                    fr.loaded = None;
                    og.rec.cast::<u8>().cast_const()
                };
                fr.held_max = fr.held_max.max(u64::from(dir[st.gran_idx as usize].data_len));
                sift_pg_base::guard::copy_opt(data.add(st.in_rec_off), out_b.add(st.out_off), st.copy_len);
            }
            if st.zero_len > 0 {
                sift_pg_base::guard::opt_slice_mut(out_b.add(st.out_off + st.copy_len), st.zero_len)
                    .fill(sift_pg_base::zero::FromZeros::new_zeroed());
            }
        }
    }
}
pub fn sift_hybrid_pass_freeze_gd(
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
fn granule_range(h: &CSiftHybridCtx<'_>, ogr: &CSiftHybridOutGran) -> CGranuleKeyRange {
    unsafe {
        let sp = h.spec;
        let nint = spec_int_keys(h.spec);
        let want = callback_result(alloc_typed::<bool>(sp.ncols.max(1) as usize, true));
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
                h.in_parts[usize::from(ogr.src_part)].part.open().raw().as_ptr().cast(),
                ogr.src_g,
                want,
                (&raw mut gd).cast(),
            )
        };
        let v = crate::host::sift_granule_open(h.rel.as_ptr(), rec, gd.data_len, ptr::from_ref(&gd).cast());
        sift_pg_base::pg::frame::global::result(|| sift_r3_granule_key_range(h.spec, &v, &mut kr));
        if rec != ogr.rec {
            pg_free(rec);
        }
        pg_free(want);
        kr
    }
}
pub(crate) fn part_key_bounds(
    hx: &CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
) -> ([u8; SIFT_BOUND_BYTES], [u8; SIFT_BOUND_BYTES]) {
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
pub fn sift_hybrid_granule_key_bounds(
    h: &CSiftHybridCtx<'_>,
    inp: &HybridInput<'_>,
    g: u32,
) -> ([u8; SIFT_KEY_BYTES_MAX], [u8; SIFT_KEY_BYTES_MAX]) {
    unsafe {
        let gd = &inp.dir[g as usize];
        let rec = sift_pg_base::pg::entry::run(h.rel.as_ptr(), || Ok(read_granule(h.rel, inp.part, g, gd)?.leak()));
        let rb = sift_rowbuf_new(core::ptr::from_ref(h.spec).cast()).cast::<CSiftRowBuf>();
        let sp = h.spec;
        let want = callback_result(alloc_typed::<bool>(sp.ncols.max(1) as usize, true));
        for k in 0..sp.nsort.max(0) as usize {
            *want.add(usize::from(*sp.sort_cols.add(k))) = true;
        }

        let v = sift_granule_open_part(h.rel, inp.part.open().raw().as_ref(), rec, gd);
        sift_pg_base::pg::frame::global::result(|| {
            sift_r3_rowbuf_add_granule_ex(
                &mut *rb,
                &v,
                &[],
                &*core::ptr::from_ref(h.spec).cast(),
                &[],
                None,
                0,
                c_int::from(gd.nrows),
                Some(sift_pg_base::guard::opt_slice(want, sp.ncols as usize)),
            )
        });
        let key = |r| {
            let mut key = [0u8; SIFT_KEY_BYTES_MAX];
            sift_hybrid_row_key_bytes(h, &*rb, r, &mut key);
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
        sift_rowbuf_free(core::ptr::NonNull::new(rb.cast()));
        pg_free(want);
        pg_free(rec.as_mut_ptr());
        (lo, hi)
    }
}
pub(crate) fn add_kll_section(
    h: &CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    part_gen: u64,
    secs: &mut [CCrcSecInput],
    nsec: &mut c_int,
) {
    unsafe {
        let sp = h.spec;
        let cur = sift_f2d_current_mcxt();
        let Some(mut kll) = sift_pg_base::pg::PgBox::from_raw(sift_f2_kll_begin(cur, sp.kll.cast(), part_gen)) else {
            return;
        };
        let want = callback_result(alloc_typed::<bool>(sp.ncols.max(1) as usize, true));
        let scratch = sift_mem_allocset_create(sift_pg_base::pg::context(cur), c"sift hybrid quantiles").as_ptr();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch);
        let ncols = sp.ncols as usize;
        let kinds = sift_pg_base::guard::opt_slice(sp.kinds, ncols);
        let scales = sift_pg_base::guard::opt_slice(sp.scales, ncols);
        let wanted = sift_pg_base::guard::opt_slice_mut(want, ncols);
        for &col in kll.columns() {
            wanted[usize::from(col)] = true;
        }
        for og in grans {
            let mut gd = og.gd;
            let rel = h.rel.as_ptr();
            let v = if og.is_pass {
                let part = h.in_parts[usize::from(og.src_part)].part.open().raw().as_ptr();
                let rec = sift_part_read_granule_cols(rel, part.cast(), og.src_g, want, (&raw mut gd).cast());
                crate::host::sift_granule_open_part(rel, part.cast(), rec, gd.data_len, ptr::from_ref(&gd).cast())
            } else {
                crate::host::sift_granule_open(rel, og.rec, gd.data_len, ptr::from_ref(&gd).cast())
            };
            sift_f2_kll_add_granule(&mut kll, &v, kinds, scales);
            sift_f2d_mcxt_reset(scratch);
        }
        drop(_mcxt);
        sift_f2d_mcxt_delete(scratch);
        pg_free(want);
        sift_f2_kll_add_section(&mut *kll, secs.as_mut_ptr().cast(), nsec);
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
