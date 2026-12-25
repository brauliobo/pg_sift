use super::*;

#[inline]
unsafe fn dset_fold(dst: *mut SiftScopeCubeAccC, src: *const SiftScopeCubeAccC, d: u32) {
    // SAFETY: `src` is valid and `d < SIFT_SCOPE_DSETS_CAP`.
    let ds = unsafe { (*src).dset[d as usize] };
    if ds.is_null() {
        return;
    }
    // SAFETY: `ds` is non-null.
    if unsafe { (*ds).overflow } {
        // SAFETY: marks destination dset overflow.
        unsafe { sift_scube_dset_append(dst, d, ptr::null(), 1) };
    } else {
        let mut n = 0u32;
        // SAFETY: normalizes and reads source dset ids.
        let ids = unsafe { sift_scube_dset_ids(src, d, &mut n) };
        // SAFETY: appends source ids into `dst`.
        unsafe { sift_scube_dset_append(dst, d, ids, n) };
    }
}

/// # Safety
/// `dst` and `src` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_copy(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
) {
    // SAFETY: sorts `src` before deep copy.
    unsafe { sift_scube_sort(src) };
    // SAFETY: copies struct header.
    unsafe { *dst = *src };
    // SAFETY: `dst` and `src` are valid.
    let (dr, sr) = unsafe { (&mut *dst, &*src) };
    // SAFETY: allocates full leaf array for `dst`.
    dr.leaf = unsafe {
        palloc(
            usize::from(sr.shape.nmeas) * size_of::<SiftScopeLeafAggC>(),
            false,
        )
    }
    .cast::<SiftScopeLeafAggC>();
    dr.null_leaves = SiftMeasMaskC::default();
    for m in 0..u32::from(sr.shape.nmeas) {
        // SAFETY: `m < nmeas`.
        unsafe { *dr.leaf.add(m as usize) = leaf_at(sr, m) };
    }
    for i in 0..ndim_all(sr) {
        // SAFETY: `i < ndim_all`.
        let sd = unsafe { &*dim_at_ptr(src.cast_mut(), i) };
        // SAFETY: `i < ndim_all`.
        let dd = unsafe { &mut *dim_at_ptr(dst, i) };
        let bytes = (sd.ngroups as usize) * rec_size(&sr.shape, u32::from(sd.nk));
        dd.groups = ptr::null_mut();
        dd.ht = ptr::null_mut();
        dd.ht_cap = 0;
        dd.cap = 0;
        if bytes > 0 {
            // SAFETY: allocates and copies group records.
            dd.groups = unsafe { palloc(bytes, false) }.cast::<c_char>();
            dd.cap = sd.ngroups;
            // SAFETY: copies `bytes` bytes.
            unsafe {
                ptr::copy_nonoverlapping(sd.groups.cast::<u8>(), dd.groups.cast::<u8>(), bytes);
            }
        }
    }
    for s in 0..SIFT_SCOPE_DSETS_CAP {
        dr.dset[s] = ptr::null_mut();
        // SAFETY: copies distinct set `s`.
        unsafe { dset_fold(dst, src, s as u32) };
    }
}

/// # Safety
/// `a` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_bytes(a: *const SiftScopeCubeAccC) -> usize {
    // SAFETY: `a` is valid.
    let ar = unsafe { &*a };
    let live_leaves = (u32::from(ar.shape.nmeas) - mm_popcount(ar.null_leaves)) as usize;
    let mut n = size_of::<SiftScopeCubeAccC>() + size_of::<SiftScopeLeafAggC>() * live_leaves;
    for i in 0..ndim_all(ar) {
        // SAFETY: `i < ndim_all`.
        let d = unsafe { &*dim_at_ptr(a.cast_mut(), i) };
        n += (d.cap as usize) * rec_size(&ar.shape, u32::from(d.nk))
            + (d.ht_cap as usize) * size_of::<u16>();
    }
    for s in 0..SIFT_SCOPE_DSETS_CAP {
        let ds = ar.dset[s];
        if !ds.is_null() {
            // SAFETY: `ds` is non-null.
            n += size_of::<SiftScopeDSetC>() + (unsafe { (*ds).cap } as usize) * size_of::<i64>();
        }
    }
    n
}

