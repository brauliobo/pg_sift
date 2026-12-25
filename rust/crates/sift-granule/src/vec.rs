//! Vectorized batch decoder and cursor (`VecCursor`, `cursor_fill_ints` dense
//! fast path) mirroring `src/col/granule/vec.c`.

use sift_codec::CcChunk;
use sift_host::{Host, SiftError};
use sift_simd::bits::bits_count;

use crate::dec::{GranuleDict, GranuleView, OpenedChunk};
use crate::{
    CENC_ALL_NULL, CENC_ALP, CENC_ALP_RD, CENC_BOOL_BITS, CENC_DICT_CODE, CENC_FIXED16,
    CENC_FLOAT_BSS, CENC_FLOAT_RAW, CENC_INT_CONST, CENC_INT_DELTA, CENC_INT_FOR, CENC_INTERVAL16,
    CENC_KEY_PRESENT, CENC_LIST_LEN, CENC_NUM64, CENC_NUM128, CENC_RLE, CENC_STR_BLOCK,
    CENC_STR_FSST, CENC_STR_INLINE, CENC_STR_VIEW, CENC_UUID16, CHUNK_ALL_NULL, ENC_KEY_ALL_ABSENT,
    ENC_KEY_ALL_PRESENT, ENC_KEY_ANY, ENC_KEY_EQ_VALID, KeyPresentMode, corrupt, invalid,
    read_i64_le, read_u16_le,
};

/// Native vector batch size (`SIFT_VEC_LEN`).
pub use sift_abi::agg::SIFT_VEC_LEN;
/// 64-bit validity words per vector (`SIFT_VEC_WORDS`).
pub use sift_abi::agg::SIFT_VEC_WORDS;

/// Target vector element type (`SiftVecType`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VecType {
    I32,
    I64,
    Num64,
    Bool,
    F64,
    Str,
    Dict32,
}

/// Mask state returned by `VecCursor::key_present` (`SiftMaskState`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MaskState {
    AllZero,
    AllOne,
    Bits,
}

/// Lightweight string view inside a vector batch.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StrView {
    pub bytes: Vec<u8>,
}

/// Decoded vector batch (`SiftVec`).
#[derive(Clone, Debug)]
pub struct VecData {
    pub vtype: VecType,
    pub nrows: usize,
    pub all_valid: bool,
    pub valid: [u64; SIFT_VEC_WORDS],
    pub scale: i16,
    pub i32s: Vec<i32>,
    pub i64s: Vec<i64>,
    pub bools: Vec<u8>,
    pub f64s: Vec<f64>,
    pub strs: Vec<StrView>,
    pub dict_codes: Vec<u32>,
    pub dict: Option<GranuleDict>,
}

impl VecData {
    pub fn new(vtype: VecType) -> Self {
        Self {
            vtype,
            nrows: 0,
            all_valid: false,
            valid: [0u64; SIFT_VEC_WORDS],
            scale: 0,
            i32s: Vec::new(),
            i64s: Vec::new(),
            bools: Vec::new(),
            f64s: Vec::new(),
            strs: Vec::new(),
            dict_codes: Vec::new(),
            dict: None,
        }
    }

    #[inline]
    pub fn is_valid(&self, i: usize) -> bool {
        self.all_valid || ((self.valid[i >> 6] >> (i & 63)) & 1) != 0
    }
}

#[inline]
fn load_word(bits: &[u8], at: usize) -> u64 {
    if at >= bits.len() {
        return 0;
    }
    let mut buf = [0u8; 8];
    let avail = (bits.len() - at).min(8);
    buf[..avail].copy_from_slice(&bits[at..at + avail]);
    u64::from_le_bytes(buf)
}

fn bits_slice(bits: &[u8], from: usize, n: usize, words: &mut [u64; SIFT_VEC_WORDS]) {
    words.fill(0);
    let mut w = 0usize;
    while w * 64 < n {
        let bit = from + 64 * w;
        let sh = bit & 7;
        let lo = load_word(bits, bit >> 3);
        let v = if sh == 0 {
            lo
        } else {
            (lo >> sh) | (load_word(bits, (bit >> 3) + 8) << (64 - sh))
        };
        words[w] = v;
        w += 1;
    }
    if (n & 63) != 0 {
        words[n >> 6] &= (1u64 << (n & 63)) - 1;
    }
}

