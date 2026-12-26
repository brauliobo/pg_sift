//! Helper sinks and pre-aggregate helpers for Format 1 cube orchestration (`RollupState`,
//! `KtabState`, `DictCountState`, `ZoneTests`, distinct merges, and coverage helpers).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_I64, SVEC_STRVIEW};
use sift_abi::col::SIFT_COLOP_CONTAINS;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f1::abi::src::SiftVecC;
use crate::f1::abi::ws::SiftSrcUnitC;
use crate::f1::engine::cube_abi::*;
use crate::f1::engine::cube_orch::{CubeState, sift_rs_f1_cube_seg_leaf};
use crate::f1::engine::preagg_eval::{
    sift_rs_eng_presence_chunks, sift_rs_eng_rollup_collect_dims, sift_rs_eng_rollup_map_dims,
    sift_rs_eng_zone_tests_net,
};
use crate::f1::engine::preagg_orch::{
    AggAccC, SiftF1PredC, SiftSrcHistC, SiftSrcRollupC, SiftStrViewC, sift_rs_eng_rollup_put,
    sift_rs_f1_hist_merge_dist, sift_rs_f1_pred_verdict, sift_rs_f1_rollup_kept,
};
use crate::f1::root::scan_sample_exports::{SiftRollupCoverDescC, sift_rs_eng_rollup_covers};
use crate::guard::host_try;
use crate::r3_aex_ffi::agg_abi::CSiftAggPipe;

/// The group a sink folds into: a parallel pipe gets one for each morsel, so it is read at the offer.
#[derive(Copy, Clone)]
pub(super) enum GroupRef {
    Direct(*mut c_void),
    Pipe(*const CSiftAggPipe),
}

impl GroupRef {
    pub(super) unsafe fn get(self) -> *mut c_void {
        match self {
            Self::Direct(group) => group,
            // SAFETY: the pipe outlives the sinks bound to it.
            Self::Pipe(pipe) => unsafe { (*pipe).group },
        }
    }
}

pub(super) struct SegCountState {
    pub(super) next: *const SiftF1UnitSinkC,
    pub(super) group: GroupRef,
    pub(super) stats: *mut c_void,
    pub(super) counted: Vec<*const c_void>,
    pub(super) read: Vec<*const c_void>,
}

impl SegCountState {
    pub(super) fn new(next: *const SiftF1UnitSinkC, group: GroupRef, stats: *mut c_void) -> Self {
        Self {
            next,
            group,
            stats,
            counted: Vec::new(),
            read: Vec::new(),
        }
    }

    pub(super) fn offer<F>(
        &mut self,
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        mut query_seg: F,
    ) -> Result<bool, SiftError>
    where
        F: FnMut() -> Result<Option<u64>, SiftError>,
    {
        let ur = unsafe { &*unit };
        let seg = if ur.nsu == 0 {
            unsafe { sift_cpg_f1rd_unit_seg(rd, src, unit) }
        } else {
            ptr::null()
        };
        let call_next = || -> Result<bool, SiftError> {
            if self.next.is_null() {
                return Ok(false);
            }
            let mut r = false;
            host_try(|heb| unsafe {
                sift_cpg_f1_sink_offer(self.next, rd, src, unit, &mut r, heb)
            })?;
            Ok(r)
        };
        if seg.is_null()
            || self.read.contains(&seg)
            || !unsafe { sift_cpg_f1_agg_takes_cells(self.group.get()) }
        {
            return call_next();
        }
        if !self.counted.contains(&seg) {
            let Some(rows) = query_seg()? else {
                self.read.push(seg);
                return call_next();
            };
            self.counted.push(seg);
            let acc = AggAccC {
                n: rows as i64,
                ..AggAccC::default()
            };
            host_try(|heb| unsafe {
                sift_cpg_f1_agg_merge_cells(self.group.get(), ptr::null(), &acc, 1, heb)
            })?;
        }
        unsafe { sift_cpg_f1_stats_add(self.stats, 0, 1, 0, 0, 0, 0) };
        Ok(true)
    }
}

