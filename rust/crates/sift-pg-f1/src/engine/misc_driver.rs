use crate::abi::src::SiftVecC;
use crate::col::pg_prim::sift_cpg_mcxt_create;
use crate::common::host_out;
use crate::consts::{SIFT_AGG_MAX_COLS, SIFT_AGG_SCORE_ATTNO};
use crate::engine::cube_abi::zero_vec;
use crate::engine::misc_orch::{
    sift_rs_eng_hyb_fold_mask, sift_rs_eng_hyb_unpack_vec, sift_rs_eng_isnull_to_valid,
};
use crate::engine::preagg_orch::SiftStrViewC;
use crate::leaf::helpers::create_context;
use crate::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_DATUM, SVEC_F64,
    SVEC_STRVIEW,
};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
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
pub use crate::scope::SiftScopePairC;
pub use sift_pg_agg_exec::abi::spec::{
    CSiftAggFoldCol as SiftAggFoldColC, CSiftHybridBatch as SiftHybridBatchC,
};
/// C-ABI mirror of `SiftScopeMembers` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeMembersC {
    pub n: u32,
    pub _pad: u32,
    pub member: *mut usize,
    pub nkeys: *mut u32,
}
#[derive(Debug)]
pub struct HybScanSetupC {
    pub src: *mut u8,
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
use crate::engine::pg::hyb_scope::{
    sift_cpg_hyb_bridge_probe, sift_cpg_hyb_call_sink, sift_cpg_hyb_fold_batch,
    sift_cpg_hyb_fold_setup, sift_cpg_hyb_hot_roots, sift_cpg_hyb_next,
    sift_cpg_hyb_scaled_numeric, sift_cpg_hyb_setup, sift_cpg_hyb_teardown,
    sift_cpg_scope_alloc_members, sift_cpg_scope_key_code, sift_cpg_scope_key_datum,
    sift_cpg_scope_key_pairs,
};
use crate::engine::pg::src_jsonb::sift_cpg_src_fill_heap_rows;
sift_pg_base::pg_status! {
    fn sift_cpg_src_vet_call(s: *mut c_void, bits: *mut u64);
    fn sift_cpg_src_bridge_probe(s: *mut c_void, tag: *const u64, live: *const u64, n: c_int, kept_out: *mut c_int);
}
/* ---- Hybrid Scan ---- */
struct ViewBuf {
    isnull: Vec<bool>,
    s: Vec<*const c_char>,
    slen: Vec<u32>,
    tag: Vec<u8>,
}
pub(crate) unsafe fn sift_rs_f1_hybrid_scan(
    s: *const sift_pg_agg_exec::abi::spec::CSiftHybridScan,
    sink: sift_pg_agg_exec::abi::spec::SiftHybridSink,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mut batch_cx = ptr::null_mut();
        let cx = host_out(ptr::null_mut(), |cx, heb| {
            sift_cpg_mcxt_create(
                ptr::null_mut(),
                c"sift f1 hybrid scan".as_ptr(),
                false,
                cx,
                heb,
            )
        })?;
        (host_result!(sift_cpg_mcxt_create(
            cx,
            c"sift f1 hybrid batch".as_ptr(),
            false,
            &mut batch_cx
        )))?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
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
            sift_cpg_hyb_setup(s, cx, &mut setup)?;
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
                    let mut mask = ptr::null();
                    let mut tag = ptr::null();
                    let mut cols = ptr::null();
                    let has_next = host_out(false, |output, err| {
                        sift_cpg_hyb_next(
                            setup.src, &mut n, &mut mask, &mut tag, &mut cols, output, err,
                        )
                    })?;
                    if !has_next {
                        break;
                    }
                    let nu = n.max(0) as usize;
                    let words = (nu + 63) / 64;
                    let tid = sift_cpg_hyb_hot_roots(setup.hot, tag, n, root.as_mut_ptr());
                    let _batch_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(batch_cx);
                    if mask.is_null() {
                        live[..words].fill(u64::MAX);
                    } else {
                        live[..words].copy_from_slice(opt_slice(mask, words));
                    }
                    if (nu & 63) != 0 && words > 0 {
                        live[words - 1] &= (1u64 << (nu & 63)) - 1;
                    }
                    let mut pass = true;
                    let mut hb = SiftHybridBatchC {
                        tid,
                        live: live.as_ptr(),
                        n,
                        exact_vis: true,
                        ..Default::default()
                    };
                    if !setup.bridge.is_null() {
                        hb.score = score.as_ptr();
                        let nk = sift_cpg_hyb_bridge_probe(
                            setup.bridge,
                            tid,
                            live.as_ptr(),
                            n,
                            kept.as_mut_ptr(),
                            score.as_mut_ptr(),
                        );
                        pass = nk > 0;
                        hb.live = kept.as_ptr();
                    }
                    if pass {
                        views.fill(ColViewC::default());
                        if setup.heap_decides {
                            hb.maybe = hb.live;
                        }
                        let max_slot = setup.col_slot[..ncols].iter().copied().max().unwrap_or(-1);
                        let cols_sl = if max_slot >= 0 {
                            opt_slice(cols, max_slot as usize + 1)
                        } else {
                            &[]
                        };
                        for i in 0..ncols {
                            let leaf = setup.col_leaf[i] as usize;
                            let slot = setup.col_slot[i];
                            let vb = &mut vbufs[i];
                            if slot >= 0 {
                                let v = &cols_sl[slot as usize];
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

                                sift_rs_eng_hyb_unpack_vec(
                                    n, v.valid, isnull_ptr, sv_ptr, s_ptr, slen_ptr,
                                );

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
                        (host_result!(sift_cpg_hyb_call_sink(sink, arg, &hb)))?;
                    }
                    drop(_batch_mcxt);
                    host_mcxt_reset(batch_cx)?;
                }
                Ok(())
            })();
            let td = sift_cpg_hyb_teardown(setup.src, setup.rel_handle);
            loop_res.and(td)
        })();
        drop(_old_mcxt);
        let del = host_mcxt_delete(cx);
        res.and(del)
    }
}
/* ---- Hybrid TombstoneFold ---- */
struct HybFoldState {
    cx: *mut HostMemCtx,
    fold: *mut c_void,
    stats: *mut sift_pg_agg_exec::abi::spec::CSiftAggScanStats,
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_hyb_fold_begin(
    spec: *const sift_pg_agg_exec::abi::spec::CSiftAggSpec,
    g: *mut sift_pg_agg_exec::group::abi::CSiftAggGroup,
    heap: *mut HostRel,
    index: *mut HostRel,
    stats: *mut sift_pg_agg_exec::abi::spec::CSiftAggScanStats,
    recheck: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    recheck_arg: *mut c_void,
    out_state: *mut *mut sift_abi::handles::SiftAggScan,
) -> Result<(), SiftError> {
    unsafe {
        let cx = create_context(ptr::null_mut(), c"sift f1 hybrid fold", false)?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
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
        let res = sift_cpg_hyb_fold_setup(spec, g, heap, index, stats, cx, &mut setup);
        drop(_old_mcxt);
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
        *out_state = Box::into_raw(st).cast();
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_f1_hyb_fold_cols(
    state: *const sift_abi::handles::SiftAggScan,
    n_out: *mut c_int,
) -> *const SiftAggFoldColC {
    unsafe {
        let st = &*state.cast::<HybFoldState>();
        *n_out = st.pub_cols.len() as c_int;
        st.pub_cols.as_ptr()
    }
}
pub unsafe fn sift_rs_f1_hyb_fold_batch(
    state: *mut sift_abi::handles::SiftAggScan,
    tid: *const u64,
    live: *const u64,
    maybe: *const u64,
    views: *const ColViewC,
    score: *const f32,
    total: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let vf = &mut *state.cast::<HybFoldState>();
        let tot = total.max(0) as usize;
        let score_sl = opt_slice(score, tot);
        let max_leaf = vf.leaf.iter().copied().max().unwrap_or(-1);
        let views_sl = if max_leaf >= 0 {
            opt_slice(views, max_leaf as usize + 1)
        } else {
            &[]
        };
        for off in (0..tot).step_by(SIFT_VEC_LEN) {
            let n = SIFT_VEC_LEN.min(tot - off);
            let mut mask = [0u64; SIFT_VEC_WORDS];
            sift_rs_eng_hyb_fold_mask(
                off as i32,
                n as i32,
                live,
                maybe,
                tid,
                vf.recheck,
                vf.recheck_arg,
                mask.as_mut_ptr(),
            );
            for i in 0..vf.ncols {
                vf.vecs[i].data = vf.data_bufs[i].as_mut_ptr().cast();
                vf.vecs[i].valid = vf.valid_bufs[i].as_mut_ptr();
                vf.vecs[i].len = n as u16;
                vf.vecs[i].all_valid = true;
                vf.vecs[i].sel = ptr::null_mut();
                if vf.attno[i] == SIFT_AGG_SCORE_ATTNO {
                    let dst_ptr: *mut f64 = vf.vecs[i].data.cast();
                    let dst = opt_slice_mut(dst_ptr, n);
                    if score_sl.is_empty() {
                        dst.fill(0.0);
                    } else {
                        for (d, &s) in dst.iter_mut().zip(&score_sl[off..off + n]) {
                            *d = f64::from(s);
                        }
                    }
                    continue;
                }
                let cv = &views_sl[vf.leaf[i] as usize];
                let vt = vf.vecs[i].r#type as u32;
                if vt == SVEC_F64 {
                    let dst_ptr: *mut f64 = vf.vecs[i].data.cast();
                    opt_slice_mut(dst_ptr, n).copy_from_slice(&opt_slice(cv.f, tot)[off..off + n]);
                } else if vt == SVEC_STRVIEW {
                    let dst_ptr: *mut SiftStrViewC = vf.vecs[i].data.cast();
                    let dst = opt_slice_mut(dst_ptr, n);
                    let src_s = opt_slice(cv.s, tot);
                    let src_slen = opt_slice(cv.slen, tot);
                    for (r, d) in dst.iter_mut().enumerate() {
                        *d = SiftStrViewC::make(src_s[off + r].cast(), src_slen[off + r]);
                    }
                } else if vt == SVEC_DATUM {
                    let dst_ptr: *mut usize = vf.vecs[i].data.cast();
                    let dst = opt_slice_mut(dst_ptr, n);
                    let src_i = opt_slice(cv.i, tot);
                    let src_null = opt_slice(cv.isnull, tot);
                    for (r, d_out) in dst.iter_mut().enumerate() {
                        let is_n = !src_null.is_empty() && src_null[off + r];
                        let mut d = 0usize;
                        if !is_n {
                            host_result!(sift_cpg_hyb_scaled_numeric(
                                src_i[off + r],
                                vf.scale[i],
                                &mut d
                            ))?;
                        }
                        *d_out = d;
                    }
                } else {
                    let dst_ptr: *mut i64 = vf.vecs[i].data.cast();
                    opt_slice_mut(dst_ptr, n).copy_from_slice(&opt_slice(cv.i, tot)[off..off + n]);
                }
                if !cv.isnull.is_null() {
                    sift_rs_eng_isnull_to_valid(
                        off as c_int,
                        n as c_int,
                        cv.isnull,
                        vf.vecs[i].valid,
                        SIFT_VEC_WORDS,
                    );
                    vf.vecs[i].all_valid = false;
                }
            }
            host_result!(sift_cpg_hyb_fold_batch(
                vf.fold,
                vf.stats.cast(),
                n as c_int,
                vf.vecs.as_mut_ptr(),
                mask.as_ptr(),
                tid.add(off)
            ))?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_hyb_fold_end(
    state: *mut sift_abi::handles::SiftAggScan,
) -> Result<(), SiftError> {
    unsafe {
        let Some(st) = sift_pg_base::guard::take_raw_box(state.cast::<HybFoldState>()) else {
            return Ok(());
        };
        host_mcxt_delete(st.cx)
    }
}
/* ---- Scope key_members ---- */
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f1_scope_key_members(
    heap: *mut HostRel,
    rel: *mut HostRel,
    ord: c_int,
    snap: *mut sift_abi::HostSnap,
    key_type: u32,
    keys: *const usize,
    nkeys: c_int,
    member_type: u32,
    by_key: bool,
    out: *mut SiftScopeMembersC,
    router: *mut *const c_void,
) -> Result<(), SiftError> {
    unsafe {
        let nk = nkeys.max(0) as usize;
        let mut codes = Vec::with_capacity(nk.max(1));
        for &key in opt_slice(keys, nk) {
            codes.push(sift_cpg_scope_key_code(key_type, key));
        }
        let groups = if by_key { nk } else { 1 };
        let out_sl = opt_slice_mut(out, groups);
        let router_sl = opt_slice_mut(router, groups);
        for g in 0..groups {
            let (mut pairs, mut n) = (ptr::null(), 0u32);
            let cptr = if nk > 0 {
                codes.as_ptr().add(g)
            } else {
                ptr::null()
            };
            let cn = if by_key { 1 } else { nkeys };
            (sift_cpg_scope_key_pairs(heap, rel, ord, snap, cptr, cn, &mut pairs, &mut n))?;
            let (mut mem_ptr, mut nk_ptr) = (ptr::null_mut(), ptr::null_mut());
            (sift_cpg_scope_alloc_members(n, &mut mem_ptr, &mut nk_ptr))?;
            let pairs_sl = opt_slice(pairs, n as usize);
            let mem_sl = opt_slice_mut(mem_ptr, n as usize);
            let nk_sl = opt_slice_mut(nk_ptr, n as usize);
            let mut out_n = 0usize;
            for (i, &p) in pairs_sl.iter().enumerate() {
                if i == 0 || p.member != pairs_sl[i - 1].member {
                    mem_sl[out_n] = sift_cpg_scope_key_datum(member_type, p.member);
                    nk_sl[out_n] = 0;
                    out_n += 1;
                }
                nk_sl[out_n - 1] += 1;
            }
            out_sl[g].member = mem_ptr;
            out_sl[g].nkeys = nk_ptr;
            out_sl[g].n = out_n as u32;
            router_sl[g] = ptr::null();
        }
        Ok(())
    }
}
/* ---- SiftF1Src fill_heap, vet, bridge_narrow ---- */
#[allow(dead_code)]
pub(crate) unsafe fn sift_rs_f1_src_fill_heap(
    s: *mut c_void,
    b: *mut c_void,
    docs: bool,
) -> Result<(), SiftError> {
    unsafe { sift_cpg_src_fill_heap_rows(s.cast(), b.cast(), docs) }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_src_vet(
    s: *mut c_void,
    n: c_int,
    unit_nrow: c_int,
    vet_from: c_int,
    ords: *const u32,
    b_mask: *const u64,
    s_mask: *mut u64,
    out_any: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let nu = n.max(0) as usize;
        let words = (nu + 63) / 64;
        if b_mask != s_mask.cast_const() {
            let b_sl = opt_slice(b_mask, words);
            let s_sl = opt_slice_mut(s_mask, words);
            for (w, slot) in s_sl.iter_mut().enumerate() {
                let mut m = u64::MAX;
                if w + 1 == words && (nu & 63) != 0 {
                    m = (1u64 << (nu & 63)) - 1;
                }
                if !b_sl.is_empty() {
                    m &= b_sl[w];
                }
                *slot = m;
            }
        }
        let s_sl = opt_slice_mut(s_mask, words);
        let uwords = crate::abi::ws::col_nwords(unit_nrow.max(0) as usize);
        let mut bits = vec![0u64; uwords.max(1)];
        let vf = vet_from.max(0) as usize;
        let ords_sl = opt_slice(ords, nu.saturating_sub(vf));
        for r in vf..nu {
            if ((s_sl[r >> 6] >> (r & 63)) & 1) != 0 {
                let o = ords_sl[r - vf] as usize;
                bits[o >> 6] |= 1u64 << (o & 63);
            }
        }
        host_result!(sift_cpg_src_vet_call(s, bits.as_mut_ptr()))?;
        for r in vf..nu {
            let o = ords_sl[r - vf] as usize;
            if ((bits[o >> 6] >> (o & 63)) & 1) == 0 {
                s_sl[r >> 6] &= !(1u64 << (r & 63));
            }
        }
        let left = s_sl.iter().fold(0u64, |acc, &w| acc | w);
        *out_any = left != 0;
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_src_bridge_narrow(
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
    unsafe {
        let _f = || {
            let nu = n.max(0) as usize;
            let words = (nu + 63) / 64;
            let mut live = [u64::MAX; SIFT_VEC_WORDS];
            if (nu & 63) != 0 && words > 0 {
                live[words - 1] = (1u64 << (nu & 63)) - 1;
            }
            let kept = host_out(0i32, |output, err| {
                sift_cpg_src_bridge_probe(s, tag, live.as_ptr(), n, output, err)
            })?;
            if kept > 0 && score_col >= 0 {
                for (d, &src) in opt_slice_mut(score_dst, nu)
                    .iter_mut()
                    .zip(opt_slice(score_src, nu))
                {
                    *d = f64::from(src);
                }
                opt_slice_mut(score_valid, words).copy_from_slice(&live[..words]);
            }
            *out_kept = kept;
            Ok(())
        };
        crate::guard::run_ffi(eb, _f)
    }
}
