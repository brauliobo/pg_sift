//! Pure-Rust map-measure discovery, P1/part counting, tuplesort pick, and
//! slot-completeness runtime orchestration (replaces 100% of
//! `src/host_pg/f2_scope_pg_mm.c`).

use crate::scope::store::Phase;
use core::ffi::{c_char, c_void};
use core::{ptr, slice};

use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLT_FLOAT4,
    SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT8,
};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c::sift_host_check_interrupts;
use crate::f2::cube::abi::SiftScopeMetaC;
use crate::host::sift_dset_filter_pick;

use super::hooks_exec::sift_rs_f2b_mm_rank_finalize;
use super::map_cells::{CSiftScopeMapMeasure, CSiftStrCell};
use super::mm_count_rt::sift_f2b_hook_mm_granule_elems;
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::structs::{CScopeParts, CScopeSlot};
use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_kept;
use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_map_selected;
use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_measure_cuts;
use crate::scope::store::cfg::structs::CF2Store;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::cfg::structs::CScopeMapMeasures;
use crate::scope::store::cfg::structs::base_measures_of;
use crate::scope::store::cfg::structs::sift_pg_build_mem;
use crate::scope::store::cfg::structs::sift_pg_def_map_key;
use crate::scope::store::cfg::structs::sift_pg_mm_match_list;
use crate::scope::store::cfg::structs::sift_pg_mm_sort_begin;
use crate::scope::store::cfg::structs::sift_pg_slot_phys_direct;
use crate::scope::store::cfg::structs::sift_pg_utf8_valid;
use crate::scope::store::delta::rt::sift_host_pg_mcxt_reset;
use crate::scope::store::list::meas_rt::sift_f2s_lists_possible;
use crate::scope::store::over::core::SIFT_SCOPE_MEAS_CAP;
use crate::scope::store::types::CSiftPart;

use crate::f2::scope::common::SIFT_SCOPE_MAP_KEY_BYTES;

pub(crate) unsafe fn phys_direct_triple(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    a: i32,
    b: i32,
    c: i32,
    err: *mut SiftErrBuf,
) -> Result<(i32, i32, i32), SiftStatus> {
    let (mut pa, mut pb, mut pc) = (-1i32, -1i32, -1i32);
    for (lf, dst) in [(a, &mut pa), (b, &mut pb), (c, &mut pc)] {
        crate::check_status(unsafe {
            sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), lf, true, dst, err)
        })?;
    }
    Ok((pa, pb, pc))
}

pub(crate) unsafe fn map_phys_of(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    m: &CSiftScopeMapMeasure,
    err: *mut SiftErrBuf,
) -> Result<Option<(i32, i32, i32)>, SiftStatus> {
    let p = unsafe { &*p_ptr };
    let st = unsafe { &*p.store.cast::<CF2Store>() };
    let par_leaf = i32::from(unsafe { (*(*st.schema).cols.add(usize::from(m.val_leaf))).parent });
    let (pr, k, v) = unsafe {
        phys_direct_triple(
            p_ptr,
            s_ptr,
            par_leaf,
            i32::from(m.key_leaf),
            i32::from(m.val_leaf),
            err,
        )?
    };
    Ok(if pr >= 0 && k >= 0 && v >= 0 {
        Some((pr, k, v))
    } else {
        None
    })
}

