//! `SEC_SCHEMA_DEFAULTS` (`0x0305`, `SDFL` v1) schema default persistence
//! (`src/col/f2/defaults.{h,c}`) and part auto-choices / policy advisor
//! (`src/col/f2/choices.{h,c}`).

use sift_f2_wire::page::crc32c;
use sift_f2_wire::tags::{SiftSecDirEntry, SiftSectionTag};
use sift_granule::CompressTier;
use sift_host::SiftError;

use crate::container::Part;
use crate::wide::SIFT_WIDE_MIN_COLS;
use crate::{corrupt_data, invalid, le, rup8};

pub const SIFT_DEFAULTS_MAGIC: u32 = 0x4C46_4453; // "SDFL"
pub const SIFT_DEFAULTS_VERSION: u16 = 1;
pub const SIFT_DEFAULTS_MAX_ATTNUM: i16 = 1664;
pub const SIFT_DEFAULTS_MAX_VALUE: usize = 16 << 20;
pub const SIFT_DEFAULTS_MAX_BYTES: usize = 64 << 20;
pub const SIFT_DEFAULT_FLAG_NULL: u8 = 1;

/// Default value storage kind (`SiftDefaultKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum DefaultKind {
    Int = 1,
    F8 = 2,
    Str = 3,
}

impl DefaultKind {
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Int),
            2 => Some(Self::F8),
            3 => Some(Self::Str),
            _ => None,
        }
    }
}

/// Validation status codes mirroring `SiftDefaultsStatus`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum DefaultsStatus {
    Ok,
    Short,
    Trailing,
    MagicBad,
    VersionBad,
    FlagsBad,
    CountBad,
    CrcBad,
    AttnumBad,
    OrderBad,
    KindBad,
    ValueBad,
    Overlap,
    PaddingBad,
    TooBig,
    Mismatch,
}

impl DefaultsStatus {
    pub const fn text(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Short => "the section is shorter than its header says",
            Self::Trailing => "the section is longer than its header says",
            Self::MagicBad => "the section has a wrong magic number",
            Self::VersionBad => "the section is of a version this build does not know",
            Self::FlagsBad => "the section sets a flag or a reserved field that is not defined",
            Self::CountBad => "the section counts more entries or bytes than a table can have",
            Self::CrcBad => "the section does not match its stamp",
            Self::AttnumBad => "the section names an attribute number that no table has",
            Self::OrderBad => "the section lists attributes out of order",
            Self::KindBad => "the section has a value of a kind that is not defined",
            Self::ValueBad => "the section has a value whose length its kind rules out",
            Self::Overlap => "the section gives a default to a dropped attribute",
            Self::PaddingBad => "the section has padding that is not zero",
            Self::TooBig => "a default value is larger than a part keeps",
            Self::Mismatch => "the defaults of the part and of the catalog differ",
        }
    }
}

/// 32-byte `SEC_SCHEMA_DEFAULTS` header (`SiftDefaultsHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DefaultsHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub stamp: u32,
    pub nentries: u32,
    pub ndropped: u32,
    pub values_len: u32,
    pub reserved: u64,
}

const _: () = assert!(core::mem::size_of::<DefaultsHdr>() == 32);

impl DefaultsHdr {
    pub const WIRE_SIZE: usize = 32;

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < Self::WIRE_SIZE {
            return None;
        }
        Some(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            flags: le::u16_at(b, 6),
            stamp: le::u32_at(b, 8),
            nentries: le::u32_at(b, 12),
            ndropped: le::u32_at(b, 16),
            values_len: le::u32_at(b, 20),
            reserved: le::u64_at(b, 24),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.flags);
        le::put_u32_at(dst, 8, self.stamp);
        le::put_u32_at(dst, 12, self.nentries);
        le::put_u32_at(dst, 16, self.ndropped);
        le::put_u32_at(dst, 20, self.values_len);
        le::put_u64_at(dst, 24, self.reserved);
    }
}

/// 16-byte default attribute entry (`SiftDefaultsEnt`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DefaultsEnt {
    pub attnum: i16,
    pub kind: u8,
    pub flags: u8,
    pub off: u32,
    pub len: u32,
    pub reserved: u32,
}

const _: () = assert!(core::mem::size_of::<DefaultsEnt>() == 16);

impl DefaultsEnt {
    pub const WIRE_SIZE: usize = 16;