fn validity_slice(c: &OpenedChunk<'_>, from: usize, n: usize, words: &mut [u64; SIFT_VEC_WORDS]) {
    if (c.cref.flags & CHUNK_ALL_NULL) != 0 {
        words.fill(0);
    } else if let Some(bm) = c.validity() {
        bits_slice(bm, from, n, words);
    } else {
        words.fill(0);
        let full = n >> 6;
        for w in words.iter_mut().take(full) {
            *w = u64::MAX;
        }
        if (n & 63) != 0 {
            words[full] = (1u64 << (n & 63)) - 1;
        }
    }
}

#[inline]
const fn is_int_enc(enc: u16) -> bool {
    matches!(
        enc,
        CENC_INT_FOR
            | CENC_INT_DELTA
            | CENC_INT_CONST
            | CENC_RLE
            | CENC_NUM64
            | CENC_BOOL_BITS
            | CENC_LIST_LEN
            | CENC_KEY_PRESENT
            | CENC_ALL_NULL
    )
}

#[inline]
const fn is_f8_enc(enc: u16) -> bool {
    matches!(
        enc,
        CENC_FLOAT_RAW | CENC_ALP | CENC_FLOAT_BSS | CENC_ALP_RD | CENC_ALL_NULL
    )
}

#[inline]
const fn is_str_enc(enc: u16) -> bool {
    matches!(
        enc,
        CENC_STR_INLINE
            | CENC_STR_BLOCK
            | CENC_STR_FSST
            | CENC_DICT_CODE
            | CENC_STR_VIEW
            | CENC_UUID16
            | CENC_NUM128
            | CENC_INTERVAL16
            | CENC_FIXED16
            | CENC_ALL_NULL
    )
}

/// Stateful batch-by-batch column vector decoder (`SiftGranVecCursor`).
#[derive(Debug)]
pub struct VecCursor<'a> {
    chunk: OpenedChunk<'a>,
    vtype: VecType,
    rank_word: usize,
    rank_sum: usize,
    dict_cache: Option<(GranuleDict, Vec<u32>)>,
    alp_all: Option<Vec<f64>>,
    int_scratch: Vec<i64>,
    keyp_const: u8,
}

impl<'a> VecCursor<'a> {
    /// Opens a vector cursor on column `col` (`sift_vec_cursor_open`).
    pub fn open<H: Host>(
        view: &GranuleView<'a>,
        col: usize,
        vtype: VecType,
        host: &H,
    ) -> Result<Self, SiftError> {
        let chunk = view.open_col(col, host)?;
        Ok(Self {
            chunk,
            vtype,
            rank_word: 0,
            rank_sum: 0,
            dict_cache: None,
            alp_all: None,
            int_scratch: Vec::new(),
            keyp_const: 0,
        })
    }

    /// Opens a key-present cursor on column `col` (`sift_vec_cursor_open_key_present`).
    pub fn open_key_present<H: Host>(
        view: &GranuleView<'a>,
        col: usize,
        host: &H,
    ) -> Result<Self, SiftError> {
        let chunk = view.open_col(col, host)?;
        let enc = chunk.cref.enc;
        let keyp_const = if (enc & ENC_KEY_ALL_ABSENT) != 0 {
            1
        } else if (enc & ENC_KEY_ALL_PRESENT) != 0 {
            2
        } else if (enc & ENC_KEY_ANY) == 0 {
            return Err(corrupt("column does not carry key-present metadata"));
        } else {
            0
        };
        Ok(Self {
            chunk,
            vtype: VecType::Bool,
            rank_word: 0,
            rank_sum: 0,
            dict_cache: None,
            alp_all: None,
            int_scratch: Vec::new(),
            keyp_const,
        })
    }

