//! String list (`0xC6`) and bit-vector (`0xC7`) codecs mirroring
//! `src/col/codec/blob.c`.

use sift_abi::SiftStatus;
use sift_abi::align::align8;
use sift_host::{Host, SiftError};

use crate::chunk::{
    CcKind, CcRole, enc_node, nd_i64, nd_u32, parse_node_slice, wrap_choose, wrap_choose_scan,
};
use crate::kernels::{bit_words, clear_tail, set_ones};
use crate::policy::{CcAlg, CcPolicy, CcScan};
use crate::{
    CC_MAXDEPTH, CC_MAXROWS, CC_UPGRADE_HINT, CC_VERSION, check_policy_host, colz_decompress,
    corrupt, pad8, put_u32_le, read_u32_le,
};

pub const CC_STRS_MAGIC: u8 = 0xC6;
pub(crate) const CC_BITS_MAGIC: u8 = 0xC7;

const CC_STRS_HDR_WORD: u32 = (CC_STRS_MAGIC as u32) | ((CC_VERSION as u32) << 8);

/// On-disk bit-vector representation forms (`CCB_*`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum BitVecForm {
    Zeros = 0,
    Ones = 1,
    Raw = 2,
    Set = 3,
    Clear = 4,
}

impl BitVecForm {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Zeros),
            1 => Some(Self::Ones),
            2 => Some(Self::Raw),
            3 => Some(Self::Set),
            4 => Some(Self::Clear),
            _ => None,
        }
    }
}

/* ===================== 0xC6 String List Codec ===================== */

/// Encodes a list of `n` strings (`offsets[0..=n]` into `bytes`) into a `0xC6`
/// string list blob appended to `out` (`sift_cc_encode_strs`).
pub fn encode_strs<H: Host>(
    out: &mut Vec<u8>,
    offsets: &[u32],
    bytes: &[u8],
    pol: &CcPolicy,
    scan: Option<&mut CcScan>,
    host: &H,
) -> Result<(), SiftError> {
    check_policy_host(*pol, host)?;
    if offsets.is_empty() {
        return Err(SiftError::InvalidParam {
            msg: "string offsets must have at least 1 entry (n + 1)".to_owned(),
        });
    }
    let n = offsets.len() - 1;
    let n32 = u32::try_from(n).map_err(|_| {
        SiftError::limit(
            "too many strings for one list",
            "Split strings across chunks.",
        )
    })?;
    if n32 > CC_MAXROWS {
        return Err(SiftError::limit(
            format!("too many strings for one list: {n32}"),
            "Split strings across chunks.",
        ));
    }

    let base_off = offsets[0] as usize;
    let end_off = offsets[n] as usize;
    if end_off < base_off || end_off > bytes.len() {
        return Err(SiftError::InvalidParam {
            msg: "string offsets out of bounds".to_owned(),
        });
    }
    let mut lens = Vec::with_capacity(n);
    for i in 0..n {
        if offsets[i + 1] < offsets[i] {
            return Err(SiftError::InvalidParam {
                msg: "string offsets are not monotonic".to_owned(),
            });
        }
        lens.push(i64::from(offsets[i + 1] - offsets[i]));
    }
    let src = &bytes[base_off..end_off];
    let total = src.len() as u32;

    let wrapped = match scan {
        Some(sc) => wrap_choose_scan(*pol, host, src, sc),
        None => wrap_choose(*pol, host, src, CcRole::Cold),
    };

    let mut ln = Vec::new();
    enc_node(
        *pol,
        CcKind::Int,
        host,
        &mut ln,
        &lens,
        CC_MAXDEPTH - 1,
        CcRole::Cold,
    );

    put_u32_le(out, CC_STRS_HDR_WORD);
    put_u32_le(out, n32);
    put_u32_le(out, ln.len() as u32);
    put_u32_le(out, total);
    out.extend_from_slice(&ln);
    if let Some(z) = wrapped {
        put_u32_le(out, u32::from(z.alg as u8));
        put_u32_le(out, z.buf.len() as u32);
        out.extend_from_slice(&z.buf);
    } else {
        put_u32_le(out, 0);
        put_u32_le(out, total);
        out.extend_from_slice(src);
    }
    pad8(out);
    Ok(())
}

/// Validates a `0xC6` string list header and returns `(total_bytes, lens_node_len)`.
fn strs_header(blob: &[u8], want_n: u32) -> Result<(u32, usize), SiftError> {
    if blob.len() < 24 || (blob.len() & 7) != 0 || read_u32_le(blob, 0)? != CC_STRS_HDR_WORD {
        return Err(corrupt("bad string list header"));
    }
    let declared_n = read_u32_le(blob, 4)?;
    let ll = read_u32_le(blob, 8)? as usize;
    let total = read_u32_le(blob, 12)?;
    if declared_n != want_n
        || want_n > CC_MAXROWS
        || (ll & 7) != 0
        || ll.checked_add(24).is_none_or(|x| x > blob.len())
    {
        return Err(corrupt("bad string list sizes"));
    }
    Ok((total, ll))
}

