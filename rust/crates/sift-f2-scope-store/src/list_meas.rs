//! Safe list-measure discovery, validation, UTF-8 sorted enum-set packing,
//! granule/slab exactness checking, and compensated Kahan row-element folding
//! replacing stateful C logic in `src/col/f2/scope/list_meas.c`.

use sift_f2_cube::{SIFT_SCOPE_MEAS_CAP, SiftMeasMask};

pub const LIST_MAX: usize = 4;
pub(crate) const LIST_ENUM_SLOTS_MAX: usize = 4;
pub const LIST_ENUM_MAX: usize = 12;
pub const LIST_VAL_BYTES: usize = 64;
pub const MEAS_ASIDE: u8 = 2;
pub use sift_abi::col::{SIFT_COLTAG_JNULL, SIFT_COLTAG_ROOTKEY};

pub const COLK_SCALAR: u8 = 1;
pub const COLS_STR: u8 = 4;
pub(crate) const COLT_INT2: u8 = 2;
pub(crate) const COLT_INT8: u8 = 4;
pub(crate) const COLT_FLOAT4: u8 = 5;
pub(crate) const COLT_FLOAT8: u8 = 6;
pub(crate) const COLD_LOSSY: u32 = 0x0001;

/// Per-column schema summary for safe list-measure eligibility & binding checks.
#[derive(Copy, Clone, Debug, Default)]
pub struct ListColMeta {
    pub parent: i32,
    pub kind: u8,
    pub store: u8,
    pub col_type: u8,
    pub flags: u32,
    pub is_map_key: bool,
    pub kept: bool,
    pub selected: bool,
    pub has_cut: bool,
    pub bin_cut: [f64; 2],
}

/// Summary of one stored `SiftScopeListMeasure` for validation/bucket matching.
#[derive(Clone, Debug, Default)]
pub struct ListMeasureMeta {
    pub parent_leaf: u16,
    pub val_leaf: u16,
    pub avg_slot: u16,
    pub cnt_slot: u16,
    pub has_bins: bool,
    pub bin_cut: [f64; 2],
    pub enum_leaves: Vec<u16>,
    pub enum_slots: Vec<u16>,
}

/// Returns whether any column under `parent` is a map-key leaf.
#[inline]
pub(crate) fn list_group_has_map_key(cols: &[ListColMeta], parent: i32) -> bool {
    cols.iter().any(|c| c.parent == parent && c.is_map_key)
}

/// Returns whether `leaf` is a valid numeric list-value leaf under a top-level group.
pub fn list_value_leaf(cols: &[ListColMeta], leaf: usize) -> bool {
    let Some(d) = cols.get(leaf) else {
        return false;
    };
    if d.parent < 0 {
        return false;
    }
    let Some(parent_col) = cols.get(d.parent as usize) else {
        return false;
    };
    let numeric = d.col_type == COLT_FLOAT4
        || d.col_type == COLT_FLOAT8
        || (d.col_type >= COLT_INT2 && d.col_type <= COLT_INT8);
    parent_col.parent < 0
        && d.kind == COLK_SCALAR
        && (d.flags & COLD_LOSSY) == 0
        && numeric
        && !list_group_has_map_key(cols, d.parent)
}

/// Returns whether `leaf` is selected for list measures.
#[inline]
pub(crate) fn list_selected(cols: &[ListColMeta], leaf: usize) -> bool {
    cols.get(leaf)
        .is_some_and(|d| d.selected && d.kept && list_value_leaf(cols, leaf))
}

/// Returns whether `leaf` is an eligible string enum sibling under `parent`.
#[inline]
pub(crate) fn list_enum_leaf_ok(cols: &[ListColMeta], parent: i32, leaf: usize) -> bool {
    cols.get(leaf).is_some_and(|d| {
        d.parent == parent
            && d.kind == COLK_SCALAR
            && d.store == COLS_STR
            && !d.is_map_key
            && d.kept
    })
}

/// Returns whether any list measures can be formed on this schema/config.
pub fn lists_possible(has_parent: bool, cur_nmeas: usize, cols: &[ListColMeta]) -> bool {
    if !has_parent || cur_nmeas + 2 > SIFT_SCOPE_MEAS_CAP as usize {
        return false;
    }
    (0..cols.len()).any(|v| list_selected(cols, v))
}

/// Returns whether list-measure inference/decoding reads `leaf`.
pub fn list_reads(has_parent: bool, cols: &[ListColMeta], leaf: usize) -> bool {
    if !has_parent {
        return false;
    }
    for v in 0..cols.len() {
        if !list_selected(cols, v) {
            continue;
        }
        let parent = cols[v].parent;
        if leaf == v || leaf as i32 == parent || list_enum_leaf_ok(cols, parent, leaf) {
            return true;
        }
    }
    false
}

