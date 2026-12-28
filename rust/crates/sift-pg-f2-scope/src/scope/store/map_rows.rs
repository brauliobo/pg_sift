use super::caches::CSiftScopeSpan;
use super::host_palloc;
use super::map_cells::{
    CMapDispatch, CSiftGranuleDict, CSiftMapProjection, CSiftScopeMapMeasure,
    sift_f2s_map_local_codes,
};
use super::maps_rt::{
    SiftF2bHookMapDecodeGroupPrepArgs, SiftF2bHookMapParentPhysArgs, SiftF2bHookMapRowsMetaArgs,
    sift_f2b_hook_map_decode_group_prep, sift_f2b_hook_map_decode_val_col,
    sift_f2b_hook_map_parent_phys, sift_f2b_hook_map_rows_meta,
    sift_f2b_hook_map_slab_check_complete, sift_f2b_hook_map_slab_check_exact,
    sift_f2b_hook_map_slab_eval, sift_f2b_hook_rows_set_meas,
};
use super::query_rt::sift_f2b_hook_string_bucket;
use crate::scope::store::delta::api::{sift_f2s_map_part_code, sift_f2s_map_strings};
use crate::scope::store::over::core::{CSiftMeasMask, SIFT_SCOPE_MEAS_CAP, span_has};
use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::col::SIFT_COLTAG_JNULL;
use sift_pg_base::host_result;
pub(crate) unsafe fn sift_scope_dict_code(
    n: u32,
    off: *const u32,
    bytes: *const c_char,
    key: *const c_char,
) -> i32 {
    unsafe {
        let key_bytes = CStr::from_ptr(key).to_bytes();
        let (mut lo, mut hi) = (0u32, n);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let o0 = (*off.add(mid as usize)) as usize;
            let o1 = (*off.add(mid as usize + 1)) as usize;
            let entry = slice::from_raw_parts((bytes as *const u8).add(o0), o1 - o0);
            match entry.cmp(key_bytes) {
                core::cmp::Ordering::Equal => return mid as i32,
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
            }
        }
        -1
    }
}
#[derive(Copy, Clone, Default)]
struct ParentPhys {
    parent: i32,
    granule: i32,
    key: i32,
    val: i32,
    is_pd: bool,
    has_phys: bool,
}
fn read_parent_phys(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    m: *const CSiftScopeMapMeasure,
    v: *const c_void,
) -> Result<ParentPhys, sift_host::SiftError> {
    let mut r = ParentPhys {
        parent: -1,
        granule: -1,
        key: -1,
        val: -1,
        is_pd: false,
        has_phys: false,
    };
    super::call_eb(|eb| unsafe {
        sift_f2b_hook_map_parent_phys(SiftF2bHookMapParentPhysArgs {
            p_ptr: p,
            s_ptr: s,
            m_ptr: m,
            v_ptr: v.cast(),
            par_out: &mut r.parent,
            g_out: &mut r.granule,
            k_out: &mut r.key,
            val_out: &mut r.val,
            pd_out: &mut r.is_pd,
            hp_out: &mut r.has_phys,
            err: eb,
        })
    })?;
    Ok(r)
}
fn read_map_rows_meta(
    p: *const crate::scope::store::structs::CScopeParts,
    r: *const c_void,
) -> (i32, *const CSiftScopeMapMeasure, CSiftMeasMask, u32) {
    let (mut nmaps, mut bm, mut tl) = (0i32, 0i32, -1i32);
    let mut entries = ptr::null();
    let (mut fm, mut pm) = (CSiftMeasMask::ZERO, CSiftMeasMask::ZERO);
    let (mut rn, mut tu) = (0u32, 1i64);
    unsafe {
        sift_f2b_hook_map_rows_meta(SiftF2bHookMapRowsMetaArgs {
            p: &*p,
            r_ptr: r.cast(),
            nm: &mut nmaps,
            ent: &mut entries,
            fm: &mut fm,
            rn: &mut rn,
            bm: &mut bm,
            pm: &mut pm,
            tl: &mut tl,
            tu: &mut tu,
        });
    }
    (nmaps, entries, fm, rn)
}
pub(crate) unsafe fn sift_rs_f2b_maps_decode(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    v: *const c_void,
    at: *const u16,
    map_mask: CSiftMeasMask,
    r: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (nmaps, entries, float_meas, rn) = read_map_rows_meta(p, r);
        if entries.is_null() || nmaps <= 0 {
            return Ok(());
        }
        let mut done = CSiftMeasMask::ZERO;
        for i in 0..(nmaps as usize) {
            let mi = &*entries.add(i);
            if done.test(i as u32) || !map_mask.test(u32::from(mi.slot)) {
                continue;
            }
            let group_parent = read_parent_phys(p, s, mi, v)?.parent;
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
            for j in i..(nmaps as usize) {
                let m = &*entries.add(j);
                if !map_mask.test(u32::from(m.slot)) {
                    continue;
                }
                let pp = read_parent_phys(p, s, m, v)?;
                let (mp, g, k, val, is_pd, has_phys) =
                    (pp.parent, pp.granule, pp.key, pp.val, pp.is_pd, pp.has_phys);
                if mp != group_parent {
                    continue;
                }
                done.set(j as u32);
                let out = host_palloc((rn.max(1) as usize) * size_of::<i64>(), true)? as *mut i64;
                let nulls = host_palloc(rn.max(1) as usize, false)? as *mut u8;
                if rn > 0 {
                    ptr::write_bytes(nulls, 1, rn as usize);
                }
                sift_f2b_hook_rows_set_meas(r.cast(), m.slot, out, nulls);
                if m.key[0] == 0 || !has_phys {
                    continue;
                }
                let mut code = -1i32;
                if is_pd {
                    code = sift_f2s_map_part_code(p, s, m, k);
                    if code < 0 {
                        continue;
                    }
                }
                parent = g;
                key = k;
                let key_len = m.key.iter().position(|&b| b == 0).unwrap_or(m.key.len()) as u32;
                slots.set(u32::from(m.slot));
                proj[usize::from(m.slot)] = CSiftMapProjection {
                    m,
                    val,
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
            let (mut eoff, mut ne) = (ptr::null_mut(), 0u32);
            let (mut has_codes, mut is_part_dict) = (false, false);
            let (mut code_arr, mut key_null) = (ptr::null_mut(), ptr::null_mut());
            let mut keys_arr = ptr::null_mut();
            let mut gdict = CSiftGranuleDict {
                n: 0,
                off: ptr::null(),
                bytes: ptr::null(),
                part: false,
                gcx_gen: 0,
            };
            let part_dispatch = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                sift_f2b_hook_map_decode_group_prep(SiftF2bHookMapDecodeGroupPrepArgs {
                    _p_ptr: p,
                    s_ptr: s.cast(),
                    v_ptr: v.cast(),
                    parent,
                    key,
                    eoff_o: &mut eoff,
                    ne_o: &mut ne,
                    hc: &mut has_codes,
                    ipd: &mut is_part_dict,
                    code_o: &mut code_arr,
                    kn_o: &mut key_null,
                    keys_o: &mut keys_arr,
                    gd: &mut gdict,
                    pd: output,
                    err: eb,
                })
            })?;
            if ne == 0 {
                continue;
            }
            let mut local_md = CMapDispatch {
                bucket: [CSiftMeasMask::ZERO; 2 * SIFT_SCOPE_MEAS_CAP],
            };
            let dispatch: *const CMapDispatch = if !has_codes {
                sift_f2s_map_strings(p)
            } else if is_part_dict {
                part_dispatch
            } else {
                sift_f2s_map_local_codes(&mut local_md, &gdict, proj.as_mut_ptr(), slots);
                &local_md as *const CMapDispatch
            };
            let mut rem = slots;
            while let Some(slot) = rem.iter().next() {
                let slot = slot as usize;
                let val_col = proj[slot].val;
                let values = host_palloc((ne as usize) * size_of::<i64>(), false)? as *mut i64;
                let nulls = host_palloc((ne as usize) * size_of::<bool>(), false)? as *mut bool;
                host_result!(sift_f2b_hook_map_decode_val_col(
                    v,
                    val_col,
                    float_meas.test(slot as u32),
                    values,
                    nulls
                ))?;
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
            let (mut probes, mut elements) = (0u64, 0u32);
            for ri in 0..(rn as usize) {
                let row = if at.is_null() {
                    ri
                } else {
                    *at.add(ri) as usize
                };
                let e0 = (*eoff.add(row)) as usize;
                let e1 = (*eoff.add(row + 1)) as usize;
                elements = elements.wrapping_add((e1 - e0) as u32);
                for e in e0..e1 {
                    let is_null = if has_codes {
                        *key_null.add(e)
                    } else {
                        (*keys_arr.add(e)).isnull
                    };
                    if is_null {
                        continue;
                    }
                    let bucket = if has_codes {
                        let c = *code_arr.add(e);
                        (c as usize) % (2 * SIFT_SCOPE_MEAS_CAP)
                    } else {
                        let kc = &*keys_arr.add(e);
                        sift_f2b_hook_string_bucket(kc.p as *const c_char, kc.len) as usize
                    };
                    let cand = disp.bucket[bucket].and(slots);
                    probes += 1;
                    for ci in cand.iter() {
                        let m = &proj[ci as usize];
                        probes += 1;
                        let matched = if has_codes {
                            *code_arr.add(e) == m.code as u32
                        } else {
                            let kc = &*keys_arr.add(e);
                            if kc.len != m.key_len {
                                false
                            } else {
                                let mm = &*m.m;
                                slice::from_raw_parts(kc.p.cast::<u8>(), kc.len as usize)
                                    == &mm.key[..(kc.len as usize)]
                            }
                        };
                        if matched {
                            let vnull = *m.nulls.add(e);
                            if !vnull {
                                *m.out.add(ri) = *m.values.add(e);
                                *m.out_null.add(ri) = 0;
                            }
                        }
                    }
                }
            }
            let path = if has_codes { "codes" } else { "bytes" };
            super::pg_leaf::debug1_str(&format!(
                "sift scope map probes {path} {} {elements} {probes}",
                slots.popcount()
            ));
        }
        let _ = (SIFT_COLTAG_JNULL, span_has);
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2s_maps_slab_exact(
    p: *const crate::scope::store::structs::CScopeParts,
    rb: *const c_void,
    want: CSiftMeasMask,
    span: *const CSiftScopeSpan,
) -> CSiftMeasMask {
    unsafe {
        let mut exact = want;
        if !want.any() {
            return exact;
        }
        let (nmaps, entries, _, _) = read_map_rows_meta(p, ptr::null());
        if entries.is_null() {
            return exact;
        }
        for m in sift_pg_base::guard::opt_slice(entries, nmaps.max(0) as usize) {
            let sl = u32::from(m.slot);
            if want.test(sl) && !sift_f2b_hook_map_slab_check_exact(p, rb, m, span) {
                let idx = sl as usize;
                if idx < 64 {
                    exact.w[0] &= !(1u64 << idx);
                } else if idx < 128 {
                    exact.w[1] &= !(1u64 << (idx - 64));
                }
            }
        }
        exact
    }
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
