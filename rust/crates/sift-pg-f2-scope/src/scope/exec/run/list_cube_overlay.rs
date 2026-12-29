use crate::f2::scope::common::check_interrupts;
use crate::f2::scope::store::list::cube::ListCubeDeltaOverlay;
use crate::shared::SCOPE_LAYOUT_LC_STR;
use sift_abi::agg::{SAGG_MAX, SAGG_MIN};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::{
    LC_ATT_ELEM_VAL_NN_BASE, LC_ATT_PF_BIN_BASE, LC_ATT_PF_DISTINCT_MEMBER, LC_ATT_PF_FACT_COUNT,
    LC_ATT_PF_VAL_BASE, LcAggAccC, LcAggDescC, LcFilterDescC, LcGroupKeyC, SLC_FLT_EQ, SLC_FLT_NE,
    SLC_FLT_VAL_NOT_NULL, lc_bucket_of_ex,
};
use sift_f2_cube::list_cube::{ListCubeReader, SiftScopeListCubeCell};
use sift_f2_cube::list_cube_pf::{SIFT_SLC_PF_BINS, SiftScopeListCubePfCell};
use sift_pg_f2_storage::storage::cube::list::{slc_read_key_cells, slc_read_pf_key};
use std::collections::{HashMap, HashSet};

const SLC_MAX_STR: usize = 3;
const SLC_MAX_VAL: usize = 2;
const SLC_FLT_IS_NULL: u8 = 2;
const SLC_FLT_IS_NOT_NULL: u8 = 3;

#[inline]
fn kahan_acc(sum: &mut f64, comp: &mut f64, val: f64) {
    let next = *sum + val;
    *comp += if sum.abs() >= val.abs() {
        (*sum - next) + val
    } else {
        (val - next) + *sum
    };
    *sum = next;
}

#[inline]
fn filter_hits(f: LcFilterDescC, str_ids: &[i32; SLC_MAX_STR]) -> bool {
    let Some(&sid) = str_ids.get(usize::from(f.str_idx)) else {
        return false;
    };
    if f.op == SLC_FLT_EQ {
        sid >= 0 && sid == f.target_id
    } else if f.op == SLC_FLT_NE {
        sid >= 0 && sid != f.target_id
    } else if f.op == SLC_FLT_IS_NULL {
        sid < 0
    } else if f.op == SLC_FLT_IS_NOT_NULL {
        sid >= 0
    } else {
        false
    }
}

#[inline]
fn passes_where(filters: &[LcFilterDescC], str_ids: &[i32; SLC_MAX_STR]) -> bool {
    filters
        .iter()
        .all(|f| !f.is_where || f.op == SLC_FLT_VAL_NOT_NULL || filter_hits(*f, str_ids))
}

#[inline]
fn remap_str_ids(src: &[i32; SLC_MAX_STR], remap: Option<&[i32]>) -> [i32; SLC_MAX_STR] {
    let Some(rm) = remap else {
        return *src;
    };
    let mut out = [-1i32; SLC_MAX_STR];
    for (slot, &s) in out.iter_mut().zip(src.iter()) {
        if let Ok(idx) = usize::try_from(s)
            && let Some(&mapped) = rm.get(idx)
        {
            *slot = mapped;
        }
    }
    out
}

#[inline]
fn apply_count(dst: &mut u64, delta: u64, subtract: bool) -> bool {
    if subtract {
        let Some(rem) = dst.checked_sub(delta) else {
            return false;
        };
        *dst = rem;
    } else {
        *dst = dst.wrapping_add(delta);
    }
    true
}

#[inline]
fn apply_val_agg(
    acc: &mut LcAggAccC,
    cnt: u64,
    sum: f64,
    mn: f64,
    mx: f64,
    subtract: bool,
) -> bool {
    if cnt == 0 {
        return true;
    }
    if subtract {
        if !apply_count(&mut acc.cnt, cnt, true) {
            return false;
        }
        if acc.cnt == 0 {
            acc.sum = 0.0;
            acc.comp = 0.0;
        } else {
            kahan_acc(&mut acc.sum, &mut acc.comp, -sum);
        }
        return true;
    }
    if acc.cnt == 0 {
        acc.mn = mn;
        acc.mx = mx;
    } else {
        acc.mn = acc.mn.min(mn);
        acc.mx = acc.mx.max(mx);
    }
    acc.cnt = acc.cnt.wrapping_add(cnt);
    kahan_acc(&mut acc.sum, &mut acc.comp, sum);
    true
}

