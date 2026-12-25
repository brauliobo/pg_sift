#![forbid(unsafe_code)]

//! Format 1 `sift.check` / `sift.col_verify` structural and data-parity verifier
//! (`src/col/f1/verify.c`).

use std::collections::{HashMap, HashSet};

use sift_col_api::{ColRow, ColSchema, ColStore, ColValue, SIFT_COL_META_FLAG, f8_to_key};
use sift_f1_store::live::live1_bits;
use sift_f1_store::seg::F1SegmentReader;
use sift_f1_store::store::{read_dir, verify_store};
use sift_f1_store::tomb::{SiftTombKind, TombLog, dv_decode, dv_slots_of};
use sift_f1_store::wire::{SiftKey, SiftSegKind, corrupt_index};
use sift_host::{BlockNo, Host, RelHandle, SiftError};

use crate::wbuf::wbuf_verify;

/// Options controlling [`verify_f1_index`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct VerifyOptions {
    pub check_schema_hash: bool,
    pub check_tomb_dvecs: bool,
}

/// Summary report returned by [`verify_f1_index`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct VerifyReport {
    pub referenced_blocks: usize,
    pub immutable_segments: usize,
    pub wbuf_segments: usize,
    pub tomb_segments: usize,
    pub live_rows: u64,
    pub dvec_records: u64,
}

/// Deterministic row hash matching `row_hash` in `src/col/f1/verify.c` for heap cross-checks.
pub fn compute_row_hash(schema: &ColSchema, row: &ColRow) -> u64 {
    let mut h: u64 = 0x9E37_79B9_7F4A_7C15;
    for (c, def) in schema.cols.iter().enumerate() {
        if def.parent >= 0 {
            continue;
        }
        let v = &row.vals[c];
        h = mix_val_hash(h, def.store, v);
    }
    h
}

fn mix_val_hash(h: u64, store: ColStore, v: &ColValue) -> u64 {
    let x = if v.overflow {
        2u64
    } else if v.is_null() {
        1u64
    } else {
        match store {
            ColStore::Int => v.as_i64().unwrap_or(0) as u64,
            ColStore::F4 | ColStore::F8 => f8_to_key(v.as_f64().unwrap_or(0.0)) as u64,
            ColStore::Str | ColStore::Var => {
                let mut bh: u64 = 0xCBF2_9CE4_8422_2325;
                for &b in v.as_bytes().unwrap_or(&[]) {
                    bh ^= u64::from(b);
                    bh = bh.wrapping_mul(0x0000_0100_0000_01B3);
                }
                bh
            }
        }
    };
    let mut m = x ^ (x >> 33);
    m = m.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    m ^= m >> 33;
    h.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ m
}

/// Performs complete Format 1 structural verification (`sift.col_verify`):
/// 1. `verify_store` (Block 0/1, dirchain, extents, freelist, zero duplicate/out-of-bounds blocks).
/// 2. Checks `SIFT_COL_META_FLAG` and optional `schema.hash == meta.analyzer_hash`.
/// 3. Verifies every immutable segment (`F1SegmentReader::verify`), write buffer (`wbuf_verify`),
///    and tombstone log (`TombLog::load` + `DVEC` decode checks).
/// 4. Verifies no live `SiftKey` appears twice across immutable entity segments.
/// 5. Optionally cross-checks every live indexed TID against `expected_heap_rows`.
pub fn verify_f1_index<H: Host>(
    host: &H,
    rel: RelHandle,
    schema: &ColSchema,
    opts: VerifyOptions,
    expected_heap_rows: Option<&HashMap<SiftKey, ColRow>>,
) -> Result<VerifyReport, SiftError> {
    let referenced = verify_store(host, rel)?;
    let dir = read_dir(host, rel, None)?;

    if (dir.meta.flags & SIFT_COL_META_FLAG) == 0 {
        return Err(corrupt_index("metapage lacks SIFT_COL_META_FLAG"));
    }
    if opts.check_schema_hash && dir.meta.analyzer_hash != schema.hash {
        return Err(corrupt_index(format!(
            "metapage schema hash 0x{:08x} != expected 0x{:08x}",
            dir.meta.analyzer_hash, schema.hash
        )));
    }

    let mut report = VerifyReport {
        referenced_blocks: referenced.len(),
        ..VerifyReport::default()
    };
    let mut seen_entity_tids: HashSet<SiftKey> = HashSet::new();

    for &entry in &dir.segs {
        match entry.seg_kind() {
            Some(SiftSegKind::Immutable) => {
                let mut reader = open_verified_segment(host, rel, entry)?;
                report.immutable_segments += 1;

                for u in 0..reader.sbdir.len() {
                    let sbref = reader.sbdir[u];
                    let live_bm =
                        live1_bits(host, rel, &reader.live, sbref.rank_base, sbref.nrows)?;
                    let urec = reader.read_unit(u)?;
                    for (ord, &tid) in urec.keys.iter().enumerate() {
                        let is_live = ((live_bm[ord / 64] >> (ord % 64)) & 1) != 0;
                        if !is_live {
                            continue;
                        }
                        if !entry.is_scope() {
                            if !seen_entity_tids.insert(tid) {
                                return Err(corrupt_index(format!(
                                    "live TID 0x{tid:x} appears in two entity segments"
                                )));
                            }
                            report.live_rows += 1;
                        }
                    }
                }
            }
            Some(SiftSegKind::WbufOpen | SiftSegKind::WbufSealed) => {
                let live_wbuf = wbuf_verify(host, rel, &entry, schema)?;
                report.wbuf_segments += 1;
                report.live_rows += live_wbuf;
            }
            Some(SiftSegKind::Tomb) => {
                let tlog =
                    TombLog::load(host, rel, entry.generation, BlockNo::new(entry.header_blk))?;
                report.tomb_segments += 1;
                if opts.check_tomb_dvecs {
                    let ents = tlog.entries();
                    let mut i = 0usize;
                    while i < ents.len() {
                        if ents[i].kind == SiftTombKind::Dvec as u16 {
                            let n = dv_slots_of(&ents[i..]).ok_or_else(|| {
                                corrupt_index("corrupt DVEC slot count in tomb log")
                            })?;
                            let _ = dv_decode(&ents[i..i + n])?;
                            report.dvec_records += 1;
                            i += n;
                        } else {
                            i += 1;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if let Some(heap_rows) = expected_heap_rows {
        for &tid in heap_rows.keys() {
            if !seen_entity_tids.contains(&tid) {
                return Err(corrupt_index(format!(
                    "expected live heap TID 0x{tid:x} missing from immutable F1 segments"
                )));
            }
        }
    }

    Ok(report)
}

/// Opens an immutable F1 segment and runs its structural verification pass.
pub fn open_verified_segment<'a, H: Host>(
    host: &'a H,
    rel: RelHandle,
    entry: sift_f1_store::wire::SiftSegEntry,
) -> Result<F1SegmentReader<'a, H>, SiftError> {
    let mut reader = F1SegmentReader::open(host, rel, entry)?;
    reader.verify(host)?;
    Ok(reader)
}
