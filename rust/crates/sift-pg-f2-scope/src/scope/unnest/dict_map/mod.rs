use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub mod codes;
pub mod emit;
pub mod slot;
use crate::f2::scope::unnest::run::abi::*;
use crate::host::{sift_gather_width, sift_rs_star_probe};
use crate::shared::CSiftAggBudget;
pub use crate::shared::CUnDictPairSlot;
use crate::shared::{CSiftAggExt, CSiftBatchSel, CSiftStrView, CSiftVec, CSiftVecParts, SIFT_AGG_MAX_DERIVE};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SVEC_STRVIEW;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::unnest::dict_pair::{UDM_PAIR_HT_CAP, compute_dict_map_needs};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::zero::FromZeros;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub(crate) use slot::{dict_dim_1key, dict_dim_2key, dict_drv_active, dict_fill_slot_inner};
const _: () = {
    assert!(size_of::<CUnDictPairSlot>() == 24);
};
#[derive(Copy, Clone, Debug)]
pub struct UnDictDrv {
    pub active: bool,
    pub vtype: u32,
    pub width: usize,
    pub typlen: i16,
    pub typbyval: bool,
    pub pg: *mut c_void,
    pub slot: usize,
    pub data: *mut u8,
    pub valid: *mut u64,
}
impl Default for UnDictDrv {
    fn default() -> Self {
        Self {
            active: false,
            vtype: 0,
            width: 0,
            typlen: 0,
            typbyval: false,
            pg: ptr::null_mut(),
            slot: 0,
            data: ptr::null_mut(),
            valid: ptr::null_mut(),
        }
    }
}
pub struct UnDictDim {
    pub active: bool,
    pub dim_1key: bool,
    pub attr_key_idx: c_int,
    pub elem_key_idx: c_int,
    pub attr_slot: c_int,
    pub dim_kexpr: *mut c_void,
    pub dim_kout: [u8; 584],
    pub dim_ktype: u32,
    pub dim_kwidth: usize,
    pub dim_ktyplen: i16,
    pub dim_ktypbyval: bool,
    pub kexpr_data: *mut c_void,
    pub kexpr_valid: *mut u64,
    pub dim_row: *mut u32,
    pub dim_multi: *mut u8,
    pub pair_ht: *mut CUnDictPairSlot,
    pub pair_used: u32,
    pub match_buf: [u32; VEC_LEN],
}
impl Default for UnDictDim {
    fn default() -> Self {
        Self {
            active: false,
            dim_1key: false,
            attr_key_idx: -1,
            elem_key_idx: 0,
            attr_slot: -1,
            dim_kexpr: ptr::null_mut(),
            dim_kout: [0u8; 584],
            dim_ktype: 0,
            dim_kwidth: 0,
            dim_ktyplen: 0,
            dim_ktypbyval: false,
            kexpr_data: ptr::null_mut(),
            kexpr_valid: ptr::null_mut(),
            dim_row: ptr::null_mut(),
            dim_multi: ptr::null_mut(),
            pair_ht: ptr::null_mut(),
            pair_used: 0,
            match_buf: [0u32; VEC_LEN],
        }
    }
}
pub struct UnDictMapState {
    pub cx: *mut sift_abi::HostMemCtx,
    pub gcx: *mut sift_abi::HostMemCtx,
    pub dict_gen: u64,
    pub batch_active: bool,
    pub dict: *const CSiftGranuleDict,
    pub codes: *const u32,
    pub valid0: *const u64,
    pub dict_sv: *mut CSiftStrView,
    pub seen: *mut u8,
    pub codes_out: [u32; VEC_LEN],
    pub todo: [u32; VEC_LEN],
    pub need_elem0_sv: bool,
    pub any_drv: bool,
    pub direct_sink: bool,
    pub fact_need: Vec<bool>,
    pub drv: [UnDictDrv; SIFT_AGG_MAX_DERIVE],
    pub dim_mask: u32,
    pub dims: [UnDictDim; UN_STAR_MAX_DIMS],
    pub keep_gen: u64,
    pub gcx_reserved: u64,
    pub dict_keep: *mut u64,
    pub batch_keep: *mut u64,
    pub batch_keep_cap: u32,
}
impl UnDictMapState {
    #[inline]
    pub(crate) fn dict_sv_sl<'a>(&self, n: usize) -> &'a [CSiftStrView] {
        unsafe { opt_slice(self.dict_sv, n) }
    }
}
#[inline]
pub(crate) fn dict_cache_valid(dict: Option<&CSiftGranuleDict>, cached_gen: u64) -> bool {
    cached_gen != 0 && dict.is_some_and(|d| d.gcx_gen == cached_gen)
}
pub(super) fn copy_cell(
    cx: &sift_abi::HostMemCtx,
    t: u32,
    typlen: i16,
    typbyval: bool,
    da: &mut [u8],
    di: usize,
    sa: &[u8],
    si: usize,
) -> Result<(), SiftError> {
    unsafe {
        if t == SVEC_STRVIEW {
            let w = size_of::<CSiftStrView>();
            let mut sv = sa[si * w..].as_ptr().cast::<CSiftStrView>().read_unaligned();
            if sv.len > 12 {
                let buf = pg_alloc_rs(cx.as_ptr(), ptr::null_mut(), 0, sv.len as usize, 0, false)?;
                let src_bytes = sv.as_bytes();
                sift_pg_base::guard::write_slice(buf.cast::<u8>(), src_bytes.as_ref());
                sv = make_str_view(buf.cast::<u8>(), sv.len);
            }
            da[di * w..].as_mut_ptr().cast::<CSiftStrView>().write_unaligned(sv);
        } else if t == SVEC_DATUM && !typbyval {
            let w = size_of::<usize>();
            let src_d = usize::from_ne_bytes(sa[si * w..(si + 1) * w].try_into().unwrap_or([0; size_of::<usize>()]));
            let mut dst_d = 0usize;
            u_pg_datum_copy(Some(cx), src_d, false, typlen, &mut dst_d)?;
            da[di * w..(di + 1) * w].copy_from_slice(&dst_d.to_ne_bytes());
        } else {
            let w = sift_gather_width(t);
            da[di * w..(di + 1) * w].copy_from_slice(&sa[si * w..(si + 1) * w]);
        }
        Ok(())
    }
}
fn is_elem0_key(x: &CSiftAggExt, d: usize, k: usize) -> Option<(u32, *mut c_void)> {
    unsafe {
        let xd = &x.dim[d];
        if xd.kx[k] == 0 {
            return (xd.fsrc[k] == UN_SRC_ELEM && xd.fslot[k] == 0).then_some((0, ptr::null_mut()));
        }
        let ke = sift_r3_pg_list_nth(x.kexpr.cast::<sift_abi::PgList>().as_ref(), xd.kx[k] - 1).as_ptr();
        let var_idx = u_pg_kexpr_var(&*ke);
        if var_idx < 0 || var_idx >= x.nrcol {
            return None;
        }
        let c = &x.rcol[var_idx as usize];
        if c.src != UN_SRC_ELEM || c.slot != 0 || c.derive != 0 {
            return None;
        }
        Some((c.typid, ke))
    }
}
fn is_attr_key(xd: &crate::shared::CSiftAggXDim, k: usize) -> bool {
    let c = unnest_class_of_oid(xd.ftype[k]);
    xd.kx[k] == 0 && xd.fsrc[k] == UN_SRC_ATTR && (c == UN_CLS_I32 || c == UN_CLS_I64 || c == UN_CLS_BOOL)
}
crate::scope::leaf::pg_safe_fns! {
fn dict_dim_keys(u: &CUnRun, d: usize) -> Option<(c_int, c_int)> {
    let x = { &*u.x };
    let xd = &x.dim[d];
    if xd.nkeys == 1 {
        return is_elem0_key(x, d, 0).map(|_| (0, -1));
    }
    if xd.nkeys == 2 {
        for a in 0..2 {
            if is_attr_key(xd, a) && is_elem0_key(x, d, 1 - a).is_some() {
                return Some(((1 - a) as c_int, a as c_int));
            }
        }
    }
    None
}
pub(crate) fn dict_open_inner(u: &mut CUnRun) -> Result<(), SiftError> {
            let (x, spec, p) = (&*u.x, &*u.spec, &*u.pipe);
        let fn_id = x.elem.r#fn;
        if fn_id != UN_E_EACH && fn_id != UN_E_EACH_TEXT && fn_id != UN_E_OBJECT_KEYS {
            return Ok(());
        }
        let cx = crate::scope::leaf::call_host_init(ptr::null_mut(), |out, err| {
            let ptr = sift_f2agg_mcxt_create(ptr::null_mut(), c"sift f2 unnest dict map".as_ptr(), err);
            if ptr.is_null() {
                status_from_err(err)
            } else {
                *out = ptr;
                SiftStatus::Ok
            }
        })?;
        let gcx = match crate::scope::leaf::call_host_init(ptr::null_mut(), |out, err| {
            let ptr = sift_f2agg_mcxt_create(cx, c"sift f2 unnest dict granule".as_ptr(), err);
            if ptr.is_null() {
                status_from_err(err)
            } else {
                *out = ptr;
                SiftStatus::Ok
            }
        }) {
            Ok(p) => p,
            Err(e) => {
                MemoryContextDelete(cx);
                return Err(e);
            }
        };
        let mut dm = Box::new(UnDictMapState {
            cx,
            gcx,
            dict_gen: 0,
            batch_active: false,
            dict: ptr::null(),
            codes: ptr::null(),
            valid0: ptr::null(),
            dict_sv: ptr::null_mut(),
            seen: ptr::null_mut(),
            codes_out: [0u32; VEC_LEN],
            todo: [0u32; VEC_LEN],
            need_elem0_sv: false,
            any_drv: false,
            direct_sink: false,
            fact_need: vec![false; u.ncols.max(1) as usize],
            drv: [UnDictDrv::default(); SIFT_AGG_MAX_DERIVE],
            dim_mask: 0,
            dims: core::array::from_fn(|_| UnDictDim::default()),
            keep_gen: 0,
            gcx_reserved: 0,
            dict_keep: ptr::null_mut(),
            batch_keep: ptr::null_mut(),
            batch_keep_cap: 0,
        });
        let nd = spec.nderive.max(0) as usize;
        let em_pg = opt_slice(u.em.pg, nd);
        for k in 0..nd {
            let d = &spec.derive[k];
            if d.kind != UN_SVD_PG_EXPR {
                continue;
            }
            let mut it: Box<CSiftAggPgItem> = Box::new(FromZeros::new_zeroed());
            sift_agg_pgexpr_item(u.spec, d, &mut *it);
            if it.nin == 1 && it.col[0].src == UN_SRC_ELEM && it.col[0].slot == 0 && it.col[0].derive == 0 {
                let vt = sift_agg_pgexpr_vec_type(spec, d);
                let (mut tl, mut tbv) = (0i16, false);
                let mut tal: core::ffi::c_char = 0;
                u_pg_type_meta(it.restype, &mut tl, &mut tbv, &mut tal)?;
                dm.drv[k] = UnDictDrv {
                    active: true,
                    vtype: vt,
                    width: sift_gather_width(vt),
                    typlen: tl,
                    typbyval: tbv,
                    pg: em_pg[k],
                    slot: u.ncols as usize + u.nel as usize + k,
                    data: ptr::null_mut(),
                    valid: ptr::null_mut(),
                };
                dm.any_drv = true;
            }
        }
        if !(x.series.lo > 0 || x.elem.semi || !p.rows.is_null()) {
            for d in 0..(x.ndims.max(0) as usize) {
                let xd = &x.dim[d];
                if xd.mode != UN_J_LEFT_EQUI
                    || xd.first_row
                    || xd.probed
                    || !x.on[d].is_null()
                    || !p.found[d].is_null()
                    || p.nparts[d] != 1
                    || (!p.dim[d].is_null() && !(*p.dim[d]).lazy.is_null())
                {
                    continue;
                }
                let Some((ek, ak)) = dict_dim_keys(u, d) else {
                    continue;
                };
                let dd = &mut dm.dims[d];
                dd.active = true;
                dd.dim_1key = ak < 0;
                dd.elem_key_idx = ek;
                dd.attr_key_idx = ak;
                dd.attr_slot = if ak < 0 { -1 } else { p.fslot[d][ak as usize] };
                if let Some((it, ke)) = is_elem0_key(x, d, ek as usize) {
                    if !ke.is_null() {
                        u_pg_kexpr_open(
                            &*dm.cx,
                            &*ke,
                            it,
                            &mut dd.dim_kexpr,
                            &mut dd.dim_kout,
                            &mut dd.dim_ktype,
                            &mut dd.dim_ktyplen,
                            &mut dd.dim_ktypbyval,
                        )?;
                        dd.dim_kwidth = sift_gather_width(dd.dim_ktype);
                    }
                }
                dm.dim_mask |= 1u32 << d;
            }
        }
        let nvec = spec.vectors();
        let mut direct: Vec<i32> = Vec::with_capacity(spec.keys.len() + nvec + nd * 4 + 1);
        direct.extend_from_slice(opt_slice(p.key_slot, spec.keys.len()));
        direct.extend_from_slice(opt_slice(p.arg_slot, nvec));
        let pgslots = opt_slice(u.em.pgslot, nd);
        let ariths = opt_slice(u.em.arith.cast::<CSiftUnArith>(), nd);
        for k in 0..nd {
            if !dm.drv[k].active {
                if spec.derive[k].kind == UN_SVD_PG_EXPR {
                    let mut it: Box<CSiftAggPgItem> = Box::new(FromZeros::new_zeroed());
                    sift_agg_pgexpr_item(u.spec, &spec.derive[k], &mut *it);
                    direct.extend_from_slice(opt_slice(pgslots[k], it.nin.max(0) as usize));
                } else {
                    let ar = &ariths[k];
                    direct.extend_from_slice(&ar.r#in[..ar.nin.max(0) as usize]);
                }
            }
        }
        let mut fslots = [0i32; UN_STAR_MAX_DIMS * UN_STAR_MAX_KEYS];
        let (mut nfslots, mut has_on_dim, mut other_kx) = (0i32, false, false);
        for d in 0..(x.ndims.max(0) as usize) {
            has_on_dim |= !x.on[d].is_null();
            if ((dm.dim_mask >> d) & 1) != 0 {
                continue;
            }
            for k in 0..(x.dim[d].nkeys.max(0) as usize) {
                fslots[nfslots as usize] = p.fslot[d][k];
                nfslots += 1;
                other_kx |= x.dim[d].kx[k] != 0;
            }
        }
        let ncols = u.ncols as usize;
        let rslots = &p.rslot[..x.nrcol as usize];
        dm.need_elem0_sv = compute_dict_map_needs(
            ncols,
            u.eused[0],
            !x.resid.is_null() || !x.jexpr.is_null() || x.series.lo != 0 || !p.rows.is_null(),
            !x.resid.is_null() || !x.jexpr.is_null() || other_kx,
            opt_slice(u.em.nan_refused, ncols),
            &direct,
            &fslots[..nfslots as usize],
            if has_on_dim { rslots } else { &[] },
            rslots,
            &mut dm.fact_need,
        );
        dm.direct_sink = p.ndims == 0
            && p.resid.is_null()
            && p.njoined == 0
            && p.series_lo.is_null()
            && p.rows.is_null()
            && p.semi_slot < 0;
        u.dict_map = Box::into_raw(dm).cast();
        Ok(())

}
pub(crate) fn dict_close_inner(u: &mut CUnRun) {
            let Some(mut dm) = sift_pg_base::guard::take_raw_box(u.dict_map.cast::<UnDictMapState>()) else {
            return;
        };
        u.dict_map = ptr::null_mut();
        let mut m = dm.dim_mask;
        while m != 0 {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            let kexpr = dm.dims[d].dim_kexpr;
            if !kexpr.is_null() {
                let hdr = &*kexpr.cast::<CSiftAggPgExprHdr>();
                u_pg_free_exec(None, hdr.econtext.as_ref(), hdr.slot.as_ref(), None);
            }
        }
        sift_agg_budget_release(u.budget, UN_AMEM_EXPR, dm.gcx_reserved);
        dm.gcx_reserved = 0;
        MemoryContextDelete(dm.cx);
        drop(dm);

}
pub(crate) fn dict_reset_inner(u: &mut CUnRun) {
            if u.dict_map.is_null() {
            return;
        }
        let dm = &mut *u.dict_map.cast::<UnDictMapState>();
        MemoryContextReset(dm.gcx);
        sift_agg_budget_release(u.budget, UN_AMEM_EXPR, dm.gcx_reserved);
        dm.gcx_reserved = 0;
        dm.dict_gen = 0;
        dm.keep_gen = 0;
        dm.batch_active = false;
        dm.dict = ptr::null();
        dm.codes = ptr::null();
        dm.valid0 = ptr::null();
        dm.dict_sv = ptr::null_mut();
        dm.seen = ptr::null_mut();
        dm.dict_keep = ptr::null_mut();

}
pub(crate) fn use_dict_inner(
    u: &mut CUnRun,
    dm: &mut UnDictMapState,
    dref: &CSiftGranuleDict,
) -> Result<bool, SiftError> {
            if dict_cache_valid(Some(dref), dm.dict_gen) {
            return Ok(true);
        }
        let nd = (*u.spec).nderive.max(0) as usize;
        let cap = (dref.n + 1) as usize;
        let words = cap.div_ceil(64) + 1;
        let mut drv_w = [0u64; SIFT_AGG_MAX_DERIVE];
        let mut dk_w = [0u64; UN_STAR_MAX_DIMS];
        let mut d1k = [false; UN_STAR_MAX_DIMS];
        let mut ndrv = 0i32;
        let mut ndims = 0i32;
        for k in 0..nd {
            if dm.drv[k].active && (ndrv as usize) < SIFT_AGG_MAX_DERIVE {
                drv_w[ndrv as usize] = dm.drv[k].width as u64;
                ndrv += 1;
            }
        }
        let mut m = dm.dim_mask;
        while m != 0 && (ndims as usize) < UN_STAR_MAX_DIMS {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            dk_w[ndims as usize] = if !dm.dims[d].dim_kexpr.is_null() { dm.dims[d].dim_kwidth as u64 } else { 0 };
            d1k[ndims as usize] = dm.dims[d].dim_1key;
            ndims += 1;
        }
        let need = sift_f2_agg::unnest::dict_pair::compute_dict_use_budget(
            dref.n,
            size_of::<CSiftStrView>() as u64,
            UN_VEC_PAD as u64,
            size_of::<CUnDictPairSlot>() as u64,
            &drv_w[..ndrv as usize],
            &dk_w[..ndims as usize],
            &d1k[..ndims as usize],
        );
        MemoryContextReset(dm.gcx);
        sift_agg_budget_release(u.budget, UN_AMEM_EXPR, dm.gcx_reserved);
        dm.gcx_reserved = 0;
        if !sift_agg_budget_try_reserve(u.budget.cast::<CSiftAggBudget>().as_mut(), UN_AMEM_EXPR, need) {
            dm.dict_gen = 0;
            dm.keep_gen = 0;
            dm.dict_sv = ptr::null_mut();
            dm.seen = ptr::null_mut();
            dm.dict_keep = ptr::null_mut();
            return Ok(false);
        }
        dm.gcx_reserved = need;
        dm.dict_gen = dref.gcx_gen;
        dm.keep_gen = 0;
        dm.dict_keep = ptr::null_mut();
        let dsv_sz = (dref.n.max(1) as usize) * size_of::<CSiftStrView>() + UN_VEC_PAD;
        dm.dict_sv = pg_alloc_rs(dm.gcx, ptr::null_mut(), 0, dsv_sz, UN_VEC_ALIGN, false)?.cast();
        let dn = dref.n as usize;
        let doff = opt_slice(dref.off, dn + 1);
        let dbytes = opt_slice(dref.bytes.cast::<u8>(), doff[dn] as usize);
        let dict_sv = opt_slice_mut(dm.dict_sv, dn);
        for (c, slot) in dict_sv.iter_mut().enumerate() {
            let (o0, o1) = (doff[c], doff[c + 1]);
            *slot = make_str_view(dbytes[o0 as usize..].as_ptr(), o1 - o0);
        }
        dm.seen = pg_alloc_rs(dm.gcx, ptr::null_mut(), 0, cap, 0, true)?.cast();
        for k in 0..nd {
            if dm.drv[k].active {
                dm.drv[k].data =
                    pg_alloc_rs(dm.gcx, ptr::null_mut(), 0, cap * dm.drv[k].width + UN_VEC_PAD, UN_VEC_ALIGN, true)?
                        .cast();
                dm.drv[k].valid = pg_alloc_rs(dm.gcx, ptr::null_mut(), 0, words * size_of::<u64>(), 0, true)?.cast();
            }
        }
        let mut bm = dm.dim_mask;
        while bm != 0 {
            let d = bm.trailing_zeros() as usize;
            bm &= bm - 1;
            let dd = &mut dm.dims[d];
            if !dd.dim_kexpr.is_null() {
                dd.kexpr_data =
                    pg_alloc_rs(dm.gcx, ptr::null_mut(), 0, cap * dd.dim_kwidth + UN_VEC_PAD, UN_VEC_ALIGN, true)?
                        .cast();
                dd.kexpr_valid = pg_alloc_rs(dm.gcx, ptr::null_mut(), 0, words * size_of::<u64>(), 0, true)?.cast();
            }
            if dd.dim_1key {
                dd.dim_row = pg_alloc_rs(dm.gcx, ptr::null_mut(), 0, cap * size_of::<u32>(), 0, true)?.cast();
                dd.dim_multi = pg_alloc_rs(dm.gcx, ptr::null_mut(), 0, cap, 0, true)?.cast();
            } else {
                dd.pair_ht =
                    pg_alloc_rs(dm.gcx, ptr::null_mut(), 0, UDM_PAIR_HT_CAP * size_of::<CUnDictPairSlot>(), 0, true)?
                        .cast();
                dd.pair_used = 0;
            }
        }
        Ok(true)

}
}
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct CSiftVxOutHdr {
    vec: CSiftVec,
}
pub(crate) fn eval_expr_on_todo(
    dst_cx: &sift_abi::HostMemCtx,
    pg: &mut c_void,
    vtype: u32,
    typlen: i16,
    typbyval: bool,
    dict_sv_s: &[CSiftStrView],
    todo_sl: &[u32],
    dst_data: &mut [u8],
    dst_valid_s: &mut [u64],
    out: &mut CSiftVxOutHdr,
) -> Result<(), SiftError> {
    let dict_n = dict_sv_s.len() as u32;
    let w = sift_gather_width(vtype);
    unsafe {
        for batch in todo_sl.chunks(VEC_LEN) {
            let cnt = batch.len();
            let mut in_sv = [CSiftStrView::empty(); VEC_LEN];
            let mut in_valid = [0u64; VEC_WORDS];
            let mut bs: CSiftBatchSel = FromZeros::new_zeroed();
            bs.n_raw = cnt as u16;
            bs.n_active = cnt as u16;
            bs.all_active = true;
            for (i, &code) in batch.iter().enumerate() {
                bs.mask[i >> 6] |= 1u64 << (i & 63);
                if code < dict_n {
                    in_sv[i] = dict_sv_s[code as usize];
                    in_valid[i >> 6] |= 1u64 << (i & 63);
                }
            }
            let in_v = CSiftVec::from_parts(CSiftVecParts {
                r#type: SVEC_STRVIEW,
                data: in_sv.as_mut_ptr().cast(),
                valid: in_valid.as_mut_ptr(),
                len: cnt as u16,
                dense: true,
                ..Default::default()
            })?;
            let in_p: [*const CSiftVec; 1] = [&in_v];
            u_pg_pgexpr_derive(pg, &in_p, &bs, &mut *ptr::from_mut(out).cast())?;
            let ovec = &out.vec;
            let ov_valid = opt_slice(ovec.valid_mut_ptr(), cnt.div_ceil(64));
            let osrc = opt_slice(ovec.data_mut_ptr().cast::<u8>(), cnt * w);
            for (i, &code) in batch.iter().enumerate() {
                let ok = ovec.all_valid || ov_valid.is_empty() || ((ov_valid[i >> 6] >> (i & 63)) & 1) != 0;
                if ok {
                    let code = code as usize;
                    copy_cell(dst_cx, vtype, typlen, typbyval, dst_data, code, osrc, i)?;
                    dst_valid_s[code >> 6] |= 1u64 << (code & 63);
                }
            }
        }
    }
    Ok(())
}
pub(super) fn dim_key_parts(
    dd: &UnDictDim,
    str_data: &mut [CSiftStrView],
    other_data: &mut [u8],
    valid: Option<&mut [u64]>,
    len: u16,
    all_valid: bool,
    datum_typid: u32,
) -> CSiftVecParts {
    let valid = valid.map_or(ptr::null_mut(), <[u64]>::as_mut_ptr);
    if dd.dim_kexpr.is_null() {
        CSiftVecParts {
            r#type: SVEC_STRVIEW,
            data: str_data.as_mut_ptr().cast(),
            valid,
            len,
            all_valid,
            dense: true,
            ..Default::default()
        }
    } else {
        let data = if dd.dim_ktype == SVEC_STRVIEW { str_data.as_mut_ptr().cast() } else { other_data.as_mut_ptr() };
        CSiftVecParts {
            r#type: dd.dim_ktype,
            data,
            valid,
            len,
            all_valid,
            dense: true,
            typid: if dd.dim_ktype == SVEC_DATUM { datum_typid } else { 0 },
            typlen: dd.dim_ktyplen,
            typbyval: dd.dim_ktypbyval,
            ..Default::default()
        }
    }
}
crate::scope::leaf::pg_safe_fns! {
pub(super) fn build_dim_key_vec(
    dd: &UnDictDim,
    dict_sv_s: &[CSiftStrView],
    kexpr_valid_s: &[u64],
    codes: &[u32],
    key_sv: &mut [CSiftStrView; VEC_LEN],
    key_buf: &mut [u8; VEC_LEN * 32 + UN_VEC_PAD],
    mut key_valid: Option<&mut [u64; VEC_WORDS]>,
) -> Result<CSiftVec, SiftError> {
        let dense = key_valid.is_none();
        let dn = dict_sv_s.len() as u32;
        let kw = dd.dim_kwidth;
        let kexpr_bytes = opt_slice(dd.kexpr_data.cast::<u8>(), (dn as usize + 1) * kw);
        let dst_bytes = opt_slice_mut(
            if dd.dim_ktype == SVEC_STRVIEW { key_sv.as_mut_ptr().cast::<u8>() } else { key_buf.as_mut_ptr() },
            codes.len() * kw,
        );
        for (i, &code_u32) in codes.iter().enumerate() {
            let code = code_u32 as usize;
            let ok = dense
                || if dd.dim_kexpr.is_null() {
                    code_u32 < dn
                } else {
                    ((kexpr_valid_s[code >> 6] >> (code & 63)) & 1) != 0
                };
            if !ok {
                continue;
            }
            if dd.dim_kexpr.is_null() {
                key_sv[i] = dict_sv_s[code];
            } else {
                dst_bytes[i * kw..(i + 1) * kw].copy_from_slice(&kexpr_bytes[code * kw..(code + 1) * kw]);
            }
            if let Some(kv) = key_valid.as_deref_mut() {
                kv[i >> 6] |= 1u64 << (i & 63);
            }
        }
        let typid = if !dd.dim_kexpr.is_null() && dd.dim_ktype == SVEC_DATUM {
            (&*dd.dim_kexpr.cast::<CSiftAggPgExprHdr>()).restype
        } else {
            0
        };
        let parts =
            dim_key_parts(dd, key_sv, key_buf, key_valid.map(|s| s.as_mut_slice()), codes.len() as u16, dense, typid);
        CSiftVec::from_parts(parts)

}
pub(crate) fn probe_1key_todo(u: &mut CUnRun, dm: &mut UnDictMapState, d: usize, todo_sl: &[u32]) {
            let dim_p = (&*u.pipe).dim[d];
        let (dim, dref) = (&*dim_p, &*dm.dict);
        let dn = dref.n as usize;
        let cap = dn + 1;
        let dict_sv_s = dm.dict_sv_sl(dn);
        let dd = &mut dm.dims[d];
        let kexpr_valid_s = opt_slice(dd.kexpr_valid, cap.div_ceil(64) + 1);
        let dim_row_s = opt_slice_mut(dd.dim_row, cap);
        let dim_multi_s = opt_slice_mut(dd.dim_multi, cap);
        let dim_next_s = opt_slice(dim.next, dim.nrows as usize);
        for batch in todo_sl.chunks(VEC_LEN) {
            let cnt = batch.len();
            let mut key_sv = [CSiftStrView::empty(); VEC_LEN];
            let mut key_buf = [0u8; VEC_LEN * 32 + UN_VEC_PAD];
            let mut key_valid = [0u64; VEC_WORDS];
            let mut active = [0u64; VEC_WORDS];
            let mut match_buf = [0u32; VEC_LEN];
            sift_f2_agg::unnest::two_stream_exec::fill_dense_mask(&mut active, cnt);
            let kvec = sift_pg_base::pg::error::callback_result(build_dim_key_vec(
                dd,
                dict_sv_s,
                kexpr_valid_s,
                batch,
                &mut key_sv,
                &mut key_buf,
                Some(&mut key_valid),
            ));
            let mut pr: crate::shared::CSiftStarProbe = FromZeros::new_zeroed();
            pr.n = cnt as u16;
            pr.active = active.as_ptr();
            pr.key[0] = &raw const kvec;
            (&mut *u.stats).dim_probes += cnt as u64;
            sift_rs_star_probe(&*dim_p, &pr, opt_slice_mut(match_buf.as_mut_ptr().cast(), cnt));
            for (&code_u32, &row) in batch.iter().zip(&match_buf) {
                let code = code_u32 as usize;
                dim_row_s[code] = row;
                dim_multi_s[code] = u8::from(!dim.unique_keys && row != 0 && dim_next_s[(row - 1) as usize] != 0);
            }
        }

}
pub(crate) fn resolve_todo_all(u: &mut CUnRun, dm: &mut UnDictMapState, ntodo: u32) -> Result<(), SiftError> {
            let (nd, dn) = ((&*u.spec).nderive.max(0) as usize, (&*dm.dict).n);
        let dlen = dn as usize + 1;
        let vwords = dlen.div_ceil(64) + 1;
        let dict_sv_s = dm.dict_sv_sl(dn as usize);
        let todo_buf: Vec<u32> = dm.todo[..ntodo as usize].to_vec();
        let gcx = dm.gcx;
        let run_eval =
            |pg: &mut c_void, vtype: u32, typlen: i16, typbyval: bool, data: *mut u8, valid: *mut u64, out: &mut CSiftVxOutHdr| {
                eval_expr_on_todo(
                    &*gcx,
                    pg,
                    vtype,
                    typlen,
                    typbyval,
                    dict_sv_s,
                    &todo_buf,
                    opt_slice_mut(data, dlen * sift_gather_width(vtype)),
                    opt_slice_mut(valid, vwords),
                    out,
                )
            };
        let pgout_p: *mut sift_pg_agg_exec::vexpr::expr_str::CSiftVxOut = u.em.pgout.cast();
        let pgouts = opt_slice_mut(pgout_p, nd);
        for (k, pgout_k) in pgouts.iter_mut().enumerate() {
            if dm.drv[k].active {
                let dr = dm.drv[k];
                run_eval(
                    &mut *dr.pg,
                    dr.vtype,
                    dr.typlen,
                    dr.typbyval,
                    dr.data.cast(),
                    dr.valid,
                    &mut *core::ptr::from_mut(pgout_k).cast(),
                )?;
            }
        }
        let mut m = dm.dim_mask;
        while m != 0 {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            if !dm.dims[d].dim_kexpr.is_null() {
                let (pg, kt, tl, tbv, kd, kv) = (
                    dm.dims[d].dim_kexpr,
                    dm.dims[d].dim_ktype,
                    dm.dims[d].dim_ktyplen,
                    dm.dims[d].dim_ktypbyval,
                    dm.dims[d].kexpr_data,
                    dm.dims[d].kexpr_valid,
                );
                let kout = &mut *dm.dims[d].dim_kout.as_mut_ptr().cast();
                run_eval(&mut *pg, kt, tl, tbv, kd.cast(), kv, kout)?;
            }
            if dm.dims[d].dim_1key {
                probe_1key_todo(u, dm, d, &todo_buf);
            }
        }
        Ok(())

}
}
pub unsafe fn sift_rs_unnest_dict_open(u: *mut CUnRun, err: *mut SiftErrBuf) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, { unsafe { dict_open_inner(&mut *u.cast::<CUnRun>()) } })
}
pub unsafe fn sift_f2_unnest_dict_close(u: *mut CUnRun) {
    if !u.is_null() {
        unsafe { dict_close_inner(&mut *u.cast::<CUnRun>()) };
    }
}
impl core::fmt::Debug for UnDictDim {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UnDictDim").field("active", &self.active).field("dim_1key", &self.dim_1key).finish()
    }
}
impl core::fmt::Debug for UnDictMapState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UnDictMapState")
            .field("batch_active", &self.batch_active)
            .field("dim_mask", &self.dim_mask)
            .finish()
    }
}
