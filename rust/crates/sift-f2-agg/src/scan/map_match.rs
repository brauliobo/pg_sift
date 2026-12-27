//! The element of each row's map that holds the key a member reads (`src/col/f2/agg/member.c`).

use super::source_batch::get_bit;

/// No element of the row holds the key.
pub const NO_ELEM: u32 = u32::MAX;

/// What [`match_map_keys`] found over a slice of rows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MapMatches {
    /// Elements written to `elems`: those that fit a `u16`.
    pub n_elems: usize,
    pub any: bool,
}

/// The maps of the rows of a granule: row `r` has the elements `offsets[r] .. offsets[r + 1]`.
#[derive(Debug)]
pub struct MapRows<'a> {
    pub parent_null: &'a [bool],
    pub offsets: &'a [u32],
    pub key_null: &'a [bool],
}

/// Per row of a slice: the matched element, and whether a key the leaf could not hold
/// was passed over before it.
#[derive(Debug)]
pub struct MapSlice<'a> {
    pub elem: &'a mut [u32],
    pub lost: &'a mut [bool],
    pub elems: &'a mut [u16],
}

impl MapRows<'_> {
    /// For each row `off + i` that `mask` selects and whose map is not NULL, finds the first
    /// element `is_key` accepts. `collect` also lists the matched elements for a sparse decode.
    pub fn match_keys(
        &self,
        off: usize,
        mask: &[u64],
        collect: bool,
        out: &mut MapSlice<'_>,
        is_key: impl Fn(usize) -> bool,
    ) -> MapMatches {
        let mut found = MapMatches::default();
        for i in 0..out.elem.len() {
            let r = off + i;
            if !get_bit(mask, i) || self.parent_null[r] {
                continue;
            }
            let mut lost = false;
            let mut hit = NO_ELEM;
            for e in self.offsets[r]..self.offsets[r + 1] {
                if self.key_null[e as usize] {
                    lost = true;
                } else if is_key(e as usize) {
                    hit = e;
                    break;
                }
            }
            out.elem[i] = hit;
            out.lost[i] = lost;
            if collect && hit != NO_ELEM {
                found.any = true;
                if let Ok(e) = u16::try_from(hit) {
                    out.elems[found.n_elems] = e;
                    found.n_elems += 1;
                }
            }
        }
        found
    }
}

/// The code of `name` in a dictionary whose string `c` is `bytes[off[c] .. off[c + 1]]`.
pub fn dict_code(off: &[u32], bytes: &[u8], name: &[u8]) -> Option<u32> {
    off.windows(2)
        .position(|win| bytes.get(win[0] as usize..win[1] as usize) == Some(name))
        .map(|code| code as u32)
}
