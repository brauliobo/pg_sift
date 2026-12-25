//! PostgreSQL varlena unwrapping and zero-copy `Numeric` binary decoder/encoder
//! matching `src/include/varatt.h` and `src/backend/utils/adt/numeric.c`.

use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_host::SiftError;

pub(crate) use sift_abi::bytes::{try_u16_at as read_u16_le, try_u32_at as read_u32_le};

/// Unwraps a little-endian PostgreSQL varlena header (4-byte uncompressed or
/// 1-byte short header) and returns the inner payload bytes.
///
/// Rejects compressed and external TOAST pointers cleanly.
pub fn unwrap_varlena(bytes: &[u8]) -> Result<&[u8], SiftError> {
    let first = *bytes.first().ok_or_else(|| SiftError::CorruptData {
        msg: "empty PostgreSQL varlena".to_owned(),
        detail: String::new(),
    })?;

    if (first & 0x01) != 0 {
        if first == 0x01 {
            return Err(SiftError::unsupported(
                "external TOAST varlena is not supported in zero-copy reader",
                "Detoast the datum before passing it to sift-shred.",
            ));
        }
        let total = usize::from(first >> 1);
        if total < 1 || total > bytes.len() {
            return Err(SiftError::CorruptData {
                msg: format!(
                    "short varlena size {total} exceeds buffer of {} bytes",
                    bytes.len()
                ),
                detail: String::new(),
            });
        }
        Ok(&bytes[1..total])
    } else if (first & 0x03) == 0x02 {
        Err(SiftError::unsupported(
            "compressed varlena is not supported in zero-copy reader",
            "Decompress/detoast the datum before passing it to sift-shred.",
        ))
    } else {
        let hdr = read_u32_le(bytes, 0).ok_or_else(|| SiftError::CorruptData {
            msg: "truncated 4-byte varlena header".to_owned(),
            detail: String::new(),
        })?;
        let total = (hdr >> 2) as usize;
        if total < 4 || total > bytes.len() || total > PG_MAX_ALLOC_SIZE {
            return Err(SiftError::CorruptData {
                msg: format!(
                    "4-byte varlena size {total} invalid for buffer of {} bytes",
                    bytes.len()
                ),
                detail: String::new(),
            });
        }
        Ok(&bytes[4..total])
    }
}

/// Special PostgreSQL `Numeric` values (`NaN`, `+Infinity`, `-Infinity`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PgNumericSpecial {
    Nan,
    PosInf,
    NegInf,
}

/// Decoded zero-copy view of a PostgreSQL on-disk `Numeric` value.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PgNumeric<'a> {
    pub neg: bool,
    pub weight: i16,
    pub dscale: u16,
    pub special: Option<PgNumericSpecial>,
    digits_raw: &'a [u8],
}

impl<'a> PgNumeric<'a> {
    /// Parses a PostgreSQL `Numeric` datum (with its 1-byte or 4-byte varlena header).
    pub fn parse_varlena(bytes: &'a [u8]) -> Result<Self, SiftError> {
        let payload = unwrap_varlena(bytes)?;
        Self::parse_payload(payload)
    }