/// Validates that stored list-measure metadata can be bound to `cols` starting at `base_nmeas`.
pub fn validate_bind_lists(
    cols: &[ListColMeta],
    base_nmeas: u16,
    lists: &[ListMeasureMeta],
) -> bool {
    if lists.len() > LIST_MAX {
        return false;
    }
    let mut expect_slot = base_nmeas;
    for m in lists {
        let vl = usize::from(m.val_leaf);
        if vl >= cols.len()
            || i32::from(m.parent_leaf) != cols[vl].parent
            || !list_value_leaf(cols, vl)
            || !cols[vl].kept
        {
            return false;
        }
        let nenums = m.enum_leaves.len();
        if m.avg_slot != expect_slot
            || m.cnt_slot != expect_slot + 1
            || usize::from(m.cnt_slot) + nenums >= SIFT_SCOPE_MEAS_CAP as usize
            || nenums > LIST_ENUM_MAX
        {
            return false;
        }
        for e in 0..nenums {
            let el = usize::from(m.enum_leaves[e]);
            if el >= cols.len()
                || m.enum_slots[e] != m.cnt_slot + 1 + (e as u16)
                || !list_enum_leaf_ok(cols, i32::from(m.parent_leaf), el)
            {
                return false;
            }
        }
        expect_slot = m.cnt_slot + 1 + (nenums as u16);
    }
    true
}

/// Checks whether stored list-measure buckets match the current base schema & cuts.
pub fn lists_buckets_match(
    has_parent: bool,
    cols: &[ListColMeta],
    base_nmeas: usize,
    map_n: usize,
    lists: &[ListMeasureMeta],
) -> bool {
    if !has_parent {
        return lists.is_empty();
    }
    let mut slot = base_nmeas + map_n;
    let mut i = 0usize;
    for v in 0..cols.len() {
        if i >= LIST_MAX || slot + 2 > SIFT_SCOPE_MEAS_CAP as usize {
            break;
        }
        if !list_selected(cols, v) {
            continue;
        }
        let Some(m) = lists.get(i) else {
            return false;
        };
        let d = &cols[v];
        if usize::from(m.val_leaf) != v
            || m.has_bins != d.has_cut
            || (d.has_cut && (d.bin_cut[0] != m.bin_cut[0] || d.bin_cut[1] != m.bin_cut[1]))
        {
            return false;
        }
        slot += 2 + m.enum_leaves.len();
        i += 1;
    }
    i == lists.len()
}

/// Candidate enum column collected during P1 or granule scan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnumCandSet {
    pub leaf: u16,
    pub exact: bool,
    pub bad: bool,
    pub vals: Vec<Vec<u8>>,
}

impl EnumCandSet {
    pub fn new(leaf: u16, exact: bool) -> Self {
        Self {
            leaf,
            exact,
            bad: false,
            vals: Vec::new(),
        }
    }

    /// Inserts `bytes` into the sorted unique candidate set, marking `bad = true`
    /// if length >= `LIST_VAL_BYTES`, contains NUL, is invalid UTF-8, or exceeds
    /// `LIST_ENUM_SLOTS_MAX` distinct values.
    pub fn add(&mut self, bytes: &[u8]) {
        if self.bad {
            return;
        }
        if bytes.len() >= LIST_VAL_BYTES
            || (!bytes.is_empty() && (bytes.contains(&0) || core::str::from_utf8(bytes).is_err()))
        {
            self.bad = true;
            return;
        }
        match self.vals.binary_search_by(|v| v.as_slice().cmp(bytes)) {
            Ok(_) => {}
            Err(pos) => {
                if self.vals.len() >= LIST_ENUM_SLOTS_MAX {
                    self.bad = true;
                    return;
                }
                self.vals.insert(pos, bytes.to_vec());
            }
        }
    }
}

/// One packed enum measure descriptor ready to write into `SiftScopeListMeasure`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackedListEnum {
    pub leaf: u16,
    pub slot: u16,
    pub val: Vec<u8>,
    pub exact: bool,
}