/// Returns the total raw byte length of the `n` strings in a `0xC6` blob
/// (`sift_cc_strs_bytes`).
pub fn strs_total_bytes(blob: &[u8], n: u32) -> Result<u32, SiftError> {
    let (total, _) = strs_header(blob, n)?;
    Ok(total)
}

/// Decodes a `0xC6` string list blob into `(offsets[0..=n], bytes[0..total])`
/// (`sift_cc_decode_strs`).
pub fn decode_strs<H: Host>(
    blob: &[u8],
    n: u32,
    host: &H,
) -> Result<(Vec<u32>, Vec<u8>), SiftError> {
    let (total, ll) = strs_header(blob, n)?;
    let (nd, used) = parse_node_slice(CcKind::Int, &blob[16..16 + ll], n, 0, host)?;
    if used != ll {
        return Err(corrupt("string lengths node does not match"));
    }
    let pos = 16 + ll;
    let form = read_u32_le(blob, pos)?;
    let clen = read_u32_le(blob, pos + 4)? as usize;
    let data_pos = pos + 8;
    let expected_end = data_pos
        .checked_add(align8(clen))
        .ok_or_else(|| corrupt("string list length overflow"))?;
    if expected_end != blob.len() {
        return Err(corrupt("string list length does not match"));
    }
    if form == 0 && clen != total as usize {
        return Err(corrupt("raw string bytes length does not match"));
    }

    let mut lens = vec![0u32; n as usize];
    if n > 0 {
        nd_u32(&nd, 0, &mut lens)?;
    }
    let mut offsets = Vec::with_capacity(n as usize + 1);
    offsets.push(0u32);
    let mut sum = 0u64;
    for &l in &lens {
        sum += u64::from(l);
        if sum > u64::from(total) {
            return Err(corrupt("string lengths exceed the bytes"));
        }
        offsets.push(sum as u32);
    }
    if sum != u64::from(total) {
        return Err(corrupt("string lengths do not add up"));
    }

    let mut bytes = vec![0u8; total as usize];
    if form == 0 {
        bytes.copy_from_slice(&blob[data_pos..data_pos + clen]);
    } else if form == u32::from(CcAlg::ZstdDict as u8) {
        return Err(SiftError::unsupported(
            "string list uses zstd dictionary compression, which this build does not provide",
            CC_UPGRADE_HINT,
        ));
    } else {
        let unsupported = || {
            SiftError::unsupported(
                format!(
                    "string list uses compression algorithm {form}, which this build does not provide"
                ),
                CC_UPGRADE_HINT,
            )
        };
        let Some(a) = u8::try_from(form)
            .ok()
            .and_then(CcAlg::from_u8)
            .filter(|&a| matches!(a, CcAlg::Lz4 | CcAlg::Zstd))
        else {
            return Err(unsupported());
        };
        colz_decompress(host, a, &blob[data_pos..data_pos + clen], &mut bytes).map_err(|e| {
            if e.status() == SiftStatus::ErrUnsupported {
                unsupported()
            } else {
                e
            }
        })?;
    }
    Ok((offsets, bytes))
}

/* ===================== 0xC7 Bit Vector Codec ===================== */