    pub fn decode(b: &[u8]) -> Self {
        Self {
            attnum: le::i16_at(b, 0),
            kind: b[2],
            flags: b[3],
            off: le::u32_at(b, 4),
            len: le::u32_at(b, 8),
            reserved: le::u32_at(b, 12),
        }
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_i16_at(dst, 0, self.attnum);
        dst[2] = self.kind;
        dst[3] = self.flags;
        le::put_u32_at(dst, 4, self.off);
        le::put_u32_at(dst, 8, self.len);
        le::put_u32_at(dst, 12, self.reserved);
    }
}

/// Decoded default value for one attribute (`SiftDefaultVal`).
#[derive(Clone, Debug)]
pub struct DefaultVal {
    pub attnum: i16,
    pub kind: DefaultKind,
    pub isnull: bool,
    pub int_val: i64,
    pub f8_val: f64,
    pub str_val: Vec<u8>,
}

impl DefaultVal {
    pub fn int(attnum: i16, v: i64) -> Self {
        Self {
            attnum,
            kind: DefaultKind::Int,
            isnull: false,
            int_val: v,
            f8_val: 0.0,
            str_val: Vec::new(),
        }
    }

    pub fn f8(attnum: i16, v: f64) -> Self {
        Self {
            attnum,
            kind: DefaultKind::F8,
            isnull: false,
            int_val: 0,
            f8_val: v,
            str_val: Vec::new(),
        }
    }

    pub fn bytes(attnum: i16, v: Vec<u8>) -> Self {
        Self {
            attnum,
            kind: DefaultKind::Str,
            isnull: false,
            int_val: 0,
            f8_val: 0.0,
            str_val: v,
        }
    }

    pub fn null(attnum: i16, kind: DefaultKind) -> Self {
        Self {
            attnum,
            kind,
            isnull: true,
            int_val: 0,
            f8_val: 0.0,
            str_val: Vec::new(),
        }
    }

    fn wire_len(&self) -> usize {
        if self.isnull {
            0
        } else if self.kind == DefaultKind::Str {
            self.str_val.len()
        } else {
            8
        }
    }

    fn val_equal(&self, other: &Self) -> bool {
        if self.attnum != other.attnum || self.kind != other.kind || self.isnull != other.isnull {
            return false;
        }
        if self.isnull {
            return true;
        }
        match self.kind {
            DefaultKind::Int => self.int_val == other.int_val,
            DefaultKind::F8 => self.f8_val.to_bits() == other.f8_val.to_bits(),
            DefaultKind::Str => self.str_val == other.str_val,
        }
    }
}

impl PartialEq for DefaultVal {
    fn eq(&self, other: &Self) -> bool {
        self.val_equal(other)
    }
}

impl Eq for DefaultVal {}

/// Part schema defaults (`SEC_SCHEMA_DEFAULTS`, `SiftSchemaDefaults`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SchemaDefaults {
    pub entries: Vec<DefaultVal>,
    pub dropped: Vec<i16>,
    pub values_bytes: usize,
    pub stamp: u32,
}