    /// Parses the inner payload of a PostgreSQL `Numeric` (without varlena header).
    pub fn parse_payload(payload: &'a [u8]) -> Result<Self, SiftError> {
        let hdr = read_u16_le(payload, 0).ok_or_else(|| SiftError::CorruptData {
            msg: "truncated PostgreSQL numeric header".to_owned(),
            detail: String::new(),
        })?;

        let sign_bits = hdr & 0xC000;
        let (neg, weight, dscale, special, digits_raw) = if sign_bits == 0x8000 {
            let neg = (hdr & 0x2000) != 0;
            let dscale = (hdr & 0x1F80) >> 7;
            let raw_w = (hdr & 0x003F) as i16;
            let weight = if (hdr & 0x0040) != 0 {
                raw_w - 0x0040
            } else {
                raw_w
            };
            (neg, weight, dscale, None, &payload[2..])
        } else if sign_bits == 0xC000 {
            let sp = match hdr & 0xF000 {
                0xC000 => PgNumericSpecial::Nan,
                0xD000 => PgNumericSpecial::PosInf,
                0xF000 => PgNumericSpecial::NegInf,
                _ => {
                    return Err(SiftError::CorruptData {
                        msg: format!("invalid PostgreSQL numeric special header 0x{hdr:04x}"),
                        detail: String::new(),
                    });
                }
            };
            (false, 0, 0, Some(sp), &payload[2..2])
        } else {
            let neg = sign_bits == 0x4000;
            let dscale = hdr & 0x3FFF;
            let w_u16 = read_u16_le(payload, 2).ok_or_else(|| SiftError::CorruptData {
                msg: "truncated PostgreSQL long numeric header".to_owned(),
                detail: String::new(),
            })?;
            (neg, w_u16 as i16, dscale, None, &payload[4..])
        };

        if !digits_raw.len().is_multiple_of(2) {
            return Err(SiftError::CorruptData {
                msg: "odd byte length in PostgreSQL numeric digits".to_owned(),
                detail: String::new(),
            });
        }
        for pair in digits_raw.chunks_exact(2) {
            let dig = u16::from_le_bytes([pair[0], pair[1]]);
            if dig >= 10_000 {
                return Err(SiftError::CorruptData {
                    msg: format!("PostgreSQL numeric base-10000 digit out of range: {dig}"),
                    detail: String::new(),
                });
            }
        }

        Ok(Self {
            neg,
            weight,
            dscale,
            special,
            digits_raw,
        })
    }

    #[inline]
    pub fn ndigits(&self) -> usize {
        self.digits_raw.len() / 2
    }

    #[inline]
    pub fn digit(&self, i: usize) -> Option<u16> {
        let off = i.checked_mul(2)?;
        read_u16_le(self.digits_raw, off)
    }

    pub fn is_zero(&self) -> bool {
        if self.special.is_some() {
            return false;
        }
        (0..self.ndigits()).all(|i| self.digit(i) == Some(0))
    }

    /// Exact `i64` conversion matching `sift_col_numeric_key_exact(0, ...)`.
    pub fn to_exact_i64(&self) -> Option<i64> {
        if self.special.is_some() {
            return None;
        }
        let nd = self.ndigits();
        if nd == 0 || self.is_zero() {
            return Some(0);
        }
        if self.weight < 0 {
            return None;
        }
        let w = self.weight as usize;
        for i in (w + 1)..nd {
            if self.digit(i)? != 0 {
                return None;
            }
        }
        let mut first_nz = 0usize;
        while first_nz < nd && self.digit(first_nz)? == 0 {
            first_nz += 1;
        }
        if first_nz > w {
            return Some(0);
        }
        if w - first_nz >= 6 {
            return None;
        }
        let mut mag = 0u128;
        for i in first_nz..=w {
            let d = if i < nd {
                u128::from(self.digit(i)?)
            } else {
                0
            };
            mag = mag.checked_mul(10_000)?.checked_add(d)?;
            if mag > (i64::MAX as u128) + 1 {
                return None;
            }
        }
        u128_to_signed_i64(self.neg, mag)
    }

    /// Exact scaled `i64` (`value * 10^scale`) matching `sift_col_numeric_key_exact`.
    pub fn to_exact_scaled_i64(&self, scale: u16) -> Option<i64> {
        if self.special.is_some() {
            return None;
        }
        let nd = self.ndigits();
        if nd == 0 || self.is_zero() {
            return Some(0);
        }
        let mut first_nz = 0usize;
        while first_nz < nd && self.digit(first_nz)? == 0 {
            first_nz += 1;
        }
        let mut last_nz = nd;
        while last_nz > first_nz && self.digit(last_nz - 1)? == 0 {
            last_nz -= 1;
        }
        if last_nz - first_nz > 6 {
            return None;
        }
        let mut d = 0u128;
        for i in first_nz..last_nz {
            d = d
                .checked_mul(10_000)?
                .checked_add(u128::from(self.digit(i)?))?;
        }
        let mut e = 4 * (i32::from(self.weight) - ((last_nz - 1) as i32)) + i32::from(scale);
        while e < 0 && d.is_multiple_of(10) {
            d /= 10;
            e += 1;
        }
        if !(0..=19).contains(&e) {
            return None;
        }
        for _ in 0..e {
            d = d.checked_mul(10)?;
            if d > (i64::MAX as u128) + 1 {
                return None;
            }
        }
        u128_to_signed_i64(self.neg, d)
    }

