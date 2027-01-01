use super::hooks_exec::sift_rs_f2b_mm_rank_finalize;
use super::map_cells::{CSiftScopeMapMeasure, CSiftStrCell};
use super::mm_count_rt::sift_f2b_hook_mm_granule_elems;
use super::pg_leaf::{sift_host_current_mcxt, sift_pg_mcxt_create};
use super::structs::{CScopeParts, CScopeSlot};
use crate::f2::cube::abi::SiftScopeMetaC;
use crate::f2::scope::common::SIFT_SCOPE_MAP_KEY_BYTES;
use crate::host::sift_dset_filter_pick;
use crate::scope::store::Phase;
use crate::scope::store::cfg::rt::{
    sift_f2b_hook_cfg_kept, sift_f2b_hook_cfg_map_selected, sift_f2b_hook_cfg_measure_cuts,
};
use crate::scope::store::cfg::structs::{
    CF2Store, CScopeCfgFull, CScopeMapMeasures, base_measures_of, sift_pg_def_map_key, sift_pg_mm_sort_begin,
    sift_pg_slot_phys_direct, sift_pg_utf8_valid,
};
use crate::scope::store::list::meas_rt::sift_f2s_lists_possible;
use crate::scope::store::over::core::SIFT_SCOPE_MEAS_CAP;
use crate::scope::store::pg::pred::map_slots_match;
use crate::scope::store::types::CSiftPart;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2,
    SIFT_COLT_INT8,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::storage::cube::core::{SiftScopeListMeasuresC, SiftScopeMapMeasuresC};
