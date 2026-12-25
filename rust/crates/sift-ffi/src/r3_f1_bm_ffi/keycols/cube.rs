//! Format 1 build-time cube, array-element, array-length, and rows-rollup defaults
//! (`src/col/f1/keycols/cube.c` cutover).

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLS_INT, SiftColDef, SiftColSchema};
use crate::flip2_f1::pagg_opt::{sift_cpagg_cal_count, sift_cpagg_dim_ok, sift_cpagg_meas_ok};
use crate::r3_f1_bm_ffi::keycols::{
    KeycolsRelInfoC, SIFT_SHRED_MAX_SPEC_BYTES, append_name, auto_list_body, cstr_to_str,
    get_opt_string, key_shaped_impl, point_key_impl, set_opt, sift_r3_kc_auto_paths_jsonb,
    sift_r3_kc_est_index_bytes, sift_r3_kc_heap_attno, sift_r3_kc_heap_rows, sift_r3_kc_is_unique,
    sift_r3_kc_leaf_name, sift_r3_kc_opt_flags, sift_r3_kc_rel_info,
};

const CUBE_STRETCHES: usize = 8;
const CUBE_STRETCH_BLOCKS: u32 = 256;
const ARR_AUTO_ROWS: f64 = 10_000.0;
const ARR_AUTO_GROWTH_PCT: f64 = 25.0;
const ARR_DISTINCT_PCT: u64 = 50;
const ARR_SAMPLE_ROWS: u32 = 4096;
const ARR_MAX_CANDS: usize = 16;
const ARR_INT_BYTES: f64 = 0.1;
const ARR_TEXT_BYTES: f64 = 1.0;
const ARR_IMAGE_ROW_INSTR: f64 = 150.0;
const ARR_ELEM_ROW_INSTR: f64 = 5.0;
const ROWS_AGREE_PCT: u32 = 90;
const SIFT_PAGG_MAX_RDIMS: usize = 6;
const SIFT_PAGG_MAX_MEAS: usize = 8;
use sift_abi::col::SIFT_COLD_DERIVED; // SIFT_COLD_FOUND (0x0020) | SIFT_COLD_SCOPE (0x0040)
const SIFT_COL_ARRLEN_AUTO: c_int = 0;
const SIFT_COL_ARRLEN_ON: c_int = 1;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct ArrCandResC {
    pub idx: c_int,
    pub hatt: i16,
    pub is_int: bool,
    pub elem_type: *const c_char,
    pub seen: u64,
    pub rows: u64,
    pub elems: u64,
    pub bytes: u64,
    pub distinct_arrs: u64,
    pub distinct_els: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CubeCandC {
    pub leaf: c_int,
    pub hatt: i16,
    pub rank: c_int,
    pub fit: u32,
    pub groups: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct RowsPairC {
    pub ok: u32,
    pub cells: u64,
}

unsafe extern "C" {
    fn sift_r3_kc_heap_nblocks(
        heap: *mut c_void,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_kc_cube_sample(
        heap: *mut c_void,
        cands: *mut CubeCandC,
        n: c_int,
        nst_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_kc_rows_sample(
        heap: *mut c_void,
        cands: *const CubeCandC,
        m: c_int,
        nst: c_int,
        pr_out: *mut RowsPairC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_kc_arr_sample(
        heap: *mut c_void,
        index: *mut c_void,
        sample: *const c_void,
        cands_out: *mut ArrCandResC,
        n_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_kc_arrlen_has_array(
        index: *mut c_void,
        has_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

unsafe fn cube_cands(index: *mut c_void, schema: *const SiftColSchema) -> Option<Vec<CubeCandC>> {
    // SAFETY: `schema` is valid and properly aligned per caller contract.
    let sr = unsafe { &*schema };
    if sr.kinds {
        return None;
    }
    let mut out = Vec::new();
    for c in 0..(sr.ncols as usize) {
        // SAFETY: `sr.cols.add` is valid and properly aligned per caller contract.
        let d = unsafe { &*sr.cols.add(c) };
        if d.parent >= 0
            || (d.flags & SIFT_COLD_DERIVED) != 0
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cpagg_dim_ok`.
            || !unsafe { sift_cpagg_dim_ok(schema, d) }
        {
            continue;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_attno`.
        let hatt = unsafe { sift_r3_kc_heap_attno(index, d) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
        let name = unsafe { cstr_to_str(sift_r3_kc_leaf_name(index, d.attno)) };
        if hatt == 0 || name.is_empty() || name.contains([',', ':', ';', ')']) {
            return None;
        }
        let rank = out.len() as c_int;
        out.push(CubeCandC {
            leaf: c as c_int,
            hatt,
            rank,
            fit: 0,
            groups: 0,
        });
    }
    Some(out)
}

fn arr_both_pays(total: f64, c: &ArrCandResC, growth: f64) -> bool {
    let saved = total * (c.rows as f64) / (c.seen as f64) * ARR_IMAGE_ROW_INSTR;
    let base = total * ARR_ELEM_ROW_INSTR;
    let speedup = (base + saved) / base;
    growth <= ARR_AUTO_GROWTH_PCT
        && saved >= 100_000.0
        && speedup >= 1.05
        && speedup.log2() / 1.05f64.log2() >= growth / 3.0 + growth / 5.0
}

pub(crate) unsafe fn auto_array_specs_impl(
    heap: *mut c_void,
    index: *mut c_void,
    sample: *const c_void,
) -> Result<String, SiftError> {
    let (mut ko_auto, mut kc_auto, mut dl_auto, mut rk_on, mut arrlen, mut has_scope) =
        (false, false, false, false, 0, false);
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_opt_flags`.
    unsafe {
        sift_r3_kc_opt_flags(
            index,
            &mut ko_auto,
            &mut kc_auto,
            &mut dl_auto,
            &mut rk_on,
            &mut arrlen,
            &mut has_scope,
        );
    }
    let mut rows = 0.0f64;
    let mut nblocks = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_rows`.
        unsafe { sift_r3_kc_heap_rows(heap, &mut rows, eb) }
    })?;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_nblocks`.
        unsafe { sift_r3_kc_heap_nblocks(heap, &mut nblocks, eb) }
    })?;
    let nst = CUBE_STRETCHES.min(nblocks.div_ceil(CUBE_STRETCH_BLOCKS) as usize);
    if arrlen != SIFT_COL_ARRLEN_ON || rows < ARR_AUTO_ROWS || nst == 0 {
        return Ok(String::new());
    }
    let mut cands = [ArrCandResC::default(); ARR_MAX_CANDS];
    let mut n: c_int = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_arr_sample`.
        unsafe { sift_r3_kc_arr_sample(heap, index, sample, cands.as_mut_ptr(), &mut n, eb) }
    })?;
    if n == 0 {
        return Ok(String::new());
    }
    let mut base = 0.0f64;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_est_index_bytes`.
        unsafe { sift_r3_kc_est_index_bytes(heap, index, &mut base, eb) }
    })?;
    let base_denom = base.max(1.0);
    let mut spec = String::new();
    for c in &cands[..(n as usize)] {
        if c.rows < 100 || c.elems == 0 {
            continue;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
        let name = unsafe { cstr_to_str(sift_r3_kc_leaf_name(index, (c.idx + 1) as i16)) };
        let alone = c.distinct_arrs * 100 > c.rows * ARR_DISTINCT_PCT;
        let nonnull = (c.rows as f64) / (c.seen as f64);
        let elem_row = nonnull * (c.elems as f64) / (c.rows as f64)
            * ((c.distinct_els.max(2) as f64).log2() / 8.0
                + if c.is_int {
                    ARR_INT_BYTES
                } else {
                    ARR_TEXT_BYTES
                });
        let image_row = nonnull * (c.bytes as f64) / (c.rows as f64)
            * ((c.distinct_arrs as f64) / (c.rows as f64)).min(1.0);
        if alone {
            if (elem_row - image_row) * 100.0 / base_denom > ARR_AUTO_GROWTH_PCT {
                continue;
            }
        } else if !arr_both_pays(rows, c, elem_row * 100.0 / base_denom) {
            continue;
        }
        if !spec.is_empty() {
            spec.push_str(", ");
        }
        if !alone {
            spec.push('+');
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`.
        let ety = unsafe { cstr_to_str(c.elem_type) };
        spec.push_str(&format!("{name}[] {ety}"));
    }
    let _ = ARR_SAMPLE_ROWS;
    Ok(spec)
}

/* ---------- FFI entrypoints ---------- */

/// FFI entrypoint for `sift_col_auto_cube`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_auto_cube(
    heap: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
        let opt = unsafe { get_opt_string(index, 5)? }.unwrap_or_default();
        if !opt.eq_ignore_ascii_case("auto") {
            return Ok(());
        }
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut rel: KeycolsRelInfoC = unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_rel_info`.
            unsafe { sift_r3_kc_rel_info(index, &mut rel, eb) }
        })?;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cube_cands`.
        let Some(mut cands) = (unsafe { cube_cands(index, rel.schema) }) else {
            return Ok(());
        };
        // SAFETY: reads `cube_dims` limit (default `SIFT_PAGG_MAX_DIMS` = 16).
        let max_dims =
            unsafe { crate::c_host::sift_host_limit_get(c"cube_dims".as_ptr(), 16) as c_int };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cpagg_cal_count`.
        let slots = max_dims - unsafe { sift_cpagg_cal_count(rel.schema) };
        if (cands.len() as c_int) <= slots || slots <= 0 {
            return Ok(());
        }
        // SAFETY: samples cube candidates on `heap`.
        if unsafe { sample_cube_cands(heap, &mut cands)? } == 0 {
            return Ok(());
        }
        cands.sort_unstable_by(|a, b| b.fit.cmp(&a.fit).then_with(|| a.rank.cmp(&b.rank)));
        let mut list = String::new();
        for c in cands.iter().take(max_dims as usize) {
            // SAFETY: `rel.schema` is valid and non-null per caller contract.
            let d = unsafe { &*(*rel.schema).cols.add(c.leaf as usize) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
            append_name(&mut list, unsafe {
                cstr_to_str(sift_r3_kc_leaf_name(index, d.attno))
            });
        }
        let v = format!("auto: {list}");
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
        unsafe { set_opt(index, c"preagg", Some(&v)) }
    })
}

unsafe fn sample_cube_cands(
    heap: *mut c_void,
    cands: &mut [CubeCandC],
) -> Result<c_int, SiftError> {
    let mut nst: c_int = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: `heap` and `cands` are valid.
        unsafe {
            sift_r3_kc_cube_sample(heap, cands.as_mut_ptr(), cands.len() as c_int, &mut nst, eb)
        }
    })?;
    Ok(nst)
}

/// FFI entrypoint for `sift_col_auto_arrlen`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_auto_arrlen(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: reads keycols option flags from `index`.
        if unsafe { super::kc_opt_flags(index) }.arrlen != SIFT_COL_ARRLEN_AUTO {
            return Ok(());
        }
        let mut has = false;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_arrlen_has_array`.
            unsafe { sift_r3_kc_arrlen_has_array(index, &mut has, eb) }
        })?;
        if has {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
            unsafe { set_opt(index, c"array_lengths", Some("on"))? };
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_auto_rows`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_auto_rows(
    heap: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
        let opt = unsafe { get_opt_string(index, 6)? }.unwrap_or_default();
        // SAFETY: reads keycols option flags from `index`.
        let has_scope = unsafe { super::kc_opt_flags(index) }.has_scope;
        if (!opt.is_empty() && !opt.eq_ignore_ascii_case("auto")) || (opt.is_empty() && has_scope) {
            return Ok(());
        }
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut rel: KeycolsRelInfoC = unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_rel_info`.
            unsafe { sift_r3_kc_rel_info(index, &mut rel, eb) }
        })?;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cube_cands`.
        let Some(mut cands) = (unsafe { cube_cands(index, rel.schema) }) else {
            return Ok(());
        };
        if cands.len() < 2 {
            return Ok(());
        }
        // SAFETY: samples cube candidates on `heap`.
        let nst = unsafe { sample_cube_cands(heap, &mut cands)? };
        if nst == 0 {
            return Ok(());
        }
        cands.sort_unstable_by(|a, b| a.groups.cmp(&b.groups).then_with(|| a.rank.cmp(&b.rank)));
        let top: Vec<CubeCandC> = cands
            .into_iter()
            .filter(|c| c.fit * 100 >= (nst as u32) * ROWS_AGREE_PCT)
            .take(SIFT_PAGG_MAX_RDIMS)
            .collect();
        let m = top.len();
        if m < 2 {
            return Ok(());
        }
        let mut pr = [RowsPairC::default(); SIFT_PAGG_MAX_RDIMS * SIFT_PAGG_MAX_RDIMS];
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_rows_sample`.
            unsafe {
                sift_r3_kc_rows_sample(heap, top.as_ptr(), m as c_int, nst, pr.as_mut_ptr(), eb)
            }
        })?;
        let mut best: Option<(usize, usize)> = None;
        for x in 0..m {
            for y in (x + 1)..m {
                let p = pr[x * m + y];
                if p.ok * 100 < (nst as u32) * ROWS_AGREE_PCT {
                    continue;
                }
                let better = match best {
                    None => true,
                    Some((bx, by)) => {
                        let bp = pr[bx * m + by];
                        p.cells < bp.cells
                            || (p.cells == bp.cells
                                && top[x].rank + top[y].rank < top[bx].rank + top[by].rank)
                    }
                };
                if better {
                    best = Some((x, y));
                }
            }
        }
        let Some((bx, by)) = best else {
            return Ok(());
        };
        let (first, second) = if top[bx].rank < top[by].rank {
            (top[bx].leaf, top[by].leaf)
        } else {
            (top[by].leaf, top[bx].leaf)
        };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
        let n1 = unsafe {
            let d = &*(*rel.schema).cols.add(first as usize);
            cstr_to_str(sift_r3_kc_leaf_name(index, d.attno))
        };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
        let n2 = unsafe {
            let d = &*(*rel.schema).cols.add(second as usize);
            cstr_to_str(sift_r3_kc_leaf_name(index, d.attno))
        };
        let mut v = format!("auto: {n1}, {n2}");
        if has_scope {
            let mut meas = String::new();
            let mut nm = 0usize;
            // SAFETY: `rel.schema` is valid and non-null per caller contract.
            let ncols = unsafe { (*rel.schema).ncols as usize };
            for c in 0..ncols {
                if nm >= SIFT_PAGG_MAX_MEAS {
                    break;
                }
                if c == (top[bx].leaf as usize) || c == (top[by].leaf as usize) {
                    continue;
                }
                // SAFETY: `rel.schema` is valid and non-null per caller contract.
                let d: &SiftColDef = unsafe { &*(*rel.schema).cols.add(c) };
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_attno`.
                let hatt = unsafe { sift_r3_kc_heap_attno(index, d) };
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
                let name = unsafe { cstr_to_str(sift_r3_kc_leaf_name(index, d.attno)) };
                if d.parent >= 0
                    || (d.flags & SIFT_COLD_DERIVED) != 0
                    || d.store != SIFT_COLS_INT
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cpagg_meas_ok`.
                    || !unsafe { sift_cpagg_meas_ok(rel.schema, d, d) }
                    || hatt == 0
                    || name.is_empty()
                    || name.contains([',', ':', ';', ')'])
                {
                    continue;
                }
                let mut uniq = false;
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_is_unique`.
                    unsafe { sift_r3_kc_is_unique(heap, hatt, &mut uniq, eb) }
                })?;
                if uniq
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_shaped_impl`.
                    || unsafe { key_shaped_impl(heap, index, rel.schema, d)? }
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `point_key_impl`.
                    || unsafe { point_key_impl(heap, index, rel.schema, d)? }.is_some()
                {
                    continue;
                }
                append_name(&mut meas, name);
                nm += 1;
            }
            if meas.is_empty() {
                v.push(':');
            } else {
                v.push_str(&format!(": {meas}"));
            }
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
        unsafe { set_opt(index, c"rollup_columns", Some(&v)) }
    })
}

