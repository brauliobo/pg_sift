//! Chunks written with the encoders of the storage.
use super::{COLUMNS, DOUBLE, FLAG, NUMERIC, Rng};
use sift_alloc::{BudgetClass, MemPressure};
use sift_codec::chunk::{CcKind, encode_chunk};
use sift_codec::float::{alprd_select_best, alprd_trailing_zeros};
use sift_codec::{f8_from_key, policy::CcPolicy};
use sift_f2_wire::alprd_encode::encode_alp_rd_body;
use sift_gpu::{job::Chunk, vk_types::*};
use sift_host::{Host, MemHost, RelHandle, SiftError, TrackerHandle};

/// A host that compresses as LZ4 does.
struct Lz4(MemHost);
impl Host for Lz4 {
    fn interrupt_pending(&self) -> bool {
        self.0.interrupt_pending()
    }
    fn check_interrupts_slow(&self) -> Result<(), SiftError> {
        self.0.check_interrupts_slow()
    }
    fn mem_pressure(&self, tracker: Option<TrackerHandle>, exact: bool) -> MemPressure {
        self.0.mem_pressure(tracker, exact)
    }
    fn mem_budget_bytes(&self, class: BudgetClass, parts: i32, ops: i32) -> usize {
        self.0.mem_budget_bytes(class, parts, ops)
    }
    fn pin_heap(&self) {}
    fn read_page(&self, rel: RelHandle, block: u32, to: &mut [u8; 8192]) -> Result<(), SiftError> {
        self.0.read_page(rel, block, to)
    }
    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64 {
        self.0.hash_bytes_ext(data, seed)
    }
    fn hash_u32_ext(&self, key: u32, seed: u64) -> u64 {
        self.0.hash_u32_ext(key, seed)
    }
    fn lz4_compress(&self, from: &[u8], to: &mut [u8]) -> Result<usize, SiftError> {
        let block = lz4_block(from);
        let room = to.get_mut(..block.len()).ok_or_else(|| SiftError::invariant("no room for the block"))?;
        room.copy_from_slice(&block);
        Ok(block.len())
    }
    fn lz4_decompress(&self, from: &[u8], to: &mut [u8]) -> Result<(), SiftError> {
        self.0.lz4_decompress(from, to)
    }
    fn zstd_compress(&self, from: &[u8], level: i32, to: &mut [u8]) -> Result<usize, SiftError> {
        self.0.zstd_compress(from, level, to)
    }
    fn zstd_decompress(&self, from: &[u8], to: &mut [u8]) -> Result<(), SiftError> {
        self.0.zstd_decompress(from, to)
    }
    fn log(&self, level: u8, message: &str) {
        self.0.log(level, message);
    }
}
fn put_length(out: &mut Vec<u8>, mut rest: usize) {
    while rest >= 255 {
        out.push(255);
        rest -= 255;
    }
    out.push(rest as u8);
}
fn put_sequence(out: &mut Vec<u8>, literals: &[u8], back: Option<(usize, usize)>) {
    let matched = back.map_or(0, |(_, length)| length - 4);
    out.push((literals.len().min(15) << 4 | matched.min(15)) as u8);
    if literals.len() >= 15 {
        put_length(out, literals.len() - 15);
    }
    out.extend_from_slice(literals);
    if let Some((distance, _)) = back {
        out.extend_from_slice(&(distance as u16).to_le_bytes());
        if matched >= 15 {
            put_length(out, matched - 15);
        }
    }
}
/// `from` as a block of LZ4, each match the last place with the same four bytes.
fn lz4_block(from: &[u8]) -> Vec<u8> {
    let mut last = std::collections::HashMap::<&[u8], usize>::new();
    let (mut out, mut start, mut at) = (Vec::new(), 0, 0);
    while at + 12 < from.len() {
        let seen = last.insert(&from[at..at + 4], at).filter(|seen| at - seen < 65_536);
        let Some(seen) = seen else {
            at += 1;
            continue;
        };
        let most = from.len() - 5 - at;
        let length = (0..most).take_while(|&i| from[seen + i] == from[at + i]).count();
        put_sequence(&mut out, &from[start..at], Some((at - seen, length)));
        at += length;
        start = at;
    }
    put_sequence(&mut out, &from[start..], None);
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Nulls {
    /// A bitmap when there are any.
    Bitmap,
    /// The list of the NULL rows, or of the others.
    Nulls,
    Values,
}
#[derive(Clone, Copy, Debug)]
pub struct Encoding {
    /// How the codec writes the integers and the doubles it takes.
    pub policy: &'static str,
    pub enc: u32,
    pub nulls: Nulls,
    /// The whole chunk is an LZ4 block.
    pub is_packed: bool,
    /// A column of one value is only the base of the chunk.
    pub is_base_only: bool,
}
impl Encoding {
    pub const fn new(policy: &'static str, enc: u32) -> Self {
        Self { policy, enc, nulls: Nulls::Bitmap, is_packed: false, is_base_only: false }
    }
    pub const fn nulls(self, nulls: Nulls) -> Self {
        Self { nulls, ..self }
    }
    pub const fn packed(self) -> Self {
        Self { is_packed: true, ..self }
    }
    /// One of those that the storage has for a column of `super::base`; each other column is one of integers.
    pub fn any(rng: &mut Rng, column: usize) -> Self {
        const INTEGERS: [Encoding; 7] = [
            Encoding::new("for", SIFT_VK_ENC_INT_FOR),
            Encoding::new("delta", SIFT_VK_ENC_INT_DELTA),
            Encoding::new("rle", SIFT_VK_ENC_RLE),
            Encoding::new("dict", SIFT_VK_ENC_DICT_CODE),
            Encoding::new("rle+for", SIFT_VK_ENC_RLE),
            Encoding::new("for+lz4", SIFT_VK_ENC_INT_FOR),
            Encoding::new("delta+for", SIFT_VK_ENC_INT_DELTA),
        ];
        const DOUBLES: [Encoding; 2] =
            [Encoding::new("alp", SIFT_VK_ENC_ALP), Encoding::new("", SIFT_VK_ENC_FLOAT_RAW)];
        const NUMERICS: [Encoding; 2] =
            [Encoding::new("for", SIFT_VK_ENC_NUM64), Encoding::new("scale+for", SIFT_VK_ENC_NUM64)];
        debug_assert!(column < COLUMNS);
        let choices: &[Self] = match column {
            DOUBLE => &DOUBLES,
            FLAG => &[Self::new("", SIFT_VK_ENC_BOOL_BITS)],
            NUMERIC => &NUMERICS,
            _ => &INTEGERS,
        };
        Self { is_packed: rng.one_in(4), ..choices[rng.below(choices.len())] }
    }
    /// What the values are, without what says which rows have one.
    fn body(&self, values: &[i64]) -> Vec<u8> {
        let doubles = || values.iter().map(|&key| f8_from_key(key));
        let mut body = match self.enc {
            SIFT_VK_ENC_INT_CONST => {
                assert!(values.iter().all(|value| *value == values[0]), "one value");
                values[0].to_le_bytes().to_vec()
            }
            SIFT_VK_ENC_BOOL_BITS => bits(values.iter().map(|value| *value != 0)),
            SIFT_VK_ENC_FLOAT_RAW => doubles().flat_map(f64::to_le_bytes).collect(),
            SIFT_VK_ENC_ALP_RD => {
                let doubles: Vec<f64> = doubles().collect();
                let zeros = alprd_trailing_zeros(&doubles);
                let best = alprd_select_best(&doubles, zeros).expect("doubles that split");
                encode_alp_rd_body(&doubles, best.lb.into(), zeros.into(), &best.dict, best.n_dict)
            }
            _ => self.coded(values),
        };
        body.resize(body.len().next_multiple_of(8), 0);
        body
    }
    fn coded(&self, values: &[i64]) -> Vec<u8> {
        let kind = if self.enc == SIFT_VK_ENC_ALP { CcKind::F8 } else { CcKind::Int };
        let policy = CcPolicy::parse(self.policy).expect("a policy");
        let mut blob = Vec::new();
        encode_chunk(&mut blob, kind, values, None, &policy, &Lz4(MemHost::default())).expect("an encoded chunk");
        let scale = 2u64.to_le_bytes();
        let head = if self.enc == SIFT_VK_ENC_NUM64 { &scale[..] } else { &[] };
        [head, &(blob.len() as u64).to_le_bytes(), &blob].concat()
    }
}
fn bits(set: impl Iterator<Item = bool>) -> Vec<u8> {
    let set: Vec<bool> = set.collect();
    let mut bytes: Vec<u8> =
        set.chunks(8).map(|byte| byte.iter().rev().fold(0, |all, &bit| all << 1 | u8::from(bit))).collect();
    bytes.resize(bytes.len().next_multiple_of(8), 0);
    bytes
}
fn listed(rows: impl Iterator<Item = usize>) -> Vec<u8> {
    let rows: Vec<u16> = rows.map(|row| row as u16).collect();
    let mut bytes: Vec<u8> = [rows.len() as u16].iter().chain(&rows).flat_map(|row| row.to_le_bytes()).collect();
    bytes.resize(bytes.len().next_multiple_of(8), 0);
    bytes
}

/// A chunk and its bytes.
pub struct StoredChunk {
    about: Chunk<'static>,
    bytes: Vec<u8>,
}
impl StoredChunk {
    pub fn new(key: SiftVkKey, column: &[Option<i64>], encoding: Encoding) -> Self {
        let values: Vec<i64> = column.iter().copied().flatten().collect();
        let nulls = column.len() - values.len();
        let rows = |is_null: bool| (0..column.len()).filter(move |&row| column[row].is_none() == is_null);
        let (mut flags, valid) = match encoding.nulls {
            _ if values.is_empty() => (SIFT_VK_CF_ALL_NULL, Vec::new()),
            _ if nulls == 0 => (SIFT_VK_CF_ALL_VALID, Vec::new()),
            Nulls::Bitmap => (0, bits(column.iter().map(Option::is_some))),
            Nulls::Nulls => (SIFT_VK_CF_NULL_SPARSE, listed(rows(true))),
            Nulls::Values => (SIFT_VK_CF_NONNULL_SPARSE, listed(rows(false))),
        };
        let body = if values.is_empty() { Vec::new() } else { encoding.body(&values) };
        let vlen = valid.len() as u32;
        let raw = [valid, body].concat();
        let (rawlen, mut bytes) = (raw.len() as u32, raw);
        if encoding.is_packed && rawlen > 0 {
            flags |= SIFT_VK_CF_LZ4;
            bytes = [&1u32.to_le_bytes()[..], &rawlen.to_le_bytes(), &lz4_block(&bytes)].concat();
        }
        let is_float = matches!(encoding.enc, SIFT_VK_ENC_ALP | SIFT_VK_ENC_ALP_RD | SIFT_VK_ENC_FLOAT_RAW);
        let (low, high) = (values.iter().min().copied().unwrap_or(0), values.iter().max().copied().unwrap_or(0));
        let w = match high.wrapping_sub(low) as u64 {
            _ if values.is_empty() => 0,
            _ if is_float => 8,
            0 if encoding.is_base_only => 0,
            0..=0xFF => 1,
            0x100..=0xFFFF => 2,
            0x1_0000..=0xFFFF_FFFF => 4,
            _ => 8,
        };
        let about = Chunk {
            key,
            bytes: None,
            enc: if values.is_empty() { SIFT_VK_ENC_ALL_NULL } else { encoding.enc },
            flags,
            nrows: column.len() as u32,
            nnonnull: values.len() as u32,
            vlen,
            rawlen,
            w,
            base: if is_float { 0 } else { low },
        };
        Self { about, bytes }
    }
    pub fn chunk(&self) -> Chunk<'_> {
        Chunk { bytes: Some(&self.bytes), ..self.about }
    }
}
