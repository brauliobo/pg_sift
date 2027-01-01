use super::caches::CSiftScopeSpan;
use super::cfg::structs::CGranuleView;
use super::host_palloc;
use super::map_cells::{CMapDispatch, MapProjection, sift_f2s_map_local_codes, sift_rs_f2b_map_part_code};
use super::maps_rt::{
    MapKeys, decode_map_group, map_columns, map_measures, map_parent, sift_f2b_hook_map_decode_val_col,
    sift_f2b_hook_map_slab_check_complete, sift_f2b_hook_map_slab_check_exact,
};
use super::query_rt::string_bucket;
use super::structs::CScopeSlot;
use crate::f2::cube::abi::SiftScopeRowsFullC;
use crate::scope::store::over::core::{CSiftMeasMask, SIFT_SCOPE_MEAS_CAP};
use core::ffi::c_char;
use core::mem::size_of;

use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub(crate) unsafe fn sift_scope_dict_code(n: u32, off: *const u32, bytes: *const c_char, key_bytes: &[u8]) -> i32 {
    unsafe {
        let off = opt_slice(off, n as usize + 1);

        sift_host::sort::binary_search_usize(0, n as usize, |mid| {
            let o0 = off[mid] as usize;
            let o1 = off[mid + 1] as usize;
            opt_slice(bytes.cast::<u8>().add(o0), o1 - o0).cmp(key_bytes)
        })
        .map_or(-1, |mid| mid as i32)
    }
}
pub(crate) unsafe fn sift_rs_f2b_maps_decode(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    v: &CGranuleView,
    at: Option<&[u16]>,
    map_mask: CSiftMeasMask,
    r: &mut SiftScopeRowsFullC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let config = p.cfg();
        let entries = map_measures(config);
        let float_meas = CSiftMeasMask { w: config.shape.float_meas.w };
        let rn = r.n;
        let mut done = CSiftMeasMask::ZERO;
        for (i, mi) in entries.iter().enumerate() {
            if done.test(i as u32) || !map_mask.test(u32::from(mi.slot)) {
                continue;
            }
            let group_parent = map_parent(p, mi);
            let mut proj = [MapProjection::default(); SIFT_SCOPE_MEAS_CAP];
            let mut slots = CSiftMeasMask::ZERO;
            let (mut parent, mut key) = (-1i32, -1i32);
            for (j, m) in entries.iter().enumerate().skip(i) {
                if !map_mask.test(u32::from(m.slot)) {
                    continue;
                }
                if map_parent(p, m) != group_parent {
                    continue;
                }
                let columns = map_columns(p, s, m, v)?;
                done.set(j as u32);
                let out = host_palloc((rn.max(1) as usize) * size_of::<i64>(), true)? as *mut i64;
                let nulls = host_palloc(rn.max(1) as usize, false)? as *mut u8;
                if rn > 0 {
                    opt_slice_mut(nulls, rn as usize).fill(1);
                }
                r.meas[m.slot as usize] = out;
                r.meas_null[m.slot as usize] = nulls;
                let Some(columns) = columns else { continue };
                if m.key[0] == 0 {
                    continue;
                }
                let mut code = -1i32;
                if columns.part_dict {
                    code = sift_rs_f2b_map_part_code(p, s, &*m, columns.key)?;
                    if code < 0 {
                        continue;
                    }
                }
                parent = columns.granule;
                key = columns.key;
                let key_len = m.key.iter().position(|&b| b == 0).unwrap_or(m.key.len()) as u32;
                slots.set(u32::from(m.slot));
                proj[usize::from(m.slot)] =
                    MapProjection { key: &m.key[..key_len as usize], val: columns.val, code, column: 0 };
            }
            if !slots.any() {
                continue;
            }
            let Some(group) = decode_map_group(v, parent, key)? else {
                continue;
            };
            let ne = group.elements;
            let local_md = CMapDispatch::empty();
            let disp = match &group.keys {
                MapKeys::Strings(_) => p.map_strings()?,
                MapKeys::Codes { dict, .. } if dict.part => s
                    .map_codes
                    .get()
                    .ok_or_else(|| sift_host::SiftError::invariant("missing scope map dictionary codes"))?
                    .as_ref(),
                MapKeys::Codes { dict, .. } => {
                    sift_f2s_map_local_codes(&local_md, dict, &mut proj, slots);
                    &local_md
                }
            };
            let mut columns = Vec::new();
            let mut rem = slots;
            while let Some(slot) = rem.iter().next() {
                let slot = slot as usize;
                let val_col = proj[slot].val;
                let (values, nulls) = sift_f2b_hook_map_decode_val_col(v, val_col, float_meas.test(slot as u32), ne)?;
                for j in rem.iter() {
                    let ju = j as usize;
                    if proj[ju].val == val_col {
                        proj[ju].column = columns.len();
                        rem.clear(j);
                    }
                }
                columns.push((values, nulls));
            }
            let at = at.unwrap_or_default();
            let (mut probes, mut elements) = (0u64, 0u32);
            for ri in 0..(rn as usize) {
                let row = if at.is_empty() { ri } else { at[ri] as usize };
                let offsets = &group.offsets[row..];
                let e0 = offsets[0] as usize;
                let e1 = offsets[1] as usize;
                elements = elements.wrapping_add((e1 - e0) as u32);
                for e in e0..e1 {
                    let bucket = match &group.keys {
                        MapKeys::Codes { values, nulls, .. } => {
                            if nulls[e] {
                                continue;
                            }
                            values[e] as usize % (2 * SIFT_SCOPE_MEAS_CAP)
                        }
                        MapKeys::Strings(keys) => {
                            let cell = &keys[e];
                            if cell.isnull {
                                continue;
                            }
                            string_bucket(opt_slice(cell.p.cast(), cell.len as usize))
                        }
                    };
                    let cand = disp.candidates(bucket, slots);
                    probes += 1;
                    for ci in cand.iter() {
                        let m = &proj[ci as usize];
                        probes += 1;
                        let matched = match &group.keys {
                            MapKeys::Codes { values, .. } => values[e] == m.code as u32,
                            MapKeys::Strings(keys) => {
                                let cell = &keys[e];
                                opt_slice(cell.p.cast::<u8>(), cell.len as usize) == m.key
                            }
                        };
                        let (values, nulls) = &columns[m.column];
                        if matched && !nulls[e] {
                            *r.meas[ci as usize].cast_mut().add(ri) = values[e];
                            *r.meas_null[ci as usize].cast_mut().add(ri) = 0;
                        }
                    }
                }
            }
            let path = match group.keys {
                MapKeys::Codes { .. } => "codes",
                MapKeys::Strings(_) => "bytes",
            };
            super::pg_leaf::debug1_str(&format!(
                "sift scope map probes {path} {} {elements} {probes}",
                slots.popcount()
            ));
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2s_maps_slab_exact(
    p: &crate::scope::store::structs::CScopeParts,
    rb: &crate::shared::CRowBuf,
    want: CSiftMeasMask,
    span: &CSiftScopeSpan,
) -> CSiftMeasMask {
    let mut exact = want;
    if !want.any() {
        return exact;
    }
    let config = p.cfg();
    for m in unsafe { map_measures(config) } {
        let sl = u32::from(m.slot);
        if want.test(sl) && !unsafe { sift_f2b_hook_map_slab_check_exact(p, rb, &*m, span) } {
            exact.clear(sl);
        }
    }
    exact
}
pub(crate) unsafe fn sift_f2s_maps_slab_complete(
    p: &crate::scope::store::structs::CScopeParts,
    rb: &crate::shared::CRowBuf,
    span: &CSiftScopeSpan,
) -> bool {
    unsafe { sift_f2b_hook_map_slab_check_complete(p, rb, span) }
}
