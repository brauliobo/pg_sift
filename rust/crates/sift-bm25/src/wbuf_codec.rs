//! Pure write-buffer bloom filter, piece sizing, and binary record packing
//! (`src/bm25/wbuf.c` + `src/bm25/wbuf_int.h`).

use sift_abi::align::align4;
/// Flag in the 16-bit inline-position header indicating a presence bitmap follows.
pub(crate) const WBUF_POS_HAS_EMPTY: u16 = 0x4000;
/// Mask for inline-position payload length in the 16-bit header.
pub(crate) const WBUF_POS_LEN_MASK: u16 = 0x3fff;
/// Byte size of `SiftWbufDocData` header (`core/f1/page.h`).
pub(crate) const WBUF_DOC_HDR_SIZE: usize = 16;

/// Computes the two bit positions for `hash` in a bloom filter of `nwords` 64-bit words
/// (where `nwords` is a positive power of two).
#[inline]
#[must_use]
pub(crate) const fn wbuf_bloom_probes(nwords: usize, hash: u32) -> (usize, usize) {
    let bits = (nwords as u32) * 64;
    let mask = bits - 1;
    let shift = 31 - bits.leading_zeros();
    ((hash & mask) as usize, ((hash >> shift) & mask) as usize)
}

/// Tests whether `hash` matches both probes in `bloom`.
#[inline]
#[must_use]
pub fn wbuf_bloom_has(bloom: &[u64], hash: u32) -> bool {
    if bloom.is_empty() || !bloom.len().is_power_of_two() {
        return false;
    }
    let (a, b) = wbuf_bloom_probes(bloom.len(), hash);
    (((bloom[a >> 6] >> (a & 63)) & (bloom[b >> 6] >> (b & 63))) & 1) != 0
}

/// Sets both probes for `hash` in `bloom`.
#[inline]
pub fn wbuf_bloom_add(bloom: &mut [u64], hash: u32) {
    if bloom.is_empty() || !bloom.len().is_power_of_two() {
        return;
    }
    let (a, b) = wbuf_bloom_probes(bloom.len(), hash);
    bloom[a >> 6] |= 1u64 << (a & 63);
    bloom[b >> 6] |= 1u64 << (b & 63);
}

#[inline]
#[must_use]
pub(crate) const fn wbuf_fdl_bytes(nfields: usize) -> usize {
    align4(nfields * 2)
}

#[inline]
#[must_use]
pub(crate) const fn wbuf_pos_bmap_bytes(nterms: usize, has_empty: bool) -> usize {
    if has_empty { nterms.div_ceil(8) } else { 0 }
}

#[inline]
#[must_use]
pub(crate) const fn wbuf_rec_raw_size(nterms: usize, term_bytes: usize, nfields: usize) -> usize {
    WBUF_DOC_HDR_SIZE + wbuf_fdl_bytes(nfields) + nterms * 6 + term_bytes
}

#[inline]
#[must_use]
pub(crate) const fn wbuf_rec_size(nterms: usize, term_bytes: usize, nfields: usize) -> usize {
    align4(wbuf_rec_raw_size(nterms, term_bytes, nfields))
}

#[inline]
#[must_use]
pub(crate) const fn wbuf_rec_size_pos(
    nterms: usize,
    term_bytes: usize,
    nfields: usize,
    pos_bytes: usize,
    has_empty: bool,
) -> usize {
    align4(
        wbuf_rec_raw_size(nterms, term_bytes, nfields)
            + 2
            + wbuf_pos_bmap_bytes(nterms, has_empty)
            + pos_bytes,
    )
}

/// Per-term sizing descriptor for write-buffer piece fitting.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WbufTermSize {
    pub term_len: u16,
    pub pos_len: u32,
    pub has_pos_ptr: bool,
}

impl WbufTermSize {
    #[inline]
    #[must_use]
    pub(crate) const fn inline_pos_len(self) -> u16 {
        if self.has_pos_ptr && self.pos_len <= WBUF_POS_LEN_MASK as u32 {
            self.pos_len as u16
        } else {
            0
        }
    }
}

/// Decides whether a document's term positions should be stored inline in an open wbuf page.
#[must_use]
pub fn wbuf_terms_pos_inlineable(terms: &[WbufTermSize], nfields: usize, max_rec: usize) -> bool {
    let mut total_pos = 0u32;
    let mut any_pos = false;
    for &t in terms {
        if t.has_pos_ptr {
            if t.pos_len > WBUF_POS_LEN_MASK as u32
                || wbuf_rec_size_pos(
                    1,
                    usize::from(t.term_len),
                    nfields,
                    t.pos_len as usize,
                    false,
                ) > max_rec
            {
                return false;
            }
            total_pos = total_pos.saturating_add(t.pos_len);
            if t.pos_len > 0 {
                any_pos = true;
            }
        }
    }
    if u64::from(total_pos) > (terms.len() as u64) * 2 {
        return false;
    }
    any_pos
}

/// Output of [`wbuf_fit_piece`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WbufFit {
    /// Number of terms that fit (`-1` if not even an empty header fits `room`).
    pub count: i32,
    pub term_bytes: usize,
    pub pos_bytes: u32,
    pub has_empty: bool,
}

/// Computes the largest prefix of `terms` whose wbuf doc record fits in `room` bytes.
#[must_use]
pub fn wbuf_fit_piece(
    room: usize,
    terms: &[WbufTermSize],
    nfields: usize,
    store_pos: bool,
) -> WbufFit {
    let min_need = if store_pos {
        wbuf_rec_size_pos(0, 0, nfields, 0, false)
    } else {
        wbuf_rec_size(0, 0, nfields)
    };
    if min_need > room {
        return WbufFit {
            count: -1,
            term_bytes: 0,
            pos_bytes: 0,
            has_empty: false,
        };
    }
    let mut n = 0usize;
    let mut tb = 0usize;
    let mut pb = 0u32;
    let mut empty = false;
    while n < terms.len() {
        let ntb = tb + usize::from(terms[n].term_len);
        let pl = if store_pos {
            terms[n].inline_pos_len()
        } else {
            0
        };
        let npb = pb + u32::from(pl);
        let nempty = empty || (store_pos && pl == 0);
        let need = if store_pos {
            wbuf_rec_size_pos(n + 1, ntb, nfields, npb as usize, nempty)
        } else {
            wbuf_rec_size(n + 1, ntb, nfields)
        };
        if need > room || (store_pos && npb > u32::from(WBUF_POS_LEN_MASK)) {
            break;
        }
        tb = ntb;
        pb = npb;
        empty = nempty;
        n += 1;
    }
    WbufFit {
        count: n as i32,
        term_bytes: tb,
        pos_bytes: pb,
        has_empty: empty,
    }
}
