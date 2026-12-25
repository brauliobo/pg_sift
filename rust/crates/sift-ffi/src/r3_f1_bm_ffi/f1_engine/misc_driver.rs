//! Rust orchestration for Format 1 engine misc drivers:
//! `HybScan`, `HybFold`, `scope_key_members`, `SiftF1Src` heap/type/key/text/vet/bridge loops,
//! and `SIFT_TESTING` SQL harnesses (`sift_test_f1_{ops,topn,unnest,match}`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::agg::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_DATUM, SVEC_F64,
    SVEC_STRVIEW,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_mcxt_create, sift_cpg_mcxt_switch, sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset,
};
use crate::r3_f1_bm_ffi::f1_engine::cube_abi::zero_vec;
use crate::r3_f1_bm_ffi::f1_engine::misc_orch::{
    sift_rs_eng_hyb_fold_mask, sift_rs_eng_hyb_unpack_vec, sift_rs_eng_isnull_to_valid,
};
use crate::r3_f1_bm_ffi::f1_engine::preagg_orch::SiftStrViewC;
use crate::r3_f1_ws_ffi::abi_src::SiftVecC;

const SIFT_AGG_MAX_COLS: usize = 256;
const SIFT_AGG_SCORE_ATTNO: c_int = -1;

/// C-ABI mirror of `ColView` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColViewC {
    pub kind: c_int,
    pub _pad0: c_int,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub keyp: *const bool,
    pub xpay: *const *const c_char,
    pub xplen: *const u32,
    pub dcode: *const u32,
    pub dict: *const c_void,
}

impl Default for ColViewC {
    fn default() -> Self {
        Self {
            kind: 0,
            _pad0: 0,
            i: ptr::null(),
            f: ptr::null(),
            s: ptr::null(),
            slen: ptr::null(),
            isnull: ptr::null(),
            tag: ptr::null(),
            keyp: ptr::null(),
            xpay: ptr::null(),
            xplen: ptr::null(),
            dcode: ptr::null(),
            dict: ptr::null(),
        }
    }
}

/// C-ABI mirror of `SiftAggFoldCol` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftAggFoldColC {
    pub attno: c_int,
    pub leaf: c_int,
    pub cls: c_int,
    pub scale: c_int,
}

/// C-ABI mirror of `SiftHybridBatch` (`src/agg/hybrid/hybrid.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftHybridBatchC {
    pub tid: *const u64,
    pub live: *const u64,
    pub score: *const f32,
    pub maybe: *const u64,
    pub n: c_int,
    pub part_slot: u16,
    pub _pad0: u16,
    pub local_g: u32,
    pub exact_vis: bool,
    pub _pad1: [u8; 3],
    pub vm_trusted: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub vm_arg: *mut c_void,
    pub cols: *const c_void,
    pub sel: *const c_void,
}

/// C-ABI mirror of `SiftScopePair` (`src/col/scope/scope.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopePairC {
    pub member: i64,
    pub key: i64,
}

/// C-ABI mirror of `SiftScopeMembers` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeMembersC {
    pub n: u32,
    pub _pad: u32,
    pub member: *mut usize,
    pub nkeys: *mut u32,
}

/// Flat descriptor extracted from PG for `HybScan`.
#[repr(C)]
#[derive(Debug)]
pub struct HybScanSetupC {
    pub src: *mut c_void,
    pub rel_handle: *mut c_void,
    pub bridge: *const c_void,
    pub hot: *const c_void,
    pub heap_decides: bool,
    pub _pad: [u8; 3],
    pub ncols: c_int,
    pub nviews: c_int,
    pub col_leaf: [c_int; SIFT_AGG_MAX_COLS],
    pub col_slot: [c_int; SIFT_AGG_MAX_COLS],
}

