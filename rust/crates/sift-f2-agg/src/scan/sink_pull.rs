//! Pure Rust algorithms backing `src/col/f2/sink/ext*.c` (`SiftF2Pull`):
//! - JSONB type name classification (`jtype_name`)
//! - Array unheld/payload/element kind predicates
//! - Granule/slice live bitmask initialization & testing (`init_live_mask`, `live_any`, `live_slice_any`)
//! - Sorted skip-generation binary search (`pull_gen_skipped`)
//! - Parent poisoning from element exception masks (`poison_parents_from_exc`)
//! - Spec leaf deduplication (`spec_dedup_leaves`).

pub use sift_abi::col::{
    SIFT_COLTAG_ARRAY, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE,
    SIFT_COLTAG_NUMBER, SIFT_COLTAG_OBJECT, SIFT_COLTAG_ROOTKEY, SIFT_COLTAG_STRING,
    SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_UNSURE,
};

pub(crate) const SIFT_ELEM_KIND_ABSENT: i64 = 0;
pub use sift_abi::agg::ELEMENT_VALUE as SIFT_ELEM_KIND_VALUE;
pub const SIFT_ELEM_KIND_JNULL: i64 = 7;

/// Maps `(tag, isnull, jbase)` to the JSON type name returned by `jsonb_typeof`
/// (`ext_table.c:sift_f2_pull_jtype_view`).
///
/// NOTE: `SIFT_COLTAG_*` values for `jtype_view` use the C header constants:
/// `1="string", 2="number", 3="boolean", 4="object", 5="array", 7="null"` — wait:
/// pass the exact C `names[]` table indexed by the raw `SIFT_COLTAG_*` enum!
#[inline]
pub fn jtype_name(
    tag: u8,
    isnull: bool,
    jbase: u8,
    coltag_number: u8,
    coltag_boolean: u8,
) -> Option<&'static str> {
    const NAMES: [Option<&str>; 8] = [
        None,
        Some("string"),
        Some("number"),
        Some("boolean"),
        Some("object"),
        Some("array"),
        None,
        Some("null"),
    ];
    let ty = if isnull || tag == coltag_number || tag == coltag_boolean {
        tag
    } else {
        jbase
    };
    NAMES.get(usize::from(ty)).copied().flatten()
}

/// Returns `true` when `tag` marks an array row that the leaves cannot hold
/// (`ext_int.h:sift_f2_pull_array_unheld`).
#[inline]
pub const fn pull_array_unheld(
    tag: u8,
    absent_empty: bool,
    tag_unknown: u8,
    tag_none: u8,
    tag_rootkey: u8,
) -> bool {
    tag != tag_unknown && !(absent_empty && (tag == tag_none || tag == tag_rootkey))
}

/// Returns `true` when `tag` carries an out-of-line JSONB exception payload
/// (`ext_slice.c:sift_f2_pull_holds_payload`).
#[inline]
pub const fn pull_holds_payload(tag: u8, tag_string: u8, tag_array: u8) -> bool {
    tag >= tag_string && tag <= tag_array
}

/// Element kind classification (`ext_table.c:elem_kind`).
#[inline]
pub const fn elem_kind_val(isnull: bool, tag: u8, tag_jnull: u8) -> i64 {
    if !isnull {
        SIFT_ELEM_KIND_VALUE
    } else if tag == tag_jnull {
        SIFT_ELEM_KIND_JNULL
    } else {
        SIFT_ELEM_KIND_ABSENT
    }
}

/// Whether an element cell is unheld by its leaf (`ext_table.c:elem_unheld`).
#[inline]
pub const fn elem_unheld(isnull: bool, tag: u8, tag_jnull: u8) -> bool {
    isnull && tag != 0 && tag != tag_jnull
}

/// Returns `true` if any bit in the first `n` rows of `live` is set (`ext.c:live_any`).
#[inline]
pub fn live_any(live: &[u64], n: u32) -> bool {
    let words = (n as usize).div_ceil(64).min(live.len());
    live[..words].iter().any(|&w| w != 0)
}

