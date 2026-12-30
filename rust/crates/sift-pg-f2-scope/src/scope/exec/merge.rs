use crate::f2::scope::common::{
    Datum, Oid, SCOPE_FCLAUSE_DIST_NOTNULL, SIFT_SCOPE_LAYOUT_MEAS, ScopeSpecInfo, SpecView,
    pg_scope_phase_visit_merge_sort, read_spec_info,
};
use crate::shared::{SiftScopeCubeAccC, SiftScopeLeafAggC, SiftScopeShapeC};
use core::cmp::Ordering;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR};
use sift_f2_agg::scope::merge_lookup::{ScopeAggPlanItem, plan_scope_merge_shape};
use sift_f2_cube::shape::{SIFT_SLA_FLOAT, SIFT_SLA_SKIP};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct ScopeCubePayHdr {
    count: u64,
    nkeys: i64,
    ndset: [u32; 2],
    dset_overflow: [bool; 2],
}
#[derive(Debug)]
struct MergeRow {
    key: Datum,
    month: i32,
    count: u64,
    nkeys: i64,
    dset_overflow: [bool; 2],
    dset_ids: [Vec<i64>; 2],
    leaf: Vec<SiftScopeLeafAggC>,
}
#[derive(Debug)]
pub struct ScopeMergeState {
    pg_ctx: *mut c_void,
    rows: Vec<MergeRow>,
    used_bytes: usize,
    budget: usize,
    has_key: bool,
    key_byval: bool,
    key_len: i16,
    key_type: Oid,
    dset1_meas: i32,
    shape: SiftScopeShapeC,
    spilled: bool,
}
pub(crate) use crate::f2::scope::exec::run::execution::*;
fn encode_payload(
    nmeas: usize,
    count: u64,
    nkeys: i64,
    dset_overflow: [bool; 2],
    dset_ids: [&[i64]; 2],
    leaf: &[SiftScopeLeafAggC],
    buf: &mut Vec<u8>,
) {
    unsafe {
        buf.clear();
        let hdr = ScopeCubePayHdr {
            count,
            nkeys,
            ndset: [dset_ids[0].len() as u32, dset_ids[1].len() as u32],
            dset_overflow,
        };
        let lbytes = nmeas * size_of::<SiftScopeLeafAggC>();
        let d0bytes = core::mem::size_of_val(dset_ids[0]);
        let d1bytes = core::mem::size_of_val(dset_ids[1]);
        buf.reserve(size_of::<ScopeCubePayHdr>() + lbytes + d0bytes + d1bytes);
        let hdr_bytes = sift_pg_base::guard::opt_slice(
            (&raw const hdr).cast::<u8>(),
            size_of::<ScopeCubePayHdr>(),
        );
        buf.extend_from_slice(hdr_bytes);
        if lbytes > 0 {
            let lb = crate::guard::opt_slice(leaf.as_ptr().cast::<u8>(), lbytes);
            buf.extend_from_slice(lb);
        }
        for ids in dset_ids {
            if !ids.is_empty() {
                let ib =
                    crate::guard::opt_slice(ids.as_ptr().cast::<u8>(), core::mem::size_of_val(ids));
                buf.extend_from_slice(ib);
            }
        }
    }
}
fn take_dset(
    cube: &SiftScopeCubeAccC,
    src_d: u32,
) -> Result<(bool, Vec<i64>), sift_host::SiftError> {
    unsafe {
        if src_d >= u32::from(cube.shape.ndsets) {
            return Ok((true, Vec::new()));
        }
        let ds_ptr = cube.dset[src_d as usize];
        if ds_ptr.is_null() {
            return Ok((false, Vec::new()));
        }
        let ds = &*ds_ptr;
        if ds.overflow {
            return Ok((true, Vec::new()));
        }
        let (n, ids_ptr) = if ds.sorted != ds.n {
            pg_merge_scube_distinct(cube, src_d)?
        } else {
            (ds.n, ds.ids as *const i64)
        };
        if n == 0 || ids_ptr.is_null() {
            return Ok((false, Vec::new()));
        }
        let ids = crate::guard::opt_slice(ids_ptr, n as usize).to_vec();
        Ok((false, ids))
    }
}
fn fill_cube_dsets(
    dst: &mut SiftScopeCubeAccC,
    ndsets: u8,
    overflow: [bool; 2],
    ids: [&[i64]; 2],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for d in 0..usize::from(ndsets).min(2) {
            if overflow[d] {
                pg_merge_scube_dset_append(dst, d as u32, ptr::null(), 1)?;
            } else if !ids[d].is_empty() {
                pg_merge_scube_dset_append(dst, d as u32, ids[d].as_ptr(), ids[d].len() as u32)?;
            }
        }
        Ok(())
    }
}
pub(super) fn read_scope_agg_items(
    spec: *const sift_abi::handles::SiftAggSpec,
) -> (ScopeSpecInfo, Vec<ScopeAggPlanItem>) {
    // SAFETY: Caller guarantees `spec` is valid when non-null.
    let Some(sv) = (unsafe { SpecView::from_opaque(spec) }) else {
        return (ScopeSpecInfo::default(), Vec::new());
    };
    let info = sv.spec_info(None);
    let aggs = sv
        .agg_descs()
        .into_iter()
        .map(|ad| ScopeAggPlanItem {
            kind: ad.kind,
            fclause: ad.fclause,
            attno: ad.attno,
            is_map: ad.is_map,
        })
        .collect();
    (info, aggs)
}
pub unsafe fn sift_rs_scope_merge_begin(
    spec: *const sift_abi::handles::SiftAggSpec,
) -> Result<*mut c_void, sift_host::SiftError> {
    let (info, aggs) = read_scope_agg_items(spec);
    let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
    let plan = plan_scope_merge_shape(
        info.by_member,
        info.map_each,
        &info.map_slots[..nmap],
        &aggs,
    );
    let has_key = info.by_key || info.by_member;
    let key_type = if info.by_member { 20 } else { info.key_type }; // INT8OID = 20
    let (key_len, key_byval, budget, pg_ctx) = unsafe { pg_merge_ctx_new(has_key, key_type) }?;
    let shape = SiftScopeShapeC {
        nmeas: plan.nmeas,
        ndsets: plan.ndsets,
        ..SiftScopeShapeC::default()
    };
    let state = Box::new(ScopeMergeState {
        pg_ctx: pg_ctx.cast(),
        rows: Vec::new(),
        used_bytes: 0,
        budget,
        has_key,
        key_byval,
        key_len,
        key_type,
        dset1_meas: plan.dset1_meas,
        shape,
        spilled: false,
    });
    Ok(Box::into_raw(state).cast())
}
pub unsafe fn sift_scope_merge_dset1_meas(merge: *const ScopeMergeState) -> i32 {
    unsafe { merge.as_ref().map_or(-1, |m| m.dset1_meas) }
}
pub unsafe fn sift_rs_scope_merge_add(
    merge: *mut ScopeMergeState,
    key: Datum,
    month: i32,
    spec: *const sift_abi::handles::SiftAggSpec,
    dset_filter_meas: i32,
    cube: *const SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if merge.is_null() || cube.is_null() {
            return Ok(());
        }
        let (m, c) = (&mut *merge, &*cube);
        if c.row_count == 0 {
            return Ok(());
        }
        let mut info = ScopeSpecInfo::default();
        read_spec_info(spec.cast(), ptr::null(), &mut info);
        let mut dset_ovf = [false; 2];
        let mut dset_ids: [Vec<i64>; 2] = [Vec::new(), Vec::new()];
        if m.shape.ndsets > 0 {
            let (ovf, ids) = take_dset(c, 0)?;
            dset_ovf[0] = ovf;
            dset_ids[0] = ids;
        }
        if m.shape.ndsets >= 2 {
            let d1m = m.dset1_meas;
            if d1m >= 0 && c.shape.ndsets >= 2 && dset_filter_meas == d1m {
                let (ovf, ids) = take_dset(c, 1)?;
                dset_ovf[1] = ovf;
                dset_ids[1] = ids;
            } else if d1m >= 0
                && (d1m as u16) < c.shape.nmeas
                && !c.leaf.is_null()
                && c.shape.ndsets >= 1
            {
                let lf = &*c.leaf.add(d1m as usize);
                if (lf.zflags & SIFT_SLA_SKIP) == 0 && lf.nnull == 0 {
                    let (ovf, ids) = take_dset(c, 0)?;
                    dset_ovf[1] = ovf;
                    dset_ids[1] = ids;
                } else {
                    dset_ovf[1] = true;
                }
            } else {
                dset_ovf[1] = true;
            }
        }
        let nmeas = usize::from(m.shape.nmeas);
        let mut leaf = vec![SiftScopeLeafAggC::default(); nmeas.min(SIFT_SCOPE_LAYOUT_MEAS)];
        if let Some(sv) = SpecView::from_opaque(spec) {
            for ad in sv.agg_descs() {
                if !ad.is_map
                    && ad.kind != SAGG_COUNT_STAR
                    && (ad.kind != SAGG_COUNT_DISTINCT || ad.fclause == SCOPE_FCLAUSE_DIST_NOTNULL)
                    && ad.attno >= 0
                {
                    let att = ad.attno as usize;
                    if att < leaf.len() && !c.leaf.is_null() {
                        let l = *c.leaf.add(att);
                        leaf[att] = l;
                        if (l.zflags & SIFT_SLA_FLOAT) != 0 {
                            m.shape.float_meas.w[att / 64] |= 1u64 << (att & 63);
                        }
                    }
                }
            }
        }
        if info.map_each {
            let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
            for &slot in &info.map_slots[..nmap] {
                let att = usize::from(slot);
                if att < leaf.len() && !c.leaf.is_null() {
                    let l = *c.leaf.add(att);
                    leaf[att] = l;
                    if (l.zflags & SIFT_SLA_FLOAT) != 0 {
                        m.shape.float_meas.w[att / 64] |= 1u64 << (att & 63);
                    }
                }
            }
        }
        if m.spilled {
            let mut pay = Vec::new();
            encode_payload(
                nmeas,
                c.row_count,
                1,
                dset_ovf,
                [&dset_ids[0], &dset_ids[1]],
                &leaf,
                &mut pay,
            );
            return pg_merge_sort_put(
                m.pg_ctx.cast(),
                m.has_key,
                key,
                month,
                pay.as_ptr(),
                pay.len(),
            );
        }
        let (copied_key, key_extra_bytes) = if m.has_key && !m.key_byval {
            pg_merge_copy_key(m.pg_ctx.cast(), false, key, m.key_len)?
        } else {
            (key, 0usize)
        };
        let row_bytes = size_of::<MergeRow>()
            + leaf.len() * size_of::<SiftScopeLeafAggC>()
            + (dset_ids[0].len() + dset_ids[1].len()) * size_of::<i64>()
            + key_extra_bytes;
        m.used_bytes = m.used_bytes.saturating_add(row_bytes);
        m.rows.push(MergeRow {
            key: copied_key,
            month,
            count: c.row_count,
            nkeys: 1,
            dset_overflow: dset_ovf,
            dset_ids,
            leaf,
        });
        if m.used_bytes > m.budget {
            pg_scope_phase_visit_merge_sort();
            pg_merge_sort_begin(m.pg_ctx.cast(), m.has_key, m.key_type)?;
            m.spilled = true;
            let mut pay = Vec::new();
            for row in m.rows.drain(..) {
                encode_payload(
                    nmeas,
                    row.count,
                    row.nkeys,
                    row.dset_overflow,
                    [&row.dset_ids[0], &row.dset_ids[1]],
                    &row.leaf,
                    &mut pay,
                );
                pg_merge_sort_put(
                    m.pg_ctx.cast(),
                    m.has_key,
                    row.key,
                    row.month,
                    pay.as_ptr(),
                    pay.len(),
                )?;
            }
            m.used_bytes = 0;
            pg_merge_reset_buf(m.pg_ctx.cast());
        }
        Ok(())
    }
}
fn emit_spilled(
    m: &mut ScopeMergeState,
    emit_fn: *const c_void,
    arg: *mut sift_abi::PgCustomScanState,
    nkeys_out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg_merge_sort_perform(m.pg_ctx.cast())?;
        let nmeas = usize::from(m.shape.nmeas);
        let lbytes = nmeas * size_of::<SiftScopeLeafAggC>();
        let mut cur_key: Datum = 0;
        let mut cur_month: i32 = 0;
        let mut cur_nkeys: i64 = 0;
        let mut have = false;
        let mut cube = SiftScopeCubeAccC::default();
        loop {
            let next = match pg_merge_sort_next(m.pg_ctx.cast(), m.has_key) {
                Ok(v) => v,
                Err(e) => {
                    if have {
                        crate::f2::scope::exec::run::pg::scube_free(&mut cube);
                    }
                    return Err(e);
                }
            };
            let Some((k, mo, pay_ptr, pay_len)) = next else {
                break;
            };
            let pay = sift_pg_base::guard::opt_slice(pay_ptr, pay_len);
            let mut hdr = ScopeCubePayHdr::default();
            sift_pg_base::guard::copy_opt(
                pay.as_ptr(),
                (&raw mut hdr).cast::<u8>(),
                size_of::<ScopeCubePayHdr>(),
            );
            let mut row_cube = SiftScopeCubeAccC::default();
            let st = pg_merge_scube_init(&mut row_cube, m.shape);
            if st.is_err() {
                if have {
                    crate::f2::scope::exec::run::pg::scube_free(&mut cube);
                }
                return st;
            }
            row_cube.row_count = hdr.count;
            if lbytes > 0 && !row_cube.leaf.is_null() {
                sift_pg_base::guard::copy_opt(
                    pay.as_ptr().add(size_of::<ScopeCubePayHdr>()),
                    row_cube.leaf.cast::<u8>(),
                    lbytes,
                );
            }
            let mut doff = size_of::<ScopeCubePayHdr>() + lbytes;
            for d in 0..usize::from(m.shape.ndsets).min(2) {
                let dlen = hdr.ndset[d] as usize;
                let dbytes = dlen * size_of::<i64>();
                if hdr.dset_overflow[d] {
                    let st = pg_merge_scube_dset_append(&mut row_cube, d as u32, ptr::null(), 1);
                    if st.is_err() {
                        crate::f2::scope::exec::run::pg::scube_free(&mut row_cube);
                        if have {
                            crate::f2::scope::exec::run::pg::scube_free(&mut cube);
                        }
                        return st;
                    }
                } else if dlen > 0 {
                    let mut tmp = vec![0i64; dlen];
                    sift_pg_base::guard::copy_opt(
                        pay.as_ptr().add(doff),
                        tmp.as_mut_ptr().cast::<u8>(),
                        dbytes,
                    );
                    let st = pg_merge_scube_dset_append(
                        &mut row_cube,
                        d as u32,
                        tmp.as_ptr(),
                        hdr.ndset[d],
                    );
                    if st.is_err() {
                        crate::f2::scope::exec::run::pg::scube_free(&mut row_cube);
                        if have {
                            crate::f2::scope::exec::run::pg::scube_free(&mut cube);
                        }
                        return st;
                    }
                }
                doff += dbytes;
            }
            let same = if have && cur_month == mo {
                if !m.has_key {
                    true
                } else {
                    let cmp = match pg_merge_cmp_key(m.pg_ctx.cast(), cur_key, k) {
                        Ok(c) => c,
                        Err(e) => {
                            crate::f2::scope::exec::run::pg::scube_free(&mut row_cube);
                            crate::f2::scope::exec::run::pg::scube_free(&mut cube);
                            return Err(e);
                        }
                    };
                    cmp == 0
                }
            } else {
                false
            };
            if same {
                cur_nkeys += hdr.nkeys;
                let st = pg_merge_scube_merge(&mut cube, &row_cube);
                crate::f2::scope::exec::run::pg::scube_free(&mut row_cube);
                if st.is_err() {
                    crate::f2::scope::exec::run::pg::scube_free(&mut cube);
                    return st;
                }
                continue;
            }
            if have {
                let st = pg_merge_emit_cb(
                    emit_fn.cast(),
                    arg,
                    cur_key,
                    cur_month,
                    &mut cube,
                    nkeys_out,
                    cur_nkeys,
                );
                pg_merge_reset_grp(m.pg_ctx.cast());
                if st.is_err() {
                    crate::f2::scope::exec::run::pg::scube_free(&mut row_cube);
                    return st;
                }
            }
            if m.has_key && !m.key_byval {
                match pg_merge_copy_key(m.pg_ctx.cast(), true, k, m.key_len) {
                    Ok((ck, _)) => cur_key = ck,
                    Err(e) => {
                        crate::f2::scope::exec::run::pg::scube_free(&mut row_cube);
                        return Err(e);
                    }
                }
            } else {
                cur_key = k;
            }
            cur_month = mo;
            cur_nkeys = hdr.nkeys;
            cube = row_cube;
            have = true;
        }
        if have {
            let st = pg_merge_emit_cb(
                emit_fn.cast(),
                arg,
                cur_key,
                cur_month,
                &mut cube,
                nkeys_out,
                cur_nkeys,
            );
            st?;
        }
        Ok(())
    }
}
fn build_row_cube(
    shape: SiftScopeShapeC,
    nmeas: usize,
    row: &MergeRow,
) -> Result<SiftScopeCubeAccC, sift_host::SiftError> {
    unsafe {
        let mut cube = SiftScopeCubeAccC::default();
        pg_merge_scube_init(&mut cube, shape)?;
        cube.row_count = row.count;
        if nmeas > 0 && !cube.leaf.is_null() {
            sift_pg_base::guard::copy_opt(row.leaf.as_ptr(), cube.leaf, nmeas);
        }
        if let Err(e) = fill_cube_dsets(
            &mut cube,
            shape.ndsets,
            row.dset_overflow,
            [&row.dset_ids[0], &row.dset_ids[1]],
        ) {
            crate::f2::scope::exec::run::pg::scube_free(&mut cube);
            return Err(e);
        }
        Ok(cube)
    }
}
fn emit_in_memory(
    m: &mut ScopeMergeState,
    emit_fn: *const c_void,
    arg: *mut sift_abi::PgCustomScanState,
    nkeys_out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = m.rows.len();
        if n == 0 {
            return Ok(());
        }
        let mut order: Vec<usize> = (0..n).collect();
        let mut cmp_err: Option<sift_host::SiftError> = None;
        let rows = &m.rows;
        let pg_ctx = m.pg_ctx;
        let has_key = m.has_key;
        sift_host::sort::sort_by(&mut order[..], &mut |&ai, &bi| {
            if cmp_err.is_some() {
                return Ordering::Equal;
            }
            let a = &rows[ai];
            let b = &rows[bi];
            if has_key {
                let c = match pg_merge_cmp_key(pg_ctx.cast(), a.key, b.key) {
                    Ok(c) => c,
                    Err(e) => {
                        cmp_err = Some(e);
                        return Ordering::Equal;
                    }
                };
                if c != 0 {
                    return c.cmp(&0);
                }
            }
            a.month.cmp(&b.month)
        });
        if let Some(e) = cmp_err {
            return Err(e);
        }
        let nmeas = usize::from(m.shape.nmeas);
        let mut rest = &order[..n];
        while let Some((&first_idx, mut tail)) = rest.split_first() {
            let first = &rows[first_idx];
            let mut cube = build_row_cube(m.shape, nmeas, first)?;
            let mut nkeys = first.nkeys;
            while let Some((&next_idx, next_tail)) = tail.split_first() {
                let row = &rows[next_idx];
                let same = if row.month != first.month {
                    false
                } else if !has_key {
                    true
                } else {
                    let c = match pg_merge_cmp_key(pg_ctx.cast(), first.key, row.key) {
                        Ok(c) => c,
                        Err(e) => {
                            crate::f2::scope::exec::run::pg::scube_free(&mut cube);
                            return Err(e);
                        }
                    };
                    c == 0
                };
                if !same {
                    break;
                }
                tail = next_tail;
                nkeys += row.nkeys;
                let mut next = match build_row_cube(m.shape, nmeas, row) {
                    Ok(c) => c,
                    Err(e) => {
                        crate::f2::scope::exec::run::pg::scube_free(&mut cube);
                        return Err(e);
                    }
                };
                let res = pg_merge_scube_merge(&mut cube, &next);
                crate::f2::scope::exec::run::pg::scube_free(&mut next);
                if let Err(e) = res {
                    crate::f2::scope::exec::run::pg::scube_free(&mut cube);
                    return Err(e);
                }
            }
            rest = tail;
            pg_merge_emit_cb(
                emit_fn.cast(),
                arg,
                first.key,
                first.month,
                &mut cube,
                nkeys_out,
                nkeys,
            )?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_scope_merge_emit_counted(
    merge: *mut ScopeMergeState,
    emit_fn: *const c_void,
    arg: *mut sift_abi::PgCustomScanState,
    nkeys_out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(mut state) = sift_pg_base::guard::take_raw_box(merge) else {
            return Ok(());
        };
        let res = if state.spilled {
            emit_spilled(&mut state, emit_fn, arg, nkeys_out)
        } else {
            emit_in_memory(&mut state, emit_fn, arg, nkeys_out)
        };
        pg_merge_ctx_free(state.pg_ctx.cast());
        res
    }
}
pub unsafe fn sift_scope_merge_free(merge: *mut ScopeMergeState) {
    unsafe {
        if let Some(state) = sift_pg_base::guard::take_raw_box(merge) {
            pg_merge_ctx_free(state.pg_ctx.cast());
        }
    }
}