/// # Safety
/// `a` must be valid; `ids` may be null (marks overflow) or valid for `n` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_dset_append(
    a: *mut SiftScopeCubeAccC,
    d: u32,
    mut ids: *const i64,
    mut n: u32,
) {
    if n == 0 {
        return;
    }
    // SAFETY: `a` is valid and `d < SIFT_SCOPE_DSETS_CAP`.
    let ar = unsafe { &mut *a };
    let mut sp = ar.dset[d as usize];
    if sp.is_null() {
        // SAFETY: allocates zeroed `SiftScopeDSetC`.
        sp = unsafe { palloc(size_of::<SiftScopeDSetC>(), true) }.cast::<SiftScopeDSetC>();
        ar.dset[d as usize] = sp;
    }
    // SAFETY: `sp` is non-null.
    let s = unsafe { &mut *sp };
    if s.overflow || ids.is_null() {
        if ids.is_null() {
            // SAFETY: marks overflow and frees id buffer.
            unsafe { dset_mark_overflow(s) };
        }
        return;
    }
    while n > 0 && !s.overflow {
        if s.n == SIFT_SCOPE_DSET_CAP {
            // SAFETY: normalizes distinct set.
            unsafe { dset_norm(s) };
            if s.overflow {
                return;
            }
            if s.n == SIFT_SCOPE_DSET_CAP {
                // SAFETY: `ids` has `n` elements.
                let slice_ids = unsafe { slice::from_raw_parts(ids, n as usize) };
                if !dset_full_has(s, slice_ids) {
                    // SAFETY: marks overflow.
                    unsafe { dset_mark_overflow(s) };
                }
                return;
            }
        }
        let take = n.min(SIFT_SCOPE_DSET_CAP - s.n);
        if s.n + take > s.cap {
            s.cap = (s.cap * 2).max(16).max(s.n + take).min(SIFT_SCOPE_DSET_CAP);
            let bytes = (s.cap as usize) * size_of::<i64>();
            // SAFETY: allocates or grows `s.ids`.
            s.ids = unsafe { repalloc_or_alloc(s.ids.cast::<c_void>(), bytes) }.cast::<i64>();
        }
        // SAFETY: copies `take` ids into `s.ids[s.n..]`.
        unsafe {
            ptr::copy_nonoverlapping(ids, s.ids.add(s.n as usize), take as usize);
            ids = ids.add(take as usize);
        }
        s.n += take;
        n -= take;
        if s.n - s.sorted > s.sorted.max(64) || s.n >= SIFT_SCOPE_DSET_CAP {
            // SAFETY: normalizes distinct set.
            unsafe { dset_norm(s) };
        }
    }
}

/// # Safety
/// `a` and `n_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_dset_ids(
    a: *const SiftScopeCubeAccC,
    d: u32,
    n_out: *mut u32,
) -> *const i64 {
    // SAFETY: `a` is valid.
    let sp = unsafe { (*a).dset[d as usize] };
    if sp.is_null() {
        // SAFETY: `n_out` is valid.
        unsafe { *n_out = 0 };
        return ptr::null();
    }
    // SAFETY: normalizes `sp` and reads count + pointer.
    unsafe {
        let s = &mut *sp;
        dset_norm(s);
        *n_out = s.n;
        s.ids
    }
}

/// # Safety
/// `a` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_distinct(a: *const SiftScopeCubeAccC, d: u32) -> u32 {
    let mut n = 0u32;
    // SAFETY: delegates to `sift_scube_dset_ids`.
    unsafe {
        let _ = sift_scube_dset_ids(a, d, &mut n);
    }
    n
}

