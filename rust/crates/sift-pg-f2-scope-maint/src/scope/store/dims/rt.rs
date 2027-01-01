#![allow(private_interfaces)]
use crate::f2::consts::{SIFT_SCOPE_ROLLUPS_CAP, SIFT_SMETA_DUAL_EXCL};
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopeRollupDefC};
use crate::f2::cube::sdict::{sift_rs_f2a_scope_dict_count, sift_rs_f2a_scope_dict_get};
use crate::f2::scope::common::{SIFT_DIM_RAW_CAP, SIFT_SCOPE_DIM_GROUPS, SIFT_SCOPE_DIMS_CAP, SIFT_SDIM_DICT};
use crate::scope::store::Phase;
use crate::scope::store::abi::CScopeDimPlan;
use crate::scope::store::cfg::maps::{kept, sift_f2s_key_order_leaf, sift_f2s_plain_leaf};
use crate::scope::store::cfg::structs::{
    CF2Store, CGranuleView, CScopeCfgFull, CScopeDimDesc, sift_pg_def_map_key, sift_pg_granule_ints,
    sift_pg_granule_strs, sift_pg_list_has_int, sift_pg_part_dict_load, sift_pg_slot_leaf_exact,
    sift_pg_slot_phys_direct, sift_pg_store_is_table,
};
use crate::scope::store::delta::rt::sift_pg_over_slot_part;
use crate::scope::store::dim_infer::infer;
use crate::scope::store::dims::ent_slot::sift_rs_f2b_dim_kex_selective;
use crate::scope::store::dims::p1::finalize_dims;
use crate::scope::store::dims::p1::{sift_f2s_dim_dict_budget, store_dictionary};
use crate::scope::store::dims::slot_ent::{
    DimColMetaFfi, sift_rs_f2b_dim_reads, sift_rs_f2b_dim_zones, sift_rs_f2b_dims_validate_explicit,
};
use crate::scope::store::list::meas_rt::{CScopeCursor, CScopeLeafStats};
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::over::core::CSiftMeasMask;
pub(crate) use crate::scope::store::pg::{sift_pg_cdict_intern, sift_pg_w4_cdict_create, sift_pg_w4_decode_keyp};
use crate::scope::store::pg::{
    sift_pg_w4_build_seed_strs, sift_pg_w4_granule_open_part, sift_pg_w4_slot_granule_cols, sift_pg_w4_slot_zone_flags,
    sift_pg_w4_unsupported_dims_err,
};
use sift_f2_scope_store::dim_infer::DimStrings as Strings;
use sift_f2_scope_store::dim_infer::{DimInferInput, DimPart, DimStrRows, DimStrSink, append_dim_dicts};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMcxtGuard, PgMemCtx};

use crate::scope::store::query_rt::sift_pg_over_slot_gdir;

use crate::scope::store::structs::CScopeParts;