/* ---- RollupState (replaces C SiftF1Rollup) ---- */

pub(super) struct RollupState {
    need: SiftSrcRollupNeedC,
    nkeys: usize,
    key: [c_int; CUBE_KEYS],
    key_text: [bool; CUBE_KEYS],
    preds: Vec<SiftF1PredC>,
    r: SiftSrcRollupC,
    kdim: [c_int; CUBE_KEYS],
    pdim: Vec<c_int>,
    kdata: [Vec<SiftStrViewC>; CUBE_KEYS],
    kvalid: [[u64; SIFT_VEC_WORDS]; CUBE_KEYS],
    kvec: [SiftVecC; CUBE_KEYS],
    kvp: [*mut SiftVecC; CUBE_KEYS],
}

impl RollupState {
    pub(super) fn open(
        key: &[c_int; CUBE_KEYS],
        key_text: &[bool; CUBE_KEYS],
        nkeys: usize,
        preds: &[SiftF1PredC],
        need: &SiftSrcRollupNeedC,
    ) -> Option<Self> {
        let mut n = *need;
        let pl: Vec<c_int> = preds.iter().map(|p| p.leaf).collect();
        n.ndims = unsafe {
            sift_rs_eng_rollup_collect_dims(
                key.as_ptr(),
                nkeys as c_int,
                pl.as_ptr(),
                pl.len() as c_int,
                SIFT_SRC_MAX_RDIMS as c_int,
                n.dim.as_mut_ptr(),
            )
        };
        if n.ndims < 2 {
            return None;
        }
        let mut kdata = [Vec::new(), Vec::new()];
        for item in kdata.iter_mut().take(nkeys) {
            *item = vec![SiftStrViewC::default(); SIFT_VEC_LEN + 4];
        }
        Some(Self {
            need: n,
            nkeys,
            key: *key,
            key_text: *key_text,
            preds: preds.to_vec(),
            r: zero_rollup(),
            kdim: [0; CUBE_KEYS],
            pdim: vec![0; preds.len().max(1)],
            kdata,
            kvalid: [[0; SIFT_VEC_WORDS]; CUBE_KEYS],
            kvec: [zero_vec(); CUBE_KEYS],
            kvp: [ptr::null_mut(); CUBE_KEYS],
        })
    }

    pub(super) fn read(
        &mut self,
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        h: &mut SiftSrcHistC,
    ) -> Result<bool, SiftError> {
        let mut ok = false;
        host_try(|eb| unsafe {
            sift_cpg_f1rd_unit_rollup(rd, src, unit, -1, &self.need, &mut self.r, &mut ok, eb)
        })?;
        if !ok {
            return Ok(false);
        }
        let mut rhd = [false; SIFT_SRC_MAX_RDIMS];
        for (j, slot) in rhd
            .iter_mut()
            .enumerate()
            .take(self.r.ndims.max(0) as usize)
        {
            *slot = !self.r.dict[j].is_null();
        }
        let pl: Vec<c_int> = self.preds.iter().map(|p| p.leaf).collect();
        let mapped = unsafe {
            sift_rs_eng_rollup_map_dims(
                self.r.dim.as_ptr(),
                rhd.as_ptr(),
                self.r.ndims,
                self.key.as_ptr(),
                self.key_text.as_ptr(),
                self.nkeys as c_int,
                pl.as_ptr(),
                pl.len() as c_int,
                self.kdim.as_mut_ptr(),
                self.pdim.as_mut_ptr(),
            )
        };
        if !mapped {
            return Ok(false);
        }
        *h = zero_hist();
        h.ngroups = self.r.ntuples;
        h.count = self.r.count;
        h.nmeas = self.r.nmeas;
        for m in 0..(self.r.nmeas.max(0) as usize) {
            h.meas[m] = self.r.meas[m];
            h.nn[m] = self.r.nn[m];
            h.sum[m] = self.r.sum[m];
            h.sumf[m] = self.r.sumf[m];
            h.min[m] = self.r.min[m];
            h.max[m] = self.r.max[m];
        }
        Ok(true)
    }