/// Encodes a bit vector of `nbits` bits (`words`) into a `0xC7` blob appended
/// to `out` (`sift_cc_encode_bits`).
pub fn encode_bits<H: Host>(
    out: &mut Vec<u8>,
    words: &[u64],
    nbits: u32,
    pol: &CcPolicy,
    host: &H,
) -> Result<BitVecForm, SiftError> {
    check_policy_host(*pol, host)?;
    let nw = bit_words(nbits);
    if words.len() < nw {
        return Err(SiftError::InvalidParam {
            msg: "bit vector words shorter than nbits".to_owned(),
        });
    }
    let mut set = 0u64;
    for (i, &word) in words.iter().take(nw).enumerate() {
        let w = if i + 1 == nw && !nbits.is_multiple_of(64) {
            word & ((1u64 << (nbits % 64)) - 1)
        } else {
            word
        };
        set += u64::from(w.count_ones());
    }

    let rawsz = align8((nbits as usize).div_ceil(8));
    let mut form = BitVecForm::Raw;
    let mut node = Vec::new();
    let mut npos = 0u32;

    if set == 0 {
        form = BitVecForm::Zeros;
    } else if set == u64::from(nbits) {
        form = BitVecForm::Ones;
    } else if set * 16 <= u64::from(nbits) || (u64::from(nbits) - set) * 16 <= u64::from(nbits) {
        let want = set * 2 <= u64::from(nbits);
        let cap = if want {
            set as usize
        } else {
            (u64::from(nbits) - set) as usize
        };
        let mut pos = Vec::with_capacity(cap);
        for i in 0..nbits {
            let bit = ((words[(i / 64) as usize] >> (i % 64)) & 1) != 0;
            if bit == want {
                pos.push(i64::from(i));
            }
        }
        npos = pos.len() as u32;
        enc_node(
            *pol,
            CcKind::Int,
            host,
            &mut node,
            &pos,
            CC_MAXDEPTH - 1,
            CcRole::Cold,
        );
        if 8 + node.len() < rawsz {
            form = if want {
                BitVecForm::Set
            } else {
                BitVecForm::Clear
            };
        }
    }

    let mut hdr = [0u8; 8];
    hdr[0] = CC_BITS_MAGIC;
    hdr[1] = form as u8;
    hdr[4..8].copy_from_slice(&nbits.to_le_bytes());
    out.extend_from_slice(&hdr);

    match form {
        BitVecForm::Zeros | BitVecForm::Ones => {}
        BitVecForm::Raw => {
            let nb = (nbits as usize).div_ceil(8);
            let mut raw = vec![0u8; rawsz];
            for (i, slot) in raw.iter_mut().take(nb).enumerate() {
                *slot = (words[i / 8] >> (8 * (i % 8))) as u8;
            }
            if nb > 0 && !nbits.is_multiple_of(8) {
                raw[nb - 1] &= (1u8 << (nbits % 8)) - 1;
            }
            out.extend_from_slice(&raw);
        }
        BitVecForm::Set | BitVecForm::Clear => {
            put_u32_le(out, npos);
            put_u32_le(out, node.len() as u32);
            out.extend_from_slice(&node);
        }
    }
    Ok(form)
}

/// Decodes a `0xC7` bit vector blob of `nbits` bits into `words`
/// (`sift_cc_decode_bits`).
pub fn decode_bits<H: Host>(
    blob: &[u8],
    nbits: u32,
    words: &mut [u64],
    host: &H,
) -> Result<(), SiftError> {
    let nw = bit_words(nbits);
    if words.len() < nw {
        return Err(corrupt("bit vector output buffer too small"));
    }
    if blob.len() < 8
        || (blob.len() & 7) != 0
        || blob[0] != CC_BITS_MAGIC
        || read_u32_le(blob, 4)? != nbits
    {
        return Err(corrupt("bad bit vector header"));
    }
    let form = BitVecForm::from_u8(blob[1]).ok_or_else(|| corrupt("unknown bit vector form"))?;
    words[..nw].fill(0);

    match form {
        BitVecForm::Zeros => {
            if blob.len() != 8 {
                return Err(corrupt("bit vector length does not match"));
            }
        }
        BitVecForm::Ones => {
            if blob.len() != 8 {
                return Err(corrupt("bit vector length does not match"));
            }
            set_ones(&mut words[..nw], nbits);
        }
        BitVecForm::Raw => {
            let nb = (nbits as usize).div_ceil(8);
            if blob.len() != 8 + align8(nb) {
                return Err(corrupt("bit vector length does not match"));
            }
            let src = &blob[8..8 + nb];
            for (i, &b) in src.iter().enumerate() {
                words[i / 8] |= u64::from(b) << (8 * (i % 8));
            }
            clear_tail(&mut words[..nw], nbits);
        }
        BitVecForm::Set | BitVecForm::Clear => {
            if blob.len() < 16 {
                return Err(corrupt("bit vector positions truncated"));
            }
            let npos = read_u32_le(blob, 8)?;
            let nl = read_u32_le(blob, 12)? as usize;
            if npos > nbits || (nl & 7) != 0 || 16usize.checked_add(nl) != Some(blob.len()) {
                return Err(corrupt("bit vector positions do not match"));
            }
            let (nd, used) = parse_node_slice(CcKind::Int, &blob[16..16 + nl], npos, 0, host)?;
            if used != nl {
                return Err(corrupt("bit vector node does not match"));
            }
            let mut pos = vec![0i64; npos as usize];
            if npos > 0 {
                nd_i64(&nd, &mut pos)?;
            }
            if form == BitVecForm::Clear {
                set_ones(&mut words[..nw], nbits);
            }
            for (i, &p) in pos.iter().enumerate() {
                if p < 0 || p >= i64::from(nbits) || (i > 0 && p <= pos[i - 1]) {
                    return Err(corrupt("bit vector position out of order"));
                }
                let bit = p as usize;
                if form == BitVecForm::Set {
                    words[bit / 64] |= 1u64 << (bit % 64);
                } else {
                    words[bit / 64] &= !(1u64 << (bit % 64));
                }
            }
        }
    }
    Ok(())
}
