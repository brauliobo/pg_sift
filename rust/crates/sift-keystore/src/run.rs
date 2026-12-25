#![forbid(unsafe_code)]

//! Epoch-based `SIFT_SEG_VALRUN` storage, string interning, adjacent run merging,
//! and journal word→code resolution over `sift_f1_store::dir_substrate` only.
//!
//! Mirrors `src/col/keystore/run.c` (zero `tomb` imports!).

use sift_abi::align::align4;
use sift_codec::{CcPolicy, decode_strs, encode_strs};
use sift_f1_store::dir_substrate::dirchain::{ChainBelowMode, ChainCaps};
use sift_f1_store::dir_substrate::store::{
    StreamReader, StreamWriter, init_store, publish_dir, read_dir, read_meta, read_seghdr,
    reserve_gen, verify_store, write_seghdr,
};
use sift_f1_store::dir_substrate::wire::{
    SIFT_FORMAT_MINOR_BASE, SiftMetaPage, SiftSegEntry, SiftSegHeader, SiftSegKind, WireCursor,
};
use sift_host::{BlockNo, CommitProof, ExtentRange, Host, RelHandle, SiftError};

use crate::view::{KeystoreView, RunDict};
use crate::{
    SIFT_KEYSTORE_FORMAT_MINOR, SIFT_KEYSTORE_MAX_CODES, SIFT_KEYSTORE_MAX_KEY_BYTES,
    SIFT_KEYSTORE_META_FLAG, VRUN_MAGIC, VRUN_MAX_BYTES, VRUN_MERGE_ABOVE, VRUN_MERGE_WIDTH,
};

/// Wire form header matching `DICT_LOOKUP | DICT_PERM_PACKED` in `col/f1/dict/serialize.c`.
const VRUN_DICT_FORM: u32 = 2 | 0x20;
const VRUN_HEAD_SIZE: usize = 32;

/// 32-byte `VRunHead` preceding the serialized run dictionary inside a `VALRUN` stream.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VRunHead {
    pub magic: u32,
    pub version: u32,
    pub epoch: u64,
    pub base: u64,
    pub n: u32,
    pub pad: u32,
}

impl VRunHead {
    pub const WIRE_SIZE: usize = VRUN_HEAD_SIZE;

    pub fn new(epoch: u64, base: u64, n: u32) -> Self {
        Self {
            magic: VRUN_MAGIC,
            version: 1,
            epoch,
            base,
            n,
            pad: 0,
        }
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.epoch.to_le_bytes());
        out.extend_from_slice(&self.base.to_le_bytes());
        out.extend_from_slice(&self.n.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(SiftError::CorruptOtherData {
                msg: "scope key store VRunHead truncated".to_owned(),
                detail: String::new(),
            });
        }
        let mut c = WireCursor::new(bytes);
        let magic = c.read_u32()?;
        let version = c.read_u32()?;
        let epoch = c.read_u64()?;
        let base = c.read_u64()?;
        let n = c.read_u32()?;
        let pad = c.read_u32()?;
        if magic != VRUN_MAGIC || version != 1 {
            return Err(SiftError::CorruptOtherData {
                msg: format!("invalid VRunHead magic=0x{magic:08x} version={version}"),
                detail: String::new(),
            });
        }
        Ok(Self {
            magic,
            version,
            epoch,
            base,
            n,
            pad,
        })
    }
}

/// Serializes a `RunDict` into `DICT_LOOKUP | DICT_PERM_PACKED` wire format using `sift-codec`.
fn encode_vrun_dict<H: Host>(
    host: &H,
    dict: &RunDict,
    policy: CcPolicy,
) -> Result<Vec<u8>, SiftError> {
    let n = dict.len() as u32;
    let bits = perm_bits(n);
    let pbytes = perm_bytes(n, bits);
    let mut strs_blob = Vec::new();
    encode_strs(
        &mut strs_blob,
        &dict.offsets,
        &dict.bytes,
        &policy,
        None,
        host,
    )?;

    let mut out = Vec::with_capacity(16 + pbytes + strs_blob.len());
    out.extend_from_slice(&VRUN_DICT_FORM.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&(strs_blob.len() as u32).to_le_bytes());
    out.extend_from_slice(&(dict.bytes.len() as u32).to_le_bytes());
    let perm_start = out.len();
    out.resize(perm_start + pbytes, 0);
    for (i, &code) in dict.sorted.iter().enumerate() {
        put_bits_le(
            &mut out[perm_start..],
            i * bits as usize,
            u64::from(code),
            bits as usize,
        );
    }
    out.extend_from_slice(&strs_blob);
    Ok(out)
}

