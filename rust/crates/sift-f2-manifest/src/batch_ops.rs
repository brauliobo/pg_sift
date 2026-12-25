//! Safe Rust state machines for streaming `PartList` cursors (`log.c`),
//! `SiftManifestBatch` publication (`partlist.c`), and initial empty-partition splits (`split.c`).

use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, SiftError};

use crate::bounds::{SIFT_BOUND_BYTES, bound_cmp, bound_inf};
use crate::partlist::{fold_add, format_partlist_checkpoint_page};
use crate::partlist_stream::{
    SourceDeltaInfo, apply_source_delta_edit, extract_source_window, summarize_source_delta,
};
use crate::wire::{
    SIFT_PART_FLAG_PACKED_SLOT, SIFT_PARTLIST_CAP, SIFT_PARTLIST_DELTA_MAX_DEPTH,
    SIFT_PARTLIST_FLAG_DELTA, SIFT_PARTLIST_HDR_SIZE, SiftColDeltaAnchor, SiftManifestScopeRef,
    SiftPartDesc, SiftPartitionEntry, part_pack_slot,
};

const INVALID_BLK: u32 = BlockNo::INVALID.as_u32();
pub const SIFT_SOURCE_PAGE_PARTS: usize = 16;

/// Safe-Rust mirror of `SiftSourceCursor` (`src/core/f2/manifest/source.h`).
#[derive(Clone, Debug)]
pub struct SourceCursorState {
    pub next: u32,
    pub generation: u64,
    pub ordinal: u32,
    pub steps: u64,
    pub reads: u64,
    pub checkpoint: bool,
    pub image: Option<Box<[u8; BLCKSZ]>>,
    pub offset: u16,
    pub depth: usize,
    pub add: usize,
    pub deltas: Vec<SourceDeltaInfo>,
}

impl SourceCursorState {
    pub fn new(entry: &SiftPartitionEntry) -> Self {
        Self {
            next: entry.manifest_blk,
            generation: entry.manifest_gen,
            ordinal: 0,
            steps: 0,
            reads: 0,
            checkpoint: false,
            image: None,
            offset: 0,
            depth: 0,
            add: 0,
            deltas: Vec::with_capacity(SIFT_PARTLIST_DELTA_MAX_DEPTH + 4),
        }
    }