pub(super) struct OverlayLcResult {
    pub keys: Vec<LcGroupKeyC>,
    pub aggs: Vec<LcAggAccC>,
    pub live_rows: Vec<u64>,
    pub distinct_members: Vec<u64>,
}

struct OverlayLcTable {
    naggs: usize,
    keys: Vec<LcGroupKeyC>,
    aggs: Vec<LcAggAccC>,
    live_rows: Vec<u64>,
    confirmed_members: Vec<HashSet<i64>>,
    uncertain_members: Vec<HashSet<i64>>,
    index: HashMap<LcGroupKeyC, usize>,
}

impl OverlayLcTable {
    fn new(naggs: usize) -> Self {
        Self {
            naggs: naggs.max(1),
            keys: Vec::with_capacity(64),
            aggs: Vec::with_capacity(64 * naggs.max(1)),
            live_rows: Vec::with_capacity(64),
            confirmed_members: Vec::new(),
            uncertain_members: Vec::new(),
            index: HashMap::with_capacity(64),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn slot_for(
        &mut self,
        scope_key: i64,
        time_b: i32,
        str_id: &[i32; SLC_MAX_STR],
        by_key: bool,
        by_month: bool,
        grain: u32,
        is_day: bool,
        group_strs: &[u8],
    ) -> usize {
        let mut sids = [-1i32; SCOPE_LAYOUT_LC_STR];
        for (slot, &gs) in sids.iter_mut().zip(group_strs.iter()) {
            if let Some(&v) = str_id.get(usize::from(gs)) {
                *slot = v;
            }
        }
        let gk = LcGroupKeyC {
            scope_key: if by_key { scope_key } else { 0 },
            bucket: if by_month {
                lc_bucket_of_ex(time_b, grain, is_day)
            } else {
                0
            },
            str_id: sids,
        };
        let next_idx = self.keys.len();
        *self.index.entry(gk).or_insert_with(|| {
            self.keys.push(gk);
            self.aggs
                .resize(self.aggs.len() + self.naggs, LcAggAccC::default());
            self.live_rows.push(0);
            next_idx
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_cell_row(
        &mut self,
        sk: i64,
        time_b: i32,
        str_id: &[i32; SLC_MAX_STR],
        remap: Option<&[i32]>,
        filters: &[LcFilterDescC],
        by_key: bool,
        by_month: bool,
        grain: u32,
        is_day: bool,
        group_strs: &[u8],
        subtract: bool,
        need_minmax: bool,
        live_delta: Option<u64>,
    ) -> Result<Option<(usize, [i32; SLC_MAX_STR])>, ()> {
        let sid = remap_str_ids(str_id, remap);
        if !passes_where(filters, &sid) {
            return Ok(None);
        }
        if subtract && need_minmax {
            return Err(());
        }
        let row_idx = self.slot_for(sk, time_b, &sid, by_key, by_month, grain, is_day, group_strs);
        if let Some(d) = live_delta
            && !apply_count(&mut self.live_rows[row_idx], d, subtract)
        {
            return Err(());
        }
        Ok(Some((row_idx, sid)))
    }

    #[allow(clippy::too_many_arguments)]
    fn fold_elem_cells(
        &mut self,
        sk: i64,
        cells: &[SiftScopeListCubeCell],
        lc_group_idx: u8,
        ranged: bool,
        t_lo: i32,
        t_hi: i32,
        by_key: bool,
        by_month: bool,
        grain: u32,
        is_day: bool,
        group_strs: &[u8],
        filters: &[LcFilterDescC],
        aggs: &[LcAggDescC],
        remap: Option<&[i32]>,
        subtract: bool,
        need_minmax: bool,
        track_live: bool,
    ) -> bool {
        for c in cells {
            if c.group_idx != lc_group_idx || (ranged && (c.month < t_lo || c.month > t_hi)) {
                continue;
            }
            let (row_idx, sid) = match self.prepare_cell_row(
                sk,
                c.month,
                &c.str_id,
                remap,
                filters,
                by_key,
                by_month,
                grain,
                is_day,
                group_strs,
                subtract,
                need_minmax,
                track_live.then_some(c.elem_count),
            ) {
                Ok(Some(v)) => v,
                Ok(None) => continue,
                Err(()) => return false,
            };
            let base = row_idx * self.naggs;
            for (j, a) in aggs.iter().enumerate() {
                if (LC_ATT_PF_VAL_BASE..LC_ATT_ELEM_VAL_NN_BASE).contains(&a.attno) {
                    continue;
                }
                if a.fclause > 0 {
                    let fidx = (a.fclause - 1) as usize;
                    if fidx >= filters.len() || !filter_hits(filters[fidx], &sid) {
                        continue;
                    }
                }
                let acc = &mut self.aggs[base + j];
                if a.attno >= LC_ATT_ELEM_VAL_NN_BASE
                    && (a.attno - LC_ATT_ELEM_VAL_NN_BASE) < (SLC_MAX_VAL as i32)
                {
                    let vidx = (a.attno - LC_ATT_ELEM_VAL_NN_BASE) as usize;
                    if !apply_count(&mut acc.cnt, c.val_count[vidx], subtract) {
                        return false;
                    }
                } else if a.kind == 0 {
                    if !apply_count(&mut acc.cnt, c.elem_count, subtract) {
                        return false;
                    }
                } else if a.kind == 1 && a.attno >= 100 && a.attno < 100 + (SLC_MAX_STR as i32) {
                    let sidx = (a.attno - 100) as usize;
                    if sid[sidx] >= 0 && !apply_count(&mut acc.cnt, c.elem_count, subtract) {
                        return false;
                    }
                } else if a.attno >= 0 && (a.attno as usize) < SLC_MAX_VAL {
                    let vidx = a.attno as usize;
                    if !apply_val_agg(
                        acc,
                        c.val_count[vidx],
                        c.val_sum[vidx],
                        c.val_min[vidx],
                        c.val_max[vidx],
                        subtract,
                    ) {
                        return false;
                    }
                }
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn fold_pf_cells(
        &mut self,
        sk: i64,
        members: &[i64],
        cells: &[SiftScopeListCubePfCell],
        lc_group_idx: u8,
        str_mask: u8,
        ranged: bool,
        t_lo: i32,
        t_hi: i32,
        by_key: bool,
        by_month: bool,
        grain: u32,
        group_strs: &[u8],
        filters: &[LcFilterDescC],
        aggs: &[LcAggDescC],
        remap: Option<&[i32]>,
        subtract: bool,
        is_base: bool,
        need_minmax: bool,
        overlay: &ListCubeDeltaOverlay,
    ) -> bool {
        let want_dist_mem = aggs.iter().any(|a| a.attno == LC_ATT_PF_DISTINCT_MEMBER);
        let rem_for_key = overlay.removed_members.get(&sk);
        for c in cells {
            if c.group_idx != lc_group_idx
                || c.str_mask != str_mask
                || (ranged && (c.day < t_lo || c.day > t_hi))
            {
                continue;
            }
            let (row_idx, _sid) = match self.prepare_cell_row(
                sk,
                c.day,
                &c.str_id,
                remap,
                filters,
                by_key,
                by_month,
                grain,
                true,
                group_strs,
                subtract,
                need_minmax,
                Some(c.fact_count),
            ) {
                Ok(Some(v)) => v,
                Ok(None) => continue,
                Err(()) => return false,
            };
            if want_dist_mem && !subtract {
                if self.confirmed_members.len() <= row_idx {
                    self.confirmed_members
                        .resize_with(row_idx + 1, HashSet::new);
                    self.uncertain_members
                        .resize_with(row_idx + 1, HashSet::new);
                }
                for &ord in &c.member_ords {
                    let Some(&mid) = members.get(ord as usize) else {
                        continue;
                    };
                    if is_base {
                        if rem_for_key.is_some_and(|v| v.binary_search(&mid).is_ok())
                            || overlay.dead_member_days.contains(&(sk, mid, c.day))
                        {
                            continue;
                        }
                        if overlay.dirty_member_days.contains(&(sk, mid, c.day)) {
                            self.uncertain_members[row_idx].insert(mid);
                        } else {
                            self.confirmed_members[row_idx].insert(mid);
                        }
                    } else {
                        self.confirmed_members[row_idx].insert(mid);
                    }
                }
            }
            let base = row_idx * self.naggs;
            for (j, a) in aggs.iter().enumerate() {
                let acc = &mut self.aggs[base + j];
                if a.attno == LC_ATT_PF_FACT_COUNT {
                    if !apply_count(&mut acc.cnt, c.fact_count, subtract) {
                        return false;
                    }
                } else if a.attno >= LC_ATT_PF_VAL_BASE
                    && a.attno < LC_ATT_PF_VAL_BASE + (SLC_MAX_VAL as i32)
                {
                    let vidx = (a.attno - LC_ATT_PF_VAL_BASE) as usize;
                    if !apply_val_agg(
                        acc,
                        c.val_fact_count[vidx],
                        c.val_fact_sum[vidx],
                        c.val_fact_min[vidx],
                        c.val_fact_max[vidx],
                        subtract,
                    ) {
                        return false;
                    }
                } else if a.attno >= LC_ATT_PF_BIN_BASE && a.attno < LC_ATT_ELEM_VAL_NN_BASE {
                    let enc = (a.attno - LC_ATT_PF_BIN_BASE) as usize;
                    let vidx = enc >> 5;
                    let bmask = enc & 31;
                    if vidx < SLC_MAX_VAL {
                        for b in 0..SIFT_SLC_PF_BINS {
                            if (bmask & (1usize << b)) != 0
                                && !apply_count(&mut acc.cnt, c.val_fact_bins[vidx][b], subtract)
                            {
                                return false;
                            }
                        }
                    }
                }
            }
        }
        true
    }
}

pub(super) fn extend_dict<'a>(unified: &mut Vec<&'a [u8]>, extra: &[&'a [u8]]) -> Vec<i32> {
    let mut index: HashMap<&[u8], i32> = HashMap::with_capacity(unified.len() + extra.len());
    for (i, &s) in unified.iter().enumerate() {
        index.insert(s, i as i32);
    }
    let mut remap = Vec::with_capacity(extra.len());
    for &s in extra {
        if let Some(&id) = index.get(s) {
            remap.push(id);
        } else {
            let id = unified.len() as i32;
            unified.push(s);
            index.insert(s, id);
            remap.push(id);
        }
    }
    remap
}

#[allow(clippy::too_many_arguments)]
pub(super) fn fold_list_cube_with_overlay<'a>(
    base_reader: &ListCubeReader<'a>,
    add_reader: Option<&ListCubeReader<'a>>,
    sub_reader: Option<&ListCubeReader<'a>>,
    add_remap: Option<&[i32]>,
    sub_remap: Option<&[i32]>,
    overlay: &ListCubeDeltaOverlay,
    keys: &[i64],
    lc_group_idx: u8,
    need_elem: bool,
    need_pf: bool,
    pf_str_mask: u8,
    ranged: bool,
    t_lo: i32,
    t_hi: i32,
    by_key: bool,
    by_month: bool,
    grain: u32,
    is_day: bool,
    group_strs: &[u8],
    filters: &[LcFilterDescC],
    aggs: &[LcAggDescC],
    keys_read: &mut u64,
    err: &mut SiftErrBuf,
) -> Result<Option<OverlayLcResult>, SiftStatus> {
    let need_minmax = aggs
        .iter()
        .any(|a| a.kind == SAGG_MIN || a.kind == SAGG_MAX);
    let want_dist_mem = need_pf && aggs.iter().any(|a| a.attno == LC_ATT_PF_DISTINCT_MEMBER);
    let mut tab = OverlayLcTable::new(aggs.len());
    let sources: [(Option<&ListCubeReader<'a>>, u8, Option<&[i32]>, bool, bool); 3] = [
        (Some(base_reader), lc_group_idx, None, false, true),
        (add_reader, 0, add_remap, false, false),
        (sub_reader, 0, sub_remap, true, false),
    ];

    for &sk in keys {
        check_interrupts(err)?;
        *keys_read += 1;

        if need_elem {
            for &(rdr_opt, gi, remap, subtract, _) in &sources {
                let Some(rdr) = rdr_opt else {
                    continue;
                };
                let Ok(cells) = slc_read_key_cells(rdr, sk) else {
                    return Ok(None);
                };
                if !tab.fold_elem_cells(
                    sk,
                    &cells,
                    gi,
                    ranged,
                    t_lo,
                    t_hi,
                    by_key,
                    by_month,
                    grain,
                    is_day,
                    group_strs,
                    filters,
                    aggs,
                    remap,
                    subtract,
                    need_minmax,
                    !need_pf,
                ) {
                    return Ok(None);
                }
            }
        }

        if need_pf {
            for &(rdr_opt, gi, remap, subtract, is_base) in &sources {
                let Some(rdr) = rdr_opt else {
                    continue;
                };
                let Ok(pf_opt) = slc_read_pf_key(rdr, sk) else {
                    return Ok(None);
                };
                if let Some(pk) = pf_opt
                    && !tab.fold_pf_cells(
                        sk,
                        &pk.members,
                        &pk.cells,
                        gi,
                        pf_str_mask,
                        ranged,
                        t_lo,
                        t_hi,
                        by_key,
                        by_month,
                        grain,
                        group_strs,
                        filters,
                        aggs,
                        remap,
                        subtract,
                        is_base,
                        need_minmax,
                        overlay,
                    )
                {
                    return Ok(None);
                }
            }
        }
    }

    let mut distinct_members = vec![0u64; tab.keys.len()];
    if want_dist_mem {
        for i in 0..tab.keys.len() {
            if tab.live_rows[i] == 0 {
                continue;
            }
            let confirmed = tab.confirmed_members.get(i);
            if let Some(unc) = tab.uncertain_members.get(i) {
                for mid in unc {
                    if !confirmed.is_some_and(|c| c.contains(mid)) {
                        return Ok(None);
                    }
                }
            }
            distinct_members[i] = confirmed.map_or(0, |c| c.len() as u64);
        }
    }

    Ok(Some(OverlayLcResult {
        keys: tab.keys,
        aggs: tab.aggs,
        live_rows: tab.live_rows,
        distinct_members,
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn run_list_cube_overlay<'a>(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    reader: &ListCubeReader<'a>,
    base_dict: Vec<&'a [u8]>,
    keys: &[i64],
    bound: bool,
    need_elem: bool,
    need_pf: bool,
    pf_str_mask: u8,
    ranged: bool,
    t_lo: i32,
    t_hi: i32,
    is_day: bool,
    aggs: &[LcAggDescC],
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        use crate::scope::exec::run::core::{bucket_ok, switch_cx};
        use crate::scope::exec::run::pg::{pg_mcxt_create, pg_mcxt_delete, state_tail};
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        let eff_keys: Vec<i64> = if bound {
            keys.to_vec()
        } else if reader.hdr.nkeys <= 256 {
            let mut v = Vec::with_capacity(reader.hdr.nkeys as usize);
            for ki in 0..reader.hdr.nkeys {
                let Ok(ke) = reader.key_entry(ki) else {
                    st.inexact = true;
                    st.fallback = c"list cube summary has unrefreshed overlay changes".as_ptr();
                    return Ok(false);
                };
                v.push(ke.scope_key);
            }
            v
        } else {
            st.inexact = true;
            st.fallback = c"list cube summary has unrefreshed overlay changes".as_ptr();
            return Ok(false);
        };
        let Some(ov) = crate::f2::scope::store::list::cube::sift_f2_scope_list_cube_overlay(
            sc,
            sp.lc_group_idx,
            &eff_keys,
            ranged,
            t_lo,
            t_hi,
            is_day,
        ) else {
            st.inexact = true;
            st.fallback = c"list cube summary has unrefreshed overlay changes".as_ptr();
            return Ok(false);
        };
        let add_reader = match ov.add_raw.as_deref() {
            Some(b) => match ListCubeReader::open(b) {
                Ok(r) => Some(r),
                Err(_) => {
                    st.inexact = true;
                    return Ok(false);
                }
            },
            None => None,
        };
        let sub_reader = match ov.sub_raw.as_deref() {
            Some(b) => match ListCubeReader::open(b) {
                Ok(r) => Some(r),
                Err(_) => {
                    st.inexact = true;
                    return Ok(false);
                }
            },
            None => None,
        };
        let mut dict = base_dict;
        let add_remap = if let Some(ref ar) = add_reader {
            let Ok(ad) = ar.read_dict() else {
                st.inexact = true;
                return Ok(false);
            };
            Some(extend_dict(&mut dict, &ad))
        } else {
            None
        };
        let sub_remap = if let Some(ref sr) = sub_reader {
            let Ok(sd) = sr.read_dict() else {
                st.inexact = true;
                return Ok(false);
            };
            Some(extend_dict(&mut dict, &sd))
        } else {
            None
        };
        let work_cx =
            pg_mcxt_create(core::ptr::null_mut(), c"sift scope list cube run".as_ptr(), err)?;
        let old_cx = switch_cx(work_cx);
        let res = (|| -> Result<bool, SiftStatus> {
            let flts = super::summary_read::build_lc_filters(sp, &dict);
            let group_strs = &sp.lc_group_str[..usize::from(sp.lc_ngroup_strs)];
            let Some(ov_res) = fold_list_cube_with_overlay(
                reader,
                add_reader.as_ref(),
                sub_reader.as_ref(),
                add_remap.as_deref(),
                sub_remap.as_deref(),
                &ov,
                &eff_keys,
                sp.lc_group_idx,
                need_elem,
                need_pf,
                pf_str_mask,
                ranged,
                t_lo,
                t_hi,
                sp.by_key,
                sp.by_month,
                st.time_grain,
                is_day,
                group_strs,
                &flts,
                aggs,
                &mut st.keys_read,
                err,
            )?
            else {
                st.inexact = true;
                st.fallback = c"list cube summary has unrefreshed overlay changes".as_ptr();
                return Ok(false);
            };
            if sp.by_month {
                for (i, gk) in ov_res.keys.iter().enumerate() {
                    if ov_res.live_rows[i] > 0 && !bucket_ok(sp, st.time_grain, gk.bucket, err)? {
                        st.inexact = true;
                        return Ok(false);
                    }
                }
            }
            let stride = aggs.len().max(1);
            let mut emitted = 0usize;
            for (i, gk) in ov_res.keys.iter().enumerate() {
                if ov_res.live_rows[i] == 0 {
                    continue;
                }
                super::summary_read::lc_emit_group(
                    st_ptr,
                    gk,
                    &ov_res.aggs[i * stride..(i + 1) * stride],
                    ov_res.distinct_members[i],
                    false,
                    &dict,
                    err,
                )?;
                emitted += 1;
            }
            if emitted == 0
                && !sp.by_key
                && !sp.by_month
                && sp.lc_ngroup_strs == 0
                && !sp.grouped_const
            {
                let gk = LcGroupKeyC {
                    scope_key: 0,
                    bucket: 0,
                    str_id: [-1; SCOPE_LAYOUT_LC_STR],
                };
                let zeros = vec![LcAggAccC::default(); stride];
                super::summary_read::lc_emit_group(st_ptr, &gk, &zeros, 0, true, &dict, err)?;
            }
            Ok(true)
        })();
        switch_cx(old_cx.cast());
        pg_mcxt_delete(work_cx);
        res
    }
}