    /// Evaluates key-presence on `[row_off, row_off + nrows)` (`sift_vec_cursor_key_present`).
    pub fn key_present(
        &self,
        row_off: usize,
        nrows: usize,
        out_mask: &mut [u64; SIFT_VEC_WORDS],
    ) -> Result<MaskState, SiftError> {
        if row_off + nrows > self.chunk.nrows || nrows > SIFT_VEC_LEN {
            return Err(invalid("key_present row range out of bounds"));
        }
        if self.keyp_const == 1 {
            return Ok(MaskState::AllZero);
        }
        if self.keyp_const == 2 {
            return Ok(MaskState::AllOne);
        }
        if (self.chunk.cref.enc & ENC_KEY_EQ_VALID) != 0 {
            validity_slice(&self.chunk, row_off, nrows, out_mask);
        } else if let Some(kh) = self.chunk.keyp_hdr {
            let data = self
                .chunk
                .keyp_data()
                .ok_or_else(|| corrupt("missing key-present data"))?;
            let mode = KeyPresentMode::from_u16(kh.mode)
                .ok_or_else(|| corrupt("invalid key-present mode"))?;
            match mode {
                KeyPresentMode::Bitmap => bits_slice(data, row_off, nrows, out_mask),
                KeyPresentMode::Array16 => {
                    out_mask.fill(0);
                    let cnt = usize::from(kh.count);
                    let end = row_off + nrows;
                    for i in 0..cnt {
                        let r = usize::from(read_u16_le(data, i * 2)?);
                        if r >= row_off && r < end {
                            let rel = r - row_off;
                            out_mask[rel >> 6] |= 1u64 << (rel & 63);
                        }
                    }
                }
                KeyPresentMode::NegArray16 => {
                    out_mask.fill(0);
                    let full = nrows >> 6;
                    for w in out_mask.iter_mut().take(full) {
                        *w = u64::MAX;
                    }
                    if (nrows & 63) != 0 {
                        out_mask[full] = (1u64 << (nrows & 63)) - 1;
                    }
                    let cnt = usize::from(kh.count);
                    let end = row_off + nrows;
                    for i in 0..cnt {
                        let r = usize::from(read_u16_le(data, i * 2)?);
                        if r >= row_off && r < end {
                            let rel = r - row_off;
                            out_mask[rel >> 6] &= !(1u64 << (rel & 63));
                        }
                    }
                }
            }
        } else {
            return Err(corrupt("missing key-present header"));
        }
        let nw = nrows.div_ceil(64);
        let hits = bits_count(&out_mask[..nw]) as usize;
        Ok(if hits == 0 {
            MaskState::AllZero
        } else if hits == nrows {
            MaskState::AllOne
        } else {
            MaskState::Bits
        })
    }

    /// Decodes rows `[row_off, row_off + nrows)` into `dst` (`sift_vec_cursor_decode`).
    pub fn decode<H: Host>(
        &mut self,
        row_off: usize,
        nrows: usize,
        dst: &mut VecData,
        host: &H,
    ) -> Result<(), SiftError> {
        if row_off + nrows > self.chunk.nrows || nrows > SIFT_VEC_LEN {
            return Err(invalid(format!(
                "rows [{row_off}, {}) are not in granule",
                row_off + nrows
            )));
        }
        dst.vtype = self.vtype;
        dst.nrows = nrows;
        validity_slice(&self.chunk, row_off, nrows, &mut dst.valid);
        let nw = nrows.div_ceil(64);
        let nn_batch = bits_count(&dst.valid[..nw]) as usize;
        dst.all_valid = nn_batch == nrows;

        let k0 = self
            .chunk
            .rank_advance(&mut self.rank_word, &mut self.rank_sum, row_off);
        let k1 = k0 + nn_batch;

        match self.vtype {
            VecType::I32 | VecType::I64 | VecType::Num64 | VecType::Bool => {
                self.cursor_fill_ints(k0, k1, nrows, dst, host)?;
            }
            VecType::F64 => {
                self.cursor_fill_f8(k0, k1, nrows, dst, host)?;
            }
            VecType::Str => {
                self.cursor_fill_strs(k0, k1, nrows, dst, host)?;
            }
            VecType::Dict32 => {
                self.cursor_fill_dict32(k0, k1, nrows, dst, host)?;
            }
        }
        Ok(())
    }

