use crate::abi::src::SiftVecC;
use crate::abi::ws::SiftSrcUnitC;
use crate::common::host_out;
use crate::engine::cube_abi::*;
use crate::engine::cube_orch::{CubeState, sift_rs_f1_cube_seg_leaf};
use crate::engine::preagg_eval::{
    SiftRsEngRollupMapDimsArgs, sift_rs_eng_presence_chunks, sift_rs_eng_rollup_collect_dims,
    sift_rs_eng_rollup_map_dims, sift_rs_eng_zone_tests_net,
};
use crate::engine::preagg_orch::{
    AggAccC, SiftF1PredC, SiftRsEngRollupPutArgs, SiftRsF1HistMergeDistArgs, SiftSrcHistC,
    SiftSrcRollupC, SiftStrViewC, sift_rs_eng_rollup_put, sift_rs_f1_hist_merge_dist,
    sift_rs_f1_pred_verdict, sift_rs_f1_rollup_kept,
};
use crate::execution_kernels::agg_abi::CSiftAggPipe;
use crate::root::scan_sample_exports::{SiftRollupCoverDescC, sift_rs_eng_rollup_covers};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_I64, SVEC_STRVIEW};
use sift_abi::col::SIFT_COL_CMP_CONTAINS;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::host_result;
#[derive(Copy, Clone)]
pub(super) enum GroupRef {
    Direct(*mut c_void),
    Pipe(*const CSiftAggPipe),
}
impl GroupRef {
    pub(super) unsafe fn get(self) -> *mut c_void {
        match self {
            Self::Direct(group) => group,
            Self::Pipe(pipe) => unsafe { (*pipe).group },
        }
    }
}
pub(super) struct SegCountState {
    pub(super) next: *const SiftF1UnitSinkC,
    pub(super) group: GroupRef,
    pub(super) stats: *mut c_void,
    pub(super) counted: Vec<*const sift_pg_col::host::types::SiftColSegmentC>,
    pub(super) read: Vec<*const sift_pg_col::host::types::SiftColSegmentC>,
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
            unsafe { sift_cpg_f1rd_unit_seg(rd, src.cast(), unit) }
        } else {
            ptr::null()
        };
        let call_next = || -> Result<bool, SiftError> {
            if self.next.is_null() {
                return Ok(false);
            }
            host_out(false, |output, err| unsafe {
                sift_cpg_f1_sink_offer(self.next, rd, src.cast(), unit, output, err)
            })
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
            unsafe {
                sift_pg_base::host_result!(sift_cpg_f1_agg_merge_cells(
                    self.group.get(),
                    ptr::null(),
                    &acc,
                    1
                ))
            }?;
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
                &key[..nkeys],
                &pl,
                SIFT_SRC_MAX_RDIMS as i32,
                opt_slice_mut(
                    n.dim.as_mut_ptr(),
                    (SIFT_SRC_MAX_RDIMS as i32).max(0) as usize,
                ),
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
        let ok = host_out(false, |output, err| unsafe {
            sift_cpg_f1rd_unit_rollup(SiftCpgF1rdUnitRollupArgs {
                rd,
                src: src.cast(),
                u: unit,
                list: -1,
                need: &self.need,
                ru: &mut self.r,
                out: output,
                eb: err,
            })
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
            sift_rs_eng_rollup_map_dims(SiftRsEngRollupMapDimsArgs {
                rdims: self.r.dim.as_ptr(),
                rhas_dict: rhd.as_ptr(),
                nrdims: self.r.ndims,
                key_leaves: self.key.as_ptr(),
                key_text: self.key_text.as_ptr(),
                nkeys: self.nkeys as i32,
                pred_leaves: pl.as_ptr(),
                npred: pl.len() as i32,
                kdim_out: self.kdim.as_mut_ptr(),
                pdim_out: self.pdim.as_mut_ptr(),
            })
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
                opt_slice(
                    self.preds.as_ptr(),
                    (self.preds.len() as i32).max(0) as usize,
                ),
                opt_slice(
                    self.pdim.as_ptr(),
                    (self.preds.len() as i32).max(0) as usize,
                ),
                self.preds.len() as i32,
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
            sift_rs_eng_rollup_put(SiftRsEngRollupPutArgs {
                r: &self.r,
                nkeys: self.nkeys as i32,
                kdim: self.kdim.as_ptr(),
                key_text: self.key_text.as_ptr(),
                kdata: kptrs.as_ptr(),
                kvalid: self.kvalid[0].as_mut_ptr(),
                vec_words: SIFT_VEC_WORDS,
                t,
                row,
            });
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
                SVEC_STRVIEW as i32
            } else {
                SVEC_I64 as i32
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
unsafe fn hd_put_i64(cp: *mut c_void, pos: u32, val: i64) {
    unsafe {
        let c = &mut *cp.cast::<HistDistCtx>();
        *c.buf.cast::<i64>().add(pos as usize) = val;
    }
}
unsafe extern "C" fn hd_put_str(cp: *mut c_void, pos: u32, b: *const u8, len: u32) {
    unsafe {
        let c = &mut *cp.cast::<HistDistCtx>();
        *c.buf.cast::<SiftStrViewC>().add(pos as usize) = SiftStrViewC::make(b, len);
    }
}
unsafe fn hd_flush(cp: *mut c_void, n: u16) {
    unsafe {
        let c = &mut *cp.cast::<HistDistCtx>();
        if c.err.is_some() {
            return;
        }
        if let Err(e) = host_result!(sift_cpg_f1_agg_merge_dist(c.g, c.agg, &mut c.v, n)) {
            c.err = Some(e);
        }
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
    v.data = buf.cast();
    v.dense = true;
    v.all_valid = true;
    v.r#type = if text {
        SVEC_STRVIEW as i32
    } else {
        SVEC_I64 as i32
    };
    let mut ctx = HistDistCtx {
        g,
        agg,
        v,
        buf,
        err: None,
    };
    unsafe {
        sift_rs_f1_hist_merge_dist(SiftRsF1HistMergeDistArgs {
            h,
            text,
            vec_len: SIFT_VEC_LEN as u32,
            keep_cb: keep,
            keep_arg: arg,
            put_i64_cb: hd_put_i64,
            put_str_cb: hd_put_str,
            flush_cb: hd_flush,
            ctx: (&raw mut ctx).cast(),
        });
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
unsafe fn pres_flush_cb(arg: *mut c_void, chunk: *const i64, n: u32) {
    unsafe {
        let c = &mut *arg.cast::<PresFlushCtx>();
        if c.err.is_some() {
            return;
        }
        ptr::copy_nonoverlapping(chunk, c.v.data.cast::<i64>(), n as usize);
        if let Err(e) = host_result!(sift_cpg_f1_agg_merge_dist(c.g, c.agg, &mut c.v, n as u16)) {
            c.err = Some(e);
        }
    }
}
pub(super) fn presence_merge_dist(
    g: *mut c_void,
    agg: c_int,
    p: &SiftSrcPresenceC,
    buf: *mut c_void,
) -> Result<(), SiftError> {
    let mut v = zero_vec();
    v.data = buf.cast();
    v.dense = true;
    v.all_valid = true;
    v.r#type = SVEC_I64 as i32;
    let mut ctx = PresFlushCtx {
        g,
        agg,
        v,
        err: None,
    };
    unsafe {
        sift_rs_eng_presence_chunks(
            opt_slice(p.keys, p.nkeys as usize),
            p.wbase,
            p.words,
            p.nwords,
            SIFT_VEC_LEN as u32,
            Some(pres_flush_cb),
            (&raw mut ctx).cast(),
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
pub(super) unsafe fn cube_zone_verdict_cb(arg: *mut c_void, i: c_int) -> c_int {
    unsafe {
        let x = &mut *arg.cast::<CubeVerdictCtx>();
        if x.err.is_some() {
            return -1;
        }
        let pred = x.preds.add(i as usize);
        let mut z = zero_unit_agg();
        let mut ok = false;
        if let Err(e) = sift_pg_base::host_result!(sift_cpg_f1rd_unit_agg(
            x.rd,
            x.src.cast(),
            x.unit,
            (*pred).leaf,
            &mut z,
            &mut ok
        )) {
            x.err = Some(e);
            return -1;
        }
        if !ok || z.nvals != i64::from((*x.unit).nrow) {
            return -1;
        }
        sift_rs_f1_pred_verdict(&*pred, &z)
    }
}
/* ---- KtabState & DictCountState ---- */
#[repr(C)]
struct KtabState {
    sink: SiftF1UnitSinkC,
    cube: *mut CubeState,
    stats: *mut c_void,
    leaf: c_int,
    answered: Vec<*const sift_pg_col::host::types::SiftColSegmentC>,
    read: Vec<*const sift_pg_col::host::types::SiftColSegmentC>,
}
#[repr(C)]
struct DictCountState {
    sink: SiftF1UnitSinkC,
    seg: SegCountState,
    leaf: c_int,
    op: c_int,
    val: Vec<u8>,
}
pub(crate) unsafe fn sift_rs_f1_ktab_begin(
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
    out_sink: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out_sink = cube;
        if cube.is_null() || !has_seg_hist {
            return Ok(());
        }
        let leaf = sift_rs_f1_cube_seg_leaf(cube.cast_const().cast());
        if leaf < 0 {
            return Ok(());
        }
        let state = KtabState {
            sink: SiftF1UnitSinkC {
                offer: Some(offer_tramp),
                arg: ptr::null_mut(),
            },
            cube: (*cube.cast::<SiftF1UnitSinkC>()).arg.cast::<CubeState>(),
            stats,
            leaf,
            answered: Vec::new(),
            read: Vec::new(),
        };
        let raw = register_box(cx, state)?;
        (*raw).sink.arg = raw.cast();
        *out_sink = raw.cast();
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_ktab_offer(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    out_done: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (k, ur) = (&mut *arg.cast::<KtabState>(), &*unit);
        let seg = if ur.nsu == 0 {
            sift_cpg_f1rd_unit_seg(rd, src.cast(), unit)
        } else {
            ptr::null()
        };
        if seg.is_null() || k.read.contains(&seg) {
            let done = (&mut *k.cube).offer(rd, src.cast(), ur)?;
            *out_done = done;
            return Ok(());
        }
        if !k.answered.contains(&seg) {
            let mut h = zero_hist();
            let sh_ok = host_out(false, |output, err| {
                sift_cpg_f1rd_seg_hist(rd, src.cast(), unit, k.leaf, &mut h, output, err)
            })?;
            let ok = if sh_ok {
                (&mut *k.cube).fold_seg_hist(&h)?
            } else {
                false
            };
            if ok {
                k.answered.push(seg);
            } else {
                k.read.push(seg);
                let done = (&mut *k.cube).offer(rd, src.cast(), ur)?;
                *out_done = done;
                return Ok(());
            }
        }
        sift_cpg_f1_stats_add(k.stats, 0, 1, 0, 0, 0, 0);
        *out_done = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_dict_count_begin(
    a: *const c_void,
    scan: *const c_void,
    cx: *mut HostMemCtx,
    next: *mut c_void,
    out_sink: &mut *mut c_void,
) -> Result<(), SiftError> {
    *out_sink = next;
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
    unsafe { sift_cpg_f1_dc_extract(a.cast(), scan, cx, &mut bi, &mut ok) }?;
    if !ok || bi.op == SIFT_COL_CMP_CONTAINS as i32 {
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
    *out_sink = raw.cast();
    Ok(())
}
pub(crate) unsafe fn sift_rs_f1_dc_offer(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    out_done: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let d = &mut *arg.cast::<DictCountState>();
        let (leaf, op, vptr, vlen) = (d.leaf, d.op, d.val.as_ptr(), d.val.len() as u32);
        let done = d.seg.offer(rd, src, unit, || {
            let (rows, ok) = host_out((0u64, false), |(rows, ok), heb| {
                sift_cpg_f1rd_seg_count(SiftCpgF1rdSegCountArgs {
                    rd,
                    src: src.cast(),
                    u: unit,
                    leaf,
                    op,
                    vp: vptr,
                    vl: vlen,
                    rows,
                    out: ok,
                    eb: heb,
                })
            })?;
            Ok(ok.then_some(rows))
        })?;
        *out_done = done;
        Ok(())
    }
}
/* ---- ZoneTests ---- */
pub(crate) unsafe fn sift_rs_f1_zone_tests_net(
    preds: *const SiftF1PredC,
    npred: c_int,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    out_res: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let n = npred.max(0) as usize;
        let ps = if n > 0 {
            core::slice::from_raw_parts(preds, n)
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
        let res = sift_rs_eng_zone_tests_net(
            opt_slice(kinds.as_ptr(), npred.max(0) as usize),
            opt_slice(leaves.as_ptr(), npred.max(0) as usize),
            npred,
            Some(cube_zone_verdict_cb),
            (&raw mut ctx).cast(),
        );
        if let Some(e) = ctx.err {
            return Err(e);
        }
        *out_res = res;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_zone_tests_keep_except(
    preds: &[SiftF1PredC],

    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    out_keep: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut keep = false;
        for p in preds {
            if p.kind == SF1P_NULL {
                let k = host_out(false, |output, err| {
                    sift_cpg_f1rd_unit_keeps_except(rd, src.cast(), unit, p.leaf, output, err)
                })?;
                if k {
                    keep = true;
                    break;
                }
            }
        }
        *out_keep = keep;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_rollup_coverage(
    sink: *const c_void,
    pa: *const c_void,
    index: *mut HostRel,
    out_cov: &mut f64,
) -> Result<(), SiftError> {
    unsafe {
        *out_cov = 0.0;
        let s = &*sink.cast::<SiftF1UnitSinkC>();
        let c = &*s.arg.cast::<CubeState>();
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
        sift_cpg_f1_preagg_rollups(pa, rds.as_mut_ptr(), &mut nr);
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
        let holds = sift_rs_eng_rollup_covers(
            &rds[..nr.max(0) as usize],
            c.need.all,
            &nml[..c.need.nmeas.max(0) as usize],
            &nmm[..c.need.nmeas.max(0) as usize],
            &ql,
        );
        if !holds {
            return Ok(());
        }
        let mut ratio = 0.0;
        (sift_cpg_f1_pre_stats_ratio(index, &mut ratio))?;
        *out_cov = ratio;
        Ok(())
    }
}