/// Sorts `cands` by `(nvals, leaf)` and greedily packs valid candidates into
/// measure slots starting at `cnt_slot + 1`, honoring `LIST_ENUM_MAX` and
/// `SIFT_SCOPE_MEAS_CAP`. Returns `(packed_enums, enum_complete_mask)`.
pub fn pack_enum_candidates(
    cands: &mut [EnumCandSet],
    cur_nmeas: usize,
    cnt_slot: u16,
) -> (Vec<PackedListEnum>, u32) {
    cands.sort_by(|a, b| {
        a.vals
            .len()
            .cmp(&b.vals.len())
            .then_with(|| a.leaf.cmp(&b.leaf))
    });
    let mut out = Vec::new();
    let mut complete_mask = 0u32;
    for ec in cands.iter() {
        if ec.bad || ec.vals.is_empty() {
            continue;
        }
        if out.len() + ec.vals.len() > LIST_ENUM_MAX {
            continue;
        }
        if cur_nmeas + out.len() + ec.vals.len() > SIFT_SCOPE_MEAS_CAP as usize {
            continue;
        }
        for val in &ec.vals {
            let idx = out.len();
            if ec.exact {
                complete_mask |= 1u32 << idx;
            }
            out.push(PackedListEnum {
                leaf: ec.leaf,
                slot: cnt_slot + 1 + (idx as u16),
                val: val.clone(),
                exact: ec.exact,
            });
        }
    }
    (out, complete_mask)
}

/// Neumaier/Kahan compensated addition matching `kahan_list_add` in `list_meas.c`.
#[inline]
pub fn kahan_list_add(sum: &mut f64, comp: &mut f64, dv: f64) -> bool {
    if !dv.is_finite() {
        return false;
    }
    let t = *sum + dv;
    *comp += if sum.abs() >= dv.abs() {
        (*sum - t) + dv
    } else {
        (dv - t) + *sum
    };
    *sum = t;
    sum.is_finite() && comp.is_finite()
}

/// Finalizes a compensated list sum into `avg = sum / cnt + comp / cnt`, returning
/// `None` if `cnt == 0` or the result is non-finite.
#[inline]
pub fn kahan_list_avg(sum: f64, comp: f64, cnt: u64) -> Option<f64> {
    if cnt == 0 {
        return None;
    }
    let c = cnt as f64;
    let avg = sum / c + comp / c;
    avg.is_finite().then_some(avg)
}

/// Builds the `SiftMeasMask` covering a list measure's `avg_slot`, `cnt_slot`,
/// and all `enum_slots`.
pub fn list_entry_slot_mask(avg_slot: u16, cnt_slot: u16, enum_slots: &[u16]) -> SiftMeasMask {
    let mut em = SiftMeasMask::ZERO;
    em.set(u32::from(avg_slot));
    em.set(u32::from(cnt_slot));
    for &s in enum_slots {
        em.set(u32::from(s));
    }
    em
}

/// Computes prefix element offsets `eoff[0..=nr]` from per-row lengths and null flags.
pub fn compute_elem_offsets(lens: &[i64], len_null: &[bool]) -> Vec<u32> {
    let nr = lens.len();
    let mut eoff = Vec::with_capacity(nr + 1);
    let mut acc = 0u32;
    eoff.push(0);
    for i in 0..nr {
        if !len_null[i] {
            acc = acc.wrapping_add(lens[i] as u32);
        }
        eoff.push(acc);
    }
    eoff
}

/// Returns whether a JSONB/slab path tag represents an exact value (`0` or `JNULL`).
#[inline]
pub const fn path_tag_exact(tag: u8) -> bool {
    tag == 0 || tag == SIFT_COLTAG_JNULL || tag == SIFT_COLTAG_ROOTKEY
}

/// Result of folding one row's list elements (for both granule decode and slab decode).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FoldedListRow {
    pub aside: bool,
    pub cnt: u64,
    pub avg_bits: i64,
    pub ecnt: [u64; LIST_ENUM_MAX],
}

/// Folds element range `e0..e1` for one row in `#![forbid(unsafe_code)]` Rust.
///
/// `enum_matches(enum_idx, elem_idx)` returns whether element `elem_idx` matches
/// enum `enum_idx`.
#[allow(clippy::too_many_arguments)]
pub fn fold_list_row_range(
    e0: usize,
    e1: usize,
    parent_aside: bool,
    vnull: &[bool],
    vtags: Option<&[u8]>,
    is_float: bool,
    fvals: &[f64],
    ivals: &[i64],
    enum_any_aside: impl Fn(usize) -> bool,
    nenums: usize,
    enum_matches: impl Fn(usize, usize) -> bool,
) -> FoldedListRow {
    let mut res = FoldedListRow {
        aside: parent_aside,
        cnt: 0,
        avg_bits: 0,
        ecnt: [0; LIST_ENUM_MAX],
    };
    if res.aside {
        return res;
    }
    let (mut sum, mut comp) = (0.0f64, 0.0f64);
    for e in e0..e1 {
        if let Some(vt) = vtags
            && !path_tag_exact(vt[e])
        {
            res.aside = true;
            return res;
        }
        if enum_any_aside(e) {
            res.aside = true;
            return res;
        }
        if vnull[e] {
            continue;
        }
        let dv = if is_float { fvals[e] } else { ivals[e] as f64 };
        if !kahan_list_add(&mut sum, &mut comp, dv) {
            res.aside = true;
            return res;
        }
        res.cnt += 1;
        for j in 0..nenums {
            if enum_matches(j, e) {
                res.ecnt[j] += 1;
            }
        }
    }
    if res.cnt > 0 {
        match kahan_list_avg(sum, comp, res.cnt) {
            Some(avg) => res.avg_bits = avg.to_bits() as i64,
            None => res.aside = true,
        }
    }
    res
}