    pub(super) fn kept(&self, t: u32) -> bool {
        unsafe {
            sift_rs_f1_rollup_kept(
                &self.r,
                self.preds.as_ptr(),
                self.pdim.as_ptr(),
                self.preds.len() as c_int,
                t,
                sift_f1_pred_cbs_ptr(),
            )
        }
    }

    pub(super) fn put(&mut self, t: u32, row: c_int) {
        let kptrs: [*mut c_void; CUBE_KEYS] = [
            self.kdata[0].as_mut_ptr().cast(),
            self.kdata[1].as_mut_ptr().cast(),
        ];
        unsafe {
            sift_rs_eng_rollup_put(
                &self.r,
                self.nkeys as c_int,
                self.kdim.as_ptr(),
                self.key_text.as_ptr(),
                kptrs.as_ptr(),
                self.kvalid[0].as_mut_ptr(),
                SIFT_VEC_WORDS,
                t,
                row,
            );
        }
    }

    pub(super) fn keys(&mut self, n: u16) -> *const *mut SiftVecC {
        for k in 0..self.nkeys {
            let mut v = zero_vec();
            v.data = self.kdata[k].as_mut_ptr().cast();
            v.valid = self.kvalid[k].as_mut_ptr();
            v.len = n;
            v.dense = true;
            v.r#type = if self.key_text[k] {
                SVEC_STRVIEW as c_int
            } else {
                SVEC_I64 as c_int
            };
            self.kvec[k] = v;
            self.kvp[k] = &mut self.kvec[k];
        }
        self.kvp.as_ptr()
    }
}

/* ---- Distinct merge helpers ---- */

struct HistDistCtx {
    g: *mut c_void,
    agg: c_int,
    v: SiftVecC,
    buf: *mut c_void,
    err: Option<SiftError>,
}

unsafe extern "C" fn hd_put_i64(cp: *mut c_void, pos: u32, val: i64) {
    let c = unsafe { &mut *cp.cast::<HistDistCtx>() };
    unsafe { *c.buf.cast::<i64>().add(pos as usize) = val };
}

unsafe extern "C" fn hd_put_str(cp: *mut c_void, pos: u32, b: *const u8, len: u32) {
    let c = unsafe { &mut *cp.cast::<HistDistCtx>() };
    unsafe { *c.buf.cast::<SiftStrViewC>().add(pos as usize) = SiftStrViewC::make(b, len) };
}

unsafe extern "C" fn hd_flush(cp: *mut c_void, n: u16) {
    let c = unsafe { &mut *cp.cast::<HistDistCtx>() };
    if c.err.is_some() {
        return;
    }
    if let Err(e) =
        host_try(|eb| unsafe { sift_cpg_f1_agg_merge_dist(c.g, c.agg, &mut c.v, n, eb) })
    {
        c.err = Some(e);
    }
}

pub(super) fn hist_merge_dist(
    g: *mut c_void,
    agg: c_int,
    h: *const SiftSrcHistC,
    text: bool,
    buf: *mut c_void,
    keep: Option<unsafe extern "C" fn(*const c_void, *const SiftSrcHistC, u32) -> bool>,
    arg: *const c_void,
) -> Result<(), SiftError> {
    let mut v = zero_vec();
    v.data = buf;
    v.dense = true;
    v.all_valid = true;
    v.r#type = if text {
        SVEC_STRVIEW as c_int
    } else {
        SVEC_I64 as c_int
    };
    let mut ctx = HistDistCtx {
        g,
        agg,
        v,
        buf,
        err: None,
    };
    unsafe {
        sift_rs_f1_hist_merge_dist(
            h,
            text,
            SIFT_VEC_LEN as u32,
            keep,
            arg,
            hd_put_i64,
            hd_put_str,
            hd_flush,
            (&mut ctx as *mut HistDistCtx).cast(),
        );
    }
    if let Some(e) = ctx.err {
        return Err(e);
    }
    Ok(())
}

struct PresFlushCtx {
    g: *mut c_void,
    agg: c_int,
    v: SiftVecC,
    err: Option<SiftError>,
}

