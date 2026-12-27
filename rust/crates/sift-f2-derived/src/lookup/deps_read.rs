//! Validated `LDEP` ver 1/2 reader, pooled-ref decoder, granule pruning, and
//! embedded `RDEP` dirty-granule propagation (`deps.c`, `deps_refs.c`, `read_rdep.c`).

use sift_host::SiftError;

use crate::rdep::{RdepReader, align8, svarint_get, varint_get};
use crate::record::{i64_at, u32_at, u64_at};

use super::{
    DepsRefRec, LookupDepsHdr, LookupDepsSlot, SIFT_LDEP_CODEC_BLOOM_ONLY, SIFT_LDEP_CODEC_FIXED64,
    SIFT_LDEP_CODEC_NONE, SIFT_LDEP_CODEC_PACKED_OFF, SIFT_LDEP_HDR_HAS_RDEP,
    SIFT_LDEP_HDR_HAS_REFS, SIFT_LDEP_HDR_KNOWN_FLAGS, SIFT_LDEP_HDR_REFS_POOLED,
    SIFT_LDEP_SLOT_BYPASS, SIFT_LDEP_SLOT_KNOWN_FLAGS, SIFT_LOOKUP_DEPS_MAGIC,
    SIFT_LOOKUP_DEPS_VERSION, SIFT_LOOKUP_DEPS_VERSION_V2, ldep_packed_bytes, lookup_spec_valid,
};

/// Validated reader over a `SEC_LOOKUP_DEPS` (`LDEP` ver 1/2) section.
#[derive(Copy, Clone, Debug)]
pub struct LookupDepsReader<'a> {
    data: &'a [u8],
    hdr: LookupDepsHdr,
    dir_end: usize,
    payload_end: usize,
    pool_nstrings: u32,
    pool_offs_start: usize,
    pool_bytes_start: usize,
    rdep_off: Option<usize>,
}

impl<'a> LookupDepsReader<'a> {
    pub fn open(data: &'a [u8], expected_spec: Option<u64>) -> Result<Self, SiftError> {
        let hdr = LookupDepsHdr::decode(data)?;
        if hdr.magic != SIFT_LOOKUP_DEPS_MAGIC
            || (hdr.version != SIFT_LOOKUP_DEPS_VERSION
                && hdr.version != SIFT_LOOKUP_DEPS_VERSION_V2)
            || (hdr.flags & !SIFT_LDEP_HDR_KNOWN_FLAGS) != 0
            || hdr.directory_off as usize != LookupDepsHdr::WIRE_SIZE
            || !lookup_spec_valid(hdr.spec)
        {
            return Err(SiftError::CorruptIndex {
                msg: "invalid LDEP section header".to_owned(),
                detail: format!("magic=0x{:08x} ver={}", hdr.magic, hdr.version),
            });
        }
        if let Some(exp) = expected_spec
            && hdr.spec != exp
        {
            return Err(SiftError::CorruptIndex {
                msg: "LDEP spec mismatch".to_owned(),
                detail: format!("found=0x{:016x} expected=0x{exp:016x}", hdr.spec),
            });
        }
        let dir_end = LookupDepsHdr::WIRE_SIZE
            .checked_add(
                (hdr.ngranules as usize)
                    .checked_mul(LookupDepsSlot::WIRE_SIZE)
                    .ok_or_else(|| SiftError::CorruptIndex {
                        msg: "LDEP directory overflow".to_owned(),
                        detail: String::new(),
                    })?,
            )
            .ok_or_else(|| SiftError::CorruptIndex {
                msg: "LDEP directory overflow".to_owned(),
                detail: String::new(),
            })?;
        let has_rdep = (hdr.flags & SIFT_LDEP_HDR_HAS_RDEP) != 0;
        if dir_end > data.len()
            || (has_rdep && hdr.data_bytes > (data.len() - dir_end) as u64)
            || (!has_rdep && hdr.data_bytes != (data.len() - dir_end) as u64)
        {
            return Err(SiftError::CorruptIndex {
                msg: "LDEP data_bytes out of bounds".to_owned(),
                detail: String::new(),
            });
        }
        let mut payload_end = dir_end + hdr.data_bytes as usize;
        let mut pool_nstrings = 0u32;
        let mut pool_offs_start = 0usize;
        let mut pool_bytes_start = 0usize;
        if (hdr.flags & SIFT_LDEP_HDR_REFS_POOLED) != 0 {
            if hdr.version < SIFT_LOOKUP_DEPS_VERSION_V2
                || (hdr.flags & SIFT_LDEP_HDR_HAS_REFS) == 0
                || hdr.data_bytes < 16
            {
                return Err(SiftError::CorruptIndex {
                    msg: "invalid pooled LDEP header".to_owned(),
                    detail: String::new(),
                });
            }
            let tr_off = payload_end - 16;
            let pool_off = u64_at(data, tr_off) as usize;
            let pool_len = u64_at(data, tr_off + 8) as usize;
            if pool_off < dir_end
                || (pool_off & 3) != 0
                || pool_len < 8
                || pool_off + pool_len != tr_off
            {
                return Err(SiftError::CorruptIndex {
                    msg: "invalid LDEP string pool bounds".to_owned(),
                    detail: String::new(),
                });
            }
            pool_nstrings = u32_at(data, pool_off);
            let hdr_bytes = 4 + (pool_nstrings as usize + 1) * 4;
            if hdr_bytes > pool_len {
                return Err(SiftError::CorruptIndex {
                    msg: "LDEP string pool offset table truncated".to_owned(),
                    detail: String::new(),
                });
            }
            pool_offs_start = pool_off + 4;
            pool_bytes_start = pool_off + hdr_bytes;
            let str_bytes = pool_len - hdr_bytes;
            if u32_at(data, pool_offs_start) != 0
                || u32_at(data, pool_offs_start + (pool_nstrings as usize) * 4) as usize
                    != str_bytes
            {
                return Err(SiftError::CorruptIndex {
                    msg: "LDEP string pool offsets inconsistent".to_owned(),
                    detail: String::new(),
                });
            }
            for i in 0..pool_nstrings as usize {
                let a = u32_at(data, pool_offs_start + i * 4);
                let b = u32_at(data, pool_offs_start + (i + 1) * 4);
                if a > b {
                    return Err(SiftError::CorruptIndex {
                        msg: "LDEP string pool offsets not monotonic".to_owned(),
                        detail: String::new(),
                    });
                }
            }
            payload_end = pool_off;
        }

        let rdep_off = if has_rdep {
            let off = align8(dir_end + hdr.data_bytes as usize);
            if off >= data.len() {
                return Err(SiftError::CorruptIndex {
                    msg: "LDEP embedded RDEP missing".to_owned(),
                    detail: String::new(),
                });
            }
            let _ = RdepReader::open(&data[off..], true)?;
            Some(off)
        } else {
            None
        };

        let reader = Self {
            data,
            hdr,
            dir_end,
            payload_end,
            pool_nstrings,
            pool_offs_start,
            pool_bytes_start,
            rdep_off,
        };
        for g in 0..hdr.ngranules {
            reader.validate_slot(g)?;
        }
        Ok(reader)
    }