/// Checks slab exactness over row element spans `estart[r]..estart[r + 1]` for rows
/// matching `row_selected(r)`.
#[allow(clippy::too_many_arguments)]
pub fn check_list_slab_exact(
    nrows: usize,
    estart: &[u32],
    ptags: Option<&[u8]>,
    vtags: Option<&[u8]>,
    vnull: &[bool],
    is_float: bool,
    fvals: &[f64],
    row_selected: impl Fn(usize) -> bool,
    enum_tag_inexact: impl Fn(usize) -> bool,
) -> bool {
    for r in 0..nrows {
        if !row_selected(r) {
            continue;
        }
        if let Some(pt) = ptags
            && pt[r] != 0
        {
            return false;
        }
        let e0 = estart[r] as usize;
        let e1 = estart[r + 1] as usize;
        for e in e0..e1 {
            if let Some(vt) = vtags
                && !path_tag_exact(vt[e])
            {
                return false;
            }
            if !vnull[e] && is_float && !fvals[e].is_finite() {
                return false;
            }
            if enum_tag_inexact(e) {
                return false;
            }
        }
    }
    true
}

/// One P1 column dictionary summary used by [`infer_lists_from_p1`].
#[derive(Clone, Debug)]
pub struct P1ListColSummary {
    pub dict_overflow: bool,
    pub has_exc: bool,
    pub active_vals: Vec<Vec<u8>>,
}

/// Inferred list-measure entry ready to be serialized into `SiftScopeListMeasure`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InferredListMeasure {
    pub parent_leaf: u16,
    pub val_leaf: u16,
    pub avg_slot: u16,
    pub cnt_slot: u16,
    pub has_bins: bool,
    pub bin_cut: [u64; 2],
    pub enum_complete_mask: u32,
    pub enums: Vec<PackedListEnum>,
}

/// Infers all list measures from P1 shared codec summaries (`sift_f2s_lists_from_p1`).
pub fn infer_lists_from_p1(
    has_parent: bool,
    base_nmeas: usize,
    cols: &[ListColMeta],
    p1_cols: &[P1ListColSummary],
) -> Option<Vec<InferredListMeasure>> {
    if !lists_possible(has_parent, base_nmeas, cols) {
        return Some(Vec::new());
    }
    if p1_cols.len() != cols.len() {
        return None;
    }
    let mut cur_nmeas = base_nmeas;
    let mut out = Vec::new();
    for (v, col) in cols.iter().enumerate() {
        if out.len() >= LIST_MAX {
            break;
        }
        if !list_selected(cols, v) {
            continue;
        }
        if cur_nmeas + 2 > SIFT_SCOPE_MEAS_CAP as usize {
            break;
        }
        let parent = col.parent;
        let avg_slot = cur_nmeas as u16;
        let cnt_slot = (cur_nmeas + 1) as u16;
        cur_nmeas += 2;
        let mut cands: Vec<EnumCandSet> = Vec::new();
        for e in 0..cols.len() {
            if cands.len() >= 16 {
                break;
            }
            if !list_enum_leaf_ok(cols, parent, e) {
                continue;
            }
            let kc = &p1_cols[e];
            if kc.dict_overflow
                || kc.active_vals.is_empty()
                || kc.active_vals.len() > LIST_ENUM_SLOTS_MAX
            {
                continue;
            }
            let exact = !kc.has_exc && !p1_cols[parent as usize].has_exc && !p1_cols[v].has_exc;
            let mut ec = EnumCandSet::new(e as u16, exact);
            for val in &kc.active_vals {
                ec.add(val);
            }
            if !ec.bad && !ec.vals.is_empty() {
                cands.push(ec);
            }
        }
        let (enums, enum_complete_mask) = pack_enum_candidates(&mut cands, cur_nmeas, cnt_slot);
        cur_nmeas += enums.len();
        out.push(InferredListMeasure {
            parent_leaf: parent as u16,
            val_leaf: v as u16,
            avg_slot,
            cnt_slot,
            has_bins: col.has_cut,
            bin_cut: if col.has_cut {
                [col.bin_cut[0].to_bits(), col.bin_cut[1].to_bits()]
            } else {
                [0, 0]
            },
            enum_complete_mask,
            enums,
        });
    }
    Some(out)
}

