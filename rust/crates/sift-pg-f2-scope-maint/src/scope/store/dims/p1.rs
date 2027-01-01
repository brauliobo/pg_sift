use crate::f2::scope::common::{SIFT_SCOPE_DIM_GROUPS, SIFT_SCOPE_DIMS_CAP};
use crate::scope::store::host_palloc;
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_pg_base::pg::alloc_typed;
pub(crate) const SIFT_F2S_DIM_STR_MAX: u32 = 63;
const SIFT_F2S_DIM_CELL_BUDGET: u32 = 128;
const SIFT_F2S_ROLLUP_MAX_PROD: u64 = 128;
const SIFT_F2S_EXPLICIT_ROLLUP_MAX_PROD: u64 = (SIFT_SCOPE_DIM_GROUPS as u64) * 2;
const SIFT_F2S_AUTO_ROLLUPS_CAP: usize = 3;
const SIFT_F2S_CUBE_CELL_BUDGET: u32 = 320;
const SIFT_F2S_DIM_DICT_MEM_MAX: u64 = 4_194_304;
const SIFT_F2S_DIM_DICT_MEM_MIN: u64 = 24_192;
use crate::f2::scope::common::{SIFT_SDIM_ARR_FLAGS, SIFT_SDIM_DICT, SIFT_SDIM_INT, SIFT_SDIM_KEY_EXISTS};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeDimDesc {
    pub leaf: i16,
    pub kind: u8,
    pub nflag_codes: u8,
    pub wide_dict: u32,
    pub flag_codes: [u32; 3],
    pub pad: u32,
}
#[derive(Debug)]
pub(crate) struct DimCandidate {
    pub desc: CSiftScopeDimDesc,
    card: u32,
    strings: Vec<Vec<u8>>,
}
impl DimCandidate {
    pub(crate) fn new(leaf: i16, kind: u8, card: u32) -> Self {
        Self { desc: CSiftScopeDimDesc { leaf, kind, ..Default::default() }, card, strings: Vec::new() }
    }
    pub(crate) fn dictionary(leaf: i16, items: Vec<(Vec<u8>, u64)>) -> Self {
        let mut cand = Self::new(leaf, SIFT_SDIM_DICT, items.len() as u32 + 1);
        cand.strings = items.into_iter().map(|(s, _)| s).collect();
        cand
    }
    pub(crate) fn flags(leaf: i16, mut items: Vec<(Vec<u8>, u64)>) -> Self {
        items.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        items.truncate(3);
        let mut cand = Self::new(leaf, SIFT_SDIM_ARR_FLAGS, 1 << items.len());
        cand.desc.nflag_codes = items.len() as u8;
        cand.strings = items.into_iter().map(|(s, _)| s).collect();
        cand
    }
}
use crate::scope::store::abi::{CScopeBuildSpec, CScopeDimPlan};
use crate::scope::store::cfg::structs::CScopeCfgFull;
const _: () = assert!(size_of::<CSiftScopeDimDesc>() == 24);
const _: () = assert!(size_of::<CScopeDimPlan>() == 32);
use crate::scope::store::build_rt::sift_f2s_build_mem;
use crate::scope::store::dims::lin_rt::{sift_f2b_hook_dims_finalize_apply, sift_f2b_hook_dims_flag_invariant};
use crate::scope::store::dims::rt::sift_f2s_plan_dict_find;
#[inline]
fn rollup_pair_score(ka: u8, kb: u8) -> i32 {
    if (ka == SIFT_SDIM_INT && kb == SIFT_SDIM_ARR_FLAGS) || (kb == SIFT_SDIM_INT && ka == SIFT_SDIM_ARR_FLAGS) {
        return 400;
    }
    if (ka == SIFT_SDIM_INT && kb == SIFT_SDIM_DICT) || (kb == SIFT_SDIM_INT && ka == SIFT_SDIM_DICT) {
        return 300;
    }
    if (ka == SIFT_SDIM_INT && kb == SIFT_SDIM_KEY_EXISTS) || (kb == SIFT_SDIM_INT && ka == SIFT_SDIM_KEY_EXISTS) {
        return 200;
    }
    if (ka == SIFT_SDIM_DICT && kb == SIFT_SDIM_ARR_FLAGS) || (kb == SIFT_SDIM_DICT && ka == SIFT_SDIM_ARR_FLAGS) {
        150
    } else {
        100
    }
}
pub(crate) unsafe fn sift_f2s_dim_dict_budget(cfg: Option<&CScopeCfgFull>) -> usize {
    let Some(cfg) = cfg else {
        return SIFT_F2S_DIM_DICT_MEM_MAX as usize;
    };
    let bm = unsafe { sift_f2s_build_mem(cfg) };
    (bm / 16).clamp(SIFT_F2S_DIM_DICT_MEM_MIN, SIFT_F2S_DIM_DICT_MEM_MAX) as usize
}
pub(crate) fn store_dictionary(plan: &mut CScopeDimPlan, strings: &[Vec<u8>]) -> Result<(), sift_host::SiftError> {
    let dict_str = alloc_typed::<*mut c_char>(strings.len().max(1), false)?;
    let dict_len = alloc_typed::<u32>(strings.len().max(1), false)?;
    for (i, s) in strings.iter().enumerate() {
        let bytes = alloc_typed::<u8>(s.len() + 1, false)?;
        unsafe {
            sift_pg_base::guard::write_slice(bytes, s);
            *bytes.add(s.len()) = 0;
            *dict_str.add(i) = bytes.cast();
            *dict_len.add(i) = s.len() as u32;
        }
    }
    plan.dict_str = dict_str;
    plan.dict_len = dict_len;
    plan.ndict = strings.len() as u32;
    Ok(())
}
pub(crate) unsafe fn sift_f2s_dim_plan_pack(plan: &CScopeDimPlan, lens_out: *mut u32, data_out: *mut u8) {
    unsafe {
        let (pl, mut off) = (plan, 0usize);
        for (k, &len) in sift_pg_base::guard::opt_slice(pl.dict_len, pl.ndict as usize).iter().enumerate() {
            *lens_out.add(k) = len;
            if len > 0 {
                {
                    let src = *pl.dict_str.add(k) as *const u8;
                    sift_pg_base::guard::copy_opt(src, data_out.add(off), len as usize);
                }
            }
            off += len as usize;
        }
    }
}
pub(crate) unsafe fn unpack_plan(
    lens: &[u32],
    data: *mut c_char,
    plan: &mut CScopeDimPlan,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nu = lens.len();
        let dict_str = if nu > 0 {
            host_palloc(nu * size_of::<*mut c_char>(), false)? as *mut *mut c_char
        } else {
            ptr::null_mut()
        };
        let dict_len = if nu > 0 { host_palloc(nu * size_of::<u32>(), false)? as *mut u32 } else { ptr::null_mut() };
        let mut off = 0usize;
        for (k, &l) in lens.iter().enumerate() {
            *dict_len.add(k) = l;
            *dict_str.add(k) = data.add(off);
            off += l as usize;
        }
        plan.ndict = nu as u32;
        plan.dict_str = dict_str;
        plan.dict_len = dict_len;
        Ok(())
    }
}
pub(crate) unsafe fn finalize_dims(
    mut raw: Vec<DimCandidate>,
    cfg: &mut CScopeCfgFull,
    spec: &mut CScopeBuildSpec,
    plan: &mut CScopeDimPlan,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let explicit = cfg.explicit_dims;
        if !explicit && raw.len() > 1 {
            sift_host::sort::sort_by_key(&mut raw, |c| (c.card, c.desc.kind, c.desc.leaf));
        }
        let mut cands: Vec<DimCandidate> = Vec::with_capacity(SIFT_SCOPE_DIMS_CAP);
        let mut total_cells = 0u32;
        for c in raw {
            if cands.len() >= SIFT_SCOPE_DIMS_CAP {
                break;
            }
            if c.desc.wide_dict != 0 || total_cells + c.card <= SIFT_F2S_DIM_CELL_BUDGET {
                if c.desc.wide_dict == 0 {
                    total_cells += c.card;
                }
                cands.push(c);
            }
        }
        let budget = sift_f2s_dim_dict_budget(Some(cfg));
        let max_items = (SIFT_SCOPE_DIMS_CAP as u32) * SIFT_SCOPE_DIM_GROUPS;
        let mut uniq: std::collections::HashSet<Vec<u8>> = std::collections::HashSet::new();
        let mut all_strs: Vec<Vec<u8>> = Vec::new();
        let mut used_bytes = 0usize;
        for c in &cands {
            let mut add_str = |bs: &[u8]| -> bool {
                if uniq.contains(bs) {
                    return true;
                }
                if all_strs.len() as u32 >= max_items
                    || (budget > 0 && used_bytes + bs.len() + 1 > budget)
                    || (!bs.is_empty() && core::str::from_utf8(bs).is_err())
                {
                    return false;
                }
                used_bytes += bs.len() + 1;
                uniq.insert(bs.to_vec());
                all_strs.push(bs.to_vec());
                true
            };
            for bytes in &c.strings {
                if bytes.len() > SIFT_F2S_DIM_STR_MAX as usize || !add_str(bytes) {
                    return Ok(false);
                }
            }
        }
        all_strs.sort_unstable();
        if !all_strs.is_empty() {
            store_dictionary(plan, &all_strs)?;
        }
        for c in &mut cands {
            if c.desc.kind == SIFT_SDIM_ARR_FLAGS {
                for (b, bytes) in c.strings.iter().enumerate() {
                    let code = sift_f2s_plan_dict_find(plan, bytes);
                    if code < 0 {
                        return sift_f2b_hook_dims_flag_invariant().map(|()| false);
                    }
                    c.desc.flag_codes[b] = code as u32;
                }
            }
        }
        let mut rcands: Vec<(i32, u32, u8, u8, bool)> = Vec::new();
        for a in 0..cands.len() {
            for b in (a + 1)..cands.len() {
                let prod = u64::from(cands[a].card) * u64::from(cands[b].card);
                let has_wide = cands[a].desc.wide_dict != 0 || cands[b].desc.wide_dict != 0;
                let explicit_wide = explicit && has_wide;
                let max_prod = if explicit_wide { SIFT_F2S_EXPLICIT_ROLLUP_MAX_PROD } else { SIFT_F2S_ROLLUP_MAX_PROD };
                if (!has_wide || explicit) && prod <= max_prod {
                    rcands.push((
                        rollup_pair_score(cands[a].desc.kind, cands[b].desc.kind),
                        prod.min(u64::from(u32::MAX)) as u32,
                        a as u8,
                        b as u8,
                        explicit_wide,
                    ));
                }
            }
        }
        sift_host::sort::sort_unstable_by(&mut rcands[..], &mut |x, y| {
            y.0.cmp(&x.0).then_with(|| x.1.cmp(&y.1)).then_with(|| x.2.cmp(&y.2)).then_with(|| x.3.cmp(&y.3))
        });
        let mut rollups: Vec<[u8; 2]> = Vec::new();
        for &(_, prod, a, b, explicit_wide) in &rcands {
            if rollups.len() >= SIFT_F2S_AUTO_ROLLUPS_CAP {
                break;
            }
            if explicit_wide || total_cells + prod <= SIFT_F2S_CUBE_CELL_BUDGET {
                rollups.push([a, b]);
                total_cells = total_cells.saturating_add(prod);
            }
        }
        sift_f2b_hook_dims_finalize_apply(cfg, spec, &cands, &rollups);
        Ok(true)
    }
}
