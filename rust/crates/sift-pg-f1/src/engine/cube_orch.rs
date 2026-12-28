use crate::abi::src::SiftVecC;
use crate::abi::ws::SiftSrcUnitC;
use crate::common::host_out;
use crate::consts::SIFT_SRC_CAL;
use crate::engine::cube_abi::*;
use crate::engine::cube_sinks::{
    CubeVerdictCtx, RollupState, cube_zone_verdict_cb, hist_merge_dist, presence_merge_dist,
};
use crate::engine::preagg_eval::{
    SiftCubeAggMetaC, SiftRsEngCubeBindHistArgs, SiftRsEngCubeUnitVerdictArgs,
    sift_rs_eng_cube_bind_hist, sift_rs_eng_cube_seg_leaf, sift_rs_eng_cube_unit_verdict,
};
use crate::engine::preagg_orch::{
    AggAccC, CubeAggFlatC, SiftF1PredC, SiftRsEngCubeFoldLoopArgs, SiftSrcHistC, SiftStrViewC,
    sift_rs_eng_cube_cal_keep, sift_rs_eng_cube_fold_loop, sift_rs_eng_cube_global_acc,
    sift_rs_f1_pred_passes,
};
use crate::engine::{SF1V_NONE, SF1V_SOME, SIFT_CAL_DAY};
use crate::leaf::helpers::create_context;
pub(crate) use crate::pagg::types::SIFT_PAGG_CAL_GROUPS;
use crate::pg::mcxt::host_mcxt_reset;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::{
    SAGG_AVG, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM, SIFT_VEC_LEN,
    SIFT_VEC_WORDS, SVEC_I64, SVEC_STRVIEW,
};
use sift_abi::pg::{DATEOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
const SF1P_NOTNULL: c_int = 1;
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct CubeState {
    sink: SiftF1UnitSinkC,
    group: *mut c_void,
    stats: *mut c_void,
    pub(super) nkeys: usize,
    pub(super) key_leaf: [c_int; CUBE_KEYS],
    key_text: [bool; CUBE_KEYS],
    cal_key: *mut c_void,
    pub(super) rollup: Option<RollupState>,
    dist_leaf: c_int,
    dist_agg: c_int,
    one_dist: bool,
    pub(super) hist_leaf: c_int,
    hist_text: bool,
    by_group: bool,
    filtered: bool,
    cal_type: u32,
    cell_keep: Vec<bool>,
    aggs: Vec<CubeAggFlatC>,
    agg_text: Vec<bool>,
    pub(super) preds: Vec<SiftF1PredC>,
    nprune: usize,
    pub(super) need: SiftSrcRollupNeedC,
    ucx: *mut HostMemCtx,
    acc: Vec<AggAccC>,
    kdata: Vec<SiftStrViewC>,
    kvalid: [u64; SIFT_VEC_WORDS],
    kvec: SiftVecC,
    kvp: [*mut SiftVecC; 1],
}
unsafe extern "C" fn cube_group_kept_cb(
    arg: *const c_void,
    h: *const SiftSrcHistC,
    r: u32,
) -> bool {
    unsafe {
        let c = &*arg.cast::<CubeState>();
        c.group_kept(&*h, r)
    }
}
struct CubeFoldCtx {
    c: *mut CubeState,
    h: *const SiftSrcHistC,
    err: Option<SiftError>,
}
unsafe extern "C" fn cfg_kept_cb(cp: *mut c_void, r: u32) -> bool {
    unsafe {
        let x = &*cp.cast::<CubeFoldCtx>();
        (&*x.c).group_kept(&*x.h, r)
    }
}
unsafe extern "C" fn cfg_put_cb(cp: *mut c_void, r: u32, row: c_int) {
    unsafe {
        let x = &*cp.cast::<CubeFoldCtx>();
        (&mut *x.c).put_key(&*x.h, r, row);
    }
}
unsafe extern "C" fn cfg_flush_cb(cp: *mut c_void, n: u16) {
    unsafe {
        let x = &mut *cp.cast::<CubeFoldCtx>();
        if x.err.is_some() {
            return;
        }
        let c = &mut *x.c;
        let keys = match c.hist_keys(n) {
            Ok(k) => k,
            Err(e) => {
                x.err = Some(e);
                return;
            }
        };
        if let Err(e) = sift_pg_base::host_result!(sift_cpg_f1_agg_merge_cells(
            c.group,
            keys,
            c.acc.as_ptr(),
            n
        )) {
            x.err = Some(e);
            return;
        }
        c.reset_kvec((*x.h).has_null);
    }
}
unsafe extern "C" fn cfr_kept_cb(cp: *mut c_void, t: u32) -> bool {
    unsafe {
        let x = &*cp.cast::<CubeFoldCtx>();
        let c = &*x.c;
        c.rollup.as_ref().is_some_and(|ru| ru.kept(t))
    }
}
unsafe extern "C" fn cfr_put_cb(cp: *mut c_void, t: u32, row: c_int) {
    unsafe {
        let x = &*cp.cast::<CubeFoldCtx>();
        let c = &mut *x.c;
        if let Some(ru) = c.rollup.as_mut() {
            ru.put(t, row);
        }
    }
}
unsafe extern "C" fn cfr_flush_cb(cp: *mut c_void, n: u16) {
    unsafe {
        let x = &mut *cp.cast::<CubeFoldCtx>();
        if x.err.is_some() {
            return;
        }
        let c = &mut *x.c;
        let keys = if c.nkeys > 0 {
            c.rollup.as_mut().map_or(ptr::null(), |ru| ru.keys(n))
        } else {
            ptr::null()
        };
        if let Err(e) = sift_pg_base::host_result!(sift_cpg_f1_agg_merge_cells(
            c.group,
            keys,
            c.acc.as_ptr(),
            n
        )) {
            x.err = Some(e);
        }
    }
}
impl CubeState {
    fn group_kept(&self, h: &SiftSrcHistC, r: u32) -> bool {
        if h.grain > 0 {
            return self.cell_keep.get(r as usize).copied().unwrap_or(false);
        }
        let cbs = sift_f1_pred_cbs_ptr();
        for p in &self.preds {
            if p.leaf == self.hist_leaf && !unsafe { sift_rs_f1_pred_passes(&*p, h, r, &*cbs) } {
                return false;
            }
        }
        true
    }
    fn unit_verdict(
        &mut self,
        rd: *const c_void,
        src: *mut u8,
        unit: *const SiftSrcUnitC,
        except: &mut c_int,
        alone: &mut bool,
    ) -> Result<c_int, SiftError> {
        let kinds: Vec<c_int> = self.preds.iter().map(|p| p.kind).collect();
        let leaves: Vec<c_int> = self.preds.iter().map(|p| p.leaf).collect();
        let mut ctx = CubeVerdictCtx {
            preds: self.preds.as_ptr(),
            rd,
            src: src.cast(),
            unit,
            err: None,
        };
        let v = unsafe {
            sift_rs_eng_cube_unit_verdict(SiftRsEngCubeUnitVerdictArgs {
                kinds: opt_slice(kinds.as_ptr(), (self.preds.len() as c_int).max(0) as usize),
                leaves: opt_slice(leaves.as_ptr(), (self.preds.len() as c_int).max(0) as usize),
                n: self.preds.len() as c_int,
                hist_leaf: self.hist_leaf,
                verdict_cb: Some(cube_zone_verdict_cb),
                arg: (&raw mut ctx).cast(),
                except_out: except,
                alone_out: alone,
                by_group_out: &mut self.by_group,
            })
        };
        if let Some(e) = ctx.err {
            return Err(e);
        }
        Ok(v)
    }
    fn global_acc(
        &self,
        rd: *const c_void,
        src: *mut u8,
        unit: &SiftSrcUnitC,
        g: &CubeAggFlatC,
        out: &mut AggAccC,
    ) -> Result<bool, SiftError> {
        *out = AggAccC::default();
        let kind = g.kind as u32;
        if kind == SAGG_COUNT_STAR {
            out.n = i64::from(unit.nrow);
            return Ok(true);
        }
        if kind == SAGG_COUNT_DISTINCT {
            return Ok(true);
        }
        if g.sketch {
            let mut blob = ptr::null();
            let ok = host_out(false, |output, err| unsafe {
                sift_cpg_f1rd_unit_hll(rd, src.cast(), unit, g.leaf, &mut blob, output, err)
            })?;
            if !ok {
                return Ok(false);
            }
            unsafe { host_result!(sift_cpg_f1_agg_sketch_acc(blob, self.ucx, out)) }?;
            return Ok(true);
        }
        let mut z = zero_unit_agg();
        let ok = host_out(false, |output, err| unsafe {
            sift_cpg_f1rd_unit_agg(rd, src.cast(), unit, g.leaf, &mut z, output, err)
        })?;
        if !ok {
            return Ok(false);
        }
        Ok(unsafe { sift_rs_eng_cube_global_acc(g, &z, i64::from(unit.nrow), out) })
    }
    fn dist_values(
        &self,
        rd: *const c_void,
        src: *mut u8,
        unit: *const SiftSrcUnitC,
        j: usize,
        h: &mut SiftSrcHistC,
        p: &mut SiftSrcPresenceC,
    ) -> Result<bool, SiftError> {
        let leaf = self.aggs[j].leaf;
        let is_text = self.agg_text[j];
        let empty_need = SiftSrcRollupNeedC::default();
        let ok = host_out(false, |output, err| unsafe {
            sift_cpg_f1rd_unit_hist(SiftCpgF1rdUnitHistArgs {
                rd,
                src: src.cast(),
                u: unit,
                dim: leaf,
                need: &empty_need,
                h,
                out: output,
                eb: err,
            })
        })?;
        if ok {
            return Ok(!is_text || !h.dict.is_null());
        }
        h.ngroups = 0;
        if is_text {
            return Ok(false);
        }
        host_out(false, |output, err| unsafe {
            sift_cpg_f1rd_unit_presence(rd, src.cast(), unit, leaf, p, output, err)
        })
    }
    fn fold_dists(
        &mut self,
        rd: *const c_void,
        src: *mut u8,
        unit: *const SiftSrcUnitC,
        do_merge: bool,
    ) -> Result<bool, SiftError> {
        for j in 0..self.aggs.len() {
            if self.aggs[j].kind as u32 != SAGG_COUNT_DISTINCT {
                continue;
            }
            let mut h = zero_hist();
            let mut p = SiftSrcPresenceC::default();
            if !self.dist_values(rd, src, unit, j, &mut h, &mut p)? {
                return Ok(false);
            }
            if do_merge && h.ngroups > 0 {
                let buf = self.kdata.as_mut_ptr().cast();
                hist_merge_dist(
                    self.group,
                    j as c_int,
                    &h,
                    self.agg_text[j],
                    buf,
                    None,
                    ptr::null(),
                )?;
            } else if do_merge {
                let buf = self.kdata.as_mut_ptr().cast();
                presence_merge_dist(self.group, j as c_int, &p, buf)?;
            }
        }
        Ok(true)
    }
    fn fold_global(
        &mut self,
        rd: *const c_void,
        src: *mut u8,
        unit: &SiftSrcUnitC,
    ) -> Result<bool, SiftError> {
        let mut h = zero_hist();
        let mut dummy_p = SiftSrcPresenceC::default();
        if self.by_group
            && (!self.one_dist
                || !self.dist_values(
                    rd,
                    src,
                    unit,
                    self.dist_agg as usize,
                    &mut h,
                    &mut dummy_p,
                )?
                || h.ngroups == 0)
        {
            return Ok(false);
        }
        for j in 0..self.aggs.len() {
            if self.by_group {
                let mut acc = AggAccC::default();
                let kind = self.aggs[j].kind as u32;
                if kind == SAGG_COUNT_STAR {
                    for r in 0..h.ngroups {
                        if self.group_kept(&h, r) {
                            acc.n += i64::from(unsafe { *h.count.add(r as usize) });
                        }
                    }
                } else if kind != SAGG_COUNT_DISTINCT {
                    return Ok(false);
                }
                self.acc[j] = acc;
            } else {
                let g = self.aggs[j];
                let mut acc = AggAccC::default();
                if !self.global_acc(rd, src, unit, &g, &mut acc)? {
                    return Ok(false);
                }
                self.acc[j] = acc;
            }
        }
        if !self.by_group && !self.fold_dists(rd, src, unit, false)? {
            return Ok(false);
        }
        unsafe {
            sift_pg_base::host_result!(sift_cpg_f1_agg_merge_cells(
                self.group,
                ptr::null(),
                self.acc.as_ptr(),
                1
            ))
        }?;
        if self.by_group {
            let self_ptr = (self as *const CubeState).cast();
            for j in 0..self.aggs.len() {
                if self.aggs[j].kind as u32 == SAGG_COUNT_DISTINCT {
                    let buf = self.kdata.as_mut_ptr().cast();
                    hist_merge_dist(
                        self.group,
                        j as c_int,
                        &h,
                        self.agg_text[j],
                        buf,
                        Some(cube_group_kept_cb),
                        self_ptr,
                    )?;
                }
            }
            return Ok(true);
        }
        self.fold_dists(rd, src, unit, true)
    }
    fn bind_hist(&mut self, h: &SiftSrcHistC) -> bool {
        let metas: Vec<SiftCubeAggMetaC> = self
            .aggs
            .iter()
            .map(|a| SiftCubeAggMetaC {
                kind: a.kind,
                leaf: a.leaf,
                is_float: a.is_float,
                linear: a.linear,
                sketch: a.sketch,
            })
            .collect();
        let mut slots = vec![-1_i32; self.aggs.len().max(1)];
        let mut hs = [false; SIFT_SRC_MAX_MEAS];
        let mut hsf = [false; SIFT_SRC_MAX_MEAS];
        let mut hmm = [false; SIFT_SRC_MAX_MEAS];
        for m in 0..(h.nmeas.max(0) as usize) {
            hs[m] = !h.sum[m].is_null();
            hsf[m] = !h.sumf[m].is_null();
            hmm[m] = !h.min[m].is_null() && !h.max[m].is_null();
        }
        let ok = unsafe {
            sift_rs_eng_cube_bind_hist(SiftRsEngCubeBindHistArgs {
                aggs: opt_slice(metas.as_ptr(), (self.aggs.len() as c_int).max(0) as usize),
                naggs: self.aggs.len() as c_int,
                key_leaf0: self.key_leaf[0],
                hist_leaf: self.hist_leaf,
                hist_meas: opt_slice(h.meas.as_ptr(), h.nmeas.max(0) as usize),
                has_sum: opt_slice(hs.as_ptr(), h.nmeas.max(0) as usize),
                has_sumf: opt_slice(hsf.as_ptr(), h.nmeas.max(0) as usize),
                has_minmax: opt_slice(hmm.as_ptr(), h.nmeas.max(0) as usize),
                nmeas: h.nmeas,
                slots_out: slots.as_mut_ptr(),
            })
        };
        if ok {
            for (j, a) in self.aggs.iter_mut().enumerate() {
                a.slot = slots[j];
            }
        }
        ok
    }
    fn reset_kvec(&mut self, has_null: bool) {
        self.kvalid.fill(0);
        let mut v = zero_vec();
        v.data = self.kdata.as_mut_ptr().cast();
        v.dense = true;
        v.r#type = if self.key_text[0] {
            SVEC_STRVIEW as c_int
        } else {
            SVEC_I64 as c_int
        };
        v.all_valid = !has_null;
        v.valid = if has_null {
            self.kvalid.as_mut_ptr()
        } else {
            ptr::null_mut()
        };
        self.kvec = v;
        self.kvp[0] = &mut self.kvec;
    }
    fn put_key(&mut self, h: &SiftSrcHistC, r: u32, row: c_int) {
        unsafe {
            let is_null = h.has_null && r == h.ngroups.saturating_sub(1);
            if !self.cal_key.is_null() {
                sift_cpg_f1_cal_key_put(self.cal_key.cast(), h, r, row);
                return;
            }
            let ru = row as usize;
            if !is_null {
                self.kvalid[ru >> 6] |= 1u64 << (ru & 63);
            }
            if self.key_text[0] {
                let sv = if is_null {
                    SiftStrViewC::default()
                } else {
                    let d = &*h.dict;
                    let code = (*h.key.add(r as usize)) as usize;
                    let (off0, off1) = (*d.off.add(code), *d.off.add(code + 1));
                    SiftStrViewC::make(d.bytes.cast::<u8>().add(off0 as usize), off1 - off0)
                };
                self.kdata[ru] = sv;
            } else {
                let val = if is_null { 0 } else { *h.key.add(r as usize) };
                *self.kdata.as_mut_ptr().cast::<i64>().add(ru) = val;
            }
        }
    }
    fn hist_keys(&mut self, n: u16) -> Result<*const *mut SiftVecC, SiftError> {
        if self.nkeys == 0 {
            return Ok(ptr::null());
        }
        self.kvec.len = n;
        self.kvp[0] = &mut self.kvec;
        if !self.cal_key.is_null() {
            let mut v = ptr::null_mut();
            unsafe { sift_cpg_f1_cal_key_vec(self.cal_key.cast(), c_int::from(n), &mut v) }?;
            self.kvp[0] = v;
        }
        Ok(self.kvp.as_ptr())
    }
    fn run_fold(
        &mut self,
        h: &SiftSrcHistC,
        kept_cb: Option<unsafe extern "C" fn(*mut c_void, u32) -> bool>,
        put_cb: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)>,
        flush_cb: unsafe extern "C" fn(*mut c_void, u16),
    ) -> Result<bool, SiftError> {
        let mut ctx = CubeFoldCtx {
            c: self as *mut CubeState,
            h: h as *const SiftSrcHistC,
            err: None,
        };
        let ok = unsafe {
            sift_rs_eng_cube_fold_loop(SiftRsEngCubeFoldLoopArgs {
                aggs: self.aggs.as_ptr(),
                naggs: self.aggs.len() as c_int,
                h,
                cbs: sift_f1_pred_cbs_ptr(),
                acc: self.acc.as_mut_ptr(),
                vec_len: SIFT_VEC_LEN as u32,
                kept_cb,
                put_key_cb: put_cb,
                flush_cb,
                ctx: (&raw mut ctx).cast(),
            })
        };
        if let Some(e) = ctx.err {
            return Err(e);
        }
        Ok(ok)
    }
    fn fold_groups(&mut self, h: &SiftSrcHistC) -> Result<bool, SiftError> {
        if (self.hist_text && h.dict.is_null()) || !self.bind_hist(h) {
            return Ok(false);
        }
        self.reset_kvec(h.has_null);
        let kept_cb: Option<unsafe extern "C" fn(*mut c_void, u32) -> bool> = if self.by_group {
            Some(cfg_kept_cb)
        } else {
            None
        };
        let put_cb: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)> = if self.nkeys > 0 {
            Some(cfg_put_cb)
        } else {
            None
        };
        if !self.run_fold(h, kept_cb, put_cb, cfg_flush_cb)? {
            return Ok(false);
        }
        let self_ptr = (self as *const CubeState).cast();
        let keep_fn = if self.by_group {
            Some(
                cube_group_kept_cb
                    as unsafe extern "C" fn(*const c_void, *const SiftSrcHistC, u32) -> bool,
            )
        } else {
            None
        };
        for j in 0..self.aggs.len() {
            if self.aggs[j].kind as u32 == SAGG_COUNT_DISTINCT {
                let buf = self.kdata.as_mut_ptr().cast();
                hist_merge_dist(
                    self.group,
                    j as c_int,
                    h,
                    self.key_text[0],
                    buf,
                    keep_fn,
                    self_ptr,
                )?;
            }
        }
        Ok(true)
    }
    pub(super) fn fold_seg_hist(&mut self, h: &SiftSrcHistC) -> Result<bool, SiftError> {
        if !unsafe { sift_cpg_f1_agg_takes_cells(self.group) } {
            return Ok(false);
        }
        self.by_group = !self.preds.is_empty();
        self.fold_groups(h)
    }
    fn fold_hist(
        &mut self,
        rd: *const c_void,
        src: *mut u8,
        unit: *const SiftSrcUnitC,
    ) -> Result<bool, SiftError> {
        let mut h = zero_hist();
        let mut ok = host_out(false, |output, err| unsafe {
            sift_cpg_f1rd_unit_hist(SiftCpgF1rdUnitHistArgs {
                rd,
                src: src.cast(),
                u: unit,
                dim: self.hist_leaf,
                need: &self.need,
                h: &mut h,
                out: output,
                eb: err,
            })
        })?;
        if !ok && self.cal_type != 0 {
            let cok = host_out(false, |output, err| unsafe {
                sift_cpg_f1rd_unit_hist(SiftCpgF1rdUnitHistArgs {
                    rd,
                    src: src.cast(),
                    u: unit,
                    dim: SIFT_SRC_CAL + self.hist_leaf,
                    need: &self.need,
                    h: &mut h,
                    out: output,
                    eb: err,
                })
            })?;
            if cok {
                let kfit = if !self.cal_key.is_null() {
                    unsafe { sift_cpg_f1_cal_key_fits(self.cal_key.cast(), &h) }
                } else {
                    self.nkeys == 0 || h.grain == SIFT_CAL_DAY
                };
                ok = kfit
                    && unsafe {
                        sift_rs_eng_cube_cal_keep(
                            &h,
                            self.preds.as_ptr(),
                            self.preds.len() as c_int,
                            self.hist_leaf,
                            self.cal_type,
                            sift_f1_pred_cbs_ptr(),
                            self.cell_keep.as_mut_ptr(),
                        )
                    };
            }
        }
        if !ok {
            return Ok(false);
        }
        self.fold_groups(&h)
    }
    fn fold_rollup(
        &mut self,
        rd: *const c_void,
        src: *mut u8,
        unit: *const SiftSrcUnitC,
    ) -> Result<bool, SiftError> {
        let mut h = zero_hist();
        let read_ok = match self.rollup.as_mut() {
            Some(ru) => ru.read(rd, src.cast(), unit, &mut h)?,
            None => return Ok(false),
        };
        if !read_ok || !self.bind_hist(&h) {
            return Ok(false);
        }
        self.run_fold(&h, Some(cfr_kept_cb), Some(cfr_put_cb), cfr_flush_cb)
    }
    fn fold_unit(
        &mut self,
        rd: *const c_void,
        src: *mut u8,
        unit: &SiftSrcUnitC,
        live: &SiftSrcUnitC,
    ) -> Result<bool, SiftError> {
        unsafe { host_mcxt_reset(self.ucx) }?;
        for i in self.nprune..self.preds.len() {
            let mut z = zero_unit_agg();
            let ok = host_out(false, |output, err| unsafe {
                sift_cpg_f1rd_unit_agg(
                    rd,
                    src.cast(),
                    live,
                    self.preds[i].leaf,
                    &mut z,
                    output,
                    err,
                )
            })?;
            if !ok || z.nvals != i64::from(live.nrow) || z.overflow {
                return Ok(false);
            }
        }
        let mut except: c_int = -1;
        let mut alone = false;
        let v = self.unit_verdict(rd, src, live, &mut except, &mut alone)?;
        let nsu = u64::from(unit.nsu.max(1));
        if v == SF1V_NONE {
            unsafe { sift_cpg_f1_stats_add(self.stats.cast(), nsu, 0, 0, 0, 0, 0) };
            return Ok(true);
        }
        let mut net_add = 0u64;
        let done = if self.nkeys > 1 {
            self.fold_rollup(rd, src, live)?
        } else if v == SF1V_SOME {
            let mut d = self.fold_rollup(rd, src, live)?;
            if !d && alone && self.dist_leaf < 0 && except >= 0 {
                let ex_ok = host_out(false, |output, err| unsafe {
                    sift_cpg_f1rd_unit_except(rd, src.cast(), live, except, output, err)
                })?;
                if ex_ok {
                    d = self.fold_hist(rd, src, live)?;
                    host_out(false, |output, err| unsafe {
                        sift_cpg_f1rd_unit_except(rd, src.cast(), live, -1, output, err)
                    })?;
                    net_add = u64::from(d);
                }
            }
            d
        } else {
            let first =
                if self.nkeys == 0 && !self.filtered && (self.dist_leaf >= 0 || !self.by_group) {
                    self.fold_global(rd, src, live)?
                } else {
                    self.fold_hist(rd, src, live)?
                };
            first || self.fold_rollup(rd, src, live)?
        };
        unsafe {
            sift_cpg_f1_stats_add(
                self.stats.cast(),
                0,
                if done { nsu } else { 0 },
                u64::from(done && unit.nsu > 0),
                u64::from(done && live.nrow < unit.nrow),
                net_add,
                0,
            );
        }
        Ok(done)
    }
    pub(super) fn offer(
        &mut self,
        rd: *const c_void,
        src: *mut u8,
        unit: &SiftSrcUnitC,
    ) -> Result<bool, SiftError> {
        let mut live = *unit;
        let mut done = false;
        if unsafe { sift_cpg_f1_agg_takes_cells(self.group) } {
            let nrows: c_int = host_out(-1, |output, err| unsafe {
                sift_cpg_f1rd_unit_rows(rd, src.cast(), unit, output, err)
            })?;
            live.nrow = nrows;
            if live.nrow >= 0 {
                done = self.fold_unit(rd, src, unit, &live)?;
            }
        }
        if !done {
            let mut ke = false;
            for p in &self.preds {
                if p.kind == SF1P_NULL {
                    let keeps = host_out(false, |output, err| unsafe {
                        sift_cpg_f1rd_unit_keeps_except(rd, src.cast(), unit, p.leaf, output, err)
                    })?;
                    if keeps {
                        ke = true;
                        break;
                    }
                }
            }
            if ke {
                unsafe { sift_cpg_f1_stats_add(self.stats.cast(), 0, 0, 0, 0, 0, 1) };
            }
        }
        Ok(done)
    }
}
pub(crate) unsafe fn sift_rs_f1_cube_begin(
    a: *const c_void,
    scan: *const sift_abi::HostIndexScan,
    cx: *mut HostMemCtx,
    out_sink: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        *out_sink = ptr::null_mut();
        let mut bi = CubeBindInC {
            group: ptr::null_mut(),
            stats: ptr::null_mut(),
            cal_key: ptr::null_mut(),
            nkeys: 0,
            key_leaf: [-1, -1],
            key_text: [false; CUBE_KEYS],
            filtered: false,
            one_dist: false,
            dist_leaf: -1,
            dist_agg: 0,
            naggs: 0,
            aggs: ptr::null(),
            agg_text: ptr::null(),
            npred: 0,
            nprune: 0,
            preds: ptr::null(),
            hist_text: false,
            hist_typid: 0,
            offer_tramp: dummy_offer,
        };
        let mut ok = false;
        sift_cpg_f1_cube_extract(a.cast(), scan.cast(), cx, &mut bi, &mut ok)?;
        if !ok {
            return Ok(());
        }
        let nkeys = bi.nkeys.max(0) as usize;
        let naggs = bi.naggs.max(0) as usize;
        let npred = bi.npred.max(0) as usize;
        let aggs = copy_slice(bi.aggs, naggs);
        let agg_text = copy_slice(bi.agg_text, naggs);
        let preds = copy_slice(bi.preds, npred);
        let mut need = SiftSrcRollupNeedC::default();
        for g in &aggs {
            let kind = g.kind as u32;
            if g.sketch || kind == SAGG_COUNT_DISTINCT {
                continue;
            }
            if g.leaf >= 0 && g.leaf != bi.key_leaf[0] {
                let mut m = 0usize;
                let nm = need.nmeas.max(0) as usize;
                while m < nm && need.meas[m].leaf != g.leaf {
                    m += 1;
                }
                if m == SIFT_SRC_MAX_MEAS {
                    return Ok(());
                }
                need.meas[m].leaf = g.leaf;
                need.meas[m].sums |= kind == SAGG_SUM || kind == SAGG_AVG;
                need.meas[m].minmax |= kind == SAGG_MIN || kind == SAGG_MAX || g.linear;
                need.nmeas = need.nmeas.max((m + 1) as c_int);
            }
        }
        let ffl = aggs.iter().find(|g| g.nf > 0).map_or(-1, |g| (*g.f).leaf);
        let ftl = preds
            .iter()
            .find(|p| p.kind != SF1P_NULL && p.kind != SF1P_NOTNULL)
            .map_or_else(|| preds.first().map_or(-1, |p| p.leaf), |p| p.leaf);
        let hist_leaf = if nkeys > 0 {
            bi.key_leaf[0]
        } else if bi.dist_leaf >= 0 {
            bi.dist_leaf
        } else if bi.filtered {
            ffl
        } else if !preds.is_empty() {
            ftl
        } else {
            -1
        };
        let mut typid: u32 = 0;
        let mut hist_text = false;
        if hist_leaf >= 0 {
            sift_cpg_f1_leaf_typid_text(a.cast(), hist_leaf, &mut typid, &mut hist_text);
        }
        let cal_ok = hist_leaf >= 0
            && hist_leaf < SIFT_SRC_CAL
            && bi.dist_leaf < 0
            && !bi.filtered
            && (!bi.cal_key.is_null()
                || if nkeys > 0 {
                    typid == DATEOID
                } else {
                    !preds.is_empty()
                        && (typid == DATEOID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID)
                });
        let (cal_type, cell_keep) = if cal_ok {
            (typid, vec![false; SIFT_PAGG_CAL_GROUPS as usize + 1])
        } else {
            (0, Vec::new())
        };
        let rollup = if !bi.filtered && bi.dist_leaf < 0 && bi.cal_key.is_null() {
            let agg_key = aggs.iter().any(|g| bi.key_leaf[..nkeys].contains(&g.leaf));
            if agg_key {
                None
            } else {
                RollupState::open(&bi.key_leaf, &bi.key_text, nkeys, &preds, &need)
            }
        } else {
            None
        };
        let mut fok = !(bi.filtered && nkeys == 0 && bi.dist_leaf >= 0);
        for g in &aggs {
            if !fok {
                break;
            }
            for i in 0..(g.nf.max(0) as usize) {
                if (*g.f.add(i)).leaf != hist_leaf {
                    fok = false;
                    break;
                }
            }
        }
        if !fok || (nkeys >= 2 && rollup.is_none()) {
            return Ok(());
        }
        let ucx = create_context(cx, c"sift f1 cube sketches", false)?;
        let state = CubeState {
            sink: SiftF1UnitSinkC {
                offer: Some(bi.offer_tramp),
                arg: ptr::null_mut(),
            },
            group: bi.group,
            stats: bi.stats,
            nkeys,
            key_leaf: bi.key_leaf,
            key_text: bi.key_text,
            cal_key: bi.cal_key,
            rollup,
            dist_leaf: bi.dist_leaf,
            dist_agg: bi.dist_agg,
            one_dist: bi.one_dist,
            hist_leaf,
            hist_text,
            by_group: false,
            filtered: bi.filtered,
            cal_type,
            cell_keep,
            aggs,
            agg_text,
            preds,
            nprune: bi.nprune.max(0) as usize,
            need,
            ucx,
            acc: vec![AggAccC::default(); SIFT_VEC_LEN * naggs.max(1)],
            kdata: vec![SiftStrViewC::default(); SIFT_VEC_LEN + 4],
            kvalid: [0; SIFT_VEC_WORDS],
            kvec: zero_vec(),
            kvp: [ptr::null_mut()],
        };
        let raw = register_box(cx, state)?;
        (*raw).sink.arg = raw.cast();
        *out_sink = raw.cast();
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_cube_offer(
    arg: *mut CubeState,
    rd: *const c_void,
    src: *mut u8,
    unit: *const SiftSrcUnitC,
    out_done: *mut bool,
) -> Result<(), SiftError> {
    let c = unsafe { &mut *arg.cast::<CubeState>() };
    let done = c.offer(rd, src, unsafe { &*unit })?;
    unsafe { *out_done = done };
    Ok(())
}
pub(crate) unsafe fn sift_rs_f1_cube_set_group(sink: *mut SiftF1UnitSinkC, g: *mut c_void) {
    let s = unsafe { &*sink.cast::<SiftF1UnitSinkC>() };
    unsafe { (*s.arg.cast::<CubeState>()).group = g };
}
pub(crate) unsafe fn sift_rs_f1_cube_seg_leaf(sink: *const SiftF1UnitSinkC) -> c_int {
    let s = unsafe { &*sink.cast::<SiftF1UnitSinkC>() };
    let c = unsafe { &*s.arg.cast::<CubeState>() };
    let pl: Vec<c_int> = c.preds.iter().map(|p| p.leaf).collect();
    {
        sift_rs_eng_cube_seg_leaf(
            c.hist_leaf,
            c.hist_text,
            c.nkeys as c_int,
            !c.cal_key.is_null(),
            c.dist_leaf,
            &pl,
        )
    }
}