/// Notes one row into dimension/rollup `dim_idx` of a cube using `s` and `d_ptr`.
///
/// # Safety
/// All pointers must be valid for `row < (*r).n`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn dim_note_row_checked(
    s: *const SiftScopeShapeC,
    d_ptr: *mut SiftScopeDimC,
    dim_idx: u32,
    r: *const SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    valid: *const bool,
    bin_cut: *const [f64; 2],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s`, `d_ptr`, and `r` are valid.
    let (sr, rr, nk) = unsafe { (&*s, &*r, u32::from((*d_ptr).nk)) };
    let ndims = u32::from(sr.ndims);
    let mut key = [0i64; SIFT_SCOPE_RDIMS_CAP];
    let mut j = 0u32;
    while j < nk {
        let comp = if dim_idx < ndims {
            dim_idx
        } else {
            u32::from(sr.rollup[(dim_idx - ndims) as usize].dim[j as usize])
        };
        let col = rr.dim[comp as usize];
        if col.is_null() {
            break;
        }
        // SAFETY: `row < rr.n`.
        let raw = unsafe { *col.add(row as usize) };
        match dim_key_checked(map, comp, raw, err) {
            Ok(v) => key[j as usize] = v,
            Err(st) => return st,
        }
        j += 1;
    }
    if j == nk {
        // SAFETY: looks up or creates group record.
        let rec = unsafe { sift_sdim_group_for(s, d_ptr, key.as_ptr()) };
        if !rec.is_null() {
            // SAFETY: folds row into group record.
            unsafe { sift_scube_shape_dim_note(s, rec, nk, r, row, valid, bin_cut) };
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn scube_add_row_inner(
    a: *mut SiftScopeCubeAccC,
    r: *const SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` and `r` are valid.
    let (ar, rr) = unsafe { (&mut *a, &*r) };
    let s = ar.shape;
    let mut valid = [false; SIFT_SCOPE_MEAS_CAP as usize];
    if mm_any(ar.null_leaves) {
        // SAFETY: materializes leaves needed by `row`.
        unsafe { row_leaves(ar, rr, row) };
    }
    let mut leaf_i = 0usize;
    for m in 0..u32::from(s.nmeas) {
        let mi = m as usize;
        if mm_test(ar.null_leaves, m) {
            valid[mi] = false;
            continue;
        }
        // SAFETY: `leaf_i` indexes packed non-null leaves.
        let l = unsafe { &mut *ar.leaf.add(leaf_i) };
        leaf_i += 1;
        let is_aside = rr.meas[mi].is_null()
            || (!rr.meas_null[mi].is_null()
                // SAFETY: `row < rr.n`.
                && unsafe { *rr.meas_null[mi].add(row as usize) } == SIFT_MEAS_ASIDE);
        if is_aside {
            valid[mi] = false;
            l.zflags |= SIFT_SLA_SKIP;
            continue;
        }
        let is_valid = rr.meas_null[mi].is_null()
            // SAFETY: `row < rr.n`.
            || unsafe { *rr.meas_null[mi].add(row as usize) } == 0;
        valid[mi] = is_valid;
        if !is_valid {
            l.nnull += 1;
            continue;
        }
        // SAFETY: `row < rr.n` and `rr.meas[mi]` is non-null.
        let v = unsafe { *rr.meas[mi].add(row as usize) };
        leaf_add_val(&ar.shape, bin_cut, l, m, ar.row_count == l.nnull, v);
    }
    if !rr.time.is_null()
        && (rr.time_null.is_null()
            // SAFETY: `row < rr.n`.
            || unsafe { *rr.time_null.add(row as usize) } == 0)
    {
        // SAFETY: `row < rr.n`.
        let t = unsafe { *rr.time.add(row as usize) };
        time_add_one(
            &mut ar.has_time,
            &mut ar.time_min,
            &mut ar.time_max,
            &mut ar.time_nn,
            &mut ar.time_min_cnt,
            &mut ar.time_max_cnt,
            t,
        );
    }
    let ndall = ndim_all(ar);
    let shape_ptr = &ar.shape as *const SiftScopeShapeC;
    for i in 0..ndall {
        let d_ptr = dim_at_ptr(a, i);
        // SAFETY: folds row into dimension `i`.
        crate::try_status!(unsafe {
            dim_note_row_checked(
                shape_ptr,
                d_ptr,
                i,
                r,
                row,
                map,
                valid.as_ptr(),
                bin_cut,
                err,
            )
        });
    }
    // SAFETY: updates distinct sets via `f2_storage::cube::sift_dset_filter_cube_row`.
    unsafe { sift_dset_filter_cube_row(a, r, row) };
    ar.row_count += 1;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scube_add_row`.
///
/// # Safety
/// `a` and `r` must be valid; `map` and `bin_cut` may be null.
pub unsafe extern "C" fn sift_rs_f2a_scube_add_row(
    a: *mut SiftScopeCubeAccC,
    r: *const SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `scube_add_row_inner`.
    unsafe { scube_add_row_inner(a, r, row, map, bin_cut, err) }
}

/// FFI entrypoint for `sift_scube_add_rows`.
///
/// # Safety
/// `a` and `r` must be valid; `sel`, `map`, and `bin_cut` may be null.
pub unsafe extern "C" fn sift_rs_f2a_scube_add_rows(
    a: *mut SiftScopeCubeAccC,
    r: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    for i in 0..nsel {
        let row = if sel.is_null() {
            i
        } else {
            // SAFETY: `i < nsel`.
            unsafe { *sel.add(i as usize) }
        };
        // SAFETY: delegates to `scube_add_row_inner`.
        crate::try_status!(unsafe { scube_add_row_inner(a, r, row, map, bin_cut, err) });
    }
    SiftStatus::Ok
}

fn dim_remapped(a: &SiftScopeCubeAccC, i: u32, map: *const SiftScopeDictMapC) -> bool {
    if map.is_null() {
        return false;
    }
    // SAFETY: `map` is valid.
    let mref = unsafe { &*map };
    // SAFETY: `i < ndim_all`.
    let nk = unsafe { u32::from((*dim_at_ptr(ptr::from_ref(a).cast_mut(), i)).nk) };
    for j in 0..nk {
        if !mref.map[comp_dim(a, i, j) as usize].is_null() {
            return true;
        }
    }
    false
}

unsafe fn scube_own_copy(
    src: *const SiftScopeCubeAccC,
    tmp: *mut SiftScopeCubeAccC,
    copied: &mut bool,
) -> *const SiftScopeCubeAccC {
    if !*copied {
        // SAFETY: deep-copies `src` into `tmp`.
        unsafe { sift_scube_copy(tmp, src) };
        *copied = true;
    }
    tmp
}

pub(super) unsafe fn scube_align(
    dst: *mut SiftScopeCubeAccC,
    mut src: *const SiftScopeCubeAccC,
    tmp: *mut SiftScopeCubeAccC,
    copied: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<*const SiftScopeCubeAccC, SiftStatus> {
    *copied = false;
    // SAFETY: `dst` and `src` are valid.
    let (d_sh, s_sh) = unsafe { ((*dst).shape, (*src).shape) };
    if d_sh.nmeas < s_sh.nmeas {
        // SAFETY: widens `dst` to `src.shape`.
        let st = unsafe { crate::f2a_cube_ffi::dim::scube_widen_inner(&mut *dst, &s_sh, err) };
        if !st.is_ok() {
            return Err(st);
        }
    } else if s_sh.nmeas < d_sh.nmeas {
        // SAFETY: copies `src` to `tmp` and widens `tmp`.
        src = unsafe { scube_own_copy(src, tmp, copied) };
        // SAFETY: widens `tmp`.
        let st = unsafe { crate::f2a_cube_ffi::dim::scube_widen_inner(&mut *tmp, &d_sh, err) };
        if !st.is_ok() {
            return Err(st);
        }
    }
    // SAFETY: re-reads shapes after widening.
    let (d_sh2, s_sh2) = unsafe { ((*dst).shape, (*src).shape) };
    if d_sh2.dim_bins && (!s_sh2.dim_bins || !mm_eq(d_sh2.bin_meas, s_sh2.bin_meas)) {
        // SAFETY: drops dim bins on `dst`.
        unsafe { sift_scube_drop_dim_bins(dst) };
    }
    // SAFETY: checks if `src` needs dim bins dropped.
    let d_bins_now = unsafe { (*dst).shape.dim_bins };
    if !d_bins_now && s_sh2.dim_bins {
        // SAFETY: copies `src` to `tmp` and drops dim bins on `tmp`.
        src = unsafe { scube_own_copy(src, tmp, copied) };
        // SAFETY: drops dim bins on `tmp`.
        unsafe { sift_scube_drop_dim_bins(tmp) };
    }
    Ok(src)
}

pub(crate) unsafe fn rec_agg_ptrs(
    shape: &SiftScopeShapeC,
    rec: *mut c_char,
    nk: u32,
) -> (
    *mut crate::f2a_cube_ffi::abi::SiftScopeGroupMC,
    *mut crate::f2a_cube_ffi::abi::SiftScopeGroupExtC,
    *mut crate::f2a_cube_ffi::abi::SiftScopeGroupBinsC,
) {
    // SAFETY: record pointers follow `sift_rec_*` layout.
    let m = unsafe { rec_m_mut(rec, nk) };
    let e = if shape.minmax {
        // SAFETY: `minmax` is true.
        unsafe { rec_ext_mut(shape, rec, nk) }
    } else {
        ptr::null_mut()
    };
    let b = if shape.dim_bins && mm_any(shape.bin_meas) {
        // SAFETY: `dim_bins` and `bin_meas` are enabled.
        unsafe { rec_bins_mut(shape, rec, nk) }
    } else {
        ptr::null_mut()
    };
    (m, e, b)
}

pub(crate) unsafe fn scube_group_merge_inner(
    a: &SiftScopeCubeAccC,
    drec: *mut c_char,
    srec: *const c_char,
    nk: u32,
) {
    // SAFETY: record pointers follow `sift_rec_*` layout.
    let ((dm, de, db), (sm, se, sb)) = unsafe {
        (
            rec_agg_ptrs(&a.shape, drec, nk),
            rec_agg_ptrs(&a.shape, srec.cast_mut(), nk),
        )
    };
    // SAFETY: adds row counts.
    unsafe {
        *rec_cnt_mut(drec, nk) += *rec_cnt_mut(srec.cast_mut(), nk);
    }
    for m in 0..u32::from(a.shape.nmeas) {
        let mi = m as usize;
        // SAFETY: `mi < nmeas`.
        let (dg, sg) = unsafe { (&mut *dm.add(mi), &*sm.add(mi)) };
        if !de.is_null() && sg.nn > 0 {
            // SAFETY: `de[mi]` and `se[mi]` are valid.
            let (dex, sex) = unsafe { (&mut *de.add(mi), &*se.add(mi)) };
            crate::f2a_cube_ffi::extrema::ext_merge_group(&a.shape, m, dg.nn > 0, dex, sex);
        }
        dg.nn += sg.nn;
        if mm_test(a.shape.float_meas, m) {
            // SAFETY: float measure uses `sum_f`.
            unsafe { dg.val.sum_f += sg.val.sum_f };
        } else {
            // SAFETY: integer measure uses `sum`.
            unsafe {
                let s = i128_from_a8(dg.val.sum).wrapping_add(i128_from_a8(sg.val.sum));
                dg.val.sum = i128_to_a8(s);
            }
        }
        if !db.is_null() && mm_test(a.shape.bin_meas, m) {
            let bi = shape_bin_ord(&a.shape, m) as usize;
            // SAFETY: `bi < shape_nbins`.
            let (dbin, sbin) = unsafe { (&mut *db.add(bi), &*sb.add(bi)) };
            for b in 0..5 {
                dbin.bin_n[b] += sbin.bin_n[b];
            }
        }
    }
}

/// # Safety
/// `a`, `drec`, and `srec` must be valid.
pub unsafe extern "C" fn sift_scube_group_merge(
    a: *const SiftScopeCubeAccC,
    drec: *mut c_char,
    srec: *const c_char,
    nk: u32,
) {
    // SAFETY: `a` is valid.
    unsafe { scube_group_merge_inner(&*a, drec, srec, nk) };
}

/// Reads a serialized cube from `sec[off..off+len]` into an accumulator, returning `Ok(None)`
/// if `sift_rs_f2a_scube_read_ext` reports `!ok`.
///
/// # Safety
/// `m`, `sec`, and `err` must be valid.
pub(crate) unsafe fn read_cube_opt(
    m: *const c_void,
    sec: *const c_void,
    off: u64,
    len: u32,
    need: SiftScopeNeedMaskC,
    err: *mut SiftErrBuf,
) -> Result<Option<SiftScopeCubeAccC>, SiftStatus> {
    // SAFETY: `sift_rs_f2a_scube_read_ext` initializes `out` when `*ok` is true.
    unsafe {
        crate::f2a_cube_ffi::read_init_opt(|out, ok| {
            // SAFETY: reads cube from section into `out`.
            crate::f2a_cube_ffi::cubewire::sift_rs_f2a_scube_read_ext(
                m, sec, off, len, need, out, ok, err,
            )
        })
    }
}

/// Reads a serialized cube from `sec[off..off+len]`, failing with `ErrInvariant(msg)` if `!ok`.
///
/// # Safety
/// `m`, `sec`, and `err` must be valid.
pub(crate) unsafe fn read_cube_checked(
    m: *const c_void,
    sec: *const c_void,
    off: u64,
    len: u32,
    need: SiftScopeNeedMaskC,
    msg: &str,
    err: *mut SiftErrBuf,
) -> Result<SiftScopeCubeAccC, SiftStatus> {
    // SAFETY: delegates to `read_cube_opt`.
    match unsafe { read_cube_opt(m, sec, off, len, need, err) }? {
        Some(c) => Ok(c),
        None => Err(set_err(err, SiftStatus::ErrInvariant, msg)),
    }
}

/// Merges time bounds from `src` into `dst` when `src.has_time` is set.
#[inline]
pub(crate) fn scube_merge_time(dst: &mut SiftScopeCubeAccC, src: &SiftScopeCubeAccC) {
    if src.has_time {
        time_merge(
            &mut dst.has_time,
            &mut dst.time_min,
            &mut dst.time_max,
            &mut dst.time_nn,
            &mut dst.time_min_cnt,
            &mut dst.time_max_cnt,
            true,
            src.time_min,
            src.time_max,
            src.time_nn,
            src.time_min_cnt,
            src.time_max_cnt,
        );
    }
}

/// Folds leaf aggregates, time extrema, and `row_count` from `src` into `dst`.
///
/// # Safety
/// `dst` and `src` must point to valid `SiftScopeCubeAccC` with compatible leaf shapes.
pub(crate) unsafe fn scube_fold_leaves_and_time(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
) {
    // SAFETY: `dst` and `src` are valid.
    let (dr, sr) = unsafe { (&mut *dst, &*src) };
    // SAFETY: folds leaf aggregates.
    unsafe { sift_scube_fold_leaves(dst, src) };
    scube_merge_time(dr, sr);
    dr.row_count += sr.row_count;
}

pub(crate) unsafe fn scube_merge_inner(
    dst: *mut SiftScopeCubeAccC,
    src_in: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tmp = NONE_CUBE.0;
    let mut copied = false;
    // SAFETY: aligns shapes of `dst` and `src_in`.
    let src = match unsafe { scube_align(dst, src_in, &mut tmp, &mut copied, err) } {
        Ok(p) => p,
        Err(st) => {
            if copied {
                // SAFETY: frees temporary copy.
                unsafe { sift_scube_free(&mut tmp) };
            }
            return st;
        }
    };
    // SAFETY: `dst` and `src` are valid.
    let (dr, sr) = unsafe { (&mut *dst, &*src) };
    let s = dr.shape;
    if !shape_equal_ref(&s, &sr.shape) {
        if copied {
            // SAFETY: frees temporary copy.
            unsafe { sift_scube_free(&mut tmp) };
        }
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope cube merge: shapes differ",
        );
    }
    // SAFETY: folds leaf aggregates, time bounds, and row count.
    unsafe { scube_fold_leaves_and_time(dst, src) };
    let ndall = ndim_all(dr);
    for i in 0..ndall {
        let dd = dim_at_ptr(dst, i);
        let sd = dim_at_ptr(src.cast_mut(), i);
        // SAFETY: `dd` and `sd` are valid.
        let (dd_ovf, sd_ovf, sd_ng, sd_nk) = unsafe {
            (
                (*dd).overflow,
                (*sd).overflow,
                (*sd).ngroups,
                u32::from((*sd).nk),
            )
        };
        if sd_ovf {
            // SAFETY: marks `dd` overflow.
            unsafe { sift_sdim_overflow(dd) };
            continue;
        }
        if !dim_remapped(dr, i, map) {
            if !dd_ovf {
                // SAFETY: merges dims linearly.
                unsafe { sift_sdim_merge(dst, dd, sd, sift_scube_group_merge) };
            }
            continue;
        }
        for g in 0..sd_ng {
            // SAFETY: `g < sd_ng`.
            let srec = unsafe { dim_rec(&sr.shape, &*sd, g) };
            let mut key = [0i64; SIFT_SCOPE_RDIMS_CAP];
            for j in 0..sd_nk {
                // SAFETY: `j < sd_nk`.
                let raw = unsafe { *rec_key(srec).add(j as usize) };
                match dim_key_checked(map, comp_dim(dr, i, j), raw, err) {
                    Ok(v) => key[j as usize] = v,
                    Err(st) => {
                        if copied {
                            // SAFETY: frees temporary copy.
                            unsafe { sift_scube_free(&mut tmp) };
                        }
                        return st;
                    }
                }
            }
            // SAFETY: looks up or inserts group in `dd`.
            let drec = unsafe { sift_sdim_group_for(&dr.shape, dd, key.as_ptr()) };
            if drec.is_null() {
                break;
            }
            // SAFETY: merges group record.
            unsafe { scube_group_merge_inner(dr, drec, srec, sd_nk) };
        }
    }
    for d in 0..u32::from(s.ndsets) {
        // SAFETY: folds distinct set `d`.
        unsafe { dset_fold(dst, src, d) };
    }
    dr.partial |= sr.partial;
    if copied {
        // SAFETY: frees temporary copy.
        unsafe { sift_scube_free(&mut tmp) };
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scube_merge`.
///
/// # Safety
/// `dst` and `src` must be valid; `map` may be null.
pub unsafe extern "C" fn sift_rs_f2a_scube_merge(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `scube_merge_inner`.
    unsafe { scube_merge_inner(dst, src, map, err) }
}