    /// Formats identically to PostgreSQL `numeric_out`.
    pub fn to_decimal_string(&self) -> String {
        if let Some(sp) = self.special {
            return match sp {
                PgNumericSpecial::Nan => "NaN".to_owned(),
                PgNumericSpecial::PosInf => "Infinity".to_owned(),
                PgNumericSpecial::NegInf => "-Infinity".to_owned(),
            };
        }

        let nd = self.ndigits();
        let mut out = String::new();
        if nd == 0 || self.is_zero() {
            out.push('0');
            if self.dscale > 0 {
                out.push('.');
                for _ in 0..self.dscale {
                    out.push('0');
                }
            }
            return out;
        }

        if self.neg {
            out.push('-');
        }

        if self.weight < 0 {
            out.push('0');
        } else {
            let w = self.weight as usize;
            let mut started = false;
            for i in 0..=w {
                let dig = if i < nd {
                    self.digit(i).unwrap_or(0)
                } else {
                    0
                };
                use core::fmt::Write as _;
                if !started {
                    if dig != 0 || i == w {
                        let _ = write!(out, "{dig}");
                        started = true;
                    }
                } else {
                    let _ = write!(out, "{dig:04}");
                }
            }
        }

        if self.dscale > 0 {
            out.push('.');
            let mut rem = usize::from(self.dscale);
            let mut group = 0i32;
            while rem > 0 {
                let idx = i32::from(self.weight) + 1 + group;
                let dig = if idx >= 0 && (idx as usize) < nd {
                    self.digit(idx as usize).unwrap_or(0)
                } else {
                    0
                };
                let chars = [
                    b'0' + (dig / 1000) as u8,
                    b'0' + ((dig / 100) % 10) as u8,
                    b'0' + ((dig / 10) % 10) as u8,
                    b'0' + (dig % 10) as u8,
                ];
                let take = rem.min(4);
                for &ch in &chars[..take] {
                    out.push(char::from(ch));
                }
                rem -= take;
                group += 1;
            }
        }

        out
    }