    /// Dense & sparse integer vector fill (`cursor_fill_ints`) using fast slice
    /// copy for `I64`/`Num64` and tight auto-vectorizable loops for `I32`/`Bool`.
    fn cursor_fill_ints<H: Host>(
        &mut self,
        k0: usize,
        k1: usize,
        nrows: usize,
        dst: &mut VecData,
        host: &H,
    ) -> Result<(), SiftError> {
        if !is_int_enc(self.chunk.enc) {
            return Err(SiftError::unsupported(
                format!(
                    "chunk encoding {} cannot decode to {:?}",
                    self.chunk.enc, self.vtype
                ),
                "Use the matching vector type.",
            ));
        }
        if self.chunk.enc == CENC_NUM64 {
            dst.scale = read_i64_le(self.chunk.body(), 0)? as i16;
        }
        let nn_batch = k1 - k0;
        self.int_scratch.resize(nn_batch, 0);
        if nn_batch > 0 {
            self.chunk
                .decode_ints_range(k0, k1, &mut self.int_scratch[..nn_batch], host)?;
        }
        let vals = &self.int_scratch[..nn_batch];
        if dst.all_valid {
            match self.vtype {
                VecType::I64 | VecType::Num64 => {
                    dst.i64s.resize(nrows, 0);
                    dst.i64s.copy_from_slice(vals);
                }
                VecType::I32 => {
                    dst.i32s.resize(nrows, 0);
                    for (d, &v) in dst.i32s.iter_mut().zip(vals.iter()) {
                        *d = v as i32;
                    }
                }
                VecType::Bool => {
                    dst.bools.resize(nrows, 0);
                    for (d, &v) in dst.bools.iter_mut().zip(vals.iter()) {
                        *d = u8::from(v != 0);
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        fn scatter_valid<T: Copy + Default>(
            dst_vec: &mut Vec<T>,
            valid: &[u64],
            nrows: usize,
            vals: &[i64],
            map: impl Fn(i64) -> T,
        ) {
            dst_vec.resize(nrows, T::default());
            let mut k = 0usize;
            for (i, slot) in dst_vec.iter_mut().enumerate().take(nrows) {
                if ((valid[i >> 6] >> (i & 63)) & 1) != 0 {
                    *slot = map(vals[k]);
                    k += 1;
                } else {
                    *slot = T::default();
                }
            }
        }
        match self.vtype {
            VecType::I64 | VecType::Num64 => {
                scatter_valid(&mut dst.i64s, &dst.valid, nrows, vals, |v| v);
            }
            VecType::I32 => {
                scatter_valid(&mut dst.i32s, &dst.valid, nrows, vals, |v| v as i32);
            }
            VecType::Bool => {
                scatter_valid(&mut dst.bools, &dst.valid, nrows, vals, |v| {
                    u8::from(v != 0)
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn cursor_fill_f8<H: Host>(
        &mut self,
        k0: usize,
        k1: usize,
        nrows: usize,
        dst: &mut VecData,
        host: &H,
    ) -> Result<(), SiftError> {
        if !is_f8_enc(self.chunk.enc) {
            return Err(SiftError::unsupported(
                format!("chunk encoding {} cannot decode to F64", self.chunk.enc),
                "Use the matching vector type.",
            ));
        }
        let nn_batch = k1 - k0;
        let dense: Vec<f64> = if self.chunk.enc == CENC_ALP {
            if self.alp_all.is_none() {
                let mut all = vec![0.0f64; self.chunk.nnonnull];
                self.chunk
                    .decode_f8_range(0, self.chunk.nnonnull, &mut all, host)?;
                self.alp_all = Some(all);
            }
            self.alp_all
                .as_ref()
                .map_or_else(Vec::new, |a| a[k0..k1].to_vec())
        } else {
            let mut buf = vec![0.0f64; nn_batch];
            if nn_batch > 0 {
                self.chunk.decode_f8_range(k0, k1, &mut buf, host)?;
            }
            buf
        };
        dst.f64s.resize(nrows, 0.0);
        if dst.all_valid {
            dst.f64s.copy_from_slice(&dense);
        } else {
            let mut k = 0usize;
            for i in 0..nrows {
                if dst.is_valid(i) {
                    dst.f64s[i] = dense[k];
                    k += 1;
                } else {
                    dst.f64s[i] = 0.0;
                }
            }
        }
        Ok(())
    }

    fn cursor_fill_strs<H: Host>(
        &mut self,
        k0: usize,
        k1: usize,
        nrows: usize,
        dst: &mut VecData,
        host: &H,
    ) -> Result<(), SiftError> {
        if !is_str_enc(self.chunk.enc) {
            return Err(SiftError::unsupported(
                format!("chunk encoding {} cannot decode to Str", self.chunk.enc),
                "Use the matching vector type.",
            ));
        }
        let dense = self.chunk.decode_strs_range(k0, k1, host)?;
        dst.strs.clear();
        dst.strs.reserve(nrows);
        let mut k = 0usize;
        for i in 0..nrows {
            if dst.is_valid(i) {
                dst.strs.push(StrView {
                    bytes: dense[k].clone(),
                });
                k += 1;
            } else {
                dst.strs.push(StrView::default());
            }
        }
        Ok(())
    }

    fn cursor_fill_dict32<H: Host>(
        &mut self,
        k0: usize,
        k1: usize,
        nrows: usize,
        dst: &mut VecData,
        host: &H,
    ) -> Result<(), SiftError> {
        if self.chunk.enc != CENC_DICT_CODE {
            return Err(SiftError::unsupported(
                format!("chunk encoding {} cannot decode to Dict32", self.chunk.enc),
                "Use Str for non-dictionary chunks.",
            ));
        }
        if self.dict_cache.is_none() {
            let (dict, codes_buf) = self.chunk.open_dict(host)?;
            let mut codes = vec![0u32; self.chunk.nnonnull];
            if self.chunk.nnonnull > 0 {
                let (cc, _) =
                    crate::framed::open_cc_blob(codes_buf, self.chunk.nnonnull as u32, host)?;
                decode_dict_codes_u32(&cc, dict.len(), &mut codes)?;
            }
            self.dict_cache = Some((dict, codes));
        }
        let Some((dict, all_codes)) = self.dict_cache.as_ref() else {
            return Ok(());
        };
        let slice = &all_codes[k0..k1];
        dst.dict_codes.resize(nrows, 0);
        if dst.all_valid {
            dst.dict_codes.copy_from_slice(slice);
        } else {
            let mut k = 0usize;
            for i in 0..nrows {
                if dst.is_valid(i) {
                    dst.dict_codes[i] = slice[k];
                    k += 1;
                } else {
                    dst.dict_codes[i] = 0;
                }
            }
        }
        dst.dict = Some(dict.clone());
        Ok(())
    }
}

fn decode_dict_codes_u32(cc: &CcChunk<'_>, max_val: u32, out: &mut [u32]) -> Result<(), SiftError> {
    if cc.min() < 0 || cc.max() >= i64::from(max_val) {
        return Err(corrupt("dictionary code out of range"));
    }
    cc.decode_u32(out)
}

/// One-shot vector decode of `[row_off, row_off + nrows)` (`sift_granule_decode_vec`).
pub fn decode_vec<H: Host>(
    view: &GranuleView<'_>,
    col: usize,
    row_off: usize,
    nrows: usize,
    vtype: VecType,
    host: &H,
) -> Result<VecData, SiftError> {
    let mut cur = VecCursor::open(view, col, vtype, host)?;
    let mut dst = VecData::new(vtype);
    cur.decode(row_off, nrows, &mut dst, host)?;
    Ok(dst)
}
