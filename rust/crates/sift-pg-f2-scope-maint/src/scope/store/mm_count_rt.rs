use super::hooks_exec::{sift_rs_f2b_mm_key_append, sift_rs_f2b_mm_key_known, sift_rs_f2b_mm_raw_add_granule};
use super::map_cells::{CSiftGranuleDict, CSiftScopeMapMeasure, CSiftStrCell, sift_rs_f2b_map_accum_cells};
use super::mm_rt::{
    finalize_pick, for_each_map_granule, map_phys_of, phys_direct_triple, put_key_to_sink, scan_map_granules,
    sift_f2b_hook_mm_key_leaf, sift_f2b_hook_mm_possible, sift_f2b_hook_mm_sort, sift_f2b_hook_mm_sort_put,
};
use crate::f2::scope::common::SIFT_SCOPE_MAP_KEY_BYTES;
use crate::scope::store::Phase;
use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_map_selected;
use crate::scope::store::cfg::structs::{
    CBuildSharedCodecs, CF2Store, CGranuleView, CScopeMapMeasures, sift_pg_granule_ints, sift_pg_granule_read_open,
    sift_pg_granule_str_codes, sift_pg_granule_strs, sift_pg_part_dict_load, sift_pg_preagg_part_open,
    sift_pg_utf8_valid,
};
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
pub(crate) fn sift_f2b_hook_mm_count(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    mut sink: impl FnMut(&CSiftScopeMapMeasure, u64) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = p.f2_store();
        let part_ptr = s.open_part(p)?.as_ptr();
        let mut pp_ptr = ptr::null();
        sift_pg_preagg_part_open(p.relation(), &mut *part_ptr, &mut pp_ptr)?;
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
                    let ex_ok = s.leaf_exact(p, ph)?;
                    if !ex_ok {
                        inex = true;
                        break;
                    }
                }
            }
            let mut d_ptr = ptr::null();
            sift_pg_part_dict_load(p.base_relation(), &mut *part_ptr, k, &mut d_ptr)?;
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
                        ok = put_key_to_sink(&mut sink, &m, &mk[i][..ml[i] as usize], mc[i])?;
                    }
                }
                if !ok {
                    let mut bad: CSiftScopeMapMeasure = sift_pg_base::zero::FromZeros::new_zeroed();
                    bad.slot = u16::MAX;
                    bad.val_leaf = v as u16;
                    bad.key_leaf = key as u16;
                    sink(&bad, 0)?;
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
                sift_rs_f2b_map_accum_cells(p.relation(), &*pp_ptr, cb, d.n, &mut cnts, &mut inex)?
            } else {
                false
            };
            if !cov && !inex && d.n > 0 && (d.n as usize) <= SIFT_SCOPE_MEAS_CAP {
                cnts.fill(1);
                cov = true;
            }
            if !cov && d.n > 0 && ppp >= 0 {
                cov = for_each_map_granule(
                    s,
                    usize::from((*part_ptr).hdr().ncols),
                    ppp,
                    k,
                    c"sift map count granule",
                    |g, want| {
                        let mut gd = CSiftGranuleDesc::default();
                        let mut gv: CGranuleView = sift_pg_base::zero::FromZeros::new_zeroed();
                        sift_pg_granule_read_open(p.relation(), &mut *part_ptr, g, want, &mut gd, &mut gv)?;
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
                    },
                )?;
            }
            if !cov && d.n > 0 {
                inex = true;
            }
            let offs = opt_slice(d.off, d.n as usize + 1);
            let dbytes = opt_slice(d.bytes.cast::<u8>(), offs.last().copied().unwrap_or(0) as usize);
            for c_i in 0..(d.n as usize) {
                let cnt = if cov { cnts[c_i] } else { 1 };
                let kbytes = &dbytes[offs[c_i] as usize..offs[c_i + 1] as usize];
                if !put_key_to_sink(&mut sink, &m, kbytes, cnt)? {
                    inex = true;
                }
            }
            if inex {
                let mut bad: CSiftScopeMapMeasure = sift_pg_base::zero::FromZeros::new_zeroed();
                bad.slot = u16::MAX;
                bad.val_leaf = v as u16;
                bad.key_leaf = key as u16;
                sink(&bad, 0)?;
            }
        }
        Ok(())
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_f2b_hook_mm_pick(sort: *mut c_void, st_ptr: &sift_pg_table::types::CSiftF2Store, c_ptr: *mut c_void, ms_ptr: *mut c_void,) -> Result<(), sift_host::SiftError> => { { let (im, ic) = finish_map_sort(&mut *sort)?; finalize_pick(&im, &ic[..im.len()], &[], st_ptr, &mut *c_ptr.cast(), &mut *ms_ptr.cast()); } Ok(()) };
}
pub(crate) fn sift_f2b_hook_mm_from_p1(
    st_ptr: &sift_pg_table::types::CSiftF2Store,
    cd_opt: Option<&CBuildSharedCodecs>,
    c_ptr: &mut crate::scope::store::cfg::structs::CScopeCfgFull,
    ms_ptr: &mut CScopeMapMeasures,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ms_ptr = sift_pg_base::zero::FromZeros::new_zeroed();
        let st = &*core::ptr::from_ref(st_ptr).cast::<CF2Store>();
        if !sift_f2b_hook_mm_possible(st, c_ptr) {
            *ok_out = true;
            return Ok(());
        }
        let Some(cd) = cd_opt else {
            *ok_out = false;
            return Ok(());
        };
        if cd.scope_cols.is_null() || cd.ncols != st.ncols {
            *ok_out = false;
            return Ok(());
        }
        let ncols = st.ncols.max(0) as usize;
        let cols = opt_slice((*st.schema).cols, ncols);
        let scols = opt_slice(cd.scope_cols, ncols);
        let dicts = opt_slice(cd.dicts, ncols);
        let mut im: Vec<CSiftScopeMapMeasure> = Vec::with_capacity(64);
        let mut ic: Vec<u64> = Vec::with_capacity(64);
        let mut pre: Vec<u16> = Vec::new();
        let mut ok = true;
        for v in 0..st.ncols {
            let key = sift_f2b_hook_mm_key_leaf(&*core::ptr::from_ref(st_ptr).cast::<CF2Store>(), v);
            if key < 0 || !sift_f2b_hook_cfg_map_selected(st, &*core::ptr::from_mut(c_ptr).cast(), v) {
                continue;
            }
            let par = i32::from(cols[v as usize].parent);
            let kc = &scols[key as usize];
            if kc.dict_overflow {
                ok = false;
                break;
            }
            if scols[v as usize].has_exc || kc.has_exc || (par >= 0 && scols[par as usize].has_exc) {
                pre.push(v as u16);
            }
            if dicts[key as usize].is_null() {
                continue;
            }
            let dlen_s = opt_slice(kc.dict_len, kc.dict_n as usize);
            let dstr_s = opt_slice(kc.dict_str, kc.dict_n as usize);
            for (x, &freq) in opt_slice(kc.dict_freq, kc.dict_n as usize).iter().enumerate() {
                if freq == 0 {
                    continue;
                }
                let (dlen, dstr) = (dlen_s[x], dstr_s[x]);
                let dbytes = opt_slice(dstr.cast::<u8>(), dlen as usize);
                if dlen == 0
                    || (dlen as usize) >= SIFT_SCOPE_MAP_KEY_BYTES
                    || dstr.is_null()
                    || !sift_pg_utf8_valid(dbytes)
                {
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
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_f2b_hook_mm_infer(sc_ptr: *mut CScopeCursor, c_ptr: *mut c_void, ms_ptr: *mut c_void,) -> Result<(), sift_host::SiftError> => { let sc = { &mut *sc_ptr }; if !{ sift_f2b_hook_mm_possible( &*sc.store.cast::<CF2Store>(), &*c_ptr.cast::<crate::scope::store::cfg::structs::CScopeCfgFull>(), ) } { return Ok(()); } let mut sort = ptr::null_mut(); { sift_f2b_hook_mm_sort(&*c_ptr.cast(), &mut sort) }?; let nparts = { (*sc.input).nparts() }; for i in 0..nparts { let p_ptr = { sc.part_at(i)? }; let slot = { &(&(*p_ptr).slots())[0] }; let _mcxt = { sift_pg_base::pg::PgMcxtGuard::switch(sc.cx) }; let rs = { sift_f2b_hook_mm_count(&*p_ptr, slot, |m, count| sift_f2b_hook_mm_sort_put(sort, m, count)) }; drop(_mcxt); rs?; } sift_f2b_hook_mm_pick(sort, &*sc.store, c_ptr, ms_ptr) };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2b_hook_mm_want(p: &crate::scope::store::structs::CScopeParts, s: &CScopeSlot, mm: CSiftMeasMask, w: &mut [bool],) -> Result<(), sift_host::SiftError> => { let ms_ptr = (p.cfg().map_meas).cast::<CScopeMapMeasures>(); if ms_ptr.is_null() { return Ok(()); } let ms = &*ms_ptr; for i in 0..usize::from(ms.n) { let m = &ms.entry[i]; if mm.test(u32::from(m.slot)) && let Some((pr, k, v)) = map_phys_of(p, s, m)? { w[pr as usize] = true; w[k as usize] = true; w[v as usize] = true; } } Ok(()) };
}
pub(crate) fn sift_f2b_hook_mm_part_exact(
    p_ptr: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    m_ptr: &CSiftScopeMapMeasure,
) -> Result<bool, sift_host::SiftError> {
    {
        let Some((pr, k, v)) = map_phys_of(p_ptr, s, m_ptr)? else {
            return Ok(false);
        };
        let mut ok = true;
        for ph in [pr, k, v] {
            let ex = s.leaf_exact(p_ptr, ph)?;
            if !ex {
                ok = false;
                break;
            }
        }
        Ok(ok)
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2b_hook_mm_granule_elems(
    rel: &HostRel,
    pt: &mut sift_pg_col::host::types::CSiftPart,
    g: u32,
    want: &[bool],
    par: i32,
    ch: i32,
    no: &mut u32,
    co: &mut *mut CSiftStrCell,
) -> Result<(), sift_host::SiftError> => {
        let mut gd = CSiftGranuleDesc::default();
        let mut gv: CGranuleView = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_pg_granule_read_open(rel, pt, g, want, &mut gd, &mut gv)?;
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
    };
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
crate::scope::store::pg::pg_safe_fns! {
    map_leaf_complete(
    p_ptr: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    keys: &mut MapKeys<'_>,
    rep: &CSiftScopeMapMeasure,
) -> Result<bool, sift_host::SiftError> => {
        let Some((pr, k, v)) = map_phys_of(p_ptr, s, rep)? else {
            return Ok(false);
        };
        for ph in [pr, k, v] {
            let ex = s.leaf_exact(p_ptr, ph)?;
            if !ex {
                return Ok(false);
            }
        }
        let p = p_ptr;
        let part = s.open_part(p_ptr)?.as_mut();
        let mut d_ptr = ptr::null();
        sift_pg_part_dict_load(p.base_relation(), part, k, &mut d_ptr)?;
        if !d_ptr.is_null() {
            let d = &*d_ptr;
            let offs = opt_slice(d.off, d.n as usize + 1);
            let dbytes = opt_slice(d.bytes.cast::<u8>(), offs.last().copied().unwrap_or(0) as usize);
            for c in 0..(d.n as usize) {
                if !keys.accept(rep, &dbytes[offs[c] as usize..offs[c + 1] as usize]) {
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
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2b_hook_mm_slot_complete(
    p_ptr: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
) -> Result<bool, sift_host::SiftError> => {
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
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2b_hook_mm_append(
    p: &crate::scope::store::structs::CScopeParts,
    ms: &mut CScopeMapMeasures,
) -> Result<bool, sift_host::SiftError> => {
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
    };
}