    /// Advances the streaming cursor by one bounded window of up to `SIFT_SOURCE_PAGE_PARTS`
    /// live descriptors (`sift_source_next` in `log.c`).
    pub fn next_window(
        &mut self,
        entry: &SiftPartitionEntry,
        max_steps: u64,
        mut read_page: impl FnMut(u32, u64) -> Result<[u8; BLCKSZ], SiftError>,
        mut check_interrupts: impl FnMut() -> Result<(), SiftError>,
        mut on_delta: impl FnMut(),
        mut on_edit: impl FnMut(),
    ) -> Result<Option<(u32, Vec<SiftPartDesc>)>, SiftError> {
        let max_deltas = SIFT_PARTLIST_DELTA_MAX_DEPTH + 4;
        while self.next != INVALID_BLK || self.add > 0 {
            check_interrupts()?;
            let checkpoint = self.next != INVALID_BLK;
            let newer = if checkpoint { self.depth } else { self.add - 1 };
            let blk = if checkpoint {
                self.next
            } else {
                self.deltas[newer].block
            };
            let cur_gen = if checkpoint {
                self.generation
            } else {
                self.deltas[newer].generation
            };

            if !checkpoint && self.deltas[newer].adds == 0 {
                self.add -= 1;
                continue;
            }
            let img_ref = match self.image.as_ref() {
                Some(img) => img,
                None => {
                    if checkpoint && self.offset == 0 {
                        self.steps += 1;
                        if self.steps > max_steps {
                            return Err(SiftError::CorruptIndex {
                                msg: format!("The list of a partition loops at block {blk}."),
                                detail: String::new(),
                            });
                        }
                    }
                    let page = read_page(blk, cur_gen)?;
                    self.reads += 1;
                    validate_partlist_header(&page, blk, entry.part_id, cur_gen)?;
                    self.image.insert(Box::new(page))
                }
            };
            let is_delta = page_is_delta(img_ref);
            if checkpoint && is_delta {
                if self.checkpoint || self.depth >= max_deltas {
                    return Err(SiftError::CorruptIndex {
                        msg: format!("Block {blk} has an invalid delta chain."),
                        detail: String::new(),
                    });
                }
                on_delta();
                let (d, next_blk, prev_gen) = summarize_source_delta(blk, cur_gen, img_ref)?;
                self.deltas.push(d);
                self.depth = self.deltas.len();
                self.add = self.depth;
                self.next = next_blk;
                self.generation = prev_gen;
                self.image = None;
                continue;
            }
            if !is_delta {
                self.checkpoint = true;
            }

            let first = self.ordinal;
            let (mut parts, total, next_blk, low, high) = extract_source_window(
                img_ref,
                blk,
                checkpoint,
                usize::from(self.offset),
                SIFT_SOURCE_PAGE_PARTS,
            )?;
            self.offset = self.offset.saturating_add(parts.len() as u16);
            if usize::from(self.offset) == total {
                if checkpoint {
                    self.next = next_blk;
                } else {
                    self.add -= 1;
                }
                self.offset = 0;
                self.image = None;
            }

            for i in (0..newer).rev() {
                if parts.is_empty() {
                    break;
                }
                let edit = self.deltas[i];
                if (edit.drops != 0 || edit.updates != 0) && low <= edit.high && edit.low <= high {
                    on_edit();
                    self.image = None;
                    let dp = read_page(edit.block, edit.generation)?;
                    self.reads += 1;
                    validate_partlist_header(&dp, edit.block, entry.part_id, edit.generation)?;
                    let kept = apply_source_delta_edit(&dp, &mut self.deltas[i], &mut parts)?;
                    parts.truncate(kept);
                }
            }

            if !parts.is_empty() {
                let n = parts.len() as u32;
                if n > entry.nparts.saturating_sub(self.ordinal) {
                    return Err(SiftError::CorruptIndex {
                        msg: format!("Block {blk} exceeds the part count of the manifest."),
                        detail: String::new(),
                    });
                }
                self.ordinal += n;
                return Ok(Some((first, parts)));
            }
        }

        for d in &self.deltas {
            if d.drops != 0 || d.updates != 0 {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Block {} edits an unknown part.", d.block),
                    detail: String::new(),
                });
            }
        }
        if self.ordinal != entry.nparts {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The part list holds {} parts, the directory says {}.",
                    self.ordinal, entry.nparts
                ),
                detail: String::new(),
            });
        }
        Ok(None)
    }
}

fn page_is_delta(page: &[u8; BLCKSZ]) -> bool {
    let Ok(reader) = sift_f2_wire::page::PageReader::open(page) else {
        return false;
    };
    let payload = reader.payload();
    if payload.len() < SIFT_PARTLIST_HDR_SIZE {
        return false;
    }
    (crate::le::u16_at(payload, 6) & SIFT_PARTLIST_FLAG_DELTA) != 0
}

fn validate_partlist_header(
    page: &[u8; BLCKSZ],
    blk: u32,
    part_id: u64,
    expect_gen: u64,
) -> Result<(), SiftError> {
    let reader = sift_f2_wire::page::PageReader::open(page)?;
    let payload = reader.payload();
    let hdr = crate::wire::SiftPartListPageData::decode(payload).map_err(|_| {
        SiftError::CorruptIndex {
            msg: format!(
                "Block {blk}: the part list of partition {part_id} has mismatched header."
            ),
            detail: String::new(),
        }
    })?;
    if hdr.part_id != part_id || hdr.manifest_gen != expect_gen {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {blk}: the part list of partition {part_id} has mismatched header."
            ),
            detail: String::new(),
        });
    }
    Ok(())
}

/// Safe-Rust state backing `SiftManifestBatch` (`src/core/f2/manifest/partlist.c`).
#[derive(Clone, Debug)]
pub struct ManifestBatchState {
    pub version: u64,
    pub key_sig: u32,
    pub before: SiftPartitionEntry,
    pub after: SiftPartitionEntry,
    pub anchor: SiftColDeltaAnchor,
    pub least: u64,
    pub oldest: u64,
    pub current: u32,
    pub created: Vec<u32>,
    pub retired: Vec<(u32, u32)>,
    pub retire_pos: usize,
    pub vectors: Vec<(u32, u32)>,
    pub packed: Vec<(u64, u32, u16)>,
    pub packed_pos: usize,
    pub scope_ref: Option<SiftManifestScopeRef>,
    pub page_buf: Vec<SiftPartDesc>,
}