use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::ffi::CSiftGranuleDesc;
use sift_pg_base::abi::sift_types::SiftColDef;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
enum Input<'a> {
    Scan(&'a mut CScopeCursor),
    Resident(&'a CScopeParts),
}
pub(crate) struct DimReader<'a> {
    source: Input<'a>,
    scratch: PgMemCtx<'a>,
    dict: Option<core::ptr::NonNull<crate::scope::store::cfg::structs::CPartDict>>,
    slot: usize,
    phys: i32,
    pphys: i32,
}
pub(crate) use crate::scope::store::abi::CScopeBuildSpec;
const _: () = {
    assert!(size_of::<CScopeBuildSpec>() == 2696);
    assert!(offset_of!(CScopeBuildSpec, flags) == 2140);
    assert!(offset_of!(CScopeBuildSpec, null_filter_leaf) == 2148);
    assert!(offset_of!(CScopeBuildSpec, dim_desc) == 2300);
    assert!(offset_of!(CScopeBuildSpec, append_dict) == 2496);
};
pub(crate) use sift_pg_cdict_intern as sift_pg_w4_cdict_intern;
pub(crate) fn doc_present_leaf(store: &CF2Store, leaf: i32) -> i32 {
    unsafe {
        let cols = (*store.schema).cols;
        let attno = (*cols.add(leaf as usize)).attno;
        let mut i = *store.att_first.add(attno as usize);
        while i >= 0 && i < store.ncols && (*cols.add(i as usize)).attno == attno {
            if (*cols.add(i as usize).cast::<SiftColDef>()).is_present() {
                return i;
            }
            i += 1;
        }
        -1
    }
}
fn resident_sample() -> SiftError {
    SiftError::invariant("dimension samples need a scan of the input")
}
impl<'a> DimReader<'a> {
    fn new(source: Input<'a>) -> Result<Self, SiftError> {
        let parent = unsafe { McxtRef::from_raw(ptr::null_mut()) };
        Ok(Self {
            source,
            scratch: PgMemCtx::small(parent, c"sift scope dim sample")?,
            dict: None,
            slot: 0,
            phys: -1,
            pphys: -1,
        })
    }
    pub(crate) fn stats(&self, leaf: u32) -> Result<sift_f2_scope_store::dim_infer::IntStats, SiftError> {
        let Input::Scan(scan) = &self.source else { return Err(resident_sample()) };
        unsafe {
            let st = &*scan.stats.cast::<CScopeLeafStats>().add(leaf as usize);
            Phase::IntDimCard.visit();
            Ok(sift_f2_scope_store::dim_infer::IntStats {
                nrows: st.shape.nrows,
                nnull: st.shape.nnull,
                range: st.range.then_some((st.min, st.max)),
                nsamples: if (*scan.input).sums.granules > 1 { 2 } else { 1 },
            })
        }
    }
    pub(crate) fn sample(&mut self, sample: u32, leaf: u32, out: &mut Vec<i64>) -> Result<bool, SiftError> {
        let Input::Scan(scan) = &mut self.source else { return Err(resident_sample()) };
        self.dict = None;
        self.scratch.reset()?;
        unsafe {
            let _mcxt = PgMcxtGuard::switch(self.scratch.mcxt().as_ptr());
            let pidx = if sample == 0 { 0 } else { (*scan.input).nparts() - 1 };
            let p_ptr = scan.part_at(pidx)?;
            let (s, mut part) = (&(&(*p_ptr).slots())[0], ptr::null_mut());
            sift_pg_over_slot_part(&*p_ptr, s, &mut part)?;
            let mut phys = -1i32;
            sift_pg_slot_phys_direct(&*p_ptr, s, leaf as i32, false, &mut phys)?;
            if phys < 0 {
                return Ok(false);
            }
            let ncols = ((*part).hdr().ncols) as usize;
            let mut want = vec![false; ncols.max(1)];
            want[phys as usize] = true;
            #[cfg(feature = "testing")]
            {
                scan.samples += 1;
            }
            let g = s.phys_first + if sample == 0 { 0 } else { s.ng - 1 };
            let (mut gd, mut rec) = (CSiftGranuleDesc::default(), ptr::null_mut());
            sift_pg_w4_slot_granule_cols(&*p_ptr, s, g, want.as_ptr(), &mut gd, &mut rec)?;
            let mut gv: CGranuleView = FromZeros::new_zeroed();
            sift_pg_w4_granule_open_part((*p_ptr).relation().as_ptr(), part, rec, gd.data_len, &gd, &mut gv)?;
            let nr = gd.nrows.max(1) as usize;
            let mut iv = vec![0i64; nr];
            let mut nl = vec![false; nr];
            sift_pg_granule_ints(&gv, phys, iv.as_mut_ptr(), nl.as_mut_ptr())?;
            out.extend(iv.into_iter().zip(nl).take(gd.nrows as usize).filter_map(|(v, null)| (!null).then_some(v)));
            Ok(true)
        }
    }
}
impl DimStrRows<Strings> for DimReader<'_> {
    fn nparts(&self) -> u32 {
        match &self.source {
            Input::Scan(scan) => unsafe { (*scan.input).nparts() },
            Input::Resident(parts) => parts.n.get() as u32,
        }
    }
    fn open_part(&mut self, i: u32, leaf: u32, is_child: bool) -> Result<DimPart, SiftError> {
        self.dict = None;
        unsafe {
            let (p, slot) = match &mut self.source {
                Input::Scan(scan) => (&*scan.part_at(i)?, 0),
                Input::Resident(parts) => {
                    if u64::from(parts.slots()[i as usize].base) < (*parts.meta).hdr.total_granules {
                        return Ok(DimPart::Skip);
                    }
                    (*parts, i as usize)
                }
            };
            self.slot = slot;
            let s = &p.slots()[slot];
            let mut part = ptr::null_mut();
            sift_pg_over_slot_part(p, s, &mut part)?;
            sift_pg_slot_phys_direct(p, s, leaf as i32, false, &mut self.phys)?;
            if is_child {
                let st = p.f2_store();
                let par = i32::from((*(*st.schema).cols.add(leaf as usize)).parent);
                sift_pg_slot_phys_direct(p, s, par, false, &mut self.pphys)?;
            } else {
                self.pphys = -1;
            }
            if self.phys < 0 {
                return Ok(DimPart::Unreadable);
            }
            if matches!(self.source, Input::Resident(_)) {
                Phase::StrDimScan.visit();
            }
            let mut dict = ptr::null();
            sift_pg_part_dict_load(p.base_relation(), part, self.phys, &mut dict)?;
            if !is_child && let Some(d) = dict.as_ref() {
                self.dict = Some(core::ptr::NonNull::from(d));
                return Ok(DimPart::Dictionary { len: d.n });
            }
            Ok(DimPart::Granules { len: s.ng })
        }
    }
    fn add_dictionary(&mut self, sink: &mut Strings) -> Result<bool, SiftError> {
        // SAFETY: open_part clears the dictionary before advancing the cursor.
        let dict = self.dict.take().ok_or_else(|| SiftError::invariant("no dimension dictionary is open"))?;
        let d = unsafe { dict.as_ref() };
        if d.n == 0 {
            return Ok(true);
        }
        let offsets = unsafe { opt_slice(d.off, d.n as usize + 1) };
        let bytes = unsafe { opt_slice(d.bytes.cast(), offsets[d.n as usize] as usize) };
        for pair in offsets.windows(2) {
            if !sink.add(&bytes[pair[0] as usize..pair[1] as usize], false)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn add_stored(&mut self, code: u32, sink: &mut Strings) -> Result<bool, SiftError> {
        let Input::Resident(parts) = &self.source else {
            return Err(SiftError::invariant("stored dimension values need the parts of a summary"));
        };
        self.scratch.reset()?;
        let text = unsafe {
            let _mcxt = PgMcxtGuard::switch(self.scratch.mcxt().as_ptr());
            sift_rs_f2a_scope_dict_get(&*parts.meta.cast(), code)?
        };
        sink.add(text.as_deref().unwrap_or_default(), false)
    }
    fn add_granule(&mut self, off: u32, allow_overflow: bool, sink: &mut Strings) -> Result<bool, SiftError> {
        self.scratch.reset()?;
        let _mcxt = unsafe { PgMcxtGuard::switch(self.scratch.mcxt().as_ptr()) };
        let p = match &self.source {
            Input::Scan(scan) => unsafe { &*scan.part },
            Input::Resident(parts) => *parts,
        };
        let s = &p.slots()[self.slot];
        let part = s.part.get();
        let ncols = unsafe { (*part).hdr().ncols } as usize;
        let mut want = vec![false; ncols.max(1)];
        want[self.phys as usize] = true;
        if self.pphys >= 0 {
            want[self.pphys as usize] = true;
        }
        let g = s.phys_first + off;
        let mut gd = CSiftGranuleDesc::default();
        let mut rec = ptr::null_mut();
        unsafe { sift_pg_w4_slot_granule_cols(p, s, g, want.as_ptr(), &mut gd, &mut rec)? };
        let mut gv: CGranuleView = FromZeros::new_zeroed();
        unsafe {
            sift_pg_w4_granule_open_part(p.relation().as_ptr(), part, rec, gd.data_len, &gd, &mut gv)?;
        }
        let mut nc = u32::from(gd.nrows);
        if self.pphys >= 0 {
            let nr = gd.nrows.max(1) as usize;
            let mut lens = vec![0i64; nr];
            let mut lnl = vec![false; nr];
            unsafe { sift_pg_granule_ints(&gv, self.pphys, lens.as_mut_ptr(), lnl.as_mut_ptr())? };
            nc = 0;
            for row in 0..usize::from(gd.nrows) {
                if !lnl[row] && lens[row] > 0 {
                    nc += lens[row] as u32;
                }
            }
        }
        if nc > 0 {
            let mut cells = vec![CSiftStrCell::default(); nc as usize];
            unsafe {
                sift_pg_granule_strs(&gv, self.phys, cells.as_mut_ptr())?;
            }
            for cell in cells {
                if !cell.isnull && !sink.add(unsafe { opt_slice(cell.p.cast(), cell.len as usize) }, allow_overflow)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
pub(crate) unsafe fn sift_f2s_dim_leaf_exact_all(p: &CScopeParts, leaf: i32) -> bool {
    let mut res = true;
    unsafe {
        crate::pg_try_fn(p.relation().as_ptr(), || {
            for i in 0..p.n.get().max(0) as usize {
                let s = &p.slots()[i];
                let mut phys = -1i32;
                sift_pg_slot_phys_direct(p, s, leaf, true, &mut phys)?;
                let mut ex = false;
                if phys >= 0 {
                    sift_pg_slot_leaf_exact(p, s, phys, &mut ex)?;
                }
                if phys < 0 || !ex {
                    res = false;
                    return Ok(());
                }
            }
            Ok(())
        });
    }
    res
}
pub(crate) unsafe fn sift_f2s_dim_key_exists_selective(p: &CScopeParts, leaf: i32) -> bool {
    unsafe {
        let total: u32 = p.base_slots().iter().map(|slot| slot.ng).sum();
        if total == 0 {
            return false;
        }
        let (mut nr, mut zf) = (Vec::with_capacity(total as usize), Vec::with_capacity(total as usize));
        crate::pg_try_fn(p.relation().as_ptr(), || {
            for i in 0..p.n.get().max(0) as usize {
                let s = &p.slots()[i];
                let mut gd_arr = ptr::null();
                sift_pg_over_slot_gdir(p, s, &mut gd_arr)?;
                let pf = s.phys_first;
                for off in 0..s.ng {
                    let g = pf + off;
                    nr.push((*gd_arr.add(g as usize)).nrows);
                    let mut flags = 0u32;
                    sift_pg_w4_slot_zone_flags(p, s, leaf, g, &mut flags)?;
                    zf.push(flags);
                }
            }
            Ok(())
        });
        sift_rs_f2b_dim_kex_selective(&nr[..total as usize], &zf[..total as usize])
    }
}
pub(crate) unsafe fn sift_f2s_plan_dict_find(plan: &CScopeDimPlan, bytes: &[u8]) -> i64 {
    unsafe {
        if !plan.lookup.is_null() {
            return crate::host::sift_cdict_find(plan.lookup, bytes.as_ptr().cast(), bytes.len() as u32);
        }
        let n = plan.ndict as usize;
        let strs = opt_slice(plan.dict_str, n);
        let lens = opt_slice(plan.dict_len, n);
        if strs.is_empty() || lens.is_empty() {
            return -1;
        }
        sift_f2_scope_store::slot_dims::plan_dict_binary_search(
            n,
            |i| opt_slice(strs[i].cast(), lens[i] as usize),
            bytes,
        )
        .map_or(-1, |i| i as i64)
    }
}
unsafe fn dim_col_meta_one(
    store: &CF2Store,
    cfg: &CScopeCfgFull,
    stats: *const CScopeLeafStats,
    leaf: i32,
) -> DimColMetaFfi {
    unsafe {
        let cols = (*store.schema).cols;
        let d_ptr = cols.add(leaf as usize);
        let d = &*d_ptr;
        let parent_kind = if d.parent >= 0 { (*cols.add(d.parent as usize)).kind } else { 0 };
        let has_path = !d.path.is_null() && *d.path != 0;
        let is_jkey = !store.spec.key_leaf.is_null() && *store.spec.key_leaf.add(leaf as usize);
        let st = if !stats.is_null() { Some(&*stats.add(leaf as usize)) } else { None };
        DimColMetaFfi {
            parent: i32::from(d.parent),
            flags: u32::from(d.flags),
            lanes: u16::from(d.lanes),
            lane: u16::from(d.lane),
            parent_kind,
            kind: d.kind,
            store: d.store,
            col_type: d.r#type,
            is_present: (*ptr::from_ref(d).cast::<SiftColDef>()).is_present(),
            is_map_key: sift_pg_def_map_key(d_ptr),
            has_path,
            is_jkey,
            is_key_order: sift_f2s_key_order_leaf(store, leaf),
            kept: kept(store, cfg.spec.cast::<crate::scope::store::cfg::structs::CScopeKeyDecl>().as_ref(), leaf),
            plain_leaf: sift_f2s_plain_leaf(&*d_ptr),
            inexact: st.is_some_and(|x| x.inexact),
            present: st.is_some_and(|x| x.present),
            absent: st.is_some_and(|x| x.absent),
            pad0: [0; 6],
        }
    }
}
pub(crate) unsafe fn sift_f2s_dim_zones(store: &CF2Store, cfg: &CScopeCfgFull, leaf: i32) -> bool {
    unsafe {
        let c = cfg;
        let m = dim_col_meta_one(store, c, ptr::null(), leaf);
        let in_exp = c.explicit_dims && sift_pg_list_has_int(c.dims.cast(), leaf);
        sift_rs_f2b_dim_zones(&m, leaf, c.member_leaf, c.time_leaf, c.explicit_dims, in_exp)
    }
}
pub(crate) fn reset_dims(cfg: &mut CScopeCfgFull, spec: &mut CScopeBuildSpec, plan: &mut CScopeDimPlan) {
    *plan = CScopeDimPlan::default();
    cfg.shape.ndims = 0;
    cfg.shape.nrollups = 0;
    cfg.shape.rollup = [SiftScopeRollupDefC::default(); SIFT_SCOPE_ROLLUPS_CAP];
    cfg.dim_desc = [CScopeDimDesc::default(); SIFT_SCOPE_DIMS_CAP];
    spec.dim_desc = [CScopeDimDesc::default(); SIFT_SCOPE_DIMS_CAP];
}
pub(crate) unsafe fn sift_f2s_dims_infer(
    scan: &mut CScopeCursor,
    cfg: &mut CScopeCfgFull,
    spec: &mut CScopeBuildSpec,
    plan: &mut CScopeDimPlan,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let store = &*scan.store.cast::<CF2Store>();
        reset_dims(cfg, spec, plan);
        let ncols = store.ncols.max(0) as usize;
        let cols: Vec<DimColMetaFfi> =
            (0..ncols).map(|c| dim_col_meta_one(store, cfg, scan.stats.cast(), c as i32)).collect();
        let el: Vec<i32> = sift_pg_base::pg::ast::list_iter_int(cfg.dims.cast()).collect();
        let nexp = el.len();
        if nexp > 0 && !sift_rs_f2b_dims_validate_explicit(&cols[..ncols], &el) {
            sift_pg_w4_unsupported_dims_err()?;
        }
        if (*scan.input).nparts() == 0 {
            spec.shape = cfg.shape;
            spec.dim_desc = cfg.dim_desc;
            return Ok(());
        }
        let meta: Vec<_> = cols.iter().map(super::slot_ent::to_dim_meta).collect();
        let inp = DimInferInput {
            cols: &meta,
            explicit: cfg.explicit_dims.then_some(&el),
            member_leaf: cfg.member_leaf,
            time_leaf: cfg.time_leaf,
            dual_excl_leaf: if (spec.flags & SIFT_SMETA_DUAL_EXCL) != 0 {
                i32::from(spec.null_filter_leaf)
            } else {
                -1
            },
            max_candidates: SIFT_DIM_RAW_CAP,
            is_table: sift_pg_store_is_table(scan.store),
        };
        let raw = infer(&mut DimReader::new(Input::Scan(scan))?, &inp, sift_f2s_dim_dict_budget(Some(cfg)))?;
        let valid = finalize_dims(raw, cfg, spec, plan)?;
        if cfg.explicit_dims && (!valid || usize::from(cfg.shape.ndims) != nexp) {
            sift_pg_w4_unsupported_dims_err()?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2s_dims_append(
    p_ptr: &CScopeParts,
    spec_ptr: &mut CScopeBuildSpec,
    plan: &mut CScopeDimPlan,
) -> Result<bool, SiftError> {
    let (p, spec) = (p_ptr, &mut *spec_ptr);
    Phase::DimsAppend.visit();
    let mut leaves = [0u32; SIFT_SCOPE_DIMS_CAP];
    let mut nleaves = 0usize;
    for d in 0..usize::from(spec.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
        if spec.dim_desc[d].kind == SIFT_SDIM_DICT {
            leaves[nleaves] = spec.dim_desc[d].leaf as u32;
            nleaves += 1;
        }
    }
    if nleaves == 0 {
        return Ok(true);
    }
    unsafe {
        let nold = sift_rs_f2a_scope_dict_count(&*p.meta.cast())?;
        let mut sink =
            Strings::new(SIFT_SCOPE_DIMS_CAP as u32 * SIFT_SCOPE_DIM_GROUPS, sift_f2s_dim_dict_budget(Some(p.cfg())));
        Phase::SeedOldDict.visit();
        if !append_dim_dicts(&mut DimReader::new(Input::Resident(p))?, &mut sink, &leaves[..nleaves], nold)? {
            return Ok(false);
        }
        let strings: Vec<_> = sink.take().into_iter().map(|(s, _)| s).collect();
        let cx = PgMemCtx::small(McxtRef::from_raw(ptr::null_mut()), c"sift scope dim append")?;
        let mut seen = ptr::null_mut();
        sift_pg_w4_cdict_create(cx.mcxt().as_ptr(), &mut seen)?;
        for bytes in &strings {
            sift_pg_cdict_intern(seen, bytes.as_ptr().cast(), bytes.len() as u32, ptr::null_mut())?;
        }
        store_dictionary(plan, &strings)?;
        plan.lookup = seen.cast();
        let _ = cx.into_raw();
        p.dim_plan.set(plan);
        if plan.ndict > nold {
            spec.append_dict = plan.dict_str.add(nold as usize).cast();
            spec.append_dict_len = plan.dict_len.add(nold as usize);
            spec.append_dict_n = plan.ndict - nold;
        }
        Ok(true)
    }
}
pub(crate) unsafe fn sift_f2s_dims_seed(
    b: &mut crate::cube::abi::RustScopeBuild,
    plan: &CScopeDimPlan,
) -> Result<(), sift_host::SiftError> {
    if plan.ndict == 0 {
        return Ok(());
    }
    unsafe { sift_pg_w4_build_seed_strs(&mut *b, plan.dict_str.cast(), plan.dict_len, plan.ndict) }
}
pub extern "C" fn sift_f2s_dims_of(cfg: &mut CScopeCfgFull, store: &CF2Store, meta: &SiftScopeMetaC) {
    cfg.shape.ndims = 0;
    cfg.shape.nrollups = 0;
    cfg.dim_desc = [CScopeDimDesc::default(); SIFT_SCOPE_DIMS_CAP];
    cfg.shape.rollup = [SiftScopeRollupDefC::default(); SIFT_SCOPE_ROLLUPS_CAP];
    if meta.ndims_meta == 0 {
        return;
    }
    let nd = usize::from(meta.ndims_meta).min(SIFT_SCOPE_DIMS_CAP);
    for d in 0..nd {
        let md = meta.dim_desc[d];
        if i32::from(md.leaf) < 0 || i32::from(md.leaf) >= store.ncols {
            cfg.shape.ndims = 0;
            return;
        }
        cfg.dim_leaf[d] = i32::from(md.leaf);
        cfg.dim_desc[d] = md;
    }
    cfg.shape.ndims = nd as u16;
    cfg.shape.nrollups = meta.nrollups_meta.min(SIFT_SCOPE_ROLLUPS_CAP as u8);
    for r in 0..usize::from(cfg.shape.nrollups) {
        cfg.shape.rollup[r] = meta.rollup_def[r];
    }
    cfg.shape.dim_bins =
        CSiftMeasMask { w: cfg.shape.bin_meas.w }.any() && (cfg.shape.ndims > 0 || cfg.shape.nrollups > 0);
}
pub(crate) unsafe fn sift_f2s_dim_reads(store_ptr: &CF2Store, cfg_ptr: &CScopeCfgFull, leaf: i32) -> bool {
    unsafe {
        let store = store_ptr;
        let m = dim_col_meta_one(store, cfg_ptr, ptr::null(), leaf);
        sift_rs_f2b_dim_reads(&m, !store.spec.key_leaf.is_null())
    }
}