unsafe extern "C" fn pres_flush_cb(arg: *mut c_void, chunk: *const i64, n: u32) {
    let c = unsafe { &mut *arg.cast::<PresFlushCtx>() };
    if c.err.is_some() {
        return;
    }
    unsafe { ptr::copy_nonoverlapping(chunk, c.v.data.cast::<i64>(), n as usize) };
    if let Err(e) =
        host_try(|eb| unsafe { sift_cpg_f1_agg_merge_dist(c.g, c.agg, &mut c.v, n as u16, eb) })
    {
        c.err = Some(e);
    }
}

pub(super) fn presence_merge_dist(
    g: *mut c_void,
    agg: c_int,
    p: &SiftSrcPresenceC,
    buf: *mut c_void,
) -> Result<(), SiftError> {
    let mut v = zero_vec();
    v.data = buf;
    v.dense = true;
    v.all_valid = true;
    v.r#type = SVEC_I64 as c_int;
    let mut ctx = PresFlushCtx {
        g,
        agg,
        v,
        err: None,
    };
    unsafe {
        sift_rs_eng_presence_chunks(
            p.keys,
            p.nkeys,
            p.wbase,
            p.words,
            p.nwords,
            SIFT_VEC_LEN as u32,
            Some(pres_flush_cb),
            (&mut ctx as *mut PresFlushCtx).cast(),
        );
    }
    if let Some(e) = ctx.err {
        return Err(e);
    }
    Ok(())
}

/* ---- Zone verdict helper ---- */

pub(super) struct CubeVerdictCtx {
    pub(super) preds: *const SiftF1PredC,
    pub(super) rd: *const c_void,
    pub(super) src: *mut c_void,
    pub(super) unit: *const SiftSrcUnitC,
    pub(super) err: Option<SiftError>,
}

pub(super) unsafe extern "C" fn cube_zone_verdict_cb(arg: *mut c_void, i: c_int) -> c_int {
    let x = unsafe { &mut *arg.cast::<CubeVerdictCtx>() };
    if x.err.is_some() {
        return -1;
    }
    let pred = unsafe { x.preds.add(i as usize) };
    let mut z = zero_unit_agg();
    let mut ok = false;
    if let Err(e) = host_try(|eb| unsafe {
        sift_cpg_f1rd_unit_agg(x.rd, x.src, x.unit, (*pred).leaf, &mut z, &mut ok, eb)
    }) {
        x.err = Some(e);
        return -1;
    }
    if !ok || z.nvals != i64::from(unsafe { (*x.unit).nrow }) {
        return -1;
    }
    unsafe { sift_rs_f1_pred_verdict(pred, &z) }
}

/* ---- KtabState & DictCountState ---- */

#[repr(C)]
struct KtabState {
    sink: SiftF1UnitSinkC,
    cube: *mut CubeState,
    stats: *mut c_void,
    leaf: c_int,
    answered: Vec<*const c_void>,
    read: Vec<*const c_void>,
}

#[repr(C)]
struct DictCountState {
    sink: SiftF1UnitSinkC,
    seg: SegCountState,
    leaf: c_int,
    op: c_int,
    val: Vec<u8>,
}

/// Constructs a `KtabState` wrapper around `cube` when a segment key-table leaf applies.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe extern "C" fn sift_rs_f1_ktab_begin(
    stats: *mut c_void,
    cx: *mut HostMemCtx,
    cube: *mut c_void,
    has_seg_hist: bool,
    offer_tramp: unsafe extern "C" fn(
        *mut c_void,
        *const c_void,
        *mut c_void,
        *const SiftSrcUnitC,
    ) -> bool,
    out_sink: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        unsafe { *out_sink = cube };
        if cube.is_null() || !has_seg_hist {
            return Ok(());
        }
        let leaf = unsafe { sift_rs_f1_cube_seg_leaf(cube) };
        if leaf < 0 {
            return Ok(());
        }
        let state = KtabState {
            sink: SiftF1UnitSinkC {
                offer: Some(offer_tramp),
                arg: ptr::null_mut(),
            },
            cube: unsafe { (*cube.cast::<SiftF1UnitSinkC>()).arg.cast::<CubeState>() },
            stats,
            leaf,
            answered: Vec::new(),
            read: Vec::new(),
        };
        let raw = register_box(cx, state)?;
        unsafe { (*raw).sink.arg = raw.cast() };
        unsafe { *out_sink = raw.cast() };
        Ok(())
    })
}