impl SchemaDefaults {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, v: DefaultVal) -> DefaultsStatus {
        if !(1..=SIFT_DEFAULTS_MAX_ATTNUM).contains(&v.attnum) {
            return DefaultsStatus::AttnumBad;
        }
        if self
            .entries
            .last()
            .is_some_and(|last| v.attnum <= last.attnum)
        {
            return DefaultsStatus::OrderBad;
        }
        if self.is_dropped(v.attnum) {
            return DefaultsStatus::Overlap;
        }
        if !v.isnull && v.kind == DefaultKind::Str && v.str_val.len() > SIFT_DEFAULTS_MAX_VALUE {
            return DefaultsStatus::TooBig;
        }
        if v.isnull && !v.str_val.is_empty() {
            return DefaultsStatus::ValueBad;
        }
        let add_bytes = rup8(v.wire_len());
        if add_bytes > SIFT_DEFAULTS_MAX_BYTES
            || self.values_bytes > SIFT_DEFAULTS_MAX_BYTES - add_bytes
        {
            return DefaultsStatus::TooBig;
        }
        self.values_bytes += add_bytes;
        self.entries.push(v);
        DefaultsStatus::Ok
    }

    pub fn add_dropped(&mut self, attnum: i16) -> DefaultsStatus {
        if !(1..=SIFT_DEFAULTS_MAX_ATTNUM).contains(&attnum) {
            return DefaultsStatus::AttnumBad;
        }
        if self.dropped.last().is_some_and(|&last| attnum <= last) {
            return DefaultsStatus::OrderBad;
        }
        if self.find(attnum).is_some() {
            return DefaultsStatus::Overlap;
        }
        self.dropped.push(attnum);
        DefaultsStatus::Ok
    }

    pub fn find(&self, attnum: i16) -> Option<&DefaultVal> {
        self.entries
            .binary_search_by_key(&attnum, |e| e.attnum)
            .ok()
            .map(|idx| &self.entries[idx])
    }

    pub fn is_dropped(&self, attnum: i16) -> bool {
        self.dropped.binary_search(&attnum).is_ok()
    }

    /// Serializes `SEC_SCHEMA_DEFAULTS` and updates `self.stamp` (`sift_defaults_encode`).
    pub fn encode(&mut self) -> Result<Vec<u8>, SiftError> {
        let mut values = 0usize;
        for e in &self.entries {
            values += rup8(e.wire_len());
        }
        if values > SIFT_DEFAULTS_MAX_BYTES || values > u32::MAX as usize {
            return Err(invalid(DefaultsStatus::TooBig.text()));
        }
        let dropped_at = DefaultsHdr::WIRE_SIZE + self.entries.len() * DefaultsEnt::WIRE_SIZE;
        let values_at = dropped_at + rup8(self.dropped.len() * 2);
        let total = values_at + values;
        let mut buf = vec![0u8; total];

        let mut v_off = 0usize;
        for (i, v) in self.entries.iter().enumerate() {
            let vlen = v.wire_len();
            let ent = DefaultsEnt {
                attnum: v.attnum,
                kind: v.kind as u8,
                flags: if v.isnull { SIFT_DEFAULT_FLAG_NULL } else { 0 },
                off: v_off as u32,
                len: vlen as u32,
                reserved: 0,
            };
            let eoff = DefaultsHdr::WIRE_SIZE + i * DefaultsEnt::WIRE_SIZE;
            ent.encode(&mut buf[eoff..eoff + DefaultsEnt::WIRE_SIZE]);
            if !v.isnull {
                let dst = &mut buf[values_at + v_off..values_at + v_off + vlen];
                match v.kind {
                    DefaultKind::Int => dst.copy_from_slice(&v.int_val.to_le_bytes()),
                    DefaultKind::F8 => dst.copy_from_slice(&v.f8_val.to_bits().to_le_bytes()),
                    DefaultKind::Str => dst.copy_from_slice(&v.str_val),
                }
            }
            v_off += rup8(vlen);
        }
        for (i, &a) in self.dropped.iter().enumerate() {
            le::put_i16_at(&mut buf, dropped_at + i * 2, a);
        }

        let stamp = crc32c(&buf[DefaultsHdr::WIRE_SIZE..]);
        self.stamp = stamp;
        let hdr = DefaultsHdr {
            magic: SIFT_DEFAULTS_MAGIC,
            version: SIFT_DEFAULTS_VERSION,
            flags: 0,
            stamp,
            nentries: self.entries.len() as u32,
            ndropped: self.dropped.len() as u32,
            values_len: values as u32,
            reserved: 0,
        };
        hdr.encode(&mut buf[..DefaultsHdr::WIRE_SIZE]);
        Ok(buf)
    }

    /// Strictly decodes and validates every byte, alignment, zero-pad, and CRC32C stamp.
    pub fn decode_with_status(buf: &[u8]) -> Result<Self, DefaultsStatus> {
        let Some(h) = DefaultsHdr::decode(buf) else {
            return Err(DefaultsStatus::Short);
        };
        if h.magic != SIFT_DEFAULTS_MAGIC {
            return Err(DefaultsStatus::MagicBad);
        }
        if h.version != SIFT_DEFAULTS_VERSION {
            return Err(DefaultsStatus::VersionBad);
        }
        if h.flags != 0 || h.reserved != 0 {
            return Err(DefaultsStatus::FlagsBad);
        }
        if h.nentries > SIFT_DEFAULTS_MAX_ATTNUM as u32
            || h.ndropped > SIFT_DEFAULTS_MAX_ATTNUM as u32
            || (h.values_len & 7) != 0
        {
            return Err(DefaultsStatus::CountBad);
        }
        if (h.values_len as usize) > SIFT_DEFAULTS_MAX_BYTES {
            return Err(DefaultsStatus::TooBig);
        }
        let dropped_at = DefaultsHdr::WIRE_SIZE + (h.nentries as usize) * DefaultsEnt::WIRE_SIZE;
        let dropped_bytes = (h.ndropped as usize) * 2;
        let values_at = dropped_at + rup8(dropped_bytes);
        let need = values_at + (h.values_len as usize);
        if buf.len() < need {
            return Err(DefaultsStatus::Short);
        }
        if buf.len() > need {
            return Err(DefaultsStatus::Trailing);
        }
        if crc32c(&buf[DefaultsHdr::WIRE_SIZE..]) != h.stamp {
            return Err(DefaultsStatus::CrcBad);
        }

        let vals = &buf[values_at..];
        let mut d = Self::new();
        let mut off = 0usize;
        for i in 0..(h.nentries as usize) {
            let eoff = DefaultsHdr::WIRE_SIZE + i * DefaultsEnt::WIRE_SIZE;
            let en = DefaultsEnt::decode(&buf[eoff..eoff + DefaultsEnt::WIRE_SIZE]);
            if en.reserved != 0 || (en.flags & !SIFT_DEFAULT_FLAG_NULL) != 0 {
                return Err(DefaultsStatus::FlagsBad);
            }
            if !(1..=SIFT_DEFAULTS_MAX_ATTNUM).contains(&en.attnum) {
                return Err(DefaultsStatus::AttnumBad);
            }
            if (en.off as usize) != off {
                return Err(DefaultsStatus::OrderBad);
            }
            let Some(kind) = DefaultKind::from_u8(en.kind) else {
                return Err(DefaultsStatus::KindBad);
            };
            let isnull = (en.flags & SIFT_DEFAULT_FLAG_NULL) != 0;
            let elen = en.len as usize;
            let len_ok = if isnull {
                elen == 0
            } else if kind == DefaultKind::Str {
                elen <= SIFT_DEFAULTS_MAX_VALUE
            } else {
                elen == 8
            };
            if !len_ok {
                return Err(DefaultsStatus::ValueBad);
            }
            let aligned = rup8(elen);
            if (en.off as usize) + aligned > (h.values_len as usize) {
                return Err(DefaultsStatus::CountBad);
            }
            if vals[off + elen..off + aligned].iter().any(|&b| b != 0) {
                return Err(DefaultsStatus::PaddingBad);
            }
            let dv = if isnull {
                DefaultVal::null(en.attnum, kind)
            } else {
                match kind {
                    DefaultKind::Int => DefaultVal::int(en.attnum, le::i64_at(vals, off)),
                    DefaultKind::F8 => DefaultVal::f8(en.attnum, le::f64_at(vals, off)),
                    DefaultKind::Str => {
                        DefaultVal::bytes(en.attnum, vals[off..off + elen].to_vec())
                    }
                }
            };
            let st = d.add(dv);
            if st != DefaultsStatus::Ok {
                return Err(st);
            }
            off += aligned;
        }
        if off != h.values_len as usize {
            return Err(DefaultsStatus::CountBad);
        }
        for i in 0..(h.ndropped as usize) {
            let a = le::i16_at(buf, dropped_at + i * 2);
            let st = d.add_dropped(a);
            if st != DefaultsStatus::Ok {
                return Err(st);
            }
        }
        if buf[dropped_at + dropped_bytes..values_at]
            .iter()
            .any(|&b| b != 0)
        {
            return Err(DefaultsStatus::PaddingBad);
        }
        d.stamp = h.stamp;
        Ok(d)
    }

    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        Self::decode_with_status(buf).map_err(|st| corrupt_data(st.text()))
    }

    /// Checks this part's defaults against current catalog defaults
    /// (`sift_defaults_check`), returning `Err(bad_attnum)` on mismatch.
    pub fn check_against_catalog(&self, catalog: &Self) -> Result<(), i16> {
        for e in &self.entries {
            if let Some(c) = catalog.find(e.attnum)
                && !c.val_equal(e)
            {
                return Err(e.attnum);
            }
        }
        for &a in &self.dropped {
            if !catalog.is_dropped(a) {
                return Err(a);
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Auto-Choices & Policy Advisor (`src/col/f2/choices.{h,c}`)
// ---------------------------------------------------------------------------

/// Recommended part layout and compression policy for a part write.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CodecPolicyAdvice {
    pub compress_tier: CompressTier,
    pub use_wide_layout: bool,
    pub compress_sections: bool,
    pub use_blocked_sections: bool,
    pub build_tid_hash: bool,
    pub build_point_dir: bool,
}

/// Advises layout, compression, and auxiliary index policy for a part write
/// based on level, column count, row count, and Format 2 minor version.
pub const fn advise_part_policy(
    level: u16,
    ncols: u16,
    nrows: u64,
    format_minor: u16,
    is_keyed: bool,
) -> CodecPolicyAdvice {
    let compress_tier = match level {
        0 => CompressTier::HotL0,
        1 => CompressTier::WarmL1,
        _ => CompressTier::ColdL2,
    };
    let use_wide_layout = format_minor >= 1 && level >= 1 && ncols >= SIFT_WIDE_MIN_COLS;
    let compress_sections = format_minor >= 1 && level >= 1;
    let use_blocked_sections = format_minor >= 3 && level >= 1;
    let build_tid_hash = level >= 1 && is_keyed && nrows >= crate::tid::SIFT_TID_HASH_MIN_ROWS;
    let build_point_dir = level >= 1 && nrows >= crate::point_dir::SIFT_POINT_MIN_ROWS as u64;
    CodecPolicyAdvice {
        compress_tier,
        use_wide_layout,
        compress_sections,
        use_blocked_sections,
        build_tid_hash,
        build_point_dir,
    }
}

/// One row of `sift.index_choices()` output (`choices.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PartChoiceRow {
    pub choice: &'static str,
    pub value: String,
    pub bytes: u64,
}

/// Aggregated choices summary across one or more opened parts.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PartChoicesSummary {
    pub parts: usize,
    pub rows: u64,
    pub granules: u64,
    pub hot_l0_parts: usize,
    pub warm_l1_parts: usize,
    pub cold_l2_parts: usize,
    pub wide_parts: usize,
    pub packed_parts: usize,
    pub section_rows: Vec<PartChoiceRow>,
}