/// Decodes a `DICT_LOOKUP | DICT_PERM_PACKED` payload into a [`RunDict`].
fn decode_vrun_dict<H: Host>(host: &H, data: &[u8]) -> Result<RunDict, SiftError> {
    if data.len() < 16 {
        return Err(SiftError::CorruptOtherData {
            msg: "VRun dictionary payload truncated".to_owned(),
            detail: String::new(),
        });
    }
    let mut c = WireCursor::new(data);
    let form = c.read_u32()?;
    let n = c.read_u32()?;
    let strs_len = c.read_u32()? as usize;
    let raw_bytes = c.read_u32()? as usize;
    if form != VRUN_DICT_FORM {
        return Err(SiftError::CorruptOtherData {
            msg: format!("unexpected VRun dictionary form 0x{form:x}"),
            detail: String::new(),
        });
    }
    let bits = perm_bits(n);
    let pbytes = perm_bytes(n, bits);
    let perm_raw = c.read_bytes(pbytes)?;
    let mut sorted = Vec::with_capacity(n as usize);
    for i in 0..n as usize {
        let code = get_bits_le(perm_raw, i * bits as usize, bits as usize) as u32;
        if code >= n {
            return Err(SiftError::CorruptOtherData {
                msg: format!("VRun permutation code {code} >= {n}"),
                detail: String::new(),
            });
        }
        sorted.push(code);
    }
    let strs_blob = c.read_bytes(strs_len)?;
    let (offsets, bytes) = decode_strs(strs_blob, n, host)?;
    if bytes.len() != raw_bytes {
        return Err(SiftError::CorruptOtherData {
            msg: format!(
                "VRun dictionary decoded {} bytes != header {raw_bytes}",
                bytes.len()
            ),
            detail: String::new(),
        });
    }
    Ok(RunDict::from_parts(offsets, bytes, Some(sorted)))
}

#[inline]
const fn perm_bits(n: u32) -> u32 {
    let mut b = 1u32;
    while (1u64 << b) < n as u64 {
        b += 1;
    }
    b
}

#[inline]
const fn perm_bytes(n: u32, bits: u32) -> usize {
    align4(((n as usize) * (bits as usize)).div_ceil(8))
}

fn put_bits_le(dst: &mut [u8], bitpos: usize, val: u64, width: usize) {
    for b in 0..width {
        if ((val >> b) & 1) != 0 {
            let pos = bitpos + b;
            dst[pos / 8] |= 1u8 << (pos % 8);
        }
    }
}

fn get_bits_le(src: &[u8], bitpos: usize, width: usize) -> u64 {
    let mut out = 0u64;
    for b in 0..width {
        let pos = bitpos + b;
        if ((src[pos / 8] >> (pos % 8)) & 1) != 0 {
            out |= 1u64 << b;
        }
    }
    out
}

#[inline]
const fn vrun_est_bytes(n: u64, str_bytes: u64) -> u64 {
    (VRUN_HEAD_SIZE as u64) + 32 + str_bytes + n * 8
}

/// Initializes a new `sift_values` store (Block 0 metapage with `SIFT_KEYSTORE_META_FLAG` + Block 1 directory).
pub fn init_keystore_store<H: Host>(host: &H, rel: RelHandle) -> Result<CommitProof, SiftError> {
    let meta = SiftMetaPage {
        format_minor: SIFT_FORMAT_MINOR_BASE,
        flags: SIFT_KEYSTORE_META_FLAG,
        ..SiftMetaPage::default()
    };
    init_store(host, rel, &meta)
}