/// FFI entrypoint for `sift_col_auto_paths`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_auto_paths(
    heap: *mut c_void,
    index: *mut c_void,
    sample: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
        let opt = unsafe { get_opt_string(index, 4)? }.unwrap_or_default();
        let (_, is_auto) = auto_list_body(&opt);
        if !opt.is_empty() && (!is_auto || opt.as_bytes().get(4) == Some(&b':')) {
            return Ok(());
        }
        let mut buf = vec![0u8; SIFT_SHRED_MAX_SPEC_BYTES + 1];
        let mut blen = 0usize;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_auto_paths_jsonb`.
            unsafe {
                sift_r3_kc_auto_paths_jsonb(
                    heap,
                    index,
                    sample,
                    buf.as_mut_ptr().cast(),
                    SIFT_SHRED_MAX_SPEC_BYTES,
                    &mut blen,
                    eb,
                )
            }
        })?;
        let mut spec = String::from_utf8_lossy(&buf[..blen]).into_owned();
        if opt.is_empty() || opt.len() == 4 {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `auto_array_specs_impl`.
            let arrs = unsafe { auto_array_specs_impl(heap, index, sample)? };
            if !arrs.is_empty() {
                let sep = if spec.is_empty() { 0 } else { 2 };
                if spec.len() + sep + arrs.len() <= SIFT_SHRED_MAX_SPEC_BYTES {
                    if !spec.is_empty() {
                        spec.push_str(", ");
                    }
                    spec.push_str(&arrs);
                }
            }
        }
        if spec.is_empty() {
            return Ok(());
        }
        let v = format!("auto: {spec}");
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
        unsafe { set_opt(index, c"paths", Some(&v)) }
    })
}