/// Flat descriptor extracted from PG for `HybFold`.
#[repr(C)]
#[derive(Debug)]
pub struct HybFoldSetupC {
    pub fold: *mut c_void,
    pub ncols: c_int,
    pub npub: c_int,
    pub attno: [c_int; SIFT_AGG_MAX_COLS],
    pub leaf: [c_int; SIFT_AGG_MAX_COLS],
    pub scale: [c_int; SIFT_AGG_MAX_COLS],
    pub vtype: [c_int; SIFT_AGG_MAX_COLS],
    pub typid: [u32; SIFT_AGG_MAX_COLS],
    pub pub_cols: [SiftAggFoldColC; SIFT_AGG_MAX_COLS],
}

unsafe extern "C" {
    fn sift_cpg_hyb_setup(
        s: *const c_void,
        cx: *mut HostMemCtx,
        out: *mut HybScanSetupC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_hyb_teardown(
        src: *mut c_void,
        rel_handle: *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_hyb_next(
        src: *mut c_void,
        n_out: *mut c_int,
        mask_out: *mut *const u64,
        tag_out: *mut *const u64,
        cols_out: *mut *const SiftVecC,
        has_next: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_hyb_hot_roots(
        hot: *const c_void,
        tag: *const u64,
        n: c_int,
        root: *mut u64,
    ) -> *const u64;
    fn sift_cpg_hyb_bridge_probe(
        bridge: *const c_void,
        tid: *const u64,
        live: *const u64,
        n: c_int,
        kept: *mut u64,
        score: *mut f32,
        out_kept: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_hyb_call_sink(
        sink: *const c_void,
        arg: *mut c_void,
        hb: *const SiftHybridBatchC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_hyb_fold_setup(
        spec: *const c_void,
        g: *mut c_void,
        heap: *mut c_void,
        index: *mut c_void,
        stats: *mut c_void,
        cx: *mut HostMemCtx,
        out: *mut HybFoldSetupC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_hyb_scaled_numeric(
        x: i64,
        scale: c_int,
        out: *mut usize,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_hyb_fold_batch(
        fold: *mut c_void,
        stats: *mut c_void,
        n: c_int,
        vecs: *mut SiftVecC,
        mask: *const u64,
        tags: *const u64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_scope_key_code(
        typid: u32,
        d: usize,
        out: *mut i64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_scope_key_datum(
        typid: u32,
        code: i64,
        out: *mut usize,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_scope_key_pairs(
        heap: *mut c_void,
        rel: *mut c_void,
        ord: c_int,
        snap: *mut c_void,
        codes: *const i64,
        ncodes: c_int,
        pairs_out: *mut *const SiftScopePairC,
        n_out: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_scope_alloc_members(
        n: u32,
        mem_out: *mut *mut usize,
        nk_out: *mut *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_src_fill_heap_rows(
        s: *mut c_void,
        b: *mut c_void,
        docs: bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_src_vet_call(s: *mut c_void, bits: *mut u64, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_cpg_src_bridge_probe(
        s: *mut c_void,
        tag: *const u64,
        live: *const u64,
        n: c_int,
        kept_out: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/* ---- Hybrid Scan ---- */

struct ViewBuf {
    isnull: Vec<bool>,
    s: Vec<*const c_char>,
    slen: Vec<u32>,
    tag: Vec<u8>,
}

/// Rust driver for `f1_hybrid_ops.scan`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_hybrid_scan(
    s: *const c_void,
    sink: *const c_void,
    arg: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        let mut batch_cx: *mut HostMemCtx = ptr::null_mut();
        host_try(|heb| unsafe {
            sift_cpg_mcxt_create(
                ptr::null_mut(),
                c"sift f1 hybrid scan".as_ptr(),
                false,
                &mut cx,
                heb,
            )
        })?;
        host_try(|heb| unsafe {
            sift_cpg_mcxt_create(
                cx,
                c"sift f1 hybrid batch".as_ptr(),
                false,
                &mut batch_cx,
                heb,
            )
        })?;
        let old = unsafe { sift_cpg_mcxt_switch(cx) };
        let res = (|| -> Result<(), SiftError> {
            let mut setup = HybScanSetupC {
                src: ptr::null_mut(),
                rel_handle: ptr::null_mut(),
                bridge: ptr::null(),
                hot: ptr::null(),
                heap_decides: false,
                _pad: [0; 3],
                ncols: 0,
                nviews: 0,
                col_leaf: [0; SIFT_AGG_MAX_COLS],
                col_slot: [-1; SIFT_AGG_MAX_COLS],
            };
            host_try(|heb| unsafe { sift_cpg_hyb_setup(s, cx, &mut setup, heb) })?;
            let ncols = setup.ncols.max(0) as usize;
            let nviews = setup.nviews.max(1) as usize;
            let mut live = [0u64; SIFT_VEC_WORDS];
            let mut kept = [0u64; SIFT_VEC_WORDS];
            let mut score = [0f32; SIFT_VEC_LEN];
            let mut root = [0u64; SIFT_VEC_LEN];
            let mut views = vec![ColViewC::default(); nviews];
            let mut vbufs: Vec<ViewBuf> = (0..ncols)
                .map(|_| ViewBuf {
                    isnull: Vec::new(),
                    s: Vec::new(),
                    slen: Vec::new(),
                    tag: Vec::new(),
                })
                .collect();
            let loop_res = (|| -> Result<(), SiftError> {
                loop {
                    let mut n = 0i32;
                    let mut mask: *const u64 = ptr::null();
                    let mut tag: *const u64 = ptr::null();
                    let mut cols: *const SiftVecC = ptr::null();
                    let mut has_next = false;
                    host_try(|heb| unsafe {
                        sift_cpg_hyb_next(
                            setup.src,
                            &mut n,
                            &mut mask,
                            &mut tag,
                            &mut cols,
                            &mut has_next,
                            heb,
                        )
                    })?;
                    if !has_next {
                        break;
                    }
                    let nu = n.max(0) as usize;
                    let words = (nu + 63) / 64;
                    let tid =
                        unsafe { sift_cpg_hyb_hot_roots(setup.hot, tag, n, root.as_mut_ptr()) };
                    unsafe { sift_cpg_mcxt_switch(batch_cx) };
                    for w in 0..words {
                        live[w] = if mask.is_null() {
                            u64::MAX
                        } else {
                            unsafe { *mask.add(w) }
                        };
                    }
                    if (nu & 63) != 0 && words > 0 {
                        live[words - 1] &= (1u64 << (nu & 63)) - 1;
                    }
                    let mut pass = true;
                    let mut hb = SiftHybridBatchC {
                        tid,
                        live: live.as_ptr(),
                        score: ptr::null(),
                        maybe: ptr::null(),
                        n,
                        part_slot: 0,
                        _pad0: 0,
                        local_g: 0,
                        exact_vis: true,
                        _pad1: [0; 3],
                        vm_trusted: None,
                        vm_arg: ptr::null_mut(),
                        cols: ptr::null(),
                        sel: ptr::null(),
                    };
                    if !setup.bridge.is_null() {
                        hb.score = score.as_ptr();
                        let mut nk = 0i32;
                        host_try(|heb| unsafe {
                            sift_cpg_hyb_bridge_probe(
                                setup.bridge,
                                tid,
                                live.as_ptr(),
                                n,
                                kept.as_mut_ptr(),
                                score.as_mut_ptr(),
                                &mut nk,
                                heb,
                            )
                        })?;
                        pass = nk > 0;
                        hb.live = kept.as_ptr();
                    }
                    if pass {
                        views.fill(ColViewC::default());
                        if setup.heap_decides {
                            hb.maybe = hb.live;
                        }
                        for i in 0..ncols {
                            let leaf = setup.col_leaf[i] as usize;
                            let slot = setup.col_slot[i];
                            let vb = &mut vbufs[i];
                            if slot >= 0 {
                                let v = unsafe { &*cols.add(slot as usize) };
                                let isnull_ptr = if v.all_valid {
                                    ptr::null_mut()
                                } else {
                                    vb.isnull.resize(nu, false);
                                    vb.isnull.as_mut_ptr()
                                };
                                let (s_ptr, slen_ptr, sv_ptr) = if v.r#type == SVEC_STRVIEW as c_int
                                {
                                    vb.s.resize(nu, ptr::null());
                                    vb.slen.resize(nu, 0);
                                    (
                                        vb.s.as_mut_ptr(),
                                        vb.slen.as_mut_ptr(),
                                        v.data.cast::<SiftStrViewC>().cast_const(),
                                    )
                                } else {
                                    (ptr::null_mut(), ptr::null_mut(), ptr::null())
                                };
                                unsafe {
                                    sift_rs_eng_hyb_unpack_vec(
                                        n, v.valid, isnull_ptr, sv_ptr, s_ptr, slen_ptr,
                                    );
                                }
                                let cv = &mut views[leaf];
                                cv.isnull = isnull_ptr;
                                if v.r#type == SVEC_STRVIEW as c_int {
                                    cv.kind = SIFT_CELL_STR as c_int;
                                    cv.s = s_ptr;
                                    cv.slen = slen_ptr;
                                } else if v.r#type == SVEC_F64 as c_int {
                                    cv.kind = SIFT_CELL_F8 as c_int;
                                    cv.f = v.data.cast();
                                } else {
                                    cv.kind = SIFT_CELL_INT as c_int;
                                    cv.i = v.data.cast();
                                }
                            } else {
                                vb.isnull.clear();
                                vb.isnull.resize(nu, true);
                                vb.tag.clear();
                                vb.tag.resize(nu, 1);
                                views[leaf] = ColViewC {
                                    kind: SIFT_CELL_INT as c_int,
                                    isnull: vb.isnull.as_ptr(),
                                    tag: vb.tag.as_ptr(),
                                    ..ColViewC::default()
                                };
                            }
                        }
                        hb.cols = views.as_ptr().cast();
                        host_try(|heb| unsafe { sift_cpg_hyb_call_sink(sink, arg, &hb, heb) })?;
                    }
                    host_try(|heb| unsafe { sift_host_pg_mcxt_reset(batch_cx, heb) })?;
                    unsafe { sift_cpg_mcxt_switch(cx) };
                }
                Ok(())
            })();
            let td =
                host_try(|heb| unsafe { sift_cpg_hyb_teardown(setup.src, setup.rel_handle, heb) });
            loop_res.and(td)
        })();
        unsafe { sift_cpg_mcxt_switch(old) };
        let del = host_try(|heb| unsafe { sift_host_pg_mcxt_delete(cx, heb) });
        res.and(del)
    })
}

/* ---- Hybrid Fold ---- */

struct HybFoldState {
    cx: *mut HostMemCtx,
    fold: *mut c_void,
    stats: *mut c_void,
    recheck: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    recheck_arg: *mut c_void,
    ncols: usize,
    attno: Vec<c_int>,
    leaf: Vec<c_int>,
    scale: Vec<c_int>,
    pub_cols: Vec<SiftAggFoldColC>,
    data_bufs: Vec<Vec<SiftStrViewC>>,
    valid_bufs: Vec<[u64; SIFT_VEC_WORDS]>,
    vecs: Vec<SiftVecC>,
}

/// Allocates a `HybFoldState` in Rust (`f1_hybrid_ops.fold_begin`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_hyb_fold_begin(
    spec: *const c_void,
    g: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    stats: *mut c_void,
    recheck: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    recheck_arg: *mut c_void,
    out_state: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        host_try(|heb| unsafe {
            sift_cpg_mcxt_create(
                ptr::null_mut(),
                c"sift f1 hybrid fold".as_ptr(),
                false,
                &mut cx,
                heb,
            )
        })?;
        let old = unsafe { sift_cpg_mcxt_switch(cx) };
        let mut setup = HybFoldSetupC {
            fold: ptr::null_mut(),
            ncols: 0,
            npub: 0,
            attno: [0; SIFT_AGG_MAX_COLS],
            leaf: [-1; SIFT_AGG_MAX_COLS],
            scale: [0; SIFT_AGG_MAX_COLS],
            vtype: [0; SIFT_AGG_MAX_COLS],
            typid: [0; SIFT_AGG_MAX_COLS],
            pub_cols: [SiftAggFoldColC::default(); SIFT_AGG_MAX_COLS],
        };
        let res = host_try(|heb| unsafe {
            sift_cpg_hyb_fold_setup(spec, g, heap, index, stats, cx, &mut setup, heb)
        });
        unsafe { sift_cpg_mcxt_switch(old) };
        res?;
        let ncols = setup.ncols.max(0) as usize;
        let npub = setup.npub.max(0) as usize;
        let mut data_bufs: Vec<Vec<SiftStrViewC>> = (0..ncols)
            .map(|_| vec![SiftStrViewC::default(); SIFT_VEC_LEN + 5])
            .collect();
        let mut valid_bufs = vec![[0u64; SIFT_VEC_WORDS]; ncols];
        let mut vecs = Vec::with_capacity(ncols);
        for i in 0..ncols {
            let mut v = zero_vec();
            v.data = data_bufs[i].as_mut_ptr().cast();
            v.valid = valid_bufs[i].as_mut_ptr();
            v.dense = true;
            v.r#type = setup.vtype[i];
            v.typid = setup.typid[i];
            v.scale = setup.scale[i] as i16;
            vecs.push(v);
        }
        let st = Box::new(HybFoldState {
            cx,
            fold: setup.fold,
            stats,
            recheck,
            recheck_arg,
            ncols,
            attno: setup.attno[..ncols].to_vec(),
            leaf: setup.leaf[..ncols].to_vec(),
            scale: setup.scale[..ncols].to_vec(),
            pub_cols: setup.pub_cols[..npub].to_vec(),
            data_bufs,
            valid_bufs,
            vecs,
        });
        unsafe { *out_state = Box::into_raw(st).cast() };
        Ok(())
    })
}

/// Returns published fold columns (`f1_hybrid_ops.fold_cols`).
///
/// # Safety
/// `state` and `n_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_hyb_fold_cols(
    state: *const c_void,
    n_out: *mut c_int,
) -> *const SiftAggFoldColC {
    let st = unsafe { &*state.cast::<HybFoldState>() };
    unsafe { *n_out = st.pub_cols.len() as c_int };
    st.pub_cols.as_ptr()
}

/// Executes `f1_hybrid_ops.fold_batch_scored` in Rust.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_hyb_fold_batch(
    state: *mut c_void,
    tid: *const u64,
    live: *const u64,
    maybe: *const u64,
    views: *const ColViewC,
    score: *const f32,
    total: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let vf = unsafe { &mut *state.cast::<HybFoldState>() };
        let tot = total.max(0) as usize;
        let mut off = 0usize;
        while off < tot {
            let n = SIFT_VEC_LEN.min(tot - off);
            let mut mask = [0u64; SIFT_VEC_WORDS];
            unsafe {
                sift_rs_eng_hyb_fold_mask(
                    off as c_int,
                    n as c_int,
                    live,
                    maybe,
                    tid,
                    vf.recheck,
                    vf.recheck_arg,
                    mask.as_mut_ptr(),
                );
            }
            for i in 0..vf.ncols {
                vf.vecs[i].data = vf.data_bufs[i].as_mut_ptr().cast();
                vf.vecs[i].valid = vf.valid_bufs[i].as_mut_ptr();
                vf.vecs[i].len = n as u16;
                vf.vecs[i].all_valid = true;
                vf.vecs[i].sel = ptr::null_mut();
                if vf.attno[i] == SIFT_AGG_SCORE_ATTNO {
                    let dst = vf.vecs[i].data.cast::<f64>();
                    for r in 0..n {
                        let sv = if score.is_null() {
                            0.0
                        } else {
                            f64::from(unsafe { *score.add(off + r) })
                        };
                        unsafe { *dst.add(r) = sv };
                    }
                    continue;
                }
                let cv = unsafe { &*views.add(vf.leaf[i] as usize) };
                let vt = vf.vecs[i].r#type as u32;
                if vt == SVEC_F64 {
                    let dst = vf.vecs[i].data.cast::<f64>();
                    for r in 0..n {
                        unsafe { *dst.add(r) = *cv.f.add(off + r) };
                    }
                } else if vt == SVEC_STRVIEW {
                    let dst = vf.vecs[i].data.cast::<SiftStrViewC>();
                    for r in 0..n {
                        unsafe {
                            *dst.add(r) = SiftStrViewC::make(
                                (*cv.s.add(off + r)).cast(),
                                *cv.slen.add(off + r),
                            );
                        }
                    }
                } else if vt == SVEC_DATUM {
                    let dst = vf.vecs[i].data.cast::<usize>();
                    for r in 0..n {
                        let is_n = !cv.isnull.is_null() && unsafe { *cv.isnull.add(off + r) };
                        let mut d = 0usize;
                        if !is_n {
                            let x = unsafe { *cv.i.add(off + r) };
                            host_try(|heb| unsafe {
                                sift_cpg_hyb_scaled_numeric(x, vf.scale[i], &mut d, heb)
                            })?;
                        }
                        unsafe { *dst.add(r) = d };
                    }
                } else {
                    let dst = vf.vecs[i].data.cast::<i64>();
                    for r in 0..n {
                        unsafe { *dst.add(r) = *cv.i.add(off + r) };
                    }
                }
                if !cv.isnull.is_null() {
                    unsafe {
                        sift_rs_eng_isnull_to_valid(
                            off as c_int,
                            n as c_int,
                            cv.isnull,
                            vf.vecs[i].valid,
                            SIFT_VEC_WORDS,
                        );
                    }
                    vf.vecs[i].all_valid = false;
                }
            }
            host_try(|heb| unsafe {
                sift_cpg_hyb_fold_batch(
                    vf.fold,
                    vf.stats,
                    n as c_int,
                    vf.vecs.as_mut_ptr(),
                    mask.as_ptr(),
                    tid.add(off),
                    heb,
                )
            })?;
            off += SIFT_VEC_LEN;
        }
        Ok(())
    })
}

/// Frees a `HybFoldState` and deletes its PG memory context (`f1_hybrid_ops.fold_end`).
///
/// # Safety
/// `state` must have been returned by `sift_rs_f1_hyb_fold_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_hyb_fold_end(
    state: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        if state.is_null() {
            return Ok(());
        }
        let st = unsafe { Box::from_raw(state.cast::<HybFoldState>()) };
        host_try(|heb| unsafe { sift_host_pg_mcxt_delete(st.cx, heb) })
    })
}

/* ---- Scope key_members ---- */

/// Rust driver for `sift_f1_scope_ops.key_members`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_scope_key_members(
    heap: *mut c_void,
    rel: *mut c_void,
    ord: c_int,
    snap: *mut c_void,
    key_type: u32,
    keys: *const usize,
    nkeys: c_int,
    member_type: u32,
    by_key: bool,
    out: *mut SiftScopeMembersC,
    router: *mut *const c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let nk = nkeys.max(0) as usize;
        let mut codes = Vec::with_capacity(nk.max(1));
        for i in 0..nk {
            let mut c = 0i64;
            host_try(|heb| unsafe {
                sift_cpg_scope_key_code(key_type, *keys.add(i), &mut c, heb)
            })?;
            codes.push(c);
        }
        let groups = if by_key { nk } else { 1 };
        for g in 0..groups {
            let mut pairs: *const SiftScopePairC = ptr::null();
            let mut n = 0u32;
            let cptr = if nk > 0 {
                unsafe { codes.as_ptr().add(g) }
            } else {
                ptr::null()
            };
            let cn = if by_key { 1 } else { nkeys };
            host_try(|heb| unsafe {
                sift_cpg_scope_key_pairs(heap, rel, ord, snap, cptr, cn, &mut pairs, &mut n, heb)
            })?;
            let mut mem_ptr: *mut usize = ptr::null_mut();
            let mut nk_ptr: *mut u32 = ptr::null_mut();
            host_try(|heb| unsafe {
                sift_cpg_scope_alloc_members(n, &mut mem_ptr, &mut nk_ptr, heb)
            })?;
            let mut out_n = 0u32;
            for i in 0..(n as usize) {
                let p = unsafe { *pairs.add(i) };
                if i == 0 || p.member != unsafe { (*pairs.add(i - 1)).member } {
                    let mut d = 0usize;
                    host_try(|heb| unsafe {
                        sift_cpg_scope_key_datum(member_type, p.member, &mut d, heb)
                    })?;
                    unsafe {
                        *mem_ptr.add(out_n as usize) = d;
                        *nk_ptr.add(out_n as usize) = 0;
                    }
                    out_n += 1;
                }
                unsafe { *nk_ptr.add((out_n - 1) as usize) += 1 };
            }
            unsafe {
                let o = &mut *out.add(g);
                o.member = mem_ptr;
                o.nkeys = nk_ptr;
                o.n = out_n;
                *router.add(g) = ptr::null();
            }
        }
        Ok(())
    })
}