const CHOICE_GROUPS: &[(&str, &[SiftSectionTag])] = &[
    ("zone_maps", &[SiftSectionTag::SecZones]),
    ("skip_index", &[SiftSectionTag::SecSkipIndex]),
    ("value_sets", &[SiftSectionTag::SecSets]),
    (
        "preaggregates",
        &[
            SiftSectionTag::SecPreagg,
            SiftSectionTag::SecPreaggSuper,
            SiftSectionTag::SecPreaggRollup,
            SiftSectionTag::SecPreaggExcept,
        ],
    ),
    (
        "sketches",
        &[SiftSectionTag::SecHll, SiftSectionTag::SecKll],
    ),
    (
        "runs_and_keys",
        &[SiftSectionTag::SecRuns, SiftSectionTag::SecKtab],
    ),
    ("point_directory", &[SiftSectionTag::SecPoint]),
    (
        "address_index",
        &[SiftSectionTag::SecTidIndex, SiftSectionTag::SecTidHash],
    ),
    ("row_pack", &[SiftSectionTag::SecRowPack]),
    ("time_strides", &[SiftSectionTag::SecGranuleTstride]),
    ("key_marks", &[SiftSectionTag::SecKeyMarks]),
    (
        "column_stats",
        &[
            SiftSectionTag::SecColStats,
            SiftSectionTag::SecMergeableStats,
        ],
    ),
    ("dictionaries", &[SiftSectionTag::SecDicts]),
    ("time_daymask", &[SiftSectionTag::SecTimeDaymask]),
    ("agg_totals", &[SiftSectionTag::SecAggTotals]),
    ("dyn_jsonb", &[SiftSectionTag::SecDynJsonb]),
];