/// Host callback trait for part-based list-measure inference (`sift_f2s_lists_infer`).
pub trait ListInferHost {
    type Error;

    /// Populates `cands` for part `part_idx` given `(parent_leaf, val_leaf)`.
    fn scan_part_enums(
        &mut self,
        part_idx: u32,
        parent_leaf: u16,
        val_leaf: u16,
        cands: &mut [EnumCandSet],
    ) -> Result<(), Self::Error>;
}

/// Infers all list measures by scanning parts through [`ListInferHost`] (`sift_f2s_lists_infer`).
pub fn infer_lists_from_parts<H: ListInferHost>(
    host: &mut H,
    has_parent: bool,
    base_nmeas: usize,
    nparts: u32,
    cols: &[ListColMeta],
) -> Result<Vec<InferredListMeasure>, H::Error> {
    if !lists_possible(has_parent, base_nmeas, cols) {
        return Ok(Vec::new());
    }
    let mut cur_nmeas = base_nmeas;
    let mut out = Vec::new();
    for (v, col) in cols.iter().enumerate() {
        if out.len() >= LIST_MAX {
            break;
        }
        if !list_selected(cols, v) {
            continue;
        }
        if cur_nmeas + 2 > SIFT_SCOPE_MEAS_CAP as usize {
            break;
        }
        let parent = col.parent;
        let avg_slot = cur_nmeas as u16;
        let cnt_slot = (cur_nmeas + 1) as u16;
        let mut cands: Vec<EnumCandSet> = Vec::new();
        for e in 0..cols.len() {
            if cands.len() >= 16 {
                break;
            }
            if list_enum_leaf_ok(cols, parent, e) {
                cands.push(EnumCandSet::new(e as u16, true));
            }
        }
        for si in 0..nparts {
            host.scan_part_enums(si, parent as u16, v as u16, &mut cands)?;
        }
        cur_nmeas += 2;
        let (enums, enum_complete_mask) = pack_enum_candidates(&mut cands, cur_nmeas, cnt_slot);
        cur_nmeas += enums.len();
        out.push(InferredListMeasure {
            parent_leaf: parent as u16,
            val_leaf: v as u16,
            avg_slot,
            cnt_slot,
            has_bins: col.has_cut,
            bin_cut: if col.has_cut {
                [col.bin_cut[0].to_bits(), col.bin_cut[1].to_bits()]
            } else {
                [0, 0]
            },
            enum_complete_mask,
            enums,
        });
    }
    Ok(out)
}

/// Computes the exact unique enum leaf list and per-enum leaf index map for
/// `decode_one_list`, returning `(unique_leaves, el_of_enum)`.
pub fn plan_decode_enum_leaves(
    enum_leaves: &[u16],
    enum_slots: &[u16],
    list_mask: SiftMeasMask,
) -> (Vec<u16>, Vec<i32>) {
    let mut unique: Vec<u16> = Vec::new();
    let mut el_of_enum = vec![-1i32; enum_leaves.len()];
    for e in 0..enum_leaves.len() {
        if !list_mask.test(u32::from(enum_slots[e])) {
            continue;
        }
        let leaf = enum_leaves[e];
        let pos = if let Some(idx) = unique.iter().position(|&l| l == leaf) {
            idx
        } else {
            unique.push(leaf);
            unique.len() - 1
        };
        el_of_enum[e] = pos as i32;
    }
    (unique, el_of_enum)
}

/// Locates which list measure entry and kind (`0=avg, 1=cnt, 2=enum`) owns measure slot `m`.
/// Returns `Some((entry_idx, kind, enum_idx))`.
pub fn find_list_slot_owner(lists: &[ListMeasureMeta], slot: u16) -> Option<(usize, u8, i32)> {
    for (i, cand) in lists.iter().enumerate() {
        if cand.avg_slot == slot {
            return Some((i, 0, -1));
        }
        if cand.cnt_slot == slot {
            return Some((i, 1, -1));
        }
        for (j, &es) in cand.enum_slots.iter().enumerate() {
            if es == slot {
                return Some((i, 2, j as i32));
            }
        }
    }
    None
}
