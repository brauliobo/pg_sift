use crate::c::CAbiHost;
use crate::f2::scope::common::check_interrupts_rs;
use crate::scope::store::structs::ScopeHandle;
use crate::shared::SCOPE_LAYOUT_LC_STR;
use sift_f2_agg::scope::exec::{LcAggAccC, LcAggDescC, LcGroupKeyC};
use sift_f2_agg::scope::list_cube_overlay::{
    OverlayFoldParams, OverlayMemberMask, extend_dict, fold_list_cube_with_overlay,
};
use sift_f2_cube::list_cube::{ListCubeReader, SlcRangeSource};
use sift_host::SiftError;

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn run_list_cube_overlay<S: SlcRangeSource>(
    st_ref: &mut sift_abi::PgCustomScanState,
    sc: &ScopeHandle,
    reader: &ListCubeReader<S>,
    base_dict: &[Vec<u8>],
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
) -> Result<bool, SiftError> {
    let st_ptr = core::ptr::from_mut(st_ref);
    unsafe {
        use crate::scope::exec::run::core::bucket_ok;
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
        let Some(ov) = crate::f2::scope::store::list::cube::list_cube_overlay(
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
        let mut dict: Vec<&[u8]> = base_dict.iter().map(Vec::as_slice).collect();
        let read_opt_dict = |r: Option<&ListCubeReader<&[u8]>>| -> Option<Option<Vec<Vec<u8>>>> {
            r.map(|rdr| rdr.read_dict()).transpose().ok()
        };
        let (Some(add_dict), Some(sub_dict)) = (read_opt_dict(add_reader.as_ref()), read_opt_dict(sub_reader.as_ref()))
        else {
            st.inexact = true;
            return Ok(false);
        };
        fn extend_opt<'a>(dict: &mut Vec<&'a [u8]>, d: Option<&'a [Vec<u8>]>) -> Option<Vec<i32>> {
            d.map(|v| {
                let refs: Vec<&'a [u8]> = v.iter().map(Vec::as_slice).collect();
                extend_dict(dict, &refs)
            })
        }
        let add_remap = extend_opt(&mut dict, add_dict.as_deref());
        let sub_remap = extend_opt(&mut dict, sub_dict.as_deref());
        let work_cx = pg_mcxt_create(core::ptr::null_mut(), c"sift scope list cube run".as_ptr())?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(work_cx);
        let res = (|| -> Result<bool, SiftError> {
            let flts = super::summary_read::build_lc_filters(sp, &dict);
            let group_strs = &sp.lc_group_str[..usize::from(sp.lc_ngroup_strs)];
            let mask = OverlayMemberMask {
                removed_members: &ov.removed_members,
                dead_member_days: &ov.dead_member_days,
                dirty_member_days: &ov.dirty_member_days,
            };
            let params = OverlayFoldParams {
                lc_group_idx: sp.lc_group_idx,
                need_elem,
                need_pf,
                pf_str_mask,
                ranged,
                t_lo,
                t_hi,
                by_key: sp.by_key,
                by_month: sp.by_month,
                grain: st.time_grain,
                is_day,
                group_strs,
                filters: &flts,
                aggs,
            };
            let Some(ov_res) = fold_list_cube_with_overlay(
                reader,
                add_reader.as_ref(),
                sub_reader.as_ref(),
                add_remap.as_deref(),
                sub_remap.as_deref(),
                &mask,
                &eff_keys,
                &params,
                Some(&CAbiHost),
                &mut st.keys_read,
                check_interrupts_rs,
            )?
            else {
                st.inexact = true;
                st.fallback = c"list cube summary has unrefreshed overlay changes".as_ptr();
                return Ok(false);
            };
            if sp.by_month {
                for (i, gk) in ov_res.keys.iter().enumerate() {
                    if ov_res.live_rows[i] > 0 && !bucket_ok(sp, st.time_grain, gk.bucket)? {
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
                    st_ref,
                    gk,
                    &ov_res.aggs[i * stride..(i + 1) * stride],
                    ov_res.distinct_members[i],
                    false,
                    &dict,
                    super::summary_read::LcEmitDims::default(),
                )?;
                emitted += 1;
            }
            if emitted == 0 && !sp.by_key && !sp.by_month && sp.lc_ngroup_strs == 0 && !sp.grouped_const {
                let gk = LcGroupKeyC { scope_key: 0, bucket: 0, str_id: [-1; SCOPE_LAYOUT_LC_STR] };
                let zeros = vec![LcAggAccC::default(); stride];
                super::summary_read::lc_emit_group(
                    st_ref,
                    &gk,
                    &zeros,
                    0,
                    true,
                    &dict,
                    super::summary_read::LcEmitDims::default(),
                )?;
            }
            Ok(true)
        })();
        drop(_mcxt);
        pg_mcxt_delete(work_cx);
        res
    }
}