    /// Converts to `f64` (matching `numeric_float8_no_overflow`).
    pub fn to_f64(&self) -> f64 {
        if let Some(sp) = self.special {
            return match sp {
                PgNumericSpecial::Nan => f64::NAN,
                PgNumericSpecial::PosInf => f64::INFINITY,
                PgNumericSpecial::NegInf => f64::NEG_INFINITY,
            };
        }
        let s = self.to_decimal_string();
        let v = s.parse::<f64>().unwrap_or(if self.neg {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
        if v == 0.0 { 0.0 } else { v }
    }
}

#[inline]
fn u128_to_signed_i64(neg: bool, mag: u128) -> Option<i64> {
    if neg {
        if mag == 0 {
            Some(0)
        } else if mag <= (i64::MAX as u128) + 1 {
            Some(-((mag - 1) as i64) - 1)
        } else {
            None
        }
    } else {
        i64::try_from(mag).ok()
    }
}

/// Encodes an `i64` as a PostgreSQL 4-byte-header `Numeric` varlena.
pub fn encode_pg_numeric_i64(v: i64) -> Vec<u8> {
    if v == 0 {
        return pack_pg_numeric(false, 0, 0, &[]);
    }
    let neg = v < 0;
    let mut mag: u128 = if neg {
        u128::from(v.unsigned_abs())
    } else {
        v as u128
    };
    let mut rev_digits = Vec::new();
    while mag > 0 {
        rev_digits.push((mag % 10_000) as u16);
        mag /= 10_000;
    }
    rev_digits.reverse();
    let weight = (rev_digits.len() as i16) - 1;
    while rev_digits.last() == Some(&0) {
        rev_digits.pop();
    }
    pack_pg_numeric(neg, weight, 0, &rev_digits)
}

/// Encodes a decimal text string as a PostgreSQL 4-byte-header `Numeric` varlena.
pub fn encode_pg_numeric_str(s: &str) -> Result<Vec<u8>, SiftError> {
    let dec = crate::dec::ShredDec::parse(s.as_bytes()).ok_or_else(|| SiftError::InvalidParam {
        msg: format!("invalid decimal number: {s:?}"),
    })?;

    if !dec.has_nonzero_digit() {
        let frac_scale = (dec.frac_digits.len() as i64)
            .saturating_sub(dec.exp)
            .max(0);
        let dscale = u16::try_from(frac_scale.clamp(0, 0x3FFF)).unwrap_or(0);
        return Ok(pack_pg_numeric(false, 0, dscale, &[]));
    }

    let mut digits = Vec::with_capacity(dec.int_digits.len() + dec.frac_digits.len());
    digits.extend_from_slice(dec.int_digits);
    digits.extend_from_slice(dec.frac_digits);

    let first_nz = digits
        .iter()
        .position(|&b| b != b'0')
        .unwrap_or(digits.len());
    let last_nz_inc = digits.iter().rposition(|&b| b != b'0').unwrap_or(0);
    let sig = &digits[first_nz..=last_nz_inc];

    let top_p10 = (dec.int_digits.len() as i64 - 1 - first_nz as i64) + dec.exp;
    let bot_p10 = top_p10 - (sig.len() as i64 - 1);

    let raw_dscale = (dec.frac_digits.len() as i64) - dec.exp;
    let dscale_i64 = raw_dscale.max(-bot_p10).max(0);
    let dscale = u16::try_from(dscale_i64).map_err(|_| SiftError::Range {
        msg: "numeric scale exceeds PostgreSQL limit".to_owned(),
    })?;
    if dscale > 0x3FFF {
        return Err(SiftError::Range {
            msg: "numeric scale exceeds PostgreSQL limit".to_owned(),
        });
    }

    let weight_i64 = top_p10.div_euclid(4);
    let weight = i16::try_from(weight_i64).map_err(|_| SiftError::Range {
        msg: "numeric weight exceeds PostgreSQL limit".to_owned(),
    })?;
    let low_group = bot_p10.div_euclid(4);
    let ngroups = usize::try_from(weight_i64 - low_group + 1).map_err(|_| SiftError::Range {
        msg: "numeric digit count exceeds limit".to_owned(),
    })?;

    let mut base10k = vec![0u16; ngroups];
    for (k, &ch) in sig.iter().enumerate() {
        let p10 = top_p10 - k as i64;
        let grp = p10.div_euclid(4);
        let rem = p10.rem_euclid(4) as u32;
        let idx = (weight_i64 - grp) as usize;
        base10k[idx] += u16::from(ch - b'0') * 10u16.pow(rem);
    }
    while base10k.last() == Some(&0) {
        base10k.pop();
    }
    Ok(pack_pg_numeric(dec.neg, weight, dscale, &base10k))
}

fn pack_pg_numeric(neg: bool, weight: i16, dscale: u16, digits: &[u16]) -> Vec<u8> {
    let use_short = dscale <= 0x3F && (-64..=63).contains(&weight);
    let hdr_bytes = if use_short { 2 } else { 4 };
    let total = 4 + hdr_bytes + digits.len() * 2;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&((total as u32) << 2).to_le_bytes());
    if use_short {
        let mut hdr: u16 = 0x8000;
        if neg {
            hdr |= 0x2000;
        }
        hdr |= (dscale & 0x3F) << 7;
        if weight < 0 {
            hdr |= 0x0040 | ((weight + 64) as u16 & 0x003F);
        } else {
            hdr |= (weight as u16) & 0x003F;
        }
        out.extend_from_slice(&hdr.to_le_bytes());
    } else {
        let sign: u16 = if neg { 0x4000 } else { 0x0000 };
        let hdr: u16 = sign | (dscale & 0x3FFF);
        out.extend_from_slice(&hdr.to_le_bytes());
        out.extend_from_slice(&weight.to_le_bytes());
    }
    for &d in digits {
        out.extend_from_slice(&d.to_le_bytes());
    }
    out
}
