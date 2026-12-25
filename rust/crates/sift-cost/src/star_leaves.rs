//! Safe-Rust implementation of star-join dimension leaf scan eligibility,
//! candidate index ordering, IOS Var validation, qual-pushdown barrier
//! planning, and batch mask/raises bit scanning (`src/agg/star/leaves.c`).

use sift_abi::agg::SVEC_BOOL;
use sift_abi::agg::SVEC_DATUM;
/// Moves `prefer_oid` (if non-zero) to the front of `oids`, removing duplicates,
/// and returns the new length (`pick_index`).
pub fn leaves_order_candidates(prefer_oid: u32, oids: &mut [u32], len: usize) -> usize {
    let n = len.min(oids.len());
    if prefer_oid == 0 {
        return n;
    }
    let mut tmp = Vec::with_capacity(n + 1);
    tmp.push(prefer_oid);
    for &oid in &oids[..n] {
        if oid != prefer_oid {
            tmp.push(oid);
        }
    }
    let out_len = tmp.len().min(oids.len());
    oids[..out_len].copy_from_slice(&tmp[..out_len]);
    out_len
}

/// Checks whether a `sift_table` leaf column type is supported (`table_holds`).
#[inline]
pub const fn leaves_table_col_ok(is_f1: bool, vec_type: u32) -> bool {
    is_f1 || (vec_type != SVEC_BOOL && vec_type != SVEC_DATUM)
}

/// Checks whether the smallest attribute index in a scan's `atts` bitmap is a
/// valid user attribute (`scan_atts`).
#[inline]
pub const fn leaves_scan_atts_ok(has_atts: bool, min_member: i32, first_low_invalid: i32) -> bool {
    has_atts && min_member > -first_low_invalid
}

/// Classifies a `Var` inside `rewrite_ios_node`:
/// - `0`: invalid (reject)
/// - `1`: plain table Var matching `relid` (copy as-is)
/// - `2`: `INDEX_VAR` with valid 1-based `varattno <= indextlist_len`
#[inline]
pub const fn leaves_ios_var_action(
    varno: u32,
    varattno: i16,
    varlevelsup: u32,
    index_var: u32,
    relid: u32,
    indextlist_len: i32,
) -> u8 {
    if varno == index_var {
        if varattno >= 1 && (varattno as i32) <= indextlist_len {
            2
        } else {
            0
        }
    } else if varno == relid && varlevelsup == 0 {
        1
    } else {
        0
    }
}

/// Validates a resolved `indextlist` Var inside `rewrite_ios_node`.
#[inline]
pub const fn leaves_ios_target_var_ok(
    varno: u32,
    varlevelsup: u32,
    varattno: i16,
    relid: u32,
) -> bool {
    varno == relid && varlevelsup == 0 && varattno > 0
}

/// Advances the qual-pushdown barrier for one clause (`split_quals`).
/// Returns `(new_stop_push, push_this_clause)`.
#[inline]
pub const fn leaves_qual_push_step(
    stop_push: bool,
    volatile_or_raises: bool,
    compiled_ok: bool,
    masks_ok: bool,
) -> (bool, bool) {
    let stop = stop_push || volatile_or_raises;
    let push = !stop && compiled_ok && masks_ok;
    (stop, push)
}

/// Finds the first row `r` in `start_row..batch_n` whose bit is set in `mask`
/// (or returns `start_row` when `mask` is empty), or `-1` if none remain.
pub fn leaves_next_active_row(mask: &[u64], start_row: u16, batch_n: u16) -> i32 {
    if start_row >= batch_n {
        return -1;
    }
    if mask.is_empty() {
        return i32::from(start_row);
    }
    let mut r = start_row as usize;
    let end = batch_n as usize;
    while r < end {
        let widx = r >> 6;
        if widx >= mask.len() {
            return -1;
        }
        let bit = r & 63;
        let shifted = mask[widx] >> bit;
        if shifted != 0 {
            let hit = r + (shifted.trailing_zeros() as usize);
            return if hit < end { hit as i32 } else { -1 };
        }
        r = (widx + 1) << 6;
    }
    -1
}

/// Returns true iff bit `row` is set in `words`.
#[inline]
pub fn leaves_bit_set(words: &[u64], row: u16) -> bool {
    let idx = (row as usize) >> 6;
    idx < words.len() && ((words[idx] >> (row & 63)) & 1) != 0
}

/// Host callbacks for safe-Rust dimension leaf scan orchestration.
pub trait LeavesHost {
    type Err;

    fn try_index(&mut self, oid: u32) -> Result<bool, Self::Err>;
    fn try_table(&mut self) -> Result<Option<u32>, Self::Err>;
    fn qual_probe(&mut self, idx: usize, stop_push: bool) -> Result<(bool, bool, bool), Self::Err>;
    fn qual_commit(&mut self, idx: usize, push: bool) -> Result<(), Self::Err>;
    fn next_batch_state(&mut self, cur_row: i32) -> Result<(bool, i32, u16, &[u64]), Self::Err>;
    fn emit_row(&mut self, row: u16, nwords: u32) -> Result<bool, Self::Err>;
}

/// Orchestrates `pick_index` candidate ordering, index probing, and table fallback.
pub fn leaves_pick_index_drive<H: LeavesHost>(
    host: &mut H,
    has_atts: bool,
    min_member: i32,
    first_low_invalid: i32,
    prefer_oid: u32,
    oids: &mut [u32],
    is_seq: bool,
) -> Result<Option<u32>, H::Err> {
    if !leaves_scan_atts_ok(has_atts, min_member, first_low_invalid) {
        return Ok(None);
    }
    let n = leaves_order_candidates(prefer_oid, oids, oids.len());
    for &oid in &oids[..n] {
        if host.try_index(oid)? {
            return Ok(Some(oid));
        }
    }
    if is_seq {
        return host.try_table();
    }
    Ok(None)
}

/// Orchestrates `split_quals` qual-pushdown barrier across all dimension clauses.
pub fn leaves_split_quals_drive<H: LeavesHost>(host: &mut H, nquals: usize) -> Result<(), H::Err> {
    let mut stop_push = false;
    for i in 0..nquals {
        let (vr, compiled, masks_ok) = host.qual_probe(i, stop_push)?;
        let (next_stop, push) = leaves_qual_push_step(stop_push, vr, compiled, masks_ok);
        stop_push = next_stop;
        host.qual_commit(i, push)?;
    }
    Ok(())
}

/// Orchestrates `sift_agg_dim_leaves_next` batch/row scan loop in safe Rust.
pub fn leaves_next_row_drive<H: LeavesHost>(
    host: &mut H,
    mut row: i32,
) -> Result<(bool, i32), H::Err> {
    loop {
        let (has_batch, cur_row, batch_n, mask) = host.next_batch_state(row)?;
        if !has_batch {
            return Ok((false, cur_row));
        }
        row = cur_row;
        let start = row.max(0) as u16;
        let next_r = leaves_next_active_row(mask, start, batch_n);
        if next_r < 0 {
            row = i32::from(batch_n);
            continue;
        }
        row = next_r + 1;
        let nwords = (u32::from(batch_n) + 63) >> 6;
        if host.emit_row(next_r as u16, nwords)? {
            return Ok((true, row));
        }
    }
}
