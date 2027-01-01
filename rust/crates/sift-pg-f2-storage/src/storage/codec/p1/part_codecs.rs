use crate::c::limit_of;
use crate::f2::storage::abi::base::{CColIn, CColPromo, CPartDict};
use crate::f2::storage::abi::granule::{
    CPartDicts, CStringInfoData, SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_ZSTD, SIFT_FSST_SIZE, SIFT_PROMO_NONE,
};
use crate::f2::storage::abi::granule_gp::{
    SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD, SIFT_CELL_STR, SIFT_CHINT_AUTO, SIFT_GRANULE_ROWS, SIFT_TIER_COLD_L2,
    host_colz_compress, sift_fsst_encode, sift_r3_fsst_put_table_try, train_fsst,
};
use crate::f2::storage::codec::p1::{
    CPartCodecs, SIFT_ZSTD_DICT_MIN_BYTES, SIFT_ZSTD_DICT_SAMPLE_CAP, SIFT_ZSTD_L2_LEVEL, sift_r3_p1_cdict_disown,
    sift_r3_p1_cdict_in, sift_r3_p1_zstd_compress_zdict, sift_r3_p1_zstd_train_dict,
};

use crate::f2::storage::granule::enc::{sb_free, sb_init};
use crate::f2::storage::l0::rowbuf::{CRows, SIFT_CHINT_ASTEXT};
use crate::storage::common::scope_alloc;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::colz;
use sift_pg_base::pg::{McxtOps, PgBox, context};
const SIFT_CODEC_SAMPLE_STRS: usize = 2048;
const SIFT_CODEC_SAMPLE_BYTES: u64 = 32768;
const SIFT_CODEC_MIN_BYTES: u64 = 4096;
const SIFT_CODEC_MIN_STRS: u64 = 64;
const SIFT_CODEC_SMALL_BYTES: u64 = 8192;
const SIFT_CODEC_FSST_AVG_MAX: u64 = 64;
const SIFT_CODEC_FSST_MAX_PCT: u64 = 82;
const SIFT_CODEC_FSST_ADOPT_PCT: u64 = 85;
const SIFT_CODEC_ZSTD_MIN_BYTES: u64 = 32768;
const SIFT_CODEC_ZSTD_PROBE: usize = 16384;
const SIFT_CODEC_ZSTD_ADOPT_PCT: u64 = 94;
struct StrSample {
    p: Vec<*const c_char>,
    len: Vec<u32>,
    bytes: u64,
    total_nn: u64,
    total_bytes: u64,
}
#[inline]
fn sampled(col: &CColIn, i: usize, cap: u32) -> u32 {
    unsafe { *col.slen.add(i) }.min(cap)
}
fn take_sample(col: &CColIn, n: usize) -> StrSample {
    unsafe {
        let mut total_nn = 0u64;
        let mut total_bytes = 0u64;
        for i in 0..n {
            if col.isnull.is_null() || !*col.isnull.add(i) {
                total_nn += 1;
                total_bytes += (*col.slen.add(i)) as u64;
            }
        }
        let stride = (total_nn / SIFT_CODEC_SAMPLE_STRS as u64).max(1);
        let cap = (total_nn as usize).min(SIFT_CODEC_SAMPLE_STRS);
        let mut sm = StrSample::new(cap, total_nn, total_bytes);
        let mut seen = 0u64;
        for i in 0..n {
            if sm.full() {
                break;
            }
            if col.isnull.is_null() || !*col.isnull.add(i) {
                let s = seen;
                seen += 1;
                if !s.is_multiple_of(stride) {
                    continue;
                }
                sm.push(col, i);
            }
        }
        sm
    }
}
impl StrSample {
    fn new(cap: usize, total_nn: u64, total_bytes: u64) -> Self {
        Self { p: Vec::with_capacity(cap), len: Vec::with_capacity(cap), bytes: 0, total_nn, total_bytes }
    }
    fn push(&mut self, col: &CColIn, i: usize) {
        let sl = sampled(col, i, SIFT_CODEC_SAMPLE_BYTES as u32);
        self.p.push(unsafe { *col.s.add(i) });
        self.len.push(sl);
        self.bytes += sl as u64;
    }
    fn full(&self) -> bool {
        self.p.len() >= SIFT_CODEC_SAMPLE_STRS || self.bytes >= SIFT_CODEC_SAMPLE_BYTES
    }
}
fn take_run(col: &CColIn, n: usize) -> StrSample {
    let cap = n.min(SIFT_CODEC_SAMPLE_STRS);
    let mut sm = StrSample::new(cap, 0, 0);
    for i in 0..n {
        if sm.full() {
            break;
        }
        if col.isnull.is_null() || !unsafe { *col.isnull.add(i) } {
            sm.push(col, i);
        }
    }
    sm
}
fn coded_bytes(t: &crate::codec::SiftFsst, sm: &StrSample) -> u64 {
    let longest = sm.len.iter().copied().max().unwrap_or(0) as usize;
    let mut buf = vec![0u8; 2 * longest + 1];
    let mut coded = 0u64;
    for (&sp, &sl) in sm.p.iter().zip(sm.len.iter()) {
        coded += unsafe { sift_fsst_encode(t, sp, sl, buf.as_mut_ptr()) } as u64;
    }
    coded
}
fn block_bytes(sm: &StrSample, tier: c_int, alg: c_int) -> u64 {
    unsafe {
        let mut raw = Vec::with_capacity((sm.bytes as usize).max(1));
        for (&sp, &sl) in sm.p.iter().zip(sm.len.iter()) {
            if sl > 0 {
                let slc = sift_pg_base::guard::opt_slice(sp.cast::<u8>(), sl as usize);
                raw.extend_from_slice(slc);
            }
        }
        let algs = [
            if alg > 0 { alg } else { i32::from(SIFT_CC_ALG_ZSTD) },
            if alg == 0 && tier != SIFT_TIER_COLD_L2 { i32::from(SIFT_CC_ALG_LZ4) } else { 0 },
        ];
        let mut best = 0usize;
        if alg >= 0 {
            for &a in &algs {
                if a > 0 && colz::available(a as u8) {
                    let cap = colz::bound(a as u8, raw.len());
                    let mut out = vec![0u8; cap.max(1)];
                    let z = host_colz_compress(a, 0, &raw, &mut out);
                    if z > 0 && (best == 0 || z < best) {
                        best = z;
                    }
                }
            }
        }
        if best > 0 { best as u64 } else { sm.bytes }
    }
}
fn adopted(dicts: &[CPartDict], col: c_int, kind: c_int) -> Option<&CPartDict> {
    dicts.iter().find(|d| i32::from(d.col) == col && i32::from(d.kind) == kind)
}
#[inline]
fn fsst_run_ok(coded: u64, block: u64, tier: c_int) -> bool {
    if tier == SIFT_TIER_COLD_L2 { coded * 100 <= block * 105 } else { coded * 3 < block * 4 }
}
fn fsst_for<'a>(
    cx: &'a sift_abi::HostMemCtx,
    col: &CColIn,
    n: usize,
    sm: &StrSample,
    tier: c_int,
    alg: c_int,
    adopt: Option<&CPartDict>,
    table: &mut CStringInfoData,
) -> Result<Option<(PgBox<'a, crate::codec::SiftFsst>, u64)>, SiftError> {
    unsafe {
        let mut t = context(cx.as_ptr()).boxed(crate::codec::SiftFsst::default())?;
        if let Some(adopt) = adopt {
            let afsst = adopt.fsst;
            sift_pg_base::guard::copy_opt(afsst.cast::<u8>(), ptr::from_mut(&mut *t).cast::<u8>(), SIFT_FSST_SIZE);
            let coded = coded_bytes(&t, sm);
            if coded * 100 <= sm.bytes * SIFT_CODEC_FSST_ADOPT_PCT {
                sift_pg_base::host_result!(sift_r3_fsst_put_table_try(table, ptr::from_ref(&*t).cast()))?;
                let est = (table.len as u64) + sm.total_bytes * coded / sm.bytes.max(1);
                return Ok(Some((t, est)));
            }
        }
        let samples: Vec<_> =
            sm.p.iter().zip(&sm.len).map(|(&p, &n)| sift_pg_base::guard::opt_slice(p.cast(), n as usize)).collect();
        train_fsst(&mut t, &samples);
        let coded = coded_bytes(&t, sm);
        sift_pg_base::host_result!(sift_r3_fsst_put_table_try(table, ptr::from_ref(&*t).cast()))?;
        let est = (table.len as u64) + sm.total_bytes * coded / sm.bytes.max(1);
        if coded * 100 > sm.bytes * SIFT_CODEC_FSST_MAX_PCT || est >= sm.total_bytes * 88 / 100 {
            return Ok(None);
        }
        let run = take_run(col, n);
        let pays = fsst_run_ok(coded_bytes(&t, &run), block_bytes(&run, tier, alg), tier);
        if pays { Ok(Some((t, est))) } else { Ok(None) }
    }
}
fn zstd_probe(col: &CColIn, n: usize, cdict: &sift_abi::handles::ZstdCDict) -> (u64, u64, u64) {
    unsafe {
        let mut buf = Vec::with_capacity(SIFT_CODEC_ZSTD_PROBE);
        for i in 0..n {
            if buf.len() >= SIFT_CODEC_ZSTD_PROBE {
                break;
            }
            if col.isnull.is_null() || !*col.isnull.add(i) {
                let sl = sampled(col, i, SIFT_CODEC_ZSTD_PROBE as u32) as usize;
                if sl > 0 {
                    let sp = *col.s.add(i);
                    buf.extend_from_slice(sift_pg_base::guard::opt_slice(sp.cast::<u8>(), sl));
                }
            }
        }
        let cap = colz::bound(SIFT_CC_ALG_ZSTD, buf.len());
        let mut out = vec![0u8; cap.max(1)];
        let with_dict = sift_r3_p1_zstd_compress_zdict(cdict, &buf, &mut out[..cap]) as u64;
        let plain = host_colz_compress(i32::from(SIFT_CC_ALG_ZSTD), SIFT_ZSTD_L2_LEVEL, &buf, &mut out) as u64;
        (with_dict, plain, buf.len() as u64)
    }
}
fn zstd_for<'a>(
    cx: &'a sift_abi::HostMemCtx,
    col: &CColIn,
    n: usize,
    sm: &StrSample,
    fsst_est: u64,
    adopt: Option<&CPartDict>,
) -> Result<Option<(&'a sift_abi::handles::ZstdCDict, &'a mut [u8])>, SiftError> {
    unsafe {
        let zlim = limit_of(c"zstd_dict_bytes", 16_384) as u64;
        let mut dict_cap = zlim.min((SIFT_ZSTD_DICT_MIN_BYTES as u64).max(sm.total_bytes / 16)) as usize;
        if let Some(adopt) = adopt.filter(|a| u64::from(a.n) <= zlim) {
            dict_cap = dict_cap.max(adopt.n as usize);
        }
        let mut dict = context(cx.as_ptr()).zeroed_slice::<u8>(dict_cap)?;
        let mut zlen = 0usize;
        if let Some(adopt) = adopt {
            let an = adopt.n as usize;
            let copy_n = an.min(dict_cap);
            sift_pg_base::guard::copy_opt(adopt.bytes.cast::<u8>(), dict.as_mut_ptr(), copy_n);
            if copy_n == an {
                zlen = an;
            }
        }
        if zlen == 0 {
            let mut buf = Vec::new();
            let mut sizes = Vec::with_capacity(SIFT_CODEC_SAMPLE_STRS);
            let stride = (sm.total_nn / SIFT_CODEC_SAMPLE_STRS as u64).max(1);
            let mut seen = 0u64;
            for i in 0..n {
                if sizes.len() >= SIFT_CODEC_SAMPLE_STRS || buf.len() >= SIFT_ZSTD_DICT_SAMPLE_CAP {
                    break;
                }
                if (col.isnull.is_null() || !*col.isnull.add(i)) && *col.slen.add(i) > 0 {
                    let s = seen;
                    seen += 1;
                    if s.is_multiple_of(stride) {
                        let take = sampled(col, i, SIFT_ZSTD_DICT_SAMPLE_CAP as u32) as usize;
                        let sp = *col.s.add(i);
                        buf.extend_from_slice(sift_pg_base::guard::opt_slice(sp.cast::<u8>(), take));
                        sizes.push(take);
                    }
                }
            }
            zlen = sift_r3_p1_zstd_train_dict(
                sift_pg_base::guard::opt_slice_mut(dict.as_mut_ptr().cast(), dict_cap),
                &buf,
                &sizes,
            );
        }
        if zlen < SIFT_ZSTD_DICT_MIN_BYTES {
            return Ok(None);
        }
        let (cb, cdict) = sift_r3_p1_cdict_in(cx, dict.as_ptr(), zlen)?;
        let Some(dictionary) = cdict.as_ref() else {
            return Ok(None);
        };
        let (with_dict, plain, probe_raw) = zstd_probe(col, n, dictionary);
        let est_dict = (zlen as u64) + sm.total_bytes * with_dict / probe_raw.max(1);
        let est_plain = sm.total_bytes * plain / probe_raw.max(1);
        let keep = with_dict > 0
            && plain > 0
            && if adopt.is_some() {
                with_dict * 100 <= plain * SIFT_CODEC_ZSTD_ADOPT_PCT
            } else {
                est_dict * 100 <= est_plain * 92 && (fsst_est == u64::MAX || est_dict * 100 < fsst_est * 90)
            };
        if keep {
            return Ok(Some((dictionary, &mut dict.leak()[..zlen])));
        }
        sift_r3_p1_cdict_disown(cb, cdict);

        Ok(None)
    }
}
pub(crate) unsafe fn sift_r3_part_codecs_train<'a>(
    parent: &'a sift_abi::HostMemCtx,
    rows: &CRows,
    tier: c_int,
    has_dict: impl Fn(usize) -> bool,
    promos: &[CColPromo],
    adopt: Option<&CPartDicts>,
) -> Result<&'a mut CPartCodecs, SiftError> {
    unsafe {
        let child = crate::storage::abi::base::sift_f2d_mcxt_create(Some(parent), c"sift part codecs")?;
        let cx = child.mcxt().as_ptr();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let nc = (rows.ncols as usize).max(1);
        let pc_ptr: *mut CPartCodecs = scope_alloc(size_of::<CPartCodecs>(), true)?.leak().as_mut_ptr().cast();
        let pc = &mut *pc_ptr;

        pc.ncols = rows.ncols;
        pc.fsst = scope_alloc(nc * core::mem::size_of::<usize>(), true)?.leak().as_mut_ptr().cast();
        pc.cdict = scope_alloc(nc * core::mem::size_of::<*mut sift_abi::handles::ZstdCDict>(), true)?
            .leak()
            .as_mut_ptr()
            .cast();
        pc.raw = scope_alloc(nc * core::mem::size_of::<*mut u8>(), true)?.leak().as_mut_ptr().cast();
        pc.rawlen = scope_alloc(nc * 4, true)?.leak().as_mut_ptr().cast();
        let ng = (rows.nrows as usize).div_ceil(SIFT_GRANULE_ROWS);
        let cols = sift_pg_base::guard::opt_slice(rows.cols, rows.ncols as usize);
        let adopt = adopt.map_or(&[][..], |a| sift_pg_base::guard::opt_slice(a.d, a.n.max(0) as usize));
        for (c, col) in cols.iter().enumerate() {
            sift_pg_base::pg::check_interrupts()?;
            let n = if col.group1 > 0 {
                let pcol = &cols[(col.group1 - 1) as usize];
                let nr = rows.nrows as usize;
                sift_pg_base::guard::opt_slice(pcol.eoff, nr + 1)[nr] as usize
            } else {
                rows.nrows as usize
            };

            let has_promo = !promos.is_empty() && promos[c].kind != SIFT_PROMO_NONE;
            if col.kind != SIFT_CELL_STR as i32
                || col.s.is_null()
                || has_dict(c)
                || has_promo
                || (col.hint & !SIFT_CHINT_ASTEXT) != SIFT_CHINT_AUTO
            {
                continue;
            }
            let sm = take_sample(col, n);
            if (ng < 2 && sm.total_bytes < SIFT_CODEC_SMALL_BYTES)
                || sm.total_bytes < SIFT_CODEC_MIN_BYTES
                || sm.total_nn < SIFT_CODEC_MIN_STRS
            {
                continue;
            }
            let mut table = CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
            sb_init(&mut table)?;
            let fsst = if sm.total_bytes < SIFT_CODEC_FSST_AVG_MAX * sm.total_nn {
                fsst_for(
                    &*cx,
                    col,
                    n,
                    &sm,
                    tier,
                    rows.compress_alg,
                    adopted(adopt, c as i32, SIFT_DICT_KIND_FSST as i32),
                    &mut table,
                )?
            } else {
                None
            };
            let mut fsst_est = u64::MAX;
            if let Some((t, est)) = fsst {
                fsst_est = est;
                *pc.fsst.add(c) = t.into_raw().cast();
                *pc.raw.add(c) = table.data.cast::<u8>();
                *pc.rawlen.add(c) = table.len as u32;
            } else {
                sb_free(&mut table);
            }
            if tier == SIFT_TIER_COLD_L2
                && rows.ncol_ids == 0
                && rows.compress_alg >= 0
                && rows.compress_alg != i32::from(SIFT_CC_ALG_LZ4)
                && colz::available(SIFT_CC_ALG_ZSTD)
                && ng >= 2
                && sm.total_bytes >= SIFT_CODEC_ZSTD_MIN_BYTES
            {
                if let Some((cdict, raw)) =
                    zstd_for(&*cx, col, n, &sm, fsst_est, adopted(adopt, c as i32, SIFT_DICT_KIND_ZSTD as i32))?
                {
                    *pc.fsst.add(c) = ptr::null_mut();
                    *pc.cdict.add(c) = ptr::from_ref(cdict).cast_mut();
                    *pc.raw.add(c) = raw.as_mut_ptr();
                    *pc.rawlen.add(c) = raw.len() as u32;
                }
            }
            if !(*pc.raw.add(c)).is_null() {
                pc.nentries += 1;
            }
        }
        pc.cx = child.into_raw().cast();
        Ok(pc)
    }
}
