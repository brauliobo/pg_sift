use crate::abi::agg::{CSiftAggDerive, SIFT_AGG_MAX_CASE};
use crate::abi::vec::CSiftGranuleDict;
use crate::consts::SVD_STRLEN;
pub use crate::consts::SVD_URL_HOST;
use crate::vexpr::expr_str::sift_vx_utf8_len;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::agg::SIFT_STR_NULL;
use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_agg_exec::par::derive::{
    extract_active_ts, fill_active_int_extract, fill_active_int_plain, fill_active_int_with, for_each_active_bit,
    gather_active_i64,
};
use sift_agg_exec::win::carry::pg_varlena_header;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
/// C-ABI mirror of `ParSrc` (`src/agg/par/ffi.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParSrc {
    pub d: *const CSiftAggDerive,
    pub at: i32,
    pub cond: [i32; SIFT_AGG_MAX_CASE],
    pub _pad0: u32,
}
pub use ParColView as CColView;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ParColView {
    pub _pad0: [u8; 8],
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const u8,
    pub slen: *const u32,
    pub isnull: *const u8,
    pub tag: *const u8,
    pub _pad2: [u8; 24],
    pub dcode: *const u32,
    pub dict: *const CSiftGranuleDict,
}
sift_pg_base::from_zeros!(ParColView);
/// C-ABI mirror of `ParLoad` (`src/agg/par/ffi.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CParLoad {
    pub n: u32,
    pub nact: u32,
    pub table: bool,
    pub _pad0: [u8; 7],
    pub active: *mut u64,
    pub cv: *mut CColView,
}
sift_pg_base::from_zeros!(CParLoad);
#[inline]
fn vx_strlen(d: &CSiftAggDerive, bytes: &[u8]) -> u32 {
    if d.utf8 { sift_vx_utf8_len(bytes) } else { bytes.len() as u32 }
}
/// C-ABI mirror of `SiftStrRef` (`src/agg/par/ffi.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStrRef {
    pub p: *const u8,
    pub len: u32,
}
impl CSiftStrRef {
    pub const fn of(text: Option<&[u8]>) -> Self {
        match text {
            Some(text) => Self { p: text.as_ptr(), len: text.len() as u32 },
            None => Self { p: ptr::null(), len: SIFT_STR_NULL },
        }
    }
}
#[inline]
pub fn par_str_at(ld: &CParLoad, cv: &CColView, r: usize) -> CSiftStrRef {
    let n = ld.n as usize;
    unsafe {
        let (p, len) = if !cv.dcode.is_null() {
            let dict = &*cv.dict;
            let code = opt_slice(cv.dcode, n)[r] as usize;
            let offs = opt_slice(dict.off, code + 2);
            let (off0, off1) = (offs[code] as usize, offs[code + 1] as usize);
            (opt_slice(dict.bytes.cast::<u8>(), off1)[off0..].as_ptr(), (off1 - off0) as u32)
        } else {
            (opt_slice(cv.s, n)[r], opt_slice(cv.slen, n)[r])
        };
        if ld.table && opt_slice(cv.tag, n).get(r).is_some_and(|&t| t == SIFT_COLTAG_WIDE_BLOB) {
            let raw = opt_slice(p, len as usize);
            let b0 = raw[0];
            let (hdr_len, total) = if (b0 & 1) != 0 {
                pg_varlena_header([b0, 0, 0, 0])
            } else {
                pg_varlena_header([raw[0], raw[1], raw[2], raw[3]])
            };
            return CSiftStrRef { p: raw[hdr_len..].as_ptr(), len: total.saturating_sub(hdr_len) as u32 };
        }
        CSiftStrRef { p, len }
    }
}
macro_rules! par_dispatch_int_src {
    ($s:expr, $ld:expr, $cv:expr, $n:expr, |$src:ident| $on_plain:expr, |$len_at:ident| $on_strlen:expr, |$ts_src:ident, $aux:ident| $on_ts:expr) => {
        if $s.d.is_null() {
            let $src = crate::guard::opt_slice($cv.i, $n);
            $on_plain
        } else {
            let d = &*$s.d;
            if d.kind == SVD_STRLEN {
                let $len_at = |r| {
                    let v = par_str_at($ld, $cv, r);
                    u64::from(vx_strlen(d, opt_slice(v.p, v.len as usize)))
                };
                $on_strlen
            } else {
                let $ts_src = crate::guard::opt_slice($cv.i, $n);
                let $aux = d.aux;
                $on_ts
            }
        }
    };
}
pub unsafe extern "C" fn par_src_ints(
    s_raw: *const c_void,
    ld_raw: *const c_void,
    xor_mask: u64,
    out: *mut u64,
) -> bool {
    unsafe {
        let s = &*s_raw.cast::<CParSrc>();
        let ld = &*ld_raw.cast::<CParLoad>();
        let cv = &opt_slice(ld.cv, (s.at + 1) as usize)[s.at as usize];
        let n = ld.n as usize;
        let active = opt_slice(ld.active, n.div_ceil(64));
        let out_s = opt_slice_mut(out, ld.nact as usize);
        par_dispatch_int_src!(
            s,
            ld,
            cv,
            n,
            |src| {
                gather_active_i64(active, src, xor_mask, out_s);
                true
            },
            |len_at| {
                for_each_active_bit(active, |i, r| out_s[i] = len_at(r) ^ xor_mask);
                true
            },
            |src, aux| extract_active_ts(active, src, aux, xor_mask, out_s)
        )
    }
}
#[inline]
fn case_holds(conds: &[(Option<&[u8]>, &[i64], i64)], r: usize, check_null: bool) -> bool {
    conds.iter().all(|&(isnull, vals, want)| !(check_null && isnull.is_some_and(|s| s[r] != 0)) && vals[r] == want)
}
pub(super) fn fill_strs_impl(
    s: &CParSrc,
    ld: &CParLoad,
    dest: &mut [core::mem::MaybeUninit<CSiftStrRef>],
    null_aware: bool,
) {
    unsafe {
        let n = ld.n as usize;
        let words = n.div_ceil(64);
        let (cv, active, isnull_s) = {
            let cv = &opt_slice(ld.cv, (s.at + 1) as usize)[s.at as usize];
            let active = opt_slice(ld.active, words);
            let isnull_s = if null_aware && !cv.isnull.is_null() { opt_slice(cv.isnull, n) } else { &[] };
            (cv, active, isnull_s)
        };
        let nullref = CSiftStrRef { p: ptr::null(), len: SIFT_STR_NULL };
        if s.d.is_null() {
            for_each_active_bit(active, |i, r| {
                dest[i].write(if null_aware && isnull_s[r] != 0 { nullref } else { par_str_at(ld, cv, r) });
            });
            return;
        }
        let d = &*s.d;
        if d.kind == SVD_URL_HOST {
            for_each_active_bit(active, |i, r| {
                if null_aware && isnull_s[r] != 0 {
                    dest[i].write(nullref);
                } else {
                    let v = par_str_at(ld, cv, r);
                    let (host, matched) = sift_agg_vexpr::url_host(opt_slice(v.p, v.len as usize));
                    dest[i].write(CSiftStrRef { p: if matched { host.as_ptr() } else { v.p }, len: host.len() as u32 });
                }
            });
            return;
        }
        let other = CSiftStrRef { p: d.else_bytes.as_ptr(), len: d.else_len as u32 };
        let ncond = d.ncond as usize;
        let mut conds: [(Option<&[u8]>, &[i64], i64); 16] = [(None, &[], 0); 16];
        for (i, slot) in conds.iter_mut().enumerate().take(ncond) {
            let ccv = &opt_slice(ld.cv, (s.cond[i] + 1) as usize)[s.cond[i] as usize];
            let cnull = (!ccv.isnull.is_null()).then(|| opt_slice(ccv.isnull, n));
            *slot = (cnull, opt_slice(ccv.i, n), d.cval[i]);
        }
        let conds = &conds[..ncond];
        for_each_active_bit(active, |i, r| {
            let holds = case_holds(conds, r, null_aware);
            dest[i].write(if holds {
                if null_aware && isnull_s[r] != 0 { nullref } else { par_str_at(ld, cv, r) }
            } else {
                other
            });
        });
    }
}
pub unsafe extern "C" fn par_src_strs(s_raw: *const c_void, ld_raw: *const c_void, out: *mut CSiftStrRef) {
    unsafe {
        let ld = &*ld_raw.cast::<CParLoad>();
        let slots = out.cast::<core::mem::MaybeUninit<CSiftStrRef>>();
        let dest = opt_slice_mut(slots, ld.nact as usize);
        fill_strs_impl(&*s_raw.cast::<CParSrc>(), ld, dest, false);
    }
}
pub fn par_fill_int_src(
    s: &CParSrc,
    ld: &CParLoad,
    xor_mask: u64,
    out_s: &mut [u64],
    kn_s: Option<&mut [u64]>,
    kbit: u32,
    nc_s: Option<&mut [u64]>,
) -> Option<bool> {
    unsafe {
        let cv = &opt_slice(ld.cv, (s.at + 1) as usize)[s.at as usize];
        let n = ld.n as usize;
        let active = opt_slice(ld.active, n.div_ceil(64));
        let isnull_s = opt_slice(cv.isnull, n);
        let (all_ok, had_null) = par_dispatch_int_src!(
            s,
            ld,
            cv,
            n,
            |src| (true, fill_active_int_plain(active, src, isnull_s, xor_mask, out_s, kn_s, kbit, nc_s)),
            |len_at| (true, fill_active_int_with(active, isnull_s, xor_mask, out_s, kn_s, kbit, nc_s, len_at)),
            |src, aux| fill_active_int_extract(active, src, isnull_s, aux, xor_mask, out_s, kn_s, kbit, nc_s)
        );
        all_ok.then_some(had_null)
    }
}
const _: () = {
    assert!(size_of::<CParSrc>() == 32);
    assert!(offset_of!(CParSrc, d) == 0);
    assert!(offset_of!(CParSrc, at) == 8);
    assert!(offset_of!(CParSrc, cond) == 12);
    assert!(size_of::<CColView>() == 96);
    assert!(offset_of!(CColView, i) == 8);
    assert!(offset_of!(CColView, s) == 24);
    assert!(offset_of!(CColView, slen) == 32);
    assert!(offset_of!(CColView, isnull) == 40);
    assert!(offset_of!(CColView, tag) == 48);
    assert!(offset_of!(CColView, dcode) == 80);
    assert!(offset_of!(CColView, dict) == 88);
    assert!(size_of::<CParLoad>() == 32);
    assert!(offset_of!(CParLoad, n) == 0);
    assert!(offset_of!(CParLoad, nact) == 4);
    assert!(offset_of!(CParLoad, table) == 8);
    assert!(offset_of!(CParLoad, active) == 16);
    assert!(offset_of!(CParLoad, cv) == 24);
};
