//! Pure-Rust map-measure counting, P1 inference, and slot-completeness
//! runtime orchestration (split from `mm_rt.rs`).

use crate::scope::store::Phase;
use core::ffi::c_void;
use core::ptr;

use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::{SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, SIFT_PDIM_DICT32};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::c::sift_host_free;

use super::hooks_exec::{sift_rs_f2b_mm_key_append, sift_rs_f2b_mm_raw_add_granule};
use super::map_cells::{CSiftGranuleDict, CSiftScopeMapMeasure, CSiftStrCell};
use super::mm_rt::{
    finalize_pick, for_each_map_granule, map_phys_of, phys_direct_triple, put_key_to_sink,
    scan_map_granules, sift_f2b_hook_mm_key_leaf, sift_f2b_hook_mm_possible, sift_f2b_hook_mm_sort,
};
use super::pg_leaf::sift_pg_mcxt_switch;
use super::scan_rt::sift_f2b_hook_cursor_part_run;
use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_map_selected;
use crate::scope::store::cfg::structs::CBuildSharedCodecs;
use crate::scope::store::cfg::structs::CF2Store;
use crate::scope::store::cfg::structs::CGranuleView;
use crate::scope::store::cfg::structs::CScopeMapMeasures;
use crate::scope::store::cfg::structs::sift_pg_granule_ints;
use crate::scope::store::cfg::structs::sift_pg_granule_read_open;
use crate::scope::store::cfg::structs::sift_pg_granule_str_codes;
use crate::scope::store::cfg::structs::sift_pg_granule_strs;
use crate::scope::store::cfg::structs::sift_pg_mm_sort_finish_all;
use crate::scope::store::cfg::structs::sift_pg_part_dict_load;
use crate::scope::store::cfg::structs::sift_pg_preagg_part_open;
use crate::scope::store::cfg::structs::sift_pg_slot_leaf_exact;
use crate::scope::store::cfg::structs::sift_pg_utf8_valid;
use crate::scope::store::delta::api::sift_f2s_map_accum_cells;
use crate::scope::store::delta::rt::sift_pg_over_slot_part;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::over::core::SIFT_SCOPE_MEAS_CAP;
use crate::scope::store::types::CScopeCursor;

use crate::f2::scope::common::SIFT_SCOPE_MAP_KEY_BYTES;