/// Tallies layout, tiers, and auxiliary sections across a slice of opened parts
/// (`sift_f2_index_choices` core logic).
pub fn tally_part_choices(parts: &[&Part]) -> PartChoicesSummary {
    let mut sum = PartChoicesSummary::default();
    let mut sec_parts = vec![0usize; CHOICE_GROUPS.len()];
    let mut sec_bytes = vec![0u64; CHOICE_GROUPS.len()];

    for part in parts {
        sum.parts += 1;
        sum.rows += part.hdr.nrows;
        sum.granules += u64::from(part.hdr.ngranules);
        match part.hdr.level {
            0 => sum.hot_l0_parts += 1,
            1 => sum.warm_l1_parts += 1,
            _ => sum.cold_l2_parts += 1,
        }
        if part.is_wide() {
            sum.wide_parts += 1;
        }
        if part.is_packed {
            sum.packed_parts += 1;
        }
        for (idx, &(_, tags)) in CHOICE_GROUPS.iter().enumerate() {
            let mut found = false;
            for &tag in tags {
                if let Some(entry) = part.section_tag(tag) {
                    found = true;
                    sec_bytes[idx] += entry.len;
                }
            }
            if found {
                sec_parts[idx] += 1;
            }
        }
    }

    for (idx, &(name, _)) in CHOICE_GROUPS.iter().enumerate() {
        if sec_parts[idx] > 0 {
            sum.section_rows.push(PartChoiceRow {
                choice: name,
                value: format!("{} of {} parts", sec_parts[idx], sum.parts),
                bytes: sec_bytes[idx],
            });
        }
    }
    let _ = core::mem::size_of::<SiftSecDirEntry>();
    sum
}