/// Outcome of [`Keystore::intern`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InternResult {
    /// Assigned code for every input key (`len == batch.len()`).
    pub codes: Vec<u32>,
    /// Number of newly appended distinct keys.
    pub appended: u32,
    /// Number of adjacent runs merged after appending (0 if no merge ran).
    pub merged_runs: usize,
    /// Retired extents from merged runs (caller recycles to freelist).
    pub retired_extents: Vec<ExtentRange>,
}

/// Result of [`Keystore::word_codes`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WordCodeMatches {
    pub codes: Vec<i64>,
    pub all_matched: bool,
    pub within_limit: bool,
}

/// Epoch-scoped `sift_values` key store handle over any `Host` (`SiftKeyStore`).
#[derive(Debug)]
pub struct Keystore<'a, H: Host> {
    host: &'a H,
    rel: RelHandle,
    pub view: KeystoreView,
    pub merge_above: usize,
    pub max_run_bytes: u64,
    pub hash_bits: u32,
}

impl<'a, H: Host> Keystore<'a, H> {
    /// Opens the key store for `epoch` (default epoch `0`).
    pub fn open(host: &'a H, rel: RelHandle, store_oid: u32, epoch: u64) -> Self {
        Self {
            host,
            rel,
            view: KeystoreView::new(store_oid, store_oid, epoch),
            merge_above: VRUN_MERGE_ABOVE,
            max_run_bytes: VRUN_MAX_BYTES,
            hash_bits: 0,
        }
    }

    /// Refreshes the cached run list from Block 0/1 when the directory version changed.
    pub fn refresh(&mut self) -> Result<(), SiftError> {
        let snap = read_dir(self.host, self.rel, None)?;
        if (snap.meta.flags & SIFT_KEYSTORE_META_FLAG) == 0 {
            return Err(SiftError::CorruptOtherData {
                msg: "relation metapage lacks SIFT_KEYSTORE_META_FLAG".to_owned(),
                detail: String::new(),
            });
        }
        if self.view.dir_version != snap.version || self.view.runs.is_empty() {
            let runs: Vec<SiftSegEntry> = snap
                .segs
                .into_iter()
                .filter(|s| {
                    s.kind == SiftSegKind::ValRun as u8
                        && u64::from(s.reserved) == self.view.epoch
                        && s.ndocs > 0
                })
                .collect();
            self.view.set_runs(snap.version, runs)?;
        }
        Ok(())
    }

    fn load_run_entry(&mut self, entry: &SiftSegEntry) -> Result<RunDict, SiftError> {
        let key = self.view.run_key(entry.generation);
        if let Some(cached) = self.view.get_cached(key) {
            return Ok(cached.clone());
        }
        if entry.bytes < (VRUN_HEAD_SIZE + 16) as u64 {
            return Err(SiftError::CorruptOtherData {
                msg: "scope key store run shorter than VRunHead".to_owned(),
                detail: String::new(),
            });
        }
        let hdr = read_seghdr(self.host, self.rel, entry)?;
        let mut sr = StreamReader::new(self.host, self.rel, hdr.extents, entry.generation);
        let raw = sr.read_vec(0, entry.bytes as usize)?;
        let vhead = VRunHead::decode(&raw)?;
        if vhead.epoch != self.view.epoch
            || vhead.base != entry.sum_dl
            || u64::from(vhead.n) != entry.ndocs
        {
            return Err(SiftError::CorruptOtherData {
                msg: "scope key store VRunHead does not match directory entry".to_owned(),
                detail: String::new(),
            });
        }
        let dict = decode_vrun_dict(self.host, &raw[VRUN_HEAD_SIZE..])?;
        if dict.len() as u32 != vhead.n {
            return Err(SiftError::CorruptOtherData {
                msg: "scope key store run dictionary count mismatch".to_owned(),
                detail: String::new(),
            });
        }
        self.view.insert_cached(key, dict.clone());
        Ok(dict)
    }

