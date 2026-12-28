use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{CStr, c_char};
use sift_f2_scope_store::cfg_plan::{
    CfgColMeta, SelectAutoCfgColsArgs, apply_null_filter_rows, classify_ring_kind,
    eval_null_filter_chunk_fast, eval_null_match, is_measure_leaf, is_mem_leaf, is_member_ok,
    is_path_leaf, is_plain_leaf, parse_measure_token, select_auto_cfg_cols,
    validate_measures_option,
};
use sift_f2_scope_store::hooks_exec2::{
    ScopeRefId, SelectDeltaPatchRowsArgs, build_group_estart, cow_dir_any_moved,
    cow_dir_patch_headers, filter_live_replaced_rows, merge_unique_i64, pair_pages_bsearch_span,
    scope_refs_cas_match, scope_refs_superseded_pairs, select_delta_patch_rows,
};
pub(crate) unsafe fn sift_rs_f2b_build_group_estart(
    counts: &[i64],
    isnull: &[bool],
    nrows: u32,
    estart_out: *mut u32,
) -> u32 {
    unsafe {
        let _nr = nrows as usize;
        let (cs, nl) = (counts, isnull);
        let est = build_group_estart(cs, nl);
        let last = *est.last().unwrap_or(&0);
        opt_slice_mut(estart_out, est.len()).copy_from_slice(&est);
        last
    }
}
pub(crate) struct SiftRsF2bSelectDeltaPatchRowsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) patch_atts: &'a0 [i16],
    pub(crate) patch_rows: &'a1 [u32],
    pub(crate) npatches: u32,
    pub(crate) nrows: u32,
    pub(crate) is_table: bool,
    pub(crate) att_first: &'a2 [i32],
    pub(crate) ncols: u32,
    pub(crate) has_px: bool,
    pub(crate) want: &'a3 [bool],
    pub(crate) patched_leaves: &'a4 mut [bool],
    pub(crate) rows_out: *mut u16,
    pub(crate) nrows_out: &'a5 mut u32,
    pub(crate) bad_row_out: &'a6 mut u32,
}
pub(crate) unsafe fn sift_rs_f2b_select_delta_patch_rows(
    SiftRsF2bSelectDeltaPatchRowsArgs {
        patch_atts,
        patch_rows,
        npatches,
        nrows,
        is_table,
        att_first,
        ncols,
        has_px,
        want,
        patched_leaves,
        rows_out,
        nrows_out,
        bad_row_out,
    }: SiftRsF2bSelectDeltaPatchRowsArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    unsafe {
        let _np = npatches as usize;
        let (atts, prows, af, w, pl) = (patch_atts, patch_rows, att_first, want, patched_leaves);
        let pairs: Vec<(i16, u32)> = atts.iter().copied().zip(prows.iter().copied()).collect();
        match select_delta_patch_rows(SelectDeltaPatchRowsArgs {
            patches: &pairs,
            nrows,
            is_table,
            att_first: af,
            ncols: ncols as usize,
            has_px,
            want: w,
            patched_leaves: pl,
        }) {
            Ok(rows) => {
                if !rows.is_empty() {
                    opt_slice_mut(rows_out, rows.len()).copy_from_slice(&rows);
                }
                *nrows_out = rows.len() as u32;
                true
            }
            Err(bad) => {
                *bad_row_out = bad;
                false
            }
        }
    }
}
pub(crate) unsafe fn sift_rs_f2b_filter_live_replaced(
    g: u32,
    rows: *const u16,
    n: u32,
    dead_sorted: &[u16],
    inserted_ok: *const bool,
    encoded_out: *mut u64,
    live_out: *mut u16,
) -> u32 {
    unsafe {
        let nu = n as usize;
        let (rs, ds, ins) = (
            opt_slice(rows, nu),
            dead_sorted,
            if inserted_ok.is_null() {
                None
            } else {
                Some(opt_slice(inserted_ok, nu))
            },
        );
        let (enc, live) = filter_live_replaced_rows(g, rs, ds, ins);
        if !enc.is_empty() {
            opt_slice_mut(encoded_out, enc.len()).copy_from_slice(&enc);
        }
        if !live.is_empty() {
            opt_slice_mut(live_out, live.len()).copy_from_slice(&live);
        }
        live.len() as u32
    }
}
#[derive(Copy, Clone, Debug, Default)]
pub struct F2bScopeRefIdC {
    pub scope_ord: u16,
    pub flags: u8,
    pub pad: u8,
    pub header_blk: u32,
    pub meta_gen: u64,
}
fn to_ref_ids(sl: &[F2bScopeRefIdC]) -> Vec<ScopeRefId> {
    sl.iter()
        .map(|r| ScopeRefId {
            scope_ord: r.scope_ord,
            flags: r.flags,
            header_blk: r.header_blk,
            meta_gen: r.meta_gen,
        })
        .collect()
}
pub(crate) fn sift_rs_f2b_scope_refs_cas_match(c: &[F2bScopeRefIdC], e: &[F2bScopeRefIdC]) -> bool {
    scope_refs_cas_match(&to_ref_ids(c), &to_ref_ids(e))
}
pub(crate) unsafe fn sift_rs_f2b_scope_refs_superseded(
    o: &[F2bScopeRefIdC],
    r: &[F2bScopeRefIdC],
    held_flag: u8,
    old_idx_out: *mut u32,
    new_idx_out: *mut u32,
) -> u32 {
    unsafe {
        let pairs = scope_refs_superseded_pairs(&to_ref_ids(o), &to_ref_ids(r), held_flag);
        let oo = opt_slice_mut(old_idx_out, pairs.len());
        let no = opt_slice_mut(new_idx_out, pairs.len());
        for (k, &(oi, ni)) in pairs.iter().enumerate() {
            oo[k] = oi as u32;
            no[k] = ni as u32;
        }
        pairs.len() as u32
    }
}
pub(crate) unsafe fn sift_rs_f2b_cow_dir_patch_headers(
    span_gens: *const u64,
    span_blks: *mut u32,
    nspans: u32,
    moved_gens: &[u64],
    moved_blks: &[u32],
) -> bool {
    let (sg, sb, mg, mb) = unsafe {
        (
            opt_slice(span_gens, nspans as usize),
            opt_slice_mut(span_blks, nspans as usize),
            moved_gens,
            moved_blks,
        )
    };
    cow_dir_patch_headers(sg, sb, mg, mb)
}
pub(crate) fn sift_rs_f2b_cow_dir_any_moved(span_gens: &[u64], moved_gens: &[u64]) -> bool {
    let (sg, mg) = (span_gens, moved_gens);
    cow_dir_any_moved(sg, mg)
}
pub(crate) unsafe fn sift_rs_f2b_merge_unique_i64(a: &[i64], b: &[i64], out: *mut i64) -> u32 {
    unsafe {
        let (sa, sb) = (a, b);
        let merged = merge_unique_i64(sa, sb);
        if !merged.is_empty() {
            opt_slice_mut(out, merged.len()).copy_from_slice(&merged);
        }
        merged.len() as u32
    }
}
pub(crate) fn sift_rs_f2b_pair_pages_bsearch(span_ids: &[i64], target: i64) -> u32 {
    pair_pages_bsearch_span(span_ids, target) as u32
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2bCfgColMetaC {
    pub parent: i32,
    pub flags: u32,
    pub lanes: u16,
    pub lane: u16,
    pub kind: u8,
    pub store: u8,
    pub col_type: u8,
    pub has_path: bool,
    pub kept: bool,
    pub is_key_order: bool,
    pub pad: [u8; 2],
}
fn to_cfg_meta(c: &F2bCfgColMetaC) -> CfgColMeta {
    CfgColMeta {
        parent: c.parent,
        flags: c.flags,
        lanes: c.lanes,
        lane: c.lane,
        kind: c.kind,
        store: c.store,
        col_type: c.col_type,
        has_path: c.has_path,
        kept: c.kept,
        is_key_order: c.is_key_order,
    }
}
pub(crate) fn sift_rs_f2b_cfg_is_plain_leaf(c: &F2bCfgColMetaC) -> bool {
    is_plain_leaf(&to_cfg_meta(&*c))
}
pub(crate) fn sift_rs_f2b_cfg_ring_kind(c: &F2bCfgColMetaC) -> i32 {
    classify_ring_kind(&to_cfg_meta(&*c))
}
pub(crate) fn sift_rs_f2b_cfg_is_path_leaf(c: &F2bCfgColMetaC) -> bool {
    is_path_leaf(&to_cfg_meta(&*c))
}
pub(crate) fn sift_rs_f2b_cfg_is_measure_leaf(c: &F2bCfgColMetaC) -> bool {
    is_measure_leaf(&to_cfg_meta(&*c))
}
pub(crate) fn sift_rs_f2b_cfg_is_mem_leaf(c: &F2bCfgColMetaC) -> bool {
    is_mem_leaf(&to_cfg_meta(&*c))
}
pub(crate) fn sift_rs_f2b_cfg_is_member_ok(is_table: bool, c: &F2bCfgColMetaC) -> bool {
    is_member_ok(is_table, &to_cfg_meta(&*c))
}
pub(crate) unsafe fn sift_rs_f2b_cfg_parse_measure_token(
    input: *const c_char,
    name_start_out: &mut usize,
    name_len_out: &mut usize,
    next_off_out: &mut usize,
    has_bins_out: &mut bool,
    cut_out: *mut f64,
) -> bool {
    unsafe {
        if input.is_null() {
            return false;
        }
        let bytes = CStr::from_ptr(input).to_bytes();
        let Some(tok) = parse_measure_token(bytes, 0) else {
            return false;
        };
        *name_start_out = tok.name_start;
        *name_len_out = tok.name_len;
        *next_off_out = tok.next_pos;
        *has_bins_out = tok.has_bins;
        *cut_out = tok.cut[0];
        *cut_out.add(1) = tok.cut[1];
        true
    }
}
pub(crate) unsafe fn sift_rs_f2b_cfg_validate_measures(val: *const c_char, max_meas: u32) -> bool {
    let bytes = if val.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(val) }.to_bytes())
    };
    validate_measures_option(bytes, max_meas as usize)
}
pub(crate) struct SiftRsF2bCfgSelectAutoArgs<'a0, 'a1, 'a2> {
    pub(crate) cols: &'a0 [F2bCfgColMetaC],
    pub(crate) member_leaf: i32,
    pub(crate) time_leaf: i32,
    pub(crate) auto_dims: bool,
    pub(crate) auto_meas: bool,
    pub(crate) cur_nmeas: u32,
    pub(crate) cur_ndims: u32,
    pub(crate) meas_cap: u32,
    pub(crate) dims_cap: u32,
    pub(crate) meas_out: *mut i32,
    pub(crate) nmeas_out: &'a1 mut u32,
    pub(crate) dims_out: *mut i32,
    pub(crate) ndims_out: &'a2 mut u32,
}
pub(crate) unsafe fn sift_rs_f2b_cfg_select_auto(
    SiftRsF2bCfgSelectAutoArgs {
        cols,
        member_leaf,
        time_leaf,
        auto_dims,
        auto_meas,
        cur_nmeas,
        cur_ndims,
        meas_cap,
        dims_cap,
        meas_out,
        nmeas_out,
        dims_out,
        ndims_out,
    }: SiftRsF2bCfgSelectAutoArgs<'_, '_, '_>,
) {
    unsafe {
        let metas: Vec<CfgColMeta> = cols.iter().map(to_cfg_meta).collect();
        let sel = select_auto_cfg_cols(SelectAutoCfgColsArgs {
            cols: &metas,
            member_leaf,
            time_leaf,
            auto_dims,
            auto_meas,
            cur_nmeas: cur_nmeas as usize,
            cur_ndims: cur_ndims as usize,
            meas_cap: meas_cap as usize,
            dims_cap: dims_cap as usize,
        });
        if !sel.meas_leaves.is_empty() {
            opt_slice_mut(meas_out, sel.meas_leaves.len()).copy_from_slice(&sel.meas_leaves);
        }
        *nmeas_out = sel.meas_leaves.len() as u32;
        if !sel.bool_dim_leaves.is_empty() {
            opt_slice_mut(dims_out, sel.bool_dim_leaves.len())
                .copy_from_slice(&sel.bool_dim_leaves);
        }
        *ndims_out = sel.bool_dim_leaves.len() as u32;
    }
}
pub(crate) fn sift_rs_f2b_cfg_null_filter_fast(chunk_flags: u16, want_null: bool) -> i32 {
    match eval_null_filter_chunk_fast(chunk_flags, want_null) {
        None => -1,
        Some(false) => 0,
        Some(true) => 1,
    }
}
pub(crate) fn sift_rs_f2b_cfg_null_match(
    col_type: u8,
    is_table: bool,
    want_null: bool,
    is_null: bool,
    tag: u8,
) -> i32 {
    match eval_null_match(col_type, is_table, want_null, is_null, tag) {
        Err(_) => -1,
        Ok(false) => 0,
        Ok(true) => 1,
    }
}
pub(crate) struct SiftRsF2bCfgNullFilterRowsArgs<'a0, 'a1> {
    pub(crate) col_type: u8,
    pub(crate) is_table: bool,
    pub(crate) want_null: bool,
    pub(crate) prev_excluded: *const u8,
    pub(crate) row_valid: &'a0 [bool],
    pub(crate) row_tags: *const u8,
    pub(crate) nrows: u32,
    pub(crate) excluded_out: &'a1 mut [u8],
}
pub(crate) unsafe fn sift_rs_f2b_cfg_null_filter_rows(
    SiftRsF2bCfgNullFilterRowsArgs {
        col_type,
        is_table,
        want_null,
        prev_excluded,
        row_valid,
        row_tags,
        nrows,
        excluded_out,
    }: SiftRsF2bCfgNullFilterRowsArgs<'_, '_>,
) -> i32 {
    let nr = nrows as usize;
    let (prev, valid, tags, out) = unsafe {
        (
            if prev_excluded.is_null() {
                None
            } else {
                Some(opt_slice(prev_excluded, nr))
            },
            row_valid,
            if row_tags.is_null() {
                None
            } else {
                Some(opt_slice(row_tags, nr))
            },
            excluded_out,
        )
    };
    match apply_null_filter_rows(col_type, is_table, want_null, prev, valid, tags, out) {
        Err(_) => -1,
        Ok(false) => 0,
        Ok(true) => 1,
    }
}