/// Returns `true` if any bit in slice `[off, off + cnt)` (where `off % 64 == 0`) is set
/// (`ext.c:live_slice_any`).
#[inline]
pub fn live_slice_any(live: &[u64], off: u16, cnt: u16) -> bool {
    let w0 = usize::from(off >> 6);
    let nw = usize::from(cnt).div_ceil(64);
    let mut any = 0u64;
    for w in 0..nw {
        if w0 + w >= live.len() {
            break;
        }
        let mut bits = live[w0 + w];
        let rem_end = (w + 1) * 64;
        if rem_end > usize::from(cnt) {
            let valid = usize::from(cnt) - w * 64;
            bits &= (1u64 << valid) - 1;
        }
        any |= bits;
    }
    any != 0
}

/// Initializes a live bitmap for `n` rows from an optional `dead` bitmap (`ext.c:init_live`).
#[inline]
pub fn init_live_mask(dead: Option<&[u64]>, n: u32, out: &mut [u64]) {
    let words = (n as usize).div_ceil(64).min(out.len());
    for (w, dst) in out.iter_mut().take(words).enumerate() {
        let mut bits = match dead {
            Some(d) if w < d.len() => !d[w],
            _ => !0u64,
        };
        let end = (w + 1) * 64;
        if end > n as usize {
            let valid = (n as usize) - w * 64;
            bits &= (1u64 << valid) - 1;
        }
        *dst = bits;
    }
}

/// Binary searches ascending `skip_gens` for `gen_id` (`ext.c:pull_gen_skipped`).
#[inline]
pub fn pull_gen_skipped(gens: &[u64], gen_id: u64) -> bool {
    gens.binary_search(&gen_id).is_ok()
}

/// Marks parent rows whose element range intersects `exc_mask` in `poison`
/// (`ext_child.c:poison_parents`).
pub fn poison_parents_from_exc(
    offsets: &[u32],
    n_parents: u32,
    exc_mask: &[u64],
    n_elems: u32,
    poison: &mut [u64],
) {
    let words = (n_elems as usize).div_ceil(64).min(exc_mask.len());
    let mut r = 0usize;
    let np = n_parents as usize;
    for (w, &mask_word) in exc_mask.iter().take(words).enumerate() {
        let mut bits = mask_word;
        while bits != 0 {
            let e = (w * 64) as u32 + bits.trailing_zeros();
            bits &= bits - 1;
            while r + 1 < np && offsets[r + 1] <= e {
                r += 1;
            }
            if (r >> 6) < poison.len() {
                poison[r >> 6] |= 1u64 << (r & 63);
            }
        }
    }
}

/// Deduplicates `leaf` into `out[..*len]` (`ext_table.c:add_leaf`).
#[inline]
pub fn push_unique_leaf(out: &mut [i32], len: &mut usize, leaf: i32) {
    if !out[..*len].contains(&leaf) && *len < out.len() {
        out[*len] = leaf;
        *len += 1;
    }
}

pub use sift_abi::agg::{
    SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_INTERVAL, SVEC_NUM64,
    SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW, SVEC_UUID,
};

/// Returns the byte stride of one cell in a `SiftVec` of type `vtype` (`src/agg/vec.h`).
#[inline]
pub const fn pull_vec_cell_size(vtype: u32) -> usize {
    match vtype {
        SVEC_BOOL => 1,
        SVEC_I32 | SVEC_DICT32 => 4,
        SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_DATUM => 8,
        SVEC_NUM256 => 32,
        _ => 16,
    }
}

/// Evaluates `jsonb_typeof` tags for a slice `[off..off + cnt)` and writes validity bits into
/// `valid_out`, returning `(all_valid, matched_names_count)` while invoking `emit(j, name)`.
#[allow(clippy::too_many_arguments)]
pub fn fill_jtype_slice(
    tags: &[u8],
    src_valid: &[u64],
    src_all_valid: bool,
    off: u16,
    cnt: u16,
    jbase: u8,
    valid_out: &mut [u64],
    mut emit: impl FnMut(usize, Option<&'static str>),
) -> bool {
    valid_out.fill(0);
    let mut all = true;
    let base = usize::from(off);
    for j in 0..usize::from(cnt) {
        let isnull = if src_all_valid {
            false
        } else {
            ((src_valid[j >> 6] >> (j & 63)) & 1) == 0
        };
        let tag = tags.get(base + j).copied().unwrap_or(0);
        let name = jtype_name(tag, isnull, jbase, SIFT_COLTAG_NUMBER, SIFT_COLTAG_BOOLEAN);
        if name.is_some() {
            valid_out[j >> 6] |= 1u64 << (j & 63);
        } else {
            all = false;
        }
        emit(j, name);
    }
    all
}