/// Executes `ktab_offer` in Rust.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe extern "C" fn sift_rs_f1_ktab_offer(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    out_done: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let k = unsafe { &mut *arg.cast::<KtabState>() };
        let ur = unsafe { &*unit };
        let seg = if ur.nsu == 0 {
            unsafe { sift_cpg_f1rd_unit_seg(rd, src, unit) }
        } else {
            ptr::null()
        };
        if seg.is_null() || k.read.contains(&seg) {
            let done = unsafe { &mut *k.cube }.offer(rd, src, ur)?;
            unsafe { *out_done = done };
            return Ok(());
        }
        if !k.answered.contains(&seg) {
            let mut h = zero_hist();
            let mut sh_ok = false;
            host_try(|heb| unsafe {
                sift_cpg_f1rd_seg_hist(rd, src, unit, k.leaf, &mut h, &mut sh_ok, heb)
            })?;
            let ok = if sh_ok {
                unsafe { &mut *k.cube }.fold_seg_hist(&h)?
            } else {
                false
            };
            if ok {
                k.answered.push(seg);
            } else {
                k.read.push(seg);
                let done = unsafe { &mut *k.cube }.offer(rd, src, ur)?;
                unsafe { *out_done = done };
                return Ok(());
            }
        }
        unsafe { sift_cpg_f1_stats_add(k.stats, 0, 1, 0, 0, 0, 0) };
        unsafe { *out_done = true };
        Ok(())
    })
}

/// Constructs a `DictCountState` unit sink when a text count-only statement qualifies.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_dict_count_begin(
    a: *const c_void,
    scan: *const c_void,
    cx: *mut HostMemCtx,
    next: *mut c_void,
    out_sink: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        unsafe { *out_sink = next };
        let mut bi = DcBindInC {
            group: ptr::null_mut(),
            stats: ptr::null_mut(),
            leaf: -1,
            op: 0,
            val_ptr: ptr::null(),
            val_len: 0,
            offer_tramp: dummy_offer,
        };
        let mut ok = false;
        host_try(|heb| unsafe { sift_cpg_f1_dc_extract(a, scan, cx, &mut bi, &mut ok, heb) })?;
        if !ok || bi.op == SIFT_COLOP_CONTAINS as c_int {
            return Ok(());
        }
        let val = if bi.val_len > 0 && !bi.val_ptr.is_null() {
            unsafe { core::slice::from_raw_parts(bi.val_ptr, bi.val_len as usize) }.to_vec()
        } else {
            Vec::new()
        };
        let state = DictCountState {
            sink: SiftF1UnitSinkC {
                offer: Some(bi.offer_tramp),
                arg: ptr::null_mut(),
            },
            seg: SegCountState::new(next.cast(), GroupRef::Direct(bi.group), bi.stats),
            leaf: bi.leaf,
            op: bi.op,
            val,
        };
        let raw = register_box(cx, state)?;
        unsafe { (*raw).sink.arg = raw.cast() };
        unsafe { *out_sink = raw.cast() };
        Ok(())
    })
}

/// Executes `dc_offer` in Rust.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe extern "C" fn sift_rs_f1_dc_offer(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    out_done: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let d = unsafe { &mut *arg.cast::<DictCountState>() };
        let (leaf, op, vptr, vlen) = (d.leaf, d.op, d.val.as_ptr(), d.val.len() as u32);
        let done = d.seg.offer(rd, src, unit, || {
            let (mut rows, mut ok) = (0u64, false);
            host_try(|heb| unsafe {
                sift_cpg_f1rd_seg_count(
                    rd, src, unit, leaf, op, vptr, vlen, &mut rows, &mut ok, heb,
                )
            })?;
            Ok(ok.then_some(rows))
        })?;
        unsafe { *out_done = done };
        Ok(())
    })
}