pub(crate) unsafe fn sift_f2b_hook_mm_count(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    sink: Option<unsafe extern "C" fn(*mut c_void, *const CSiftScopeMapMeasure, u64)>,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = &*p_ptr;
        let st = &*p.store.cast::<CF2Store>();
        let mut part_ptr = ptr::null_mut();
        crate::try_status!(sift_pg_over_slot_part(
            p_ptr,
            s_ptr.cast(),
            &mut part_ptr,
            err
        ));
        let mut pp_ptr = ptr::null();
        let rs = sift_pg_preagg_part_open(p.rel, part_ptr, &mut pp_ptr, err);
        sift_pg_base::try_status!(rs);
        let cols = (*st.schema).cols;
        for v in 0..st.ncols {
            let key = sift_f2b_hook_mm_key_leaf(p.store.cast(), v);
            if key < 0 || !sift_f2b_hook_cfg_map_selected(p.store, p.sc.cast(), v) {
                continue;
            }
            let par = i32::from((*cols.add(v as usize)).parent);
            let (k, vp, ppp) = match phys_direct_triple(p_ptr, s_ptr, key, v, par, err) {
                Ok(t) => t,
                Err(rs) => return rs,
            };
            if k < 0 || vp < 0 {
                continue;
            }
            let mut m: CSiftScopeMapMeasure = core::mem::zeroed();
            m.val_leaf = v as u16;
            m.key_leaf = key as u16;
            let mut inex = ppp < 0;
            if !inex {
                for &ph in &[ppp, k, vp] {
                    let mut ex_ok = false;
                    crate::try_status!(sift_pg_slot_leaf_exact(p_ptr, s_ptr, ph, &mut ex_ok, err));
                    if !ex_ok {
                        inex = true;
                        break;
                    }
                }
            }
            let mut d_ptr = ptr::null();
            crate::try_status!(sift_pg_part_dict_load(p.rel, part_ptr, k, &mut d_ptr, err));
            if d_ptr.is_null() {
                let mut ok = !inex;
                if ok {
                    let mut mk = [[0u8; SIFT_SCOPE_MAP_KEY_BYTES]; SIFT_SCOPE_MEAS_CAP];
                    let mut ml = [0u32; SIFT_SCOPE_MEAS_CAP];
                    let mut mc = [0u64; SIFT_SCOPE_MEAS_CAP];
                    let mut mn = 0u32;
                    ok = match scan_map_granules(p_ptr, s_ptr, part_ptr, ppp, k, err, |ks| {
                        sift_rs_f2b_mm_raw_add_granule(
                            mk.as_mut_ptr(),
                            ml.as_mut_ptr(),
                            mc.as_mut_ptr(),
                            &mut mn,
                            ks.as_ptr(),
                            ks.len() as u32,
                        )
                    }) {
                        Ok(v) => v,
                        Err(e) => return e,
                    };
                    for i in 0..(mn as usize) {
                        if !ok {
                            break;
                        }
                        ok = put_key_to_sink(sink, arg, &m, mk[i].as_ptr().cast(), ml[i], mc[i]);
                    }
                }
                if !ok {
                    let mut bad: CSiftScopeMapMeasure = core::mem::zeroed();
                    bad.slot = u16::MAX;
                    bad.val_leaf = v as u16;
                    bad.key_leaf = key as u16;
                    if let Some(f) = sink {
                        f(arg, &bad, 0);
                    }
                }
                continue;
            }
            let d = &*d_ptr;
            let mut cnts = vec![0u64; d.n as usize];
            let mut cb = -1i32;
            if !pp_ptr.is_null() {
                let pp = &*pp_ptr;
                let ncubes = i32::from(u16::from_ne_bytes([pp.hdr_pad[6], pp.hdr_pad[7]]));
                for ci in 0..ncubes.min(48) as usize {
                    let cdesc = &pp.cube[ci];
                    if (cdesc.flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS
                        && cdesc.ndims == 1
                        && cdesc.dim_kind[0] == SIFT_PDIM_DICT32
                        && i32::from(cdesc.dim_leaf[0]) == k
                    {
                        cb = ci as i32;
                        break;
                    }
                }
            }
            let mut cov = if cb >= 0 {
                sift_f2s_map_accum_cells(
                    p.rel,
                    pp_ptr.cast(),
                    cb,
                    d.n,
                    cnts.as_mut_ptr(),
                    &mut inex,
                )
            } else {
                false
            };
            if !cov && !inex && d.n > 0 && (d.n as usize) <= SIFT_SCOPE_MEAS_CAP {
                cnts.fill(1);
                cov = true;
            }
            if !cov && d.n > 0 && ppp >= 0 {
                cov = match for_each_map_granule(
                    s_ptr.cast(),
                    part_ptr,
                    ppp,
                    k,
                    c"sift map count granule".as_ptr(),
                    err,
                    |g, want, eb| {
                        let mut gd: CSiftGranuleDesc = core::mem::zeroed();
                        let mut gv: CGranuleView = core::mem::zeroed();
                        crate::check_status(sift_pg_granule_read_open(
                            p.rel,
                            part_ptr,
                            g,
                            want.as_ptr(),
                            &mut gd,
                            &mut gv,
                            eb,
                        ))?;
                        let nr = usize::from(gd.nrows);
                        let mut ln = vec![0i64; nr.max(1)];
                        let mut lnl = vec![false; nr.max(1)];
                        let rs =
                            sift_pg_granule_ints(&gv, ppp, ln.as_mut_ptr(), lnl.as_mut_ptr(), eb);
                        if rs != SiftStatus::Ok {
                            return Err(rs);
                        }
                        let ne: u32 = (0..nr).map(|r| if lnl[r] { 0 } else { ln[r] as u32 }).sum();
                        if ne > 0 {
                            let mut cds = vec![0u32; ne as usize];
                            let mut kn = vec![false; ne as usize];
                            let mut gdct: CSiftGranuleDict = core::mem::zeroed();
                            let mut got_codes = false;
                            crate::check_status(sift_pg_granule_str_codes(
                                &gv,
                                k,
                                cds.as_mut_ptr(),
                                kn.as_mut_ptr(),
                                &mut gdct,
                                &mut got_codes,
                                eb,
                            ))?;
                            if !got_codes || !gdct.part {
                                return Ok(false);
                            }
                            for e in 0..(ne as usize) {
                                if !kn[e] && cds[e] < d.n {
                                    cnts[cds[e] as usize] += 1;
                                } else {
                                    inex = true;
                                }
                            }
                        }
                        Ok(true)
                    },
                ) {
                    Ok(v) => v,
                    Err(rs) => return rs,
                };
            }
            if !cov && d.n > 0 {
                inex = true;
            }
            for c_i in 0..(d.n as usize) {
                let (o0, o1) = (*d.off.add(c_i), *d.off.add(c_i + 1));
                let cnt = if cov { cnts[c_i] } else { 1 };
                if !put_key_to_sink(sink, arg, &m, d.bytes.add(o0 as usize), o1 - o0, cnt) {
                    inex = true;
                }
            }
            if inex {
                let mut bad: CSiftScopeMapMeasure = core::mem::zeroed();
                bad.slot = u16::MAX;
                bad.val_leaf = v as u16;
                bad.key_leaf = key as u16;
                if let Some(f) = sink {
                    f(arg, &bad, 0);
                }
            }
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_f2b_hook_mm_pick(
    sort: *mut c_void,
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    c_ptr: *mut c_void,
    ms_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut im = ptr::null_mut();
    let mut ic = ptr::null_mut();
    let mut n = 0u32;
    crate::try_status!(unsafe { sift_pg_mm_sort_finish_all(sort, &mut im, &mut ic, &mut n, err) });
    unsafe {
        finalize_pick(im, ic, n, ptr::null(), 0, st_ptr, c_ptr, ms_ptr);
        sift_host_free(ic);
        sift_host_free(im);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_mm_from_p1(
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    cd_ptr: *const c_void,
    c_ptr: *mut c_void,
    ms_ptr: *mut c_void,
    ok_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        ptr::write_bytes(ms_ptr.cast::<CScopeMapMeasures>(), 0, 1);
        if !sift_f2b_hook_mm_possible(st_ptr, c_ptr) {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let st = &*st_ptr.cast::<CF2Store>();
        if cd_ptr.is_null() {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let cd = &*cd_ptr.cast::<CBuildSharedCodecs>();
        if cd.scope_cols.is_null() || cd.ncols != st.ncols {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let cols = (*st.schema).cols;
        let mut im: Vec<CSiftScopeMapMeasure> = Vec::with_capacity(64);
        let mut ic: Vec<u64> = Vec::with_capacity(64);
        let mut pre: Vec<u16> = Vec::new();
        let mut ok = true;
        for v in 0..st.ncols {
            let key = sift_f2b_hook_mm_key_leaf(st_ptr.cast(), v);
            if key < 0 || !sift_f2b_hook_cfg_map_selected(st_ptr, c_ptr, v) {
                continue;
            }
            let par = i32::from((*cols.add(v as usize)).parent);
            let kc = &*cd.scope_cols.add(key as usize);
            if kc.dict_overflow {
                ok = false;
                break;
            }
            if (*cd.scope_cols.add(v as usize)).has_exc
                || kc.has_exc
                || (par >= 0 && (*cd.scope_cols.add(par as usize)).has_exc)
            {
                pre.push(v as u16);
            }
            if (*cd.dicts.add(key as usize)).is_null() {
                continue;
            }
            for (x, &freq) in sift_pg_base::guard::opt_slice(kc.dict_freq, kc.dict_n as usize)
                .iter()
                .enumerate()
            {
                if freq == 0 {
                    continue;
                }
                let (dlen, dstr) = (*kc.dict_len.add(x), *kc.dict_str.add(x));
                if dlen == 0
                    || (dlen as usize) >= SIFT_SCOPE_MAP_KEY_BYTES
                    || !sift_pg_utf8_valid(dstr, dlen)
                {
                    pre.push(v as u16);
                    continue;
                }
                let mut ent: CSiftScopeMapMeasure = core::mem::zeroed();
                ent.val_leaf = v as u16;
                ent.key_leaf = key as u16;

                ptr::copy_nonoverlapping(dstr.cast::<u8>(), ent.key.as_mut_ptr(), dlen as usize);

                im.push(ent);
                ic.push(freq);
            }
        }
        if ok {
            finalize_pick(
                im.as_ptr(),
                ic.as_ptr(),
                im.len() as u32,
                pre.as_ptr(),
                pre.len() as u32,
                st_ptr,
                c_ptr,
                ms_ptr,
            );
        }
        *ok_out = ok;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_f2b_hook_mm_infer(
    sc_ptr: *mut c_void,
    c_ptr: *mut c_void,
    ms_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = unsafe { &*sc_ptr.cast::<CScopeCursor>() };
    if !unsafe { sift_f2b_hook_mm_possible(sc.store, c_ptr) } {
        return SiftStatus::Ok;
    }
    let mut sort = ptr::null_mut();
    crate::try_status!(unsafe { sift_f2b_hook_mm_sort(c_ptr, &mut sort, err) });
    let nparts = unsafe { (*sc.input).nparts };
    for i in 0..nparts {
        let mut p_ptr = ptr::null_mut();
        crate::try_status!(unsafe { sift_f2b_hook_cursor_part_run(sc_ptr, i, &mut p_ptr, err) });
        let s_ptr = unsafe { (*p_ptr).s }.cast::<c_void>();
        let old = unsafe { sift_pg_mcxt_switch(sc.cx) };
        let rs = unsafe {
            sift_f2b_hook_mm_count(
                p_ptr,
                s_ptr,
                Some(crate::scope::store::cfg::api::sift_f2s_maps_sort_put),
                sort,
                err,
            )
        };
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        sift_pg_base::try_status!(rs);
    }
    unsafe { sift_f2b_hook_mm_pick(sort, sc.store, c_ptr, ms_ptr, err) }
}

pub(crate) unsafe fn sift_f2b_hook_mm_want(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    mm: CSiftMeasMask,
    w: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_ptr };
    let ms_ptr = unsafe { (*p.sc).map_meas }.cast::<CScopeMapMeasures>();
    if ms_ptr.is_null() {
        return SiftStatus::Ok;
    }
    let ms = unsafe { &*ms_ptr };
    for i in 0..usize::from(ms.n) {
        let m = &ms.entry[i];
        if mm.test(u32::from(m.slot)) {
            if let Some((pr, k, v)) = match unsafe { map_phys_of(p_ptr, s_ptr, m, err) } {
                Ok(v) => v,
                Err(e) => return e,
            } {
                unsafe {
                    *w.add(pr as usize) = true;
                    *w.add(k as usize) = true;
                    *w.add(v as usize) = true;
                }
            }
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_mm_part_exact(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    m_ptr: *const CSiftScopeMapMeasure,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let m = unsafe { &*m_ptr };
    let Some((pr, k, v)) = (match unsafe { map_phys_of(p_ptr, s_ptr, m, err) } {
        Ok(v) => v,
        Err(e) => return e,
    }) else {
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    };
    let mut ok = true;
    for ph in [pr, k, v] {
        let mut ex = false;
        crate::try_status!(unsafe { sift_pg_slot_leaf_exact(p_ptr, s_ptr, ph, &mut ex, err) });
        if !ex {
            ok = false;
            break;
        }
    }
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_mm_granule_elems(
    rel: *mut HostRel,
    pt: *mut sift_pg_col::host::types::CSiftPart,
    g: u32,
    w: *const bool,
    par: i32,
    ch: i32,
    no: *mut u32,
    co: *mut *mut CSiftStrCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut gd = CSiftGranuleDesc::default();
    let mut gv: CGranuleView = unsafe { core::mem::zeroed() };
    crate::try_status!(unsafe { sift_pg_granule_read_open(rel, pt, g, w, &mut gd, &mut gv, err) });
    let nr = usize::from(gd.nrows);
    let mut l = vec![0i64; nr.max(1)];
    let mut nl = vec![false; nr.max(1)];
    crate::try_status!(unsafe {
        sift_pg_granule_ints(&gv, par, l.as_mut_ptr(), nl.as_mut_ptr(), err)
    });
    let n: u32 = (0..nr).map(|r| if nl[r] { 0 } else { l[r] as u32 }).sum();
    let cs = unsafe {
        crate::f2::scope::store::common::host_alloc_cur(
            (n as usize).max(1) * core::mem::size_of::<CSiftStrCell>(),
            false,
            err,
        )
    }
    .cast::<CSiftStrCell>();
    if cs.is_null() {
        return SiftStatus::ErrOom;
    }
    if n > 0 {
        crate::try_status!(unsafe { sift_pg_granule_strs(&gv, ch, cs, err) });
    }
    unsafe {
        *no = n;
        *co = cs;
    }
    SiftStatus::Ok
}

unsafe fn map_key_check_or_append(
    ms: *const CScopeMapMeasures,
    rep: *const CSiftScopeMapMeasure,
    s: *const u8,
    l: u32,
    ap: *mut CScopeMapMeasures,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        Phase::MapKey.visit();
        if !ap.is_null() {
            let a = &mut *ap;
            return sift_rs_f2b_mm_key_append(
                a.entry.as_mut_ptr(),
                &mut a.n,
                a.slot_cut.as_mut_ptr(),
                rep,
                s,
                l,
                true,
            );
        }
        let m = &*ms;
        let mut n_ro = m.n;

        sift_rs_f2b_mm_key_append(
            m.entry.as_ptr().cast_mut(),
            &mut n_ro,
            m.slot_cut.as_ptr().cast_mut(),
            rep,
            s,
            l,
            false,
        )
    }
}

unsafe fn map_leaf_complete(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    ms: *const CScopeMapMeasures,
    rep: &CSiftScopeMapMeasure,
    ap: *mut CScopeMapMeasures,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let Some((pr, k, v)) = map_phys_of(p_ptr, s_ptr, rep, err)? else {
            return Ok(false);
        };
        for ph in [pr, k, v] {
            let mut ex = false;
            crate::check_status(sift_pg_slot_leaf_exact(p_ptr, s_ptr, ph, &mut ex, err))?;
            if !ex {
                return Ok(false);
            }
        }
        let p = &*p_ptr;
        let mut part = ptr::null_mut();
        crate::check_status(sift_pg_over_slot_part(p_ptr, s_ptr.cast(), &mut part, err))?;
        let mut d_ptr = ptr::null();
        crate::check_status(sift_pg_part_dict_load(p.rel, part, k, &mut d_ptr, err))?;
        if !d_ptr.is_null() {
            let d = &*d_ptr;
            for c in 0..(d.n as usize) {
                let (o0, o1) = (*d.off.add(c), *d.off.add(c + 1));
                if !map_key_check_or_append(ms, rep, d.bytes.add(o0 as usize).cast(), o1 - o0, ap) {
                    return Ok(false);
                }
            }
            return Ok(true);
        }

        scan_map_granules(p_ptr, s_ptr, part, pr, k, err, |ks| {
            for cell in ks {
                if cell.isnull || !map_key_check_or_append(ms, rep, cell.p.cast(), cell.len, ap) {
                    return false;
                }
            }
            true
        })
    }
}

pub(crate) unsafe fn sift_f2b_hook_mm_slot_complete(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_ptr };
    let mut ok = true;
    let s_end = unsafe { p.s.add(p.n.max(0) as usize) }.cast::<c_void>();
    if (s_ptr as usize) >= (s_end as usize) {
        let ms_ptr = unsafe { (*p.sc).map_meas }.cast::<CScopeMapMeasures>();
        if !ms_ptr.is_null() {
            let ms = unsafe { &*ms_ptr };
            for i in 0..usize::from(ms.n) {
                if !ok {
                    break;
                }
                let m = &ms.entry[i];
                if !p.map_meas.test(u32::from(m.slot)) {
                    continue;
                }
                let first = (0..i).all(|j| {
                    !p.map_meas.test(u32::from(ms.entry[j].slot))
                        || ms.entry[j].val_leaf != m.val_leaf
                });
                if first {
                    if m.complete == 0 {
                        ok = false;
                    } else {
                        ok = match unsafe {
                            map_leaf_complete(p_ptr, s_ptr, ms_ptr, m, ptr::null_mut(), err)
                        } {
                            Ok(v) => v,
                            Err(e) => return e,
                        };
                    }
                }
            }
        }
    }
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_mm_append(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    ms_ptr: *mut CScopeMapMeasures,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_ptr };
    let meta = unsafe { &*p.meta };
    let ap = if (meta.list_meas[0] as u16) == 0 {
        ms_ptr
    } else {
        ptr::null_mut()
    };
    let ms = unsafe { &*ms_ptr };
    Phase::MapsAppend.visit();
    let mut ok = true;
    let mut s_i = p.n - 1;
    while s_i >= 0 && ok {
        let slot = unsafe { p.s.add(s_i as usize) };
        if u64::from(unsafe { (*slot).base }) < meta.hdr.total_granules {
            break;
        }
        let n = usize::from(ms.n);
        for i in 0..n {
            if !ok {
                break;
            }
            let first = (0..i).all(|j| ms.entry[j].val_leaf != ms.entry[i].val_leaf);
            if first && ms.entry[i].complete != 0 {
                ok = match unsafe {
                    map_leaf_complete(p_ptr, slot.cast(), ms_ptr, &ms.entry[i], ap, err)
                } {
                    Ok(v) => v,
                    Err(e) => return e,
                };
            }
        }
        s_i -= 1;
    }
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}