    #[inline]
    pub const fn header(&self) -> LookupDepsHdr {
        self.hdr
    }

    pub fn slot(&self, g: u32) -> Result<LookupDepsSlot, SiftError> {
        if g >= self.hdr.ngranules {
            return Err(SiftError::CorruptIndex {
                msg: format!("LDEP granule {g} out of range"),
                detail: String::new(),
            });
        }
        let off = LookupDepsHdr::WIRE_SIZE + (g as usize) * LookupDepsSlot::WIRE_SIZE;
        LookupDepsSlot::decode(&self.data[off..off + LookupDepsSlot::WIRE_SIZE])
    }

    pub fn rdep(&self) -> Result<Option<RdepReader<'a>>, SiftError> {
        match self.rdep_off {
            Some(off) => Ok(Some(RdepReader::open(&self.data[off..], false)?)),
            None => Ok(None),
        }
    }

    fn validate_slot(&self, g: u32) -> Result<(), SiftError> {
        let s = self.slot(g)?;
        if (s.flags & !SIFT_LDEP_SLOT_KNOWN_FLAGS) != 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!("LDEP slot {g} has unknown flags"),
                detail: String::new(),
            });
        }
        if (s.flags & SIFT_LDEP_SLOT_BYPASS) != 0 {
            if s.flags != SIFT_LDEP_SLOT_BYPASS
                || s.fk_codec != SIFT_LDEP_CODEC_NONE
                || s.map_codec != SIFT_LDEP_CODEC_NONE
                || s.nfks != 0
                || s.nmaps != 0
            {
                return Err(SiftError::CorruptIndex {
                    msg: format!("LDEP bypass slot {g} carries non-bypass fields"),
                    detail: String::new(),
                });
            }
            return Ok(());
        }
        if s.nfks > 0 && s.fk_min > s.fk_max {
            return Err(SiftError::CorruptIndex {
                msg: format!("LDEP slot {g} has inverted fk bounds"),
                detail: String::new(),
            });
        }
        let range_ok = |off: u32, len: usize| -> bool {
            len == 0 || ((off as usize) >= self.dir_end && (off as usize) + len <= self.payload_end)
        };
        match s.fk_codec {
            SIFT_LDEP_CODEC_NONE | SIFT_LDEP_CODEC_BLOOM_ONLY => {}
            SIFT_LDEP_CODEC_FIXED64 => {
                if s.nfks == 0 || !range_ok(s.fk_off, s.nfks as usize * 8) {
                    return Err(SiftError::CorruptIndex {
                        msg: format!("LDEP slot {g} fixed64 fk list out of bounds"),
                        detail: String::new(),
                    });
                }
            }
            SIFT_LDEP_CODEC_PACKED_OFF => {
                if self.hdr.version < SIFT_LOOKUP_DEPS_VERSION_V2
                    || s.nfks == 0
                    || (s.fk_off as usize) < self.dir_end
                    || (s.fk_off as usize) >= self.payload_end
                {
                    return Err(SiftError::CorruptIndex {
                        msg: format!("LDEP slot {g} packed fk list invalid"),
                        detail: String::new(),
                    });
                }
                let bw = self.data[s.fk_off as usize];
                if bw > 63
                    || (bw == 0 && s.fk_min != s.fk_max)
                    || !range_ok(s.fk_off, ldep_packed_bytes(s.nfks, bw))
                {
                    return Err(SiftError::CorruptIndex {
                        msg: format!("LDEP slot {g} packed fk bit-width invalid"),
                        detail: String::new(),
                    });
                }
            }
            _ => {
                return Err(SiftError::CorruptIndex {
                    msg: format!("LDEP slot {g} invalid fk_codec"),
                    detail: String::new(),
                });
            }
        }
        if s.map_codec == SIFT_LDEP_CODEC_FIXED64
            && (s.nmaps == 0 || !range_ok(s.map_off, s.nmaps as usize * 8))
        {
            return Err(SiftError::CorruptIndex {
                msg: format!("LDEP slot {g} map list out of bounds"),
                detail: String::new(),
            });
        }
        if !range_ok(s.refs_off, s.refs_len as usize) {
            return Err(SiftError::CorruptIndex {
                msg: format!("LDEP slot {g} refs span out of bounds"),
                detail: String::new(),
            });
        }
        Ok(())
    }

    fn pool_lookup(&self, code: u64) -> Result<Option<Vec<u8>>, SiftError> {
        if code == 0 {
            return Ok(None);
        }
        if code > u64::from(self.pool_nstrings) {
            return Err(SiftError::CorruptIndex {
                msg: "LDEP pooled ref string id out of range".to_owned(),
                detail: String::new(),
            });
        }
        let id = (code - 1) as usize;
        let start = u32_at(self.data, self.pool_offs_start + id * 4) as usize;
        let end = u32_at(self.data, self.pool_offs_start + (id + 1) * 4) as usize;
        Ok(Some(
            self.data[self.pool_bytes_start + start..self.pool_bytes_start + end].to_vec(),
        ))
    }

    pub fn decode_granule_refs(&self, g: u32, n_out: usize) -> Result<Vec<DepsRefRec>, SiftError> {
        let s = self.slot(g)?;
        if s.refs_len == 0 {
            return Ok(Vec::new());
        }
        let slice = &self.data[s.refs_off as usize..s.refs_off as usize + s.refs_len as usize];
        let pooled = (self.hdr.flags & SIFT_LDEP_HDR_REFS_POOLED) != 0;
        let mut out = Vec::new();
        let mut pos = 0usize;
        if pooled {
            let mut prev_fk = 0i64;
            while pos < slice.len() {
                let delta =
                    svarint_get(slice, &mut pos).ok_or_else(|| SiftError::CorruptIndex {
                        msg: "LDEP truncated pooled ref delta".to_owned(),
                        detail: String::new(),
                    })?;
                let fk = prev_fk.wrapping_add(delta);
                prev_fk = fk;
                let mut codes = [0u64; 4];
                for c in &mut codes {
                    *c = varint_get(slice, &mut pos).ok_or_else(|| SiftError::CorruptIndex {
                        msg: "LDEP truncated pooled ref code".to_owned(),
                        detail: String::new(),
                    })?;
                }
                out.push(DepsRefRec {
                    fk,
                    keys: [self.pool_lookup(codes[0])?, self.pool_lookup(codes[1])?],
                    outs: [self.pool_lookup(codes[2])?, self.pool_lookup(codes[3])?],
                });
            }
        } else {
            while pos < slice.len() {
                if slice.len() - pos < 24 {
                    return Err(SiftError::CorruptIndex {
                        msg: "LDEP truncated verbatim ref".to_owned(),
                        detail: String::new(),
                    });
                }
                let fk = i64_at(slice, pos);
                let kl = [u32_at(slice, pos + 8), u32_at(slice, pos + 12)];
                let ol = [u32_at(slice, pos + 16), u32_at(slice, pos + 20)];
                pos += 24;
                let mut keys: [Option<Vec<u8>>; 2] = [None, None];
                let mut outs: [Option<Vec<u8>>; 2] = [None, None];
                for i in 0..2 {
                    if kl[i] != u32::MAX {
                        let len = kl[i] as usize;
                        if slice.len() - pos < len {
                            return Err(SiftError::CorruptIndex {
                                msg: "LDEP truncated ref key".to_owned(),
                                detail: String::new(),
                            });
                        }
                        keys[i] = Some(slice[pos..pos + len].to_vec());
                        pos += len;
                    }
                }
                for i in 0..n_out.min(2) {
                    if ol[i] != u32::MAX {
                        let len = ol[i] as usize;
                        if slice.len() - pos < len {
                            return Err(SiftError::CorruptIndex {
                                msg: "LDEP truncated ref out".to_owned(),
                                detail: String::new(),
                            });
                        }
                        outs[i] = Some(slice[pos..pos + len].to_vec());
                        pos += len;
                    }
                }
                out.push(DepsRefRec { fk, keys, outs });
            }
        }
        Ok(out)
    }
}
