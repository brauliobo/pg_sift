use super::hooks_exec::{sift_rs_f2b_mm_key_append, sift_rs_f2b_mm_key_known, sift_rs_f2b_mm_raw_add_granule};
use super::map_cells::{CSiftGranuleDict, CSiftScopeMapMeasure, CSiftStrCell, sift_rs_f2b_map_accum_cells};
use super::mm_rt::{
    finalize_pick, for_each_map_granule, map_phys_of, phys_direct_triple, put_key_to_sink, scan_map_granules,
    sift_f2b_hook_mm_key_leaf, sift_f2b_hook_mm_possible, sift_f2b_hook_mm_sort,
};
use crate::f2::scope::common::SIFT_SCOPE_MAP_KEY_BYTES;
use crate::scope::store::Phase;
use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_map_selected;
use crate::scope::store::cfg::structs::{
    CBuildSharedCodecs, CF2Store, CGranuleView, CScopeMapMeasures, sift_pg_granule_ints, sift_pg_granule_read_open,
    sift_pg_granule_str_codes, sift_pg_granule_strs, sift_pg_part_dict_load, sift_pg_preagg_part_open,
    sift_pg_slot_leaf_exact, sift_pg_utf8_valid,
};
use crate::scope::store::delta::rt::sift_pg_over_slot_part;
use crate::scope::store::over::core::{CSiftMeasMask, SIFT_SCOPE_MEAS_CAP};
use crate::scope::store::pg::pred::finish_map_sort;
use crate::scope::store::structs::CScopeSlot;
use crate::scope::store::types::CScopeCursor;
use core::ffi::c_void;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::{SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, SIFT_PDIM_DICT32};
use sift_abi::{HostRel, SiftStatus};
use sift_pg_base::guard::opt_slice;
pub(crate) unsafe fn sift_f2b_hook_mm_count(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    sink: Option<unsafe extern "C" fn(*mut c_void, *const CSiftScopeMapMeasure, u64)>,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = p.f2_store();
        let mut part_ptr = ptr::null_mut();
        sift_pg_over_slot_part(p, s, &mut part_ptr)?;
        let mut pp_ptr = ptr::null();
        sift_pg_preagg_part_open(sift_pg_base::pg::held(p.rel), part_ptr, &mut pp_ptr)?;
        let cols = (*st.schema).cols;
        let cols_s = sift_pg_base::guard::opt_slice(cols, (st.ncols) as usize);
        for v in 0..st.ncols {
            let key = sift_f2b_hook_mm_key_leaf(p.f2_store(), v);
            if key < 0 || !sift_f2b_hook_cfg_map_selected(st, p.cfg(), v) {
                continue;
            }
            let par = i32::from(cols_s[v as usize].parent);
            let (k, vp, ppp) = phys_direct_triple(p, s, key, v, par)?;
            if k < 0 || vp < 0 {
                continue;
            }
            let mut m: CSiftScopeMapMeasure = sift_pg_base::zero::FromZeros::new_zeroed();
            m.val_leaf = v as u16;
            m.key_leaf = key as u16;
            let mut inex = ppp < 0;
            if !inex {
                for &ph in &[ppp, k, vp] {
                    let mut ex_ok = false;
                    sift_pg_slot_leaf_exact(p, s, ph, &mut ex_ok)?;
                    if !ex_ok {
                        inex = true;
                        break;
                    }
                }
            }
            let mut d_ptr = ptr::null();
            sift_pg_part_dict_load(p.rel.cast::<sift_abi::HostRel>().as_ref(), part_ptr, k, &mut d_ptr)?;
            if d_ptr.is_null() {
                let mut ok = !inex;
                if ok {
                    let mut mk = [[0u8; SIFT_SCOPE_MAP_KEY_BYTES]; SIFT_SCOPE_MEAS_CAP];
                    let mut ml = [0u32; SIFT_SCOPE_MEAS_CAP];
                    let mut mc = [0u64; SIFT_SCOPE_MEAS_CAP];
                    let mut mn = 0u32;
                    ok = scan_map_granules(p, s, &mut *part_ptr, ppp, k, |ks| {
                        sift_rs_f2b_mm_raw_add_granule(
                            &mut mk[..SIFT_SCOPE_MEAS_CAP],
                            &mut ml[..SIFT_SCOPE_MEAS_CAP],
                            &mut mc[..SIFT_SCOPE_MEAS_CAP],
                            &mut mn,
                            &ks,
                        )
                    })?;
                    for i in 0..(mn as usize) {
                        if !ok {
                            break;
                        }
                        ok = put_key_to_sink(sink, arg, &m, mk[i].as_ptr().cast(), ml[i], mc[i]);
                    }
                }
                if !ok {
                    let mut bad: CSiftScopeMapMeasure = sift_pg_base::zero::FromZeros::new_zeroed();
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
                sift_rs_f2b_map_accum_cells(&*p.rel, pp_ptr.cast(), cb, d.n, &mut cnts, &mut inex)?
            } else {
                false
            };
            if !cov && !inex && d.n > 0 && (d.n as usize) <= SIFT_SCOPE_MEAS_CAP {
                cnts.fill(1);
                cov = true;
            }
            if !cov && d.n > 0 && ppp >= 0 {
                cov =
                    for_each_map_granule(s, &mut *part_ptr, ppp, k, c"sift map count granule".as_ptr(), |g, want| {
                        let mut gd = CSiftGranuleDesc::default();
                        let mut gv: CGranuleView = sift_pg_base::zero::FromZeros::new_zeroed();
                        sift_pg_granule_read_open(&*p.rel, part_ptr, g, want.as_ptr(), &mut gd, &mut gv)?;
                        let nr = usize::from(gd.nrows);
                        let mut ln = vec![0i64; nr.max(1)];
                        let mut lnl = vec![false; nr.max(1)];
                        sift_pg_granule_ints(&gv, ppp, ln.as_mut_ptr(), lnl.as_mut_ptr())?;
                        let ne: u32 = (0..nr).map(|r| if lnl[r] { 0 } else { ln[r] as u32 }).sum();
                        if ne > 0 {
                            let mut cds = vec![0u32; ne as usize];
                            let mut kn = vec![false; ne as usize];
                            let mut gdct: CSiftGranuleDict = sift_pg_base::zero::FromZeros::new_zeroed();
                            let got_codes =
                                sift_pg_granule_str_codes(&gv, k, cds.as_mut_ptr(), kn.as_mut_ptr(), &mut gdct)?;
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
                    })?;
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
                let mut bad: CSiftScopeMapMeasure = sift_pg_base::zero::FromZeros::new_zeroed();
                bad.slot = u16::MAX;
                bad.val_leaf = v as u16;
                bad.key_leaf = key as u16;
                if let Some(f) = sink {
                    f(arg, &bad, 0);
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_mm_pick(
    sort: *mut c_void,
    st_ptr: &sift_pg_table::types::CSiftF2Store,
    c_ptr: *mut c_void,
    ms_ptr: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (im, ic) = finish_map_sort(sort)?;
        finalize_pick(&im, &ic[..im.len()], &[], st_ptr, &mut *c_ptr.cast(), &mut *ms_ptr.cast());
    }
    Ok(())
}
pub(crate) unsafe fn sift_f2b_hook_mm_from_p1(
    st_ptr: &sift_pg_table::types::CSiftF2Store,
    cd_ptr: *const CBuildSharedCodecs,
    c_ptr: &mut crate::scope::store::cfg::structs::CScopeCfgFull,
    ms_ptr: &mut CScopeMapMeasures,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *(core::ptr::from_mut(ms_ptr).cast::<CScopeMapMeasures>()) = sift_pg_base::zero::FromZeros::new_zeroed();
        if !sift_f2b_hook_mm_possible(
            &*core::ptr::from_ref(st_ptr).cast::<CF2Store>(),
            &*core::ptr::from_mut(c_ptr).cast::<crate::scope::store::cfg::structs::CScopeCfgFull>(),
        ) {
            *ok_out = true;
            return Ok(());
        }
        let st = &*core::ptr::from_ref(st_ptr).cast::<CF2Store>();
        if cd_ptr.is_null() {
            *ok_out = false;
            return Ok(());
        }
        let cd = &*cd_ptr.cast::<CBuildSharedCodecs>();
        if cd.scope_cols.is_null() || cd.ncols != st.ncols {
            *ok_out = false;
            return Ok(());
        }
        let cols = (*st.schema).cols;
        let mut im: Vec<CSiftScopeMapMeasure> = Vec::with_capacity(64);
        let mut ic: Vec<u64> = Vec::with_capacity(64);
        let mut pre: Vec<u16> = Vec::new();
        let mut ok = true;
        for v in 0..st.ncols {
            let key = sift_f2b_hook_mm_key_leaf(&*core::ptr::from_ref(st_ptr).cast::<CF2Store>(), v);
            if key < 0 || !sift_f2b_hook_cfg_map_selected(st, &*core::ptr::from_mut(c_ptr).cast(), v) {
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
            for (x, &freq) in opt_slice(kc.dict_freq, kc.dict_n as usize).iter().enumerate() {
                if freq == 0 {
                    continue;
                }
                let (dlen, dstr) = (*kc.dict_len.add(x), *kc.dict_str.add(x));
                if dlen == 0 || (dlen as usize) >= SIFT_SCOPE_MAP_KEY_BYTES || !sift_pg_utf8_valid(dstr, dlen) {
                    pre.push(v as u16);
                    continue;
                }
                let mut ent: CSiftScopeMapMeasure = sift_pg_base::zero::FromZeros::new_zeroed();
                ent.val_leaf = v as u16;
                ent.key_leaf = key as u16;
                sift_pg_base::guard::copy_opt(dstr.cast::<u8>(), ent.key.as_mut_ptr(), dlen as usize);
                im.push(ent);
                ic.push(freq);
            }
        }
        if ok {
            finalize_pick(&im, &ic[..im.len()], &pre, st_ptr, &mut *core::ptr::from_mut(c_ptr).cast(), ms_ptr);
        }
        *ok_out = ok;
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_mm_infer(
    sc_ptr: *mut CScopeCursor,
    c_ptr: *mut c_void,
    ms_ptr: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let sc = unsafe { &mut *sc_ptr };
    if !unsafe {
        sift_f2b_hook_mm_possible(
            &*sc.store.cast::<CF2Store>(),
            &*c_ptr.cast::<crate::scope::store::cfg::structs::CScopeCfgFull>(),
        )
    } {
        return Ok(());
    }
    let mut sort = ptr::null_mut();
    unsafe { sift_f2b_hook_mm_sort(&*c_ptr.cast(), &mut sort) }?;
    let nparts = unsafe { (*sc.input).nparts() };
    for i in 0..nparts {
        let p_ptr = unsafe { sc.part_at(i)? };
        let slot = unsafe { &(&(*p_ptr).slots())[0] };
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(sc.cx) };
        let rs = unsafe {
            sift_f2b_hook_mm_count(&*p_ptr, slot, Some(crate::scope::store::cfg::api::sift_f2s_maps_sort_put), sort)
        };
        drop(_mcxt);
        rs?;
    }
    unsafe { sift_f2b_hook_mm_pick(sort, &*sc.store, c_ptr, ms_ptr) }
}
pub(crate) unsafe fn sift_f2b_hook_mm_want(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    mm: CSiftMeasMask,
    w: &mut [bool],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ms_ptr = (p.cfg().map_meas).cast::<CScopeMapMeasures>();
        if ms_ptr.is_null() {
            return Ok(());
        }
        let ms = &*ms_ptr;
        for i in 0..usize::from(ms.n) {
            let m = &ms.entry[i];
            if mm.test(u32::from(m.slot))
                && let Some((pr, k, v)) = map_phys_of(p, s, m)?
            {
                w[pr as usize] = true;
                w[k as usize] = true;
                w[v as usize] = true;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_mm_part_exact(
    p_ptr: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    m_ptr: &CSiftScopeMapMeasure,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let Some((pr, k, v)) = map_phys_of(p_ptr, s, m_ptr)? else {
            return Ok(false);
        };
        let mut ok = true;
        for ph in [pr, k, v] {
            let mut ex = false;
            sift_pg_slot_leaf_exact(p_ptr, s, ph, &mut ex)?;
            if !ex {
                ok = false;
                break;
            }
        }
        Ok(ok)
    }
}
pub(crate) unsafe fn sift_f2b_hook_mm_granule_elems(
    rel: &HostRel,
    pt: &mut sift_pg_col::host::types::CSiftPart,
    g: u32,
    w: *const bool,
    par: i32,
    ch: i32,
    no: &mut u32,
    co: &mut *mut CSiftStrCell,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut gd = CSiftGranuleDesc::default();
        let mut gv: CGranuleView = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_pg_granule_read_open(rel, pt, g, w, &mut gd, &mut gv)?;
        let nr = usize::from(gd.nrows);
        let mut l = vec![0i64; nr.max(1)];
        let mut nl = vec![false; nr.max(1)];
        sift_pg_granule_ints(&gv, par, l.as_mut_ptr(), nl.as_mut_ptr())?;
        let n: u32 = (0..nr).map(|r| if nl[r] { 0 } else { l[r] as u32 }).sum();
        let cs = (crate::f2::scope::store::common::host_palloc(
            (n as usize).max(1) * core::mem::size_of::<CSiftStrCell>(),
            false,
        )?)
        .cast::<CSiftStrCell>();
        if cs.is_null() {
            return Err(crate::err_of(SiftStatus::ErrOom, "out of memory"));
        }
        if n > 0 {
            sift_pg_granule_strs(&gv, ch, cs)?;
        }
        *no = n;
        *co = cs;
        Ok(())
    }
}
/// The map measures that keys are looked up in, and added to when their owner grows them.
enum MapKeys<'a> {
    Known(&'a CScopeMapMeasures),
    Growing(&'a mut CScopeMapMeasures),
}
impl MapKeys<'_> {
    fn measures(&self) -> &CScopeMapMeasures {
        match self {
            Self::Known(ms) => ms,
            Self::Growing(ms) => ms,
        }
    }
    fn accept(&mut self, rep: &CSiftScopeMapMeasure, key: &[u8]) -> bool {
        Phase::MapKey.visit();
        match self {
            Self::Known(ms) => {
                let n = usize::from(ms.n).min(SIFT_SCOPE_MEAS_CAP);
                sift_rs_f2b_mm_key_known(&ms.entry[..n], rep, key)
            }
            Self::Growing(ms) => {
                let CScopeMapMeasures { entry, n, slot_cut, .. } = &mut **ms;
                sift_rs_f2b_mm_key_append(entry, n, slot_cut, rep, key)
            }
        }
    }
}
unsafe fn map_leaf_complete(
    p_ptr: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    keys: &mut MapKeys<'_>,
    rep: &CSiftScopeMapMeasure,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let Some((pr, k, v)) = map_phys_of(p_ptr, s, rep)? else {
            return Ok(false);
        };
        for ph in [pr, k, v] {
            let mut ex = false;
            sift_pg_slot_leaf_exact(p_ptr, s, ph, &mut ex)?;
            if !ex {
                return Ok(false);
            }
        }
        let (p, mut part) = (p_ptr, ptr::null_mut());
        sift_pg_over_slot_part(p_ptr, s, &mut part)?;
        let mut d_ptr = ptr::null();
        sift_pg_part_dict_load(p.rel.cast::<sift_abi::HostRel>().as_ref(), part, k, &mut d_ptr)?;
        if !d_ptr.is_null() {
            let d = &*d_ptr;
            for c in 0..(d.n as usize) {
                let (o0, o1) = (*d.off.add(c), *d.off.add(c + 1));
                let key = sift_pg_base::guard::opt_slice(d.bytes.add(o0 as usize).cast(), (o1 - o0) as usize);
                if !keys.accept(rep, key) {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        scan_map_granules(p_ptr, s, &mut *part, pr, k, |ks| {
            for cell in ks {
                if cell.isnull || !keys.accept(rep, sift_pg_base::guard::opt_slice(cell.p.cast(), (cell.len) as usize))
                {
                    return false;
                }
            }
            true
        })
    }
}
pub(crate) unsafe fn sift_f2b_hook_mm_slot_complete(
    p_ptr: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (p, mut ok) = (p_ptr, true);
        if p.slot_index(s) >= p.n.get() {
            let ms_ptr = (p.cfg().map_meas).cast::<CScopeMapMeasures>();
            if !ms_ptr.is_null() {
                let ms = &*ms_ptr;
                for i in 0..usize::from(ms.n) {
                    if !ok {
                        break;
                    }
                    let m = &ms.entry[i];
                    if !p.map_meas.test(u32::from(m.slot)) {
                        continue;
                    }
                    let first = (0..i)
                        .all(|j| !p.map_meas.test(u32::from(ms.entry[j].slot)) || ms.entry[j].val_leaf != m.val_leaf);
                    if first {
                        if m.complete == 0 {
                            ok = false;
                        } else {
                            ok = map_leaf_complete(p_ptr, s, &mut MapKeys::Known(ms), m)?;
                        }
                    }
                }
            }
        }
        Ok(ok)
    }
}
pub(crate) unsafe fn sift_f2b_hook_mm_append(
    p: &crate::scope::store::structs::CScopeParts,
    ms: &mut CScopeMapMeasures,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let meta = &*p.meta;
        let grows = (meta.list_meas[0] as u16) == 0;
        let mut keys = if grows { MapKeys::Growing(ms) } else { MapKeys::Known(ms) };
        Phase::MapsAppend.visit();
        let (mut ok, mut s_i) = (true, p.n.get() - 1);
        while s_i >= 0 && ok {
            let slot = &p.slots()[s_i as usize];
            if u64::from(slot.base) < meta.hdr.total_granules {
                break;
            }
            for i in 0..usize::from(keys.measures().n) {
                if !ok {
                    break;
                }
                let entry = &keys.measures().entry;
                let first = (0..i).all(|j| entry[j].val_leaf != entry[i].val_leaf);
                if first && entry[i].complete != 0 {
                    let rep = entry[i];
                    ok = map_leaf_complete(p, slot, &mut keys, &rep)?;
                }
            }
            s_i -= 1;
        }
        Ok(ok)
    }
}