/* ---- SiftF1Src fill_heap, vet, bridge_narrow ---- */

/// Rust entrypoint for `sift_f1_src_fill_heap`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_src_fill_heap(
    s: *mut c_void,
    b: *mut c_void,
    docs: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        host_try(|heb| unsafe { sift_cpg_src_fill_heap_rows(s, b, docs, heb) })
    })
}

/// Rust implementation of `sift_f1_src_vet` bitmap scatter/gather.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_src_vet(
    s: *mut c_void,
    n: c_int,
    unit_nrow: c_int,
    vet_from: c_int,
    ords: *const u32,
    b_mask: *const u64,
    s_mask: *mut u64,
    out_any: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let nu = n.max(0) as usize;
        let words = (nu + 63) / 64;
        if b_mask != s_mask.cast_const() {
            for w in 0..words {
                let mut m = u64::MAX;
                if w + 1 == words && (nu & 63) != 0 {
                    m = (1u64 << (nu & 63)) - 1;
                }
                if !b_mask.is_null() {
                    m &= unsafe { *b_mask.add(w) };
                }
                unsafe { *s_mask.add(w) = m };
            }
        }
        let uwords = crate::r3_f1_ws_ffi::abi::col_nwords(unit_nrow.max(0) as usize);
        let mut bits = vec![0u64; uwords.max(1)];
        let vf = vet_from.max(0) as usize;
        for r in vf..nu {
            if ((unsafe { *s_mask.add(r >> 6) } >> (r & 63)) & 1) != 0 {
                let o = unsafe { *ords.add(r - vf) } as usize;
                bits[o >> 6] |= 1u64 << (o & 63);
            }
        }
        host_try(|heb| unsafe { sift_cpg_src_vet_call(s, bits.as_mut_ptr(), heb) })?;
        for r in vf..nu {
            let o = unsafe { *ords.add(r - vf) } as usize;
            if ((bits[o >> 6] >> (o & 63)) & 1) == 0 {
                unsafe { *s_mask.add(r >> 6) &= !(1u64 << (r & 63)) };
            }
        }
        let mut left = 0u64;
        for w in 0..words {
            left |= unsafe { *s_mask.add(w) };
        }
        unsafe { *out_any = left != 0 };
        Ok(())
    })
}

/// Rust implementation of `sift_f1_src_bridge_narrow`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_src_bridge_narrow(
    s: *mut c_void,
    n: c_int,
    tag: *const u64,
    score_col: c_int,
    score_src: *const f32,
    score_dst: *mut f64,
    score_valid: *mut u64,
    out_kept: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let nu = n.max(0) as usize;
        let words = (nu + 63) / 64;
        let mut live = [u64::MAX; SIFT_VEC_WORDS];
        if (nu & 63) != 0 && words > 0 {
            live[words - 1] = (1u64 << (nu & 63)) - 1;
        }
        let mut kept = 0i32;
        host_try(|heb| unsafe {
            sift_cpg_src_bridge_probe(s, tag, live.as_ptr(), n, &mut kept, heb)
        })?;
        if kept > 0 && score_col >= 0 {
            for r in 0..nu {
                unsafe { *score_dst.add(r) = f64::from(*score_src.add(r)) };
            }
            for w in 0..words {
                unsafe { *score_valid.add(w) = live[w] };
            }
        }
        unsafe { *out_kept = kept };
        Ok(())
    })
}
