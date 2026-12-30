use super::caches::CSiftScopeSpan;
use super::cfg::structs::{CGranuleView, CScopeCfgFull};
use super::host_palloc;
use super::map_cells::{CMapDispatch, CSiftMapProjection, sift_f2s_map_local_codes};
use super::maps_rt::{
    MapKeys, decode_map_group, map_columns, map_measures, map_parent,
    sift_f2b_hook_map_decode_val_col, sift_f2b_hook_map_slab_check_complete,
    sift_f2b_hook_map_slab_check_exact, sift_f2b_hook_map_slab_eval, sift_f2b_hook_rows_set_meas,
};
use super::query_rt::sift_f2b_hook_string_bucket;
use super::structs::CScopeSlot;
use crate::f2::cube::abi::SiftScopeRowsFullC;
use crate::scope::store::delta::api::{sift_f2s_map_part_code, sift_f2s_map_strings};
use crate::scope::store::over::core::{CSiftMeasMask, SIFT_SCOPE_MEAS_CAP};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub(crate) unsafe fn sift_scope_dict_code(
    n: u32,
    off: *const u32,
    bytes: *const c_char,
    key: *const c_char,
) -> i32 {
    unsafe {
        let off = opt_slice(off, n as usize + 1);
        let key_bytes = sift_pg_base::cstr::cstr_bytes(key);
        sift_host::sort::binary_search_usize(0, n as usize, |mid| {
            let o0 = off[mid] as usize;
            let o1 = off[mid + 1] as usize;
            opt_slice(bytes.cast::<u8>().add(o0), o1 - o0).cmp(key_bytes)
        })
        .map_or(-1, |mid| mid as i32)
    }
}
pub(crate) unsafe fn sift_rs_f2b_maps_decode(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut CScopeSlot,
    v: *const CGranuleView,
    at: *const u16,
    map_mask: CSiftMeasMask,
    r: *mut SiftScopeRowsFullC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let config = &*(*p).sc.cast::<CScopeCfgFull>();
        let entries = map_measures(config);
        let float_meas = CSiftMeasMask {
            w: config.shape.float_meas.w,
        };
        let rn = r.as_ref().map_or(0, |rows| rows.n);
        let mut done = CSiftMeasMask::ZERO;
        for (i, mi) in entries.iter().enumerate() {
            if done.test(i as u32) || !map_mask.test(u32::from(mi.slot)) {
                continue;
            }
            let group_parent = map_parent(&*p, mi);
            let mut proj: [CSiftMapProjection; SIFT_SCOPE_MEAS_CAP] = [CSiftMapProjection {
                m: ptr::null(),
                val: 0,
                code: -1,
                key_len: 0,
                pad: 0,
                out: ptr::null_mut(),
                out_null: ptr::null_mut(),
                values: ptr::null(),
                nulls: ptr::null(),
            };
                SIFT_SCOPE_MEAS_CAP];
            let mut slots = CSiftMeasMask::ZERO;
            let (mut parent, mut key) = (-1i32, -1i32);
            for (j, m) in entries.iter().enumerate().skip(i) {
                if !map_mask.test(u32::from(m.slot)) {
                    continue;
                }
                if map_parent(&*p, m) != group_parent {
                    continue;
                }
                let columns = map_columns(p, s, m, &*v)?;
                done.set(j as u32);
                let out = host_palloc((rn.max(1) as usize) * size_of::<i64>(), true)? as *mut i64;
                let nulls = host_palloc(rn.max(1) as usize, false)? as *mut u8;
                if rn > 0 {
                    opt_slice_mut(nulls, rn as usize).fill(1);
                }
                sift_f2b_hook_rows_set_meas(r.cast(), m.slot, out, nulls);
                let Some(columns) = columns else { continue };
                if m.key[0] == 0 {
                    continue;
                }
                let mut code = -1i32;
                if columns.part_dict {
                    code = sift_f2s_map_part_code(p, s.cast(), m, columns.key);
                    if code < 0 {
                        continue;
                    }
                }
                parent = columns.granule;
                key = columns.key;
                let key_len = m.key.iter().position(|&b| b == 0).unwrap_or(m.key.len()) as u32;
                slots.set(u32::from(m.slot));
                proj[usize::from(m.slot)] = CSiftMapProjection {
                    m,
                    val: columns.val,
                    code,
                    key_len,
                    pad: 0,
                    out,
                    out_null: nulls,
                    values: ptr::null(),
                    nulls: ptr::null(),
                };
            }
            if !slots.any() {
                continue;
            }
            let Some(group) = decode_map_group(&*v, parent, key)? else {
                continue;
            };
            let ne = group.elements;
            let mut local_md = CMapDispatch {
                bucket: [CSiftMeasMask::ZERO; 2 * SIFT_SCOPE_MEAS_CAP],
            };
            let dispatch: *const CMapDispatch = match &group.keys {
                MapKeys::Strings(_) => sift_f2s_map_strings(p),
                MapKeys::Codes { dict, .. } if dict.part => (*s).map_codes.cast(),
                MapKeys::Codes { dict, .. } => {
                    sift_f2s_map_local_codes(&mut local_md, dict, proj.as_mut_ptr(), slots);
                    &local_md
                }
            };
            let mut rem = slots;
            while let Some(slot) = rem.iter().next() {
                let slot = slot as usize;
                let val_col = proj[slot].val;
                let values = host_palloc(ne * size_of::<i64>(), false)? as *mut i64;
                let nulls = host_palloc(ne * size_of::<bool>(), false)? as *mut bool;
                sift_f2b_hook_map_decode_val_col(
                    v,
                    val_col,
                    float_meas.test(slot as u32),
                    values,
                    nulls,
                )?;
                for j in rem.iter() {
                    let ju = j as usize;
                    if proj[ju].val == val_col {
                        proj[ju].values = values;
                        proj[ju].nulls = nulls;
                        rem.clear(j);
                    }
                }
            }
            let disp = &*dispatch;
            let at = opt_slice(at, rn as usize);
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
                            sift_f2b_hook_string_bucket(cell.p.cast(), cell.len) as usize
                        }
                    };
                    let cand = disp.bucket[bucket].and(slots);
                    probes += 1;
                    for ci in cand.iter() {
                        let m = &proj[ci as usize];
                        probes += 1;
                        let matched = match &group.keys {
                            MapKeys::Codes { values, .. } => values[e] == m.code as u32,
                            MapKeys::Strings(keys) => {
                                let cell = &keys[e];
                                let measure = &*m.m;
                                cell.len == m.key_len
                                    && opt_slice(cell.p.cast::<u8>(), cell.len as usize)
                                        == &measure.key[..cell.len as usize]
                            }
                        };
                        if matched && !opt_slice(m.nulls, ne)[e] {
                            opt_slice_mut(m.out, rn as usize)[ri] = opt_slice(m.values, ne)[e];
                            opt_slice_mut(m.out_null, rn as usize)[ri] = 0;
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
    p: *const crate::scope::store::structs::CScopeParts,
    rb: *const c_void,
    want: CSiftMeasMask,
    span: *const CSiftScopeSpan,
) -> CSiftMeasMask {
    let mut exact = want;
    if !want.any() {
        return exact;
    }
    let config = unsafe { &*(*p).sc.cast::<CScopeCfgFull>() };
    for m in unsafe { map_measures(config) } {
        let sl = u32::from(m.slot);
        if want.test(sl) && !unsafe { sift_f2b_hook_map_slab_check_exact(p.cast(), rb, m, span) } {
            exact.clear(sl);
        }
    }
    exact
}
pub(crate) unsafe fn sift_f2s_maps_slab_complete(
    p: *const c_void,
    rb: *const c_void,
    span: &CSiftScopeSpan,
) -> bool {
    unsafe { sift_f2b_hook_map_slab_check_complete(p.cast(), rb, span) }
}
pub(crate) unsafe fn sift_f2s_map_slab(
    p: *const c_void,
    rb: *const c_void,
    row: i32,
    m: i32,
    value: *mut i64,
    isnull: *mut u8,
) {
    unsafe { sift_f2b_hook_map_slab_eval(p.cast(), rb.cast(), row, m, value, isnull) };
}