pub(crate) unsafe fn phys_direct_triple(
    p_ptr: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    a: i32,
    b: i32,
    c: i32,
) -> Result<(i32, i32, i32), sift_host::SiftError> {
    let (mut pa, mut pb, mut pc) = (-1i32, -1i32, -1i32);
    for (lf, dst) in [(a, &mut pa), (b, &mut pb), (c, &mut pc)] {
        unsafe { sift_pg_slot_phys_direct(p_ptr, s, lf, true, dst) }?;
    }
    Ok((pa, pb, pc))
}
pub(crate) unsafe fn map_phys_of(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    m: &CSiftScopeMapMeasure,
) -> Result<Option<(i32, i32, i32)>, sift_host::SiftError> {
    unsafe {
        let st = p.f2_store();
        let par_leaf = i32::from((*(*st.schema).cols.add(usize::from(m.val_leaf))).parent);
        let (pr, k, v) = phys_direct_triple(p, s, par_leaf, i32::from(m.key_leaf), i32::from(m.val_leaf))?;
        Ok(if pr >= 0 && k >= 0 && v >= 0 { Some((pr, k, v)) } else { None })
    }
}
pub(crate) unsafe fn sift_f2b_hook_mm_key_leaf(st_ptr: &CF2Store, v: i32) -> i32 {
    unsafe {
        let st = st_ptr;
        let cols = (*st.schema).cols;
        let d = &*cols.add(v as usize);
        if d.parent < 0
            || { (*cols.add(d.parent as usize)).parent >= 0 }
            || d.kind != SIFT_COLK_SCALAR
            || (d.flags & SIFT_COLD_LOSSY) != 0
            || (d.r#type != SIFT_COLT_FLOAT4
                && d.r#type != SIFT_COLT_FLOAT8
                && (d.r#type < SIFT_COLT_INT2 || d.r#type > SIFT_COLT_INT8))
        {
            return -1;
        }
        let cols_s = sift_pg_base::guard::opt_slice(cols, (st.ncols) as usize);
        for k in 0..st.ncols {
            let kd = &cols_s[k as usize];
            if kd.parent == d.parent && sift_pg_def_map_key(kd) {
                return k;
            }
        }
        -1
    }
}
pub(crate) unsafe fn sift_f2b_hook_mm_possible(st_ptr: &CF2Store, c_ptr: &CScopeCfgFull) -> bool {
    let (st, c) = (st_ptr, c_ptr);
    if st.spec.parent.is_null() || usize::from(c.shape.nmeas) == SIFT_SCOPE_MEAS_CAP {
        return false;
    }
    for v in 0..st.ncols {
        if unsafe { sift_f2b_hook_mm_key_leaf(st, v) >= 0 && sift_f2b_hook_cfg_map_selected(st, c, v) } {
            return true;
        }
    }
    false
}
pub(crate) unsafe fn sift_f2b_hook_mm_reads(st_ptr: &CF2Store, c_ptr: &CScopeCfgFull, lf: i32) -> bool {
    let (st, c) = (st_ptr, c_ptr);
    if st.spec.parent.is_null() || usize::from(c.shape.nmeas) == SIFT_SCOPE_MEAS_CAP {
        return false;
    }
    let cols = unsafe { (*st.schema).cols };
    for v in 0..st.ncols {
        let k = unsafe { sift_f2b_hook_mm_key_leaf(st, v) };
        if k >= 0
            && (lf == v || lf == k || lf == i32::from(unsafe { (*cols.add(v as usize)).parent }))
            && unsafe { sift_f2b_hook_cfg_map_selected(st, c, v) }
        {
            return true;
        }
    }
    false
}
pub(crate) unsafe fn sift_f2b_hook_mm_bind_from(c: &mut CScopeCfgFull, st: &CF2Store, fr: i32) {
    unsafe {
        let (ms, cols) = (&*c.map_meas, (*st.schema).cols);
        for i in (fr.max(0) as usize)..usize::from(ms.n) {
            let m = &ms.entry[i];
            let sl = usize::from(m.slot);
            let store_k = (*cols.add(usize::from(m.val_leaf))).store;
            c.meas_leaf[sl] = i32::from(m.val_leaf);
            if store_k == SIFT_COLS_F4 || store_k == SIFT_COLS_F8 {
                c.shape.float_meas.w[sl >> 6] |= 1u64 << (sl & 63);
            }
            if m.has_bins != 0 {
                c.shape.bin_meas.w[sl >> 6] |= 1u64 << (sl & 63);
                c.bin_cut[sl] = m.bin_cut;
            }
            c.shape.nmeas += 1;
        }
    }
}
unsafe fn bind_maps_inner(c: &mut CScopeCfgFull, st: &CF2Store, ms_ptr: &CScopeMapMeasures) {
    c.map_meas = core::ptr::from_ref(ms_ptr).cast();
    unsafe { sift_f2b_hook_mm_bind_from(c, st, 0) };
    c.dset_filter_meas = unsafe {
        sift_dset_filter_pick(
            core::ptr::from_ref(ms_ptr).cast::<SiftScopeMapMeasuresC>().as_ref(),
            c.list_meas.cast::<SiftScopeListMeasuresC>().as_ref(),
        )
    };
    if c.shape.ndsets > 0 && c.dset_filter_meas >= 0 {
        c.shape.ndsets = 2;
    }
}
pub(crate) unsafe fn sift_f2b_hook_mm_bind(c: &mut CScopeCfgFull, st: &CF2Store, ms: &CScopeMapMeasures) -> bool {
    if ms.n == 0 {
        return true;
    }
    if ms.entry[0].slot != c.shape.nmeas {
        return false;
    }
    for i in 0..usize::from(ms.n) {
        let m = &ms.entry[i];
        let vl = i32::from(m.val_leaf);
        if vl >= st.ncols
            || unsafe { sift_f2b_hook_mm_key_leaf(st, vl) } != i32::from(m.key_leaf)
            || !unsafe { sift_f2b_hook_cfg_kept(st, c.spec, vl) }
        {
            return false;
        }
    }
    unsafe { bind_maps_inner(c, st, ms) };
    true
}
pub(crate) unsafe fn sift_f2b_hook_mm_cuts_match(c: &CScopeCfgFull, ms: &CScopeMapMeasures) -> bool {
    for i in 0..usize::from(ms.n) {
        let m = &ms.entry[i];
        let ct = unsafe { sift_f2b_hook_cfg_measure_cuts(c, i32::from(m.val_leaf)) };
        if (m.has_bins != 0).then_some(m.bin_cut) != ct {
            return false;
        }
    }
    true
}
pub(crate) unsafe fn sift_f2b_hook_mm_of(c: &mut CScopeCfgFull, st: &CF2Store, meta: &SiftScopeMetaC) -> bool {
    unsafe { sift_f2b_hook_mm_bind(c, st, &*(&raw const meta.map_meas).cast()) }
}
pub(crate) unsafe fn sift_f2b_hook_mm_match(c_ptr: &CScopeCfgFull, ms_list: *const c_void) -> bool {
    let c = c_ptr;
    unsafe { map_slots_match(c, base_measures_of(c), ms_list) }
}
pub(crate) use crate::scope::store::cfg::structs::sift_pg_mm_sort_put_rec as sift_f2b_hook_mm_sort_put;
pub(crate) unsafe fn sift_f2b_hook_mm_sort(
    c_ptr: &CScopeCfgFull,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let kb = (crate::scope::store::build_rt::sift_f2s_build_mem(c_ptr) / 8 / 1024) as i32;
        sift_pg_mm_sort_begin(kb, out)
    }
}
pub(crate) unsafe fn finalize_pick(
    im: &[CSiftScopeMapMeasure],
    ic: &[u64],
    pre_inex: &[u16],
    st_ptr: &sift_pg_table::types::CSiftF2Store,
    c_ptr: &mut CScopeCfgFull,
    ms_ptr: &mut CScopeMapMeasures,
) {
    unsafe {
        let (st, c, ms) = (
            &*core::ptr::from_ref(st_ptr).cast::<CF2Store>(),
            &*core::ptr::from_mut(c_ptr).cast::<CScopeCfgFull>(),
            &mut *core::ptr::from_mut(ms_ptr).cast::<CScopeMapMeasures>(),
        );
        let nl = st.ncols.max(1) as usize;
        let mut hcut = vec![false; nl];
        let mut cuts = vec![[0.0f64; 2]; nl];
        Phase::FinishMapsPick.visit();
        for v in 0..st.ncols.max(0) as usize {
            let ct = sift_f2b_hook_cfg_measure_cuts(c, v as i32);
            if let Some(cut) = ct {
                hcut[v] = true;
                cuts[v] = cut;
            }
        }
        let allow_complete = !c.owner.is_null()
            && !c.spec.is_null()
            && !sift_f2s_lists_possible(core::ptr::from_ref(st_ptr).cast(), core::ptr::from_mut(c_ptr).cast());
        sift_rs_f2b_mm_rank_finalize(
            im,
            ic,
            pre_inex,
            c.shape.nmeas,
            allow_complete,
            opt_slice(hcut.as_ptr(), (st.ncols as u32) as usize),
            opt_slice(cuts.as_ptr(), (st.ncols as u32) as usize),
            sift_pg_base::guard::opt_slice_mut(ms.entry.as_mut_ptr(), SIFT_SCOPE_MEAS_CAP),
            &mut ms.n,
            &mut ms.built_n,
        );
        bind_maps_inner(c_ptr, &*core::ptr::from_ref(st_ptr).cast(), ms_ptr);
    }
}
pub(crate) unsafe fn put_key_to_sink(
    sink: Option<unsafe extern "C" fn(*mut c_void, *const CSiftScopeMapMeasure, u64)>,
    arg: *mut c_void,
    m: &CSiftScopeMapMeasure,
    k: *const c_char,
    l: u32,
    cnt: u64,
) -> bool {
    unsafe {
        if l == 0 || (l as usize) >= SIFT_SCOPE_MAP_KEY_BYTES || !sift_pg_utf8_valid(k, l) {
            return false;
        }
        let mut e = *m;
        {
            sift_pg_base::guard::copy_opt(k.cast::<u8>(), e.key.as_mut_ptr(), l as usize);
            if let Some(f) = sink {
                f(arg, &e, cnt);
            }
        }
        true
    }
}
pub(crate) unsafe fn for_each_map_granule(
    s: &CScopeSlot,
    part_ptr: *mut CSiftPart,
    pr: i32,
    k: i32,
    cx_name: *const c_char,
    mut body: impl FnMut(u32, &[bool]) -> Result<bool, sift_host::SiftError>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let part = &*part_ptr;
        let mut want = vec![false; usize::from(part.hdr().ncols).max(1)];
        want[pr as usize] = true;
        want[k as usize] = true;
        let parent_cx = sift_host_current_mcxt();
        let mut cx = ptr::null_mut();
        sift_pg_base::guard::call_host(|err| {
            sift_pg_mcxt_create(sift_pg_base::pg::context(parent_cx), cx_name, false, &mut cx, err)
        })?;
        let mut ok = true;
        let mut res = Ok(());
        for off in 0..s.ng {
            if !ok {
                break;
            }
            if let Err(e) = sift_pg_base::pg::error::check_interrupts() {
                res = Err(e);
                break;
            }
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            match body(s.phys_first + off, &want) {
                Ok(cont) => ok = cont,
                Err(e) => res = Err(e),
            }
            drop(_mcxt);
            sift_pg_base::pg::mcxt::pg_mcxt_reset((cx).cast());
            if res.is_err() {
                break;
            }
        }
        sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
        res?;
        Ok(ok)
    }
}
pub(crate) unsafe fn scan_map_granules(
    p_ptr: &CScopeParts,
    s: &CScopeSlot,
    part_ptr: &mut sift_pg_col::host::types::CSiftPart,
    pr: i32,
    k: i32,
    mut on_granule: impl FnMut(&[CSiftStrCell]) -> bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let rel = p_ptr.rel;
        for_each_map_granule(s, part_ptr, pr, k, c"sift map complete granule".as_ptr(), |g, want| {
            let (mut ne, mut ks) = (0u32, ptr::null_mut());
            sift_f2b_hook_mm_granule_elems(
                sift_pg_base::pg::held(rel),
                part_ptr,
                g,
                want.as_ptr(),
                pr,
                k,
                &mut ne,
                &mut ks,
            )?;
            let sl = if ne > 0 && !ks.is_null() { sift_pg_base::guard::opt_slice(ks, ne as usize) } else { &[] };
            Ok(on_granule(sl))
        })
    }
}