/* ---- ZoneTests ---- */

/// Evaluates `sift_f1_zone_tests_net` directly in Rust.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe extern "C" fn sift_rs_f1_zone_tests_net(
    preds: *const SiftF1PredC,
    npred: c_int,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    out_res: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let n = npred.max(0) as usize;
        let ps = if n > 0 {
            unsafe { core::slice::from_raw_parts(preds, n) }
        } else {
            &[]
        };
        let kinds: Vec<c_int> = ps.iter().map(|p| p.kind).collect();
        let leaves: Vec<c_int> = ps.iter().map(|p| p.leaf).collect();
        let mut ctx = CubeVerdictCtx {
            preds,
            rd,
            src,
            unit,
            err: None,
        };
        let res = unsafe {
            sift_rs_eng_zone_tests_net(
                kinds.as_ptr(),
                leaves.as_ptr(),
                npred,
                Some(cube_zone_verdict_cb),
                (&mut ctx as *mut CubeVerdictCtx).cast(),
            )
        };
        if let Some(e) = ctx.err {
            return Err(e);
        }
        unsafe { *out_res = res };
        Ok(())
    })
}

/// Evaluates `sift_f1_zone_tests_keep_except` directly in Rust.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe extern "C" fn sift_rs_f1_zone_tests_keep_except(
    preds: *const SiftF1PredC,
    npred: c_int,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    out_keep: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut keep = false;
        for i in 0..(npred.max(0) as usize) {
            let p = unsafe { &*preds.add(i) };
            if p.kind == SF1P_NULL {
                let mut k = false;
                host_try(|heb| unsafe {
                    sift_cpg_f1rd_unit_keeps_except(rd, src, unit, p.leaf, &mut k, heb)
                })?;
                if k {
                    keep = true;
                    break;
                }
            }
        }
        unsafe { *out_keep = keep };
        Ok(())
    })
}

/// Computes rollup coverage ratio for `sift_f1_rollup_coverage`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rollup_coverage(
    sink: *const c_void,
    pa: *const c_void,
    index: *mut c_void,
    out_cov: *mut f64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        unsafe { *out_cov = 0.0 };
        let s = unsafe { &*sink.cast::<SiftF1UnitSinkC>() };
        let c = unsafe { &*s.arg.cast::<CubeState>() };
        let needs_rollup = c.nkeys > 1 || c.preds.iter().any(|p| p.leaf != c.hist_leaf);
        if !needs_rollup || c.rollup.is_none() {
            return Ok(());
        }
        let mut rds = [SiftRollupCoverDescC {
            list: 0,
            ndims: 0,
            dims: ptr::null(),
            nmeas: 0,
            meas: ptr::null(),
        }; 8];
        let mut nr: c_int = 0;
        unsafe { sift_cpg_f1_preagg_rollups(pa, rds.as_mut_ptr(), &mut nr) };
        let mut nml = [0_i32; SIFT_SRC_MAX_MEAS];
        let mut nmm = [false; SIFT_SRC_MAX_MEAS];
        let nm = c.need.nmeas.max(0) as usize;
        for i in 0..nm {
            nml[i] = c.need.meas[i].leaf;
            nmm[i] = c.need.meas[i].minmax;
        }
        let mut ql = Vec::with_capacity(c.nkeys + c.preds.len());
        ql.extend_from_slice(&c.key_leaf[..c.nkeys]);
        ql.extend(c.preds.iter().map(|p| p.leaf));
        let holds = unsafe {
            sift_rs_eng_rollup_covers(
                rds.as_ptr(),
                nr,
                c.need.all,
                nml.as_ptr(),
                nmm.as_ptr(),
                c.need.nmeas,
                ql.as_ptr(),
                ql.len() as c_int,
            )
        };
        if !holds {
            return Ok(());
        }
        let mut ratio = 0.0;
        host_try(|heb| unsafe { sift_cpg_f1_pre_stats_ratio(index, &mut ratio, heb) })?;
        unsafe { *out_cov = ratio };
        Ok(())
    })
}