impl ManifestBatchState {
    pub fn begin(
        before: SiftPartitionEntry,
        version: u64,
        key_sig: u32,
        new_gen: u64,
        anchor: SiftColDeltaAnchor,
    ) -> Self {
        let mut after = before;
        after.reset_no_parts();
        after.manifest_blk = INVALID_BLK;
        after.manifest_gen = new_gen;
        Self {
            version,
            key_sig,
            before,
            after,
            anchor,
            least: u64::MAX,
            oldest: 0,
            current: INVALID_BLK,
            created: Vec::new(),
            retired: Vec::new(),
            retire_pos: 0,
            vectors: Vec::new(),
            packed: Vec::new(),
            packed_pos: 0,
            scope_ref: None,
            page_buf: Vec::with_capacity(SIFT_PARTLIST_CAP),
        }
    }

    pub fn push_part(&mut self, part: SiftPartDesc) -> Result<(), SiftError> {
        crate::manifest::edit::check_part_in_partition(&self.before, &part)?;
        self.page_buf.push(part);
        fold_add(&mut self.after, &[part]);
        self.least = self.least.min(part.part_gen);
        if part.min_xid != 0 && (self.oldest == 0 || part.min_xid < self.oldest) {
            self.oldest = part.min_xid;
        }
        Ok(())
    }

    pub fn format_flush_page(
        &mut self,
        alloc_first: Option<u32>,
        next_blk: u32,
    ) -> Result<(u32, [u8; BLCKSZ]), SiftError> {
        let first = self.current == INVALID_BLK;
        if first {
            let blk = alloc_first.ok_or_else(|| SiftError::Invariant {
                msg: "first batch flush requires allocated block".to_owned(),
            })?;
            self.after.manifest_blk = blk;
            self.current = blk;
        }
        let write_blk = self.current;
        let anchor = if first && self.anchor.has_chain() {
            Some(&self.anchor)
        } else {
            None
        };
        let mut img = [0u8; BLCKSZ];
        format_partlist_checkpoint_page(
            &mut img,
            self.after.part_id,
            self.after.manifest_gen,
            &self.page_buf,
            BlockNo::new(next_blk),
            anchor,
        )?;
        self.current = next_blk;
        self.page_buf.clear();
        Ok((write_blk, img))
    }

    pub fn expect_input(&mut self, input: &SiftPartDesc, dv_len: u32) {
        if input.dv_blk != INVALID_BLK {
            self.vectors.push((input.dv_blk, dv_len));
        }
        if (input.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0 {
            self.packed.push((
                input.part_gen,
                input.header_blk,
                part_pack_slot(input.flags),
            ));
        }
    }

    pub fn entry_still_current(&self, now: &SiftPartitionEntry, version: u64) -> bool {
        if now.part_id != self.before.part_id
            || now.manifest_blk != self.before.manifest_blk
            || now.manifest_gen != self.before.manifest_gen
        {
            return false;
        }
        version == self.version || now == &self.before
    }
}

/// Splits a freshly initialized single-partition manifest into `1 + keys.len()` empty partitions
/// (`build_split_empty` in `split.c`).
pub fn split_empty_entries(
    manifest_version: u64,
    initial: &SiftPartitionEntry,
    keys: &[[u8; SIFT_BOUND_BYTES]],
    first_id: u64,
) -> Result<Vec<SiftPartitionEntry>, SiftError> {
    if manifest_version != 1 || initial.part_id != 1 {
        return Err(SiftError::Invariant {
            msg: "sift: expected a newly initialized manifest".to_owned(),
        });
    }
    let mut out = Vec::with_capacity(keys.len() + 1);
    out.push(*initial);
    for (i, key) in keys.iter().enumerate() {
        let Some(prev) = out.last_mut() else {
            return Err(SiftError::Invariant {
                msg: "split_empty_entries: missing initial partition".to_owned(),
            });
        };
        if bound_cmp(key, &prev.key_lo) != core::cmp::Ordering::Greater || !bound_inf(&prev.key_hi)
        {
            return Err(SiftError::Invariant {
                msg: "sift: invalid initial partition bounds".to_owned(),
            });
        }
        prev.key_hi = *key;
        let mut next = *initial;
        next.part_id = first_id + (i as u64);
        next.key_lo = *key;
        out.push(next);
    }
    Ok(out)
}