    /// Looks up the assigned code for `s` across cached/stored runs (`sift_keystore_find_code`).
    pub fn find_code(&mut self, s: &[u8]) -> Result<Option<u32>, SiftError> {
        if self.view.dir_version == 0 {
            self.refresh()?;
        }
        let runs = self.view.runs.clone();
        for entry in runs.iter().rev() {
            let dict = self.load_run_entry(entry)?;
            if let Some(local) = dict.find_ordered(s) {
                return Ok(Some((entry.sum_dl as u32) + local));
            }
        }
        Ok(None)
    }

    /// Resolves `code` back to its byte string (`sift_keystore_string`).
    pub fn string_of(&mut self, code: u32) -> Result<Vec<u8>, SiftError> {
        if u64::from(code) >= self.view.total_codes {
            self.refresh()?;
        }
        let Some(run_idx) = self.view.run_at(u64::from(code)) else {
            return Err(SiftError::CorruptOtherData {
                msg: format!(
                    "scope key store code {code} past total codes {}",
                    self.view.total_codes
                ),
                detail: String::new(),
            });
        };
        let entry = self.view.runs[run_idx];
        let dict = self.load_run_entry(&entry)?;
        let local = (u64::from(code) - entry.sum_dl) as u32;
        dict.get(local)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| SiftError::CorruptOtherData {
                msg: format!("scope key store local code {local} missing in run"),
                detail: String::new(),
            })
    }

    /// Resolves journal member hashes (`words`) to all matching codes (`sift_keystore_word_codes`).
    pub fn word_codes(
        &mut self,
        words: &[i64],
        limit: usize,
    ) -> Result<WordCodeMatches, SiftError> {
        if self.view.dir_version == 0 {
            self.refresh()?;
        }
        let mut matched = vec![false; words.len()];
        let mut hits = 0usize;
        let mut out = Vec::new();
        let mut within_limit = true;
        let runs = self.view.runs.clone();
        let hash_bits = self.hash_bits;

        for entry in &runs {
            if !within_limit || words.is_empty() {
                break;
            }
            let key = self.view.run_key(entry.generation);
            let _ = self.load_run_entry(entry)?;
            let mut local_hits = Vec::new();
            for (j, &w) in words.iter().enumerate() {
                local_hits.clear();
                if let Some(dict) = self.view.get_cached(key) {
                    dict.probe_word(w as u64, hash_bits, &mut local_hits);
                }
                for &lc in &local_hits {
                    if out.len() >= limit {
                        within_limit = false;
                        break;
                    }
                    out.push((entry.sum_dl + u64::from(lc)) as i64);
                    if !matched[j] {
                        matched[j] = true;
                        hits += 1;
                    }
                }
                if !within_limit {
                    break;
                }
            }
        }
        Ok(WordCodeMatches {
            codes: out,
            all_matched: hits == words.len(),
            within_limit,
        })
    }

    /// Interns `batch` into the epoch's append-only code space (`sift_keystore_intern`),
    /// appending bounded runs for unseen keys and merging adjacent runs once above `merge_above`.
    pub fn intern<A>(
        &mut self,
        batch: &[&[u8]],
        policy: CcPolicy,
        mut alloc_block: A,
    ) -> Result<InternResult, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        self.refresh()?;
        if batch.is_empty() {
            return Ok(InternResult::default());
        }
        let mut codes = vec![u32::MAX; batch.len()];
        let mut missing = batch.len();

        // Map existing codes newest-run first.
        let existing_runs = self.view.runs.clone();
        for entry in existing_runs.iter().rev() {
            if missing == 0 {
                break;
            }
            let dict = self.load_run_entry(entry)?;
            for (i, s) in batch.iter().enumerate() {
                if codes[i] != u32::MAX {
                    continue;
                }
                if let Some(local) = dict.find_ordered(s) {
                    codes[i] = (entry.sum_dl as u32) + local;
                    missing -= 1;
                }
            }
        }
        if missing == 0 {
            return Ok(InternResult {
                codes,
                appended: 0,
                merged_runs: 0,
                retired_extents: Vec::new(),
            });
        }

        // Deduplicate missing keys in arrival order and enforce key length / code ceiling.
        let base_lo = self.view.total_codes;
        let mut fresh: Vec<&[u8]> = Vec::with_capacity(missing);
        let mut fresh_map: std::collections::HashMap<&[u8], u32> =
            std::collections::HashMap::with_capacity(missing);
        for (i, &s) in batch.iter().enumerate() {
            if codes[i] != u32::MAX {
                continue;
            }
            if s.len() > SIFT_KEYSTORE_MAX_KEY_BYTES {
                return Err(SiftError::limit(
                    format!(
                        "a scope key of {} bytes is longer than the {SIFT_KEYSTORE_MAX_KEY_BYTES} bytes a scope key store holds",
                        s.len()
                    ),
                    "Use a shorter key, or a key column of an integer type.",
                ));
            }
            let offset = if let Some(&existing_off) = fresh_map.get(s) {
                existing_off
            } else {
                let off = fresh.len() as u32;
                fresh.push(s);
                fresh_map.insert(s, off);
                off
            };
            codes[i] = (base_lo as u32) + offset;
        }
        let appended = fresh.len() as u32;
        if base_lo + u64::from(appended) > SIFT_KEYSTORE_MAX_CODES {
            return Err(SiftError::limit(
                format!("scope key store cannot hold more than {SIFT_KEYSTORE_MAX_CODES} keys"),
                "Use an integer key column or partition the scope.",
            ));
        }

        // Emit one or more bounded runs (`<= max_run_bytes`).
        let mut pos = 0usize;
        while pos < fresh.len() {
            let mut cnt = 0usize;
            let mut str_bytes = 0u64;
            while pos + cnt < fresh.len() {
                let len = fresh[pos + cnt].len() as u64;
                if cnt > 0 && vrun_est_bytes((cnt + 1) as u64, str_bytes + len) > self.max_run_bytes
                {
                    break;
                }
                str_bytes += len;
                cnt += 1;
            }
            let lo = base_lo + pos as u64;
            let _ = self.write_and_publish_run(
                &fresh[pos..pos + cnt],
                lo,
                policy,
                &[],
                &mut alloc_block,
            )?;
            pos += cnt;
        }
        self.refresh()?;

        let (merged_runs, retired_extents) = self.maybe_merge_runs(policy, &mut alloc_block)?;
        Ok(InternResult {
            codes,
            appended,
            merged_runs,
            retired_extents,
        })
    }

    /// Merges the smallest adjacent window (`2..=VRUN_MERGE_WIDTH`) when run count exceeds `merge_above`.
    pub fn maybe_merge_runs<A>(
        &mut self,
        policy: CcPolicy,
        alloc_block: &mut A,
    ) -> Result<(usize, Vec<ExtentRange>), SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        self.refresh()?;
        let n = self.view.runs.len();
        if n <= self.merge_above {
            return Ok((0, Vec::new()));
        }
        let runs = self.view.runs.clone();
        for width in (2..=VRUN_MERGE_WIDTH).rev() {
            if width > n {
                continue;
            }
            let mut best: Option<(usize, u64, u32)> = None;
            for i in 0..=n - width {
                let bytes: u64 = runs[i..i + width].iter().map(|r| r.bytes).sum();
                if bytes > self.max_run_bytes || best.is_some_and(|(_, bb, _)| bytes >= bb) {
                    continue;
                }
                let lo = runs[i].sum_dl;
                let total_n = runs[i + width - 1].sum_dl + runs[i + width - 1].ndocs - lo;
                let mut raw = 0u64;
                for r in &runs[i..i + width] {
                    raw += self.load_run_entry(r)?.str_bytes() as u64;
                }
                if vrun_est_bytes(total_n, raw) > self.max_run_bytes {
                    continue;
                }
                best = Some((i, bytes, total_n as u32));
            }
            if let Some((best_i, _, _)) = best {
                let window = &runs[best_i..best_i + width];
                let lo = window[0].sum_dl;
                let mut all_strings: Vec<Vec<u8>> = Vec::new();
                for r in window {
                    let dict = self.load_run_entry(r)?;
                    for c in 0..dict.len() as u32 {
                        all_strings.push(dict.get(c).unwrap_or(&[]).to_vec());
                    }
                }
                let refs: Vec<&[u8]> = all_strings.iter().map(Vec::as_slice).collect();
                let retired = self.write_and_publish_run(&refs, lo, policy, window, alloc_block)?;
                self.refresh()?;
                return Ok((width, retired));
            }
        }
        Ok((0, Vec::new()))
    }

    fn write_and_publish_run<A>(
        &mut self,
        strings: &[&[u8]],
        base_code: u64,
        policy: CcPolicy,
        replaced: &[SiftSegEntry],
        alloc_block: &mut A,
    ) -> Result<Vec<ExtentRange>, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        if strings.is_empty() {
            return Err(SiftError::Invariant {
                msg: format!("attempted to write empty keystore run at code {base_code}"),
            });
        }
        let dict = RunDict::from_slices(strings);
        let dict_bytes = encode_vrun_dict(self.host, &dict, policy)?;
        let vhead = VRunHead::new(self.view.epoch, base_code, strings.len() as u32);
        let mut payload = Vec::with_capacity(VRUN_HEAD_SIZE + dict_bytes.len());
        vhead.encode(&mut payload);
        payload.extend_from_slice(&dict_bytes);

        let generation = reserve_gen(self.host, self.rel)?;
        let mut sw = StreamWriter::new(self.host, self.rel, generation, &mut *alloc_block);
        sw.write(&payload)?;
        let extents = sw.finish()?;

        let hdr_blk = alloc_block()?;
        let seghdr = SiftSegHeader {
            generation,
            ndocs: strings.len() as u64,
            extents: extents.clone(),
            ..SiftSegHeader::default()
        };
        let _proof = write_seghdr(self.host, self.rel, hdr_blk, &seghdr)?;

        let new_entry = SiftSegEntry {
            generation,
            kind: SiftSegKind::ValRun as u8,
            format: SIFT_KEYSTORE_FORMAT_MINOR,
            flags: 0,
            header_blk: hdr_blk.as_u32(),
            sb_lo: 0,
            sb_hi: 0,
            reserved: self.view.epoch as u32,
            pad: 0,
            ndocs: strings.len() as u64,
            sum_dl: base_code,
            bytes: payload.len() as u64,
        };

        // Collect extents of replaced runs so caller can recycle them.
        let mut retired = Vec::new();
        for old in replaced {
            let ohdr = read_seghdr(self.host, self.rel, old)?;
            retired.extend(ohdr.extents);
            retired.push(ExtentRange::single(BlockNo::new(old.header_blk))?);
        }

        let cur = read_dir(self.host, self.rel, None)?;
        let mut new_segs: Vec<SiftSegEntry> = cur
            .segs
            .into_iter()
            .filter(|s| !replaced.iter().any(|old| old.generation == s.generation))
            .collect();
        new_segs.push(new_entry);

        let mut new_meta = read_meta(self.host, self.rel)?;
        new_meta.next_gen = new_meta.next_gen.max(generation + 1);
        let mut max_blk = new_meta.high_water;
        max_blk = max_blk.max(hdr_blk.as_u32() + 1);
        for e in &extents {
            max_blk = max_blk.max(e.end_raw());
        }
        new_meta.high_water = max_blk;

        let _pub_res = publish_dir(
            self.host,
            self.rel,
            &mut new_meta,
            &new_segs,
            &[],
            ChainCaps::default(),
            0,
            ChainBelowMode::Defer,
            |_| Ok(Some(alloc_block()?)),
        )?;
        Ok(retired)
    }

    /// Structurally verifies Block 0/1, extents, and every `VRUN` header & dictionary for this epoch.
    pub fn verify(&mut self) -> Result<u64, SiftError> {
        let _ = verify_store(self.host, self.rel)?;
        self.view.clear_cache();
        self.view.dir_version = 0;
        self.refresh()?;
        let runs = self.view.runs.clone();
        for r in &runs {
            let _ = self.load_run_entry(r)?;
        }
        Ok(self.view.total_codes)
    }
}