pub(crate) unsafe fn sift_f2b_hook_mm_key_leaf(st_ptr: *const CF2Store, v: i32) -> i32 {
    let st = unsafe { &*st_ptr };
    let cols = unsafe { (*st.schema).cols };
    let d = unsafe { &*cols.add(v as usize) };
    if d.parent < 0
        || unsafe { (*cols.add(d.parent as usize)).parent >= 0 }
        || d.kind != SIFT_COLK_SCALAR
        || (d.flags & SIFT_COLD_LOSSY) != 0
        || (d.r#type != SIFT_COLT_FLOAT4
            && d.r#type != SIFT_COLT_FLOAT8
            && (d.r#type < SIFT_COLT_INT2 || d.r#type > SIFT_COLT_INT8))
    {
        return -1;
    }
    for k in 0..st.ncols {
        let kd = unsafe { &*cols.add(k as usize) };
        if kd.parent == d.parent && unsafe { sift_pg_def_map_key(kd) } {
            return k;
        }
    }
    -1
}

pub(crate) unsafe fn sift_f2b_hook_mm_possible(
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    c_ptr: *const c_void,
) -> bool {
    let (st, c) = unsafe { (&*st_ptr.cast::<CF2Store>(), &*c_ptr.cast::<CScopeCfgFull>()) };
    if st.spec.parent.is_null() || usize::from(c.shape.nmeas) == SIFT_SCOPE_MEAS_CAP {
        return false;
    }
    for v in 0..st.ncols {
        if unsafe {
            sift_f2b_hook_mm_key_leaf(st_ptr.cast(), v) >= 0
                && sift_f2b_hook_cfg_map_selected(st_ptr, c_ptr, v)
        } {
            return true;
        }
    }
    false
}

pub(crate) unsafe fn sift_f2b_hook_mm_reads(
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    c_ptr: *const c_void,
    lf: i32,
) -> bool {
    let (st, c) = unsafe { (&*st_ptr.cast::<CF2Store>(), &*c_ptr.cast::<CScopeCfgFull>()) };
    if st.spec.parent.is_null() || usize::from(c.shape.nmeas) == SIFT_SCOPE_MEAS_CAP {
        return false;
    }
    let cols = unsafe { (*st.schema).cols };
    for v in 0..st.ncols {
        let k = unsafe { sift_f2b_hook_mm_key_leaf(st_ptr.cast(), v) };
        if k >= 0
            && (lf == v || lf == k || lf == i32::from(unsafe { (*cols.add(v as usize)).parent }))
            && unsafe { sift_f2b_hook_cfg_map_selected(st_ptr, c_ptr, v) }
        {
            return true;
        }
    }
    false
}

pub(crate) unsafe fn sift_f2b_hook_mm_bind_from(
    c_ptr: *mut CScopeCfgFull,
    st_ptr: *const CF2Store,
    fr: i32,
) {
    let (c, st) = unsafe { (&mut *c_ptr, &*st_ptr) };
    let (ms, cols) = unsafe { (&*c.map_meas, (*st.schema).cols) };
    for i in (fr.max(0) as usize)..usize::from(ms.n) {
        let m = &ms.entry[i];
        let sl = usize::from(m.slot);
        let store_k = unsafe { (*cols.add(usize::from(m.val_leaf))).store };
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

unsafe fn bind_maps_inner(
    c_ptr: *mut c_void,
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    ms_ptr: *const c_void,
) {
    let c = unsafe { &mut *c_ptr.cast::<CScopeCfgFull>() };
    c.map_meas = ms_ptr.cast();
    unsafe { sift_f2b_hook_mm_bind_from(c_ptr.cast(), st_ptr.cast(), 0) };
    c.dset_filter_meas = unsafe { sift_dset_filter_pick(ms_ptr.cast(), c.list_meas.cast()) };
    if c.shape.ndsets > 0 && c.dset_filter_meas >= 0 {
        c.shape.ndsets = 2;
    }
}

pub(crate) unsafe fn sift_f2b_hook_mm_bind(
    c_ptr: *mut c_void,
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    ms_ptr: *const c_void,
) -> bool {
    let (c, st, ms) = unsafe {
        (
            &*c_ptr.cast::<CScopeCfgFull>(),
            &*st_ptr.cast::<CF2Store>(),
            &*ms_ptr.cast::<CScopeMapMeasures>(),
        )
    };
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
            || unsafe { sift_f2b_hook_mm_key_leaf(st_ptr.cast(), vl) } != i32::from(m.key_leaf)
            || !unsafe { sift_f2b_hook_cfg_kept(st_ptr, c.spec, vl) }
        {
            return false;
        }
    }
    unsafe { bind_maps_inner(c_ptr, st_ptr, ms_ptr) };
    true
}

pub(crate) unsafe fn sift_f2b_hook_mm_cuts_match(
    c_ptr: *const c_void,
    ms_ptr: *const CScopeMapMeasures,
) -> bool {
    let ms = unsafe { &*ms_ptr };
    for i in 0..usize::from(ms.n) {
        let m = &ms.entry[i];
        let ct = unsafe { sift_f2b_hook_cfg_measure_cuts(c_ptr, i32::from(m.val_leaf)) };
        if (m.has_bins != 0) != !ct.is_null() {
            return false;
        }
        if !ct.is_null()
            && (m.bin_cut[0] != unsafe { *ct } || m.bin_cut[1] != unsafe { *ct.add(1) })
        {
            return false;
        }
    }
    true
}

pub(crate) unsafe fn sift_f2b_hook_mm_of(
    c_ptr: *mut c_void,
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    m_ptr: *const SiftScopeMetaC,
) -> bool {
    let meta = unsafe { &*m_ptr };
    unsafe { sift_f2b_hook_mm_bind(c_ptr, st_ptr, (&raw const meta.map_meas).cast()) }
}

pub(crate) unsafe fn sift_f2b_hook_mm_match(c_ptr: *const c_void, ms_list: *const c_void) -> bool {
    let c = unsafe { &*c_ptr.cast::<CScopeCfgFull>() };
    let bs = base_measures_of(c);
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_pg_mm_match_list(c_ptr.cast(), bs, ms_list, &mut ok, &mut eb) };
    ok
}

pub(crate) use crate::scope::store::cfg::structs::sift_pg_mm_sort_put_rec as sift_f2b_hook_mm_sort_put;

pub(crate) unsafe fn sift_f2b_hook_mm_sort(
    c_ptr: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let kb = (unsafe { sift_pg_build_mem(c_ptr) } / 8 / 1024) as i32;
    unsafe { sift_pg_mm_sort_begin(kb, out, err) }
}

pub(crate) unsafe fn finalize_pick(
    im: *const CSiftScopeMapMeasure,
    ic: *const u64,
    nitems: u32,
    pre_inex: *const u16,
    npre: u32,
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    c_ptr: *mut c_void,
    ms_ptr: *mut c_void,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (st, c, ms) = (
            &*st_ptr.cast::<CF2Store>(),
            &*c_ptr.cast::<CScopeCfgFull>(),
            &mut *ms_ptr.cast::<CScopeMapMeasures>(),
        );
        let nl = st.ncols.max(1) as usize;
        let mut hcut = vec![false; nl];
        let mut cuts = vec![[0.0f64; 2]; nl];
        Phase::FinishMapsPick.visit();
        for v in 0..st.ncols.max(0) as usize {
            let ct = sift_f2b_hook_cfg_measure_cuts(c_ptr, v as i32);
            if !ct.is_null() {
                hcut[v] = true;
                cuts[v] = [*ct, *ct.add(1)];
            }
        }
        let allow_complete = !c.owner.is_null()
            && !c.spec.is_null()
            && !sift_f2s_lists_possible(st_ptr.cast(), c_ptr.cast());

        sift_rs_f2b_mm_rank_finalize(
            im,
            ic,
            nitems,
            pre_inex,
            npre,
            c.shape.nmeas,
            allow_complete,
            hcut.as_ptr(),
            cuts.as_ptr(),
            st.ncols as u32,
            ms.entry.as_mut_ptr(),
            &mut ms.n,
            &mut ms.built_n,
        );
        bind_maps_inner(c_ptr, st_ptr, ms_ptr);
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
    if l == 0 || (l as usize) >= SIFT_SCOPE_MAP_KEY_BYTES || !unsafe { sift_pg_utf8_valid(k, l) } {
        return false;
    }
    let mut e = *m;
    unsafe {
        ptr::copy_nonoverlapping(k.cast::<u8>(), e.key.as_mut_ptr(), l as usize);
        if let Some(f) = sink {
            f(arg, &e, cnt);
        }
    }
    true
}

pub(crate) unsafe fn for_each_map_granule(
    s_ptr: *mut CScopeSlot,
    part_ptr: *mut CSiftPart,
    pr: i32,
    k: i32,
    cx_name: *const c_char,
    err: *mut SiftErrBuf,
    mut body: impl FnMut(u32, &[bool], *mut SiftErrBuf) -> Result<bool, SiftStatus>,
) -> Result<bool, SiftStatus> {
    let (s, part) = unsafe { (&*s_ptr, &*part_ptr) };
    let mut want = vec![false; usize::from(part.hdr.ncols).max(1)];
    want[pr as usize] = true;
    want[k as usize] = true;
    let parent_cx = sift_host_current_mcxt();
    let mut cx = ptr::null_mut();
    crate::check_status(unsafe { sift_pg_mcxt_create(parent_cx, cx_name, false, &mut cx, err) })?;
    let mut ok = true;
    let mut status = SiftStatus::Ok;
    for off in 0..s.ng {
        if !ok {
            break;
        }
        status = unsafe { sift_host_check_interrupts(err) };
        if status != SiftStatus::Ok {
            break;
        }
        let old = unsafe { sift_pg_mcxt_switch(cx) };
        match body(s.phys_first + off, &want, err) {
            Ok(cont) => ok = cont,
            Err(st) => status = st,
        }
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        let _ = unsafe { sift_host_pg_mcxt_reset(cx, err) };
        if status != SiftStatus::Ok {
            break;
        }
    }
    let _ = unsafe { sift_host_pg_mcxt_delete(cx, err) };
    if status != SiftStatus::Ok {
        return Err(status);
    }
    Ok(ok)
}

pub(crate) unsafe fn scan_map_granules(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut c_void,
    part_ptr: *mut sift_pg_col::host::types::CSiftPart,
    pr: i32,
    k: i32,
    err: *mut SiftErrBuf,
    mut on_granule: impl FnMut(&[CSiftStrCell]) -> bool,
) -> Result<bool, SiftStatus> {
    let rel = unsafe { (*p_ptr).rel };
    unsafe {
        for_each_map_granule(
            s_ptr.cast(),
            part_ptr,
            pr,
            k,
            c"sift map complete granule".as_ptr(),
            err,
            |g, want, eb| {
                let mut ne = 0u32;
                let mut ks = ptr::null_mut();
                crate::check_status(sift_f2b_hook_mm_granule_elems(
                    rel,
                    part_ptr,
                    g,
                    want.as_ptr(),
                    pr,
                    k,
                    &mut ne,
                    &mut ks,
                    eb,
                ))?;
                let sl = if ne > 0 && !ks.is_null() {
                    slice::from_raw_parts(ks, ne as usize)
                } else {
                    &[]
                };
                Ok(on_granule(sl))
            },
        )
    }
}
