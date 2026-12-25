//! Safe Rust CoW `PackOwners` edit collector, packed-page verifier, 4-level radix
//! rewriter, and tree walker (`src/core/f2/manifest/owners.c`).

use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SiftPageType};
use sift_host::{BlockNo, SiftError};

use crate::le;
use crate::owners::{
    OWNER_FANOUT, OWNER_LEAVES, OWNER_MAGIC, OWNER_NODE_HDR_SIZE, OWNER_REF_SIZE,
    OWNER_ROOT_FANOUT, OwnerEdit, OwnerRef, owner_node_size, owner_prefix_of,
    trimmed_owner_node_used, validate_owner_node_buf,
};
use crate::wire::{
    SIFT_OWNER_HEIGHT, SIFT_OWNER_LAYOUT, SIFT_PACKED_MAX_SLOTS, SIFT_PART_FLAG_PACKED_SLOT,
    SiftOwnerRoot, SiftPartDesc, part_pack_slot,
};

const INVALID_BLK: u32 = BlockNo::INVALID.as_u32();
const SIFT_PACKED_VERSION: u16 = 1;
const SIFT_PACKED_PAGE_HDR_SIZE: usize = 272;
/// Default in-memory sort window before spilling runs (`OWNER_RUN` in `owners.c`).
pub const OWNER_RUN: usize = 256;
/// Wire size of one spilled `OwnerEdit` record (16 bytes LE).
pub const OWNER_EDIT_BYTES: usize = 16;
/// Bounded scratch footprint of one CoW `PackOwners` pass (`OWNER_SCRATCH <= 64 KiB`).
pub const OWNER_SCRATCH_BYTES: u64 =
    (4 * 4112 + BLCKSZ + OWNER_RUN * OWNER_EDIT_BYTES + 8192 + 2 * BLCKSZ + 256) as u64;

/// Statistics deltas accrued during one `PackOwners` prepare/rewrite pass.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct OwnerPassStats {
    pub probes: u64,
    pub checks: u64,
    pub reads: u64,
    pub writes: u64,
    pub packed_retired: u64,
    pub visit_apply_page: u64,
    pub visit_rewrite_node: u64,
    pub spill_read: u64,
    pub spill_written: u64,
    pub peak: u64,
}

/// Collected packed-slot ownership edits for one manifest change (`OwnerChanges` in `owners.c`).
#[derive(Clone, Debug, Default)]
pub struct OwnerEditSet {
    pub edits: Vec<OwnerEdit>,
    pub rehome: bool,
}

impl OwnerEditSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, blk: u32, slot: u16, add: bool, generation: u64) {
        self.edits.push(OwnerEdit {
            blk: BlockNo::new(blk),
            slot,
            add,
            generation,
        });
    }

    /// Records the ownership diff between `before` and optional `after` (`sift_mf_owner_change`).
    pub fn record_part_change(&mut self, before: &SiftPartDesc, after: Option<&SiftPartDesc>) {
        let was = (before.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0;
        let now = after.is_some_and(|a| (a.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0);
        if was
            && now
            && let Some(a) = after
            && before.part_gen == a.part_gen
            && before.header_blk == a.header_blk
            && part_pack_slot(before.flags) == part_pack_slot(a.flags)
        {
            return;
        }
        if was {
            self.push(
                before.header_blk,
                part_pack_slot(before.flags),
                false,
                before.part_gen,
            );
        }
        if now && let Some(a) = after {
            self.push(a.header_blk, part_pack_slot(a.flags), true, a.part_gen);
        }
    }

    pub fn sort_edits(&mut self) {
        self.edits.sort_by_key(|e| (e.blk.as_u32(), e.slot));
    }
}

/// Host callbacks for CoW `PackOwners` tree rewriting (`owners.c`).
pub trait OwnerRewriteHost {
    fn read_owner_page(&self, blk: u32, generation: u64) -> Result<[u8; BLCKSZ], SiftError>;
    fn read_packed_page(&self, blk: u32) -> Result<[u8; BLCKSZ], SiftError>;
    fn alloc_and_write_owner_node(
        &self,
        img: &[u8; BLCKSZ],
        generation: u64,
    ) -> Result<u32, SiftError>;
    fn new_gen(&self) -> Result<u64, SiftError>;
    fn retire_block(&self, blk: u32, structural: bool) -> Result<(), SiftError>;
}

/// Host callbacks for spilling and merging sorted `OwnerEdit` runs when
/// the edit count exceeds `run_size` (`flush_run` / `merge_pair` in `owners.c`).
pub trait OwnerSpillHost {
    type Run;
    fn create_run(&mut self) -> Result<Self::Run, SiftError>;
    fn write_run(&mut self, run: &mut Self::Run, data: &[u8]) -> Result<(), SiftError>;
    fn rewind_run(&mut self, run: &mut Self::Run) -> Result<(), SiftError>;
    fn read_run(&mut self, run: &mut Self::Run, dst: &mut [u8]) -> Result<(), SiftError>;
    fn close_run(&mut self, run: Self::Run);
}

/// In-memory `OwnerSpillHost` used by unit tests and pure-Rust callers.
#[derive(Default, Debug)]
pub struct MemOwnerSpill;

impl OwnerSpillHost for MemOwnerSpill {
    type Run = (Vec<u8>, usize);

    fn create_run(&mut self) -> Result<Self::Run, SiftError> {
        Ok((Vec::new(), 0))
    }

    fn write_run(&mut self, run: &mut Self::Run, data: &[u8]) -> Result<(), SiftError> {
        run.0.extend_from_slice(data);
        Ok(())
    }

    fn rewind_run(&mut self, run: &mut Self::Run) -> Result<(), SiftError> {
        run.1 = 0;
        Ok(())
    }

    fn read_run(&mut self, run: &mut Self::Run, dst: &mut [u8]) -> Result<(), SiftError> {
        let end = run.1.saturating_add(dst.len());
        if end > run.0.len() {
            return Err(SiftError::Invariant {
                msg: "short read on packed ownership spill run".to_owned(),
            });
        }
        dst.copy_from_slice(&run.0[run.1..end]);
        run.1 = end;
        Ok(())
    }

    fn close_run(&mut self, _run: Self::Run) {}
}

fn encode_edit(e: &OwnerEdit) -> [u8; OWNER_EDIT_BYTES] {
    let mut b = [0u8; OWNER_EDIT_BYTES];
    b[0..4].copy_from_slice(&e.blk.as_u32().to_le_bytes());
    b[4..6].copy_from_slice(&e.slot.to_le_bytes());
    b[6] = u8::from(e.add);
    b[8..16].copy_from_slice(&e.generation.to_le_bytes());
    b
}

fn decode_edit(b: &[u8; OWNER_EDIT_BYTES]) -> OwnerEdit {
    OwnerEdit {
        blk: BlockNo::new(le::u32_at(b, 0)),
        slot: le::u16_at(b, 4),
        add: b[6] != 0,
        generation: le::u64_at(b, 8),
    }
}

fn edit_key(e: &OwnerEdit) -> (u32, u16) {
    (e.blk.as_u32(), e.slot)
}

fn close_runs<S: OwnerSpillHost>(spill: &mut S, runs: &mut [Option<S::Run>; 2]) {
    for r in runs.iter_mut() {
        if let Some(h) = r.take() {
            spill.close_run(h);
        }
    }
}

fn read_spilled_edit<S: OwnerSpillHost>(
    spill: &mut S,
    run: &mut S::Run,
) -> Result<OwnerEdit, SiftError> {
    let mut raw = [0u8; OWNER_EDIT_BYTES];
    spill.read_run(run, &mut raw)?;
    Ok(decode_edit(&raw))
}

fn merge_pair_runs<S: OwnerSpillHost>(
    spill: &mut S,
    in_runs: &mut [Option<S::Run>; 2],
    out: &mut S::Run,
    left: usize,
    right: usize,
    stats: &mut OwnerPassStats,
) -> Result<(), SiftError> {
    let mut rem = [left, right];
    let mut head = [
        OwnerEdit {
            blk: BlockNo::INVALID,
            slot: 0,
            add: false,
            generation: 0,
        },
        OwnerEdit {
            blk: BlockNo::INVALID,
            slot: 0,
            add: false,
            generation: 0,
        },
    ];
    let bytes = ((left + right) * OWNER_EDIT_BYTES) as u64;
    stats.spill_read += bytes;
    stats.spill_written += bytes;

    for i in 0..2 {
        if rem[i] > 0 {
            let r = in_runs[i].as_mut().ok_or_else(|| SiftError::Invariant {
                msg: "missing packed ownership merge input run".to_owned(),
            })?;
            head[i] = read_spilled_edit(spill, r)?;
        }
    }
    while rem[0] > 0 || rem[1] > 0 {
        let i = usize::from(rem[0] == 0 || (rem[1] > 0 && edit_key(&head[0]) > edit_key(&head[1])));
        let enc = encode_edit(&head[i]);
        spill.write_run(out, &enc)?;
        rem[i] -= 1;
        if rem[i] > 0 {
            let r = in_runs[i].as_mut().ok_or_else(|| SiftError::Invariant {
                msg: "missing packed ownership merge input run".to_owned(),
            })?;
            head[i] = read_spilled_edit(spill, r)?;
        }
    }
    Ok(())
}

fn sort_or_spill_edits<S: OwnerSpillHost>(
    spill: &mut S,
    edits: &mut [OwnerEdit],
    run_size: usize,
    stats: &mut OwnerPassStats,
) -> Result<Option<S::Run>, SiftError> {
    let run_cap = run_size.max(1);
    let total = edits.len();
    if total <= run_cap {
        edits.sort_by_key(edit_key);
        return Ok(None);
    }

    let mut runs: [Option<S::Run>; 2] = [None, None];
    let mut buf = Vec::with_capacity(run_cap * OWNER_EDIT_BYTES);
    let spill_res: Result<(), SiftError> = (|| {
        for (chunk_idx, chunk) in edits.chunks_mut(run_cap).enumerate() {
            chunk.sort_by_key(edit_key);
            let k = chunk_idx & 1;
            if runs[k].is_none() {
                runs[k] = Some(spill.create_run()?);
            }
            buf.clear();
            for e in chunk.iter() {
                buf.extend_from_slice(&encode_edit(e));
            }
            if let Some(r) = runs[k].as_mut() {
                spill.write_run(r, &buf)?;
            }
            stats.spill_written += (chunk.len() * OWNER_EDIT_BYTES) as u64;
        }

        let mut width = run_cap;
        while width < total {
            let mut out: [Option<S::Run>; 2] = [None, None];
            let pass_res: Result<(), SiftError> = (|| {
                for r in runs.iter_mut().flatten() {
                    spill.rewind_run(r)?;
                }
                let mut k = 0usize;
                let mut start = 0usize;
                while start < total {
                    let left = (total - start).min(width);
                    let right = (total - start - left).min(width);
                    if out[k].is_none() {
                        out[k] = Some(spill.create_run()?);
                    }
                    if let Some(dst) = out[k].as_mut() {
                        merge_pair_runs(spill, &mut runs, dst, left, right, stats)?;
                    }
                    k ^= 1;
                    start += width * 2;
                }
                Ok(())
            })();
            close_runs(spill, &mut runs);
            if let Err(e) = pass_res {
                close_runs(spill, &mut out);
                return Err(e);
            }
            runs = out;
            width = width.saturating_mul(2);
        }
        if let Some(r) = runs[0].as_mut() {
            spill.rewind_run(r)?;
        }
        Ok(())
    })();

    if let Err(e) = spill_res {
        close_runs(spill, &mut runs);
        return Err(e);
    }
    if let Some(extra) = runs[1].take() {
        spill.close_run(extra);
    }
    Ok(runs[0].take())
}

enum CursorSource<'a, S: OwnerSpillHost> {
    Mem {
        edits: &'a [OwnerEdit],
        pos: usize,
    },
    Spilled {
        spill: &'a mut S,
        run: Option<S::Run>,
        rem: usize,
        cur: Option<OwnerEdit>,
    },
}

struct RewriteCursor<'a, S: OwnerSpillHost> {
    src: CursorSource<'a, S>,
    rehome: bool,
}

impl<'a, S: OwnerSpillHost> RewriteCursor<'a, S> {
    fn from_mem(edits: &'a [OwnerEdit], rehome: bool) -> Self {
        Self {
            src: CursorSource::Mem { edits, pos: 0 },
            rehome,
        }
    }

    fn from_spilled(
        spill: &'a mut S,
        run: S::Run,
        total: usize,
        rehome: bool,
        stats: &mut OwnerPassStats,
    ) -> Result<Self, SiftError> {
        let mut cursor = Self {
            src: CursorSource::Spilled {
                spill,
                run: Some(run),
                rem: total,
                cur: None,
            },
            rehome,
        };
        if let Err(e) = cursor.advance(stats) {
            cursor.close();
            return Err(e);
        }
        Ok(cursor)
    }

    fn peek(&self) -> Option<OwnerEdit> {
        match &self.src {
            CursorSource::Mem { edits, pos } => edits.get(*pos).copied(),
            CursorSource::Spilled { cur, .. } => *cur,
        }
    }

    fn advance(&mut self, stats: &mut OwnerPassStats) -> Result<(), SiftError> {
        match &mut self.src {
            CursorSource::Mem { edits, pos } => {
                if *pos < edits.len() {
                    *pos += 1;
                }
                Ok(())
            }
            CursorSource::Spilled {
                spill,
                run,
                rem,
                cur,
            } => {
                if *rem == 0 {
                    *cur = None;
                    return Ok(());
                }
                let r = run.as_mut().ok_or_else(|| SiftError::Invariant {
                    msg: "missing packed ownership spill stream".to_owned(),
                })?;
                *cur = Some(read_spilled_edit(*spill, r)?);
                stats.spill_read += OWNER_EDIT_BYTES as u64;
                *rem -= 1;
                Ok(())
            }
        }
    }

    fn close(self) {
        if let CursorSource::Spilled { spill, mut run, .. } = self.src
            && let Some(r) = run.take()
        {
            spill.close_run(r);
        }
    }
}

fn decode_owner_node_bytes(
    page: &[u8; BLCKSZ],
    oref: OwnerRef,
    level: u8,
    prefix: u32,
) -> Result<Vec<u8>, SiftError> {
    let used = validate_owner_node_buf(
        page,
        BlockNo::new(oref.blk),
        oref.generation,
        oref.reserved,
        level,
        prefix,
    )?;
    let full = owner_node_size(level);
    let mut node = vec![0u8; full];
    let reader = PageReader::open(page)?;
    node[..used].copy_from_slice(&reader.payload()[..used]);
    Ok(node)
}

fn read_owner_node_bytes<H: OwnerRewriteHost>(
    host: &H,
    oref: OwnerRef,
    level: u8,
    prefix: u32,
) -> Result<Vec<u8>, SiftError> {
    let page = host.read_owner_page(oref.blk, oref.generation)?;
    decode_owner_node_bytes(&page, oref, level, prefix)
}

fn apply_packed_page<H: OwnerRewriteHost, S: OwnerSpillHost>(
    host: &H,
    cur: &mut RewriteCursor<'_, S>,
    gens: &mut [u64; SIFT_PACKED_MAX_SLOTS],
    stats: &mut OwnerPassStats,
) -> Result<(), SiftError> {
    stats.visit_apply_page += 1;
    let Some(first) = cur.peek() else {
        return Ok(());
    };
    let blk = first.blk.as_u32();
    let adding = first.add;
    let page = host.read_packed_page(blk)?;
    let reader = PageReader::open(&page)?;
    let payload = reader.payload();
    let used = payload.len();

    stats.probes += 1;
    if used < SIFT_PACKED_PAGE_HDR_SIZE {
        return Err(SiftError::CorruptIndex {
            msg: format!("Invalid packed page at block {blk}."),
            detail: String::new(),
        });
    }
    let version = le::u16_at(payload, 4);
    let nslots = le::u16_at(payload, 6) as usize;
    let used_end = le::u16_at(payload, 12) as usize;
    let reserved = le::u16_at(payload, 14);
    if version != SIFT_PACKED_VERSION
        || nslots == 0
        || nslots > SIFT_PACKED_MAX_SLOTS
        || used_end != used
        || reserved != 0
    {
        return Err(SiftError::CorruptIndex {
            msg: format!("Invalid packed page at block {blk}."),
            detail: String::new(),
        });
    }

    let mut live = false;
    for (i, slot_gen) in gens.iter_mut().enumerate().take(SIFT_PACKED_MAX_SLOTS) {
        stats.checks += 1;
        let slot_off = 16 + i * 16;
        let p_gen = le::u64_at(payload, slot_off);
        let p_off = le::u16_at(payload, slot_off + 12) as usize;
        let p_len = le::u16_at(payload, slot_off + 14) as usize;

        if i < nslots
            && (p_gen == 0
                || p_off < SIFT_PACKED_PAGE_HDR_SIZE
                || (p_off & 7) != 0
                || p_off.saturating_add(p_len) > used_end)
        {
            return Err(SiftError::CorruptIndex {
                msg: format!("Invalid descriptor of packed block {blk} slot {i}."),
                detail: String::new(),
            });
        }
        if *slot_gen != 0 && (adding || i >= nslots || *slot_gen != p_gen) {
            return Err(SiftError::CorruptIndex {
                msg: format!("Unexpected owner of packed block {blk} slot {i}."),
                detail: String::new(),
            });
        }
        if let Some(next) = cur.peek()
            && next.blk.as_u32() == blk
            && usize::from(next.slot) == i
        {
            if adding != next.add
                || i >= nslots
                || p_gen != next.generation
                || next.generation == 0
                || (!adding && *slot_gen != next.generation)
            {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Wrong generation for packed block {blk} slot {i}."),
                    detail: String::new(),
                });
            }
            *slot_gen = if adding { next.generation } else { 0 };
            cur.advance(stats)?;
        }
        live |= *slot_gen != 0;
    }

    if cur.peek().is_some_and(|e| e.blk.as_u32() == blk) {
        return Err(SiftError::CorruptIndex {
            msg: format!("Invalid or duplicate slot change for packed block {blk}."),
            detail: String::new(),
        });
    }
    if !live {
        stats.packed_retired += 1;
        host.retire_block(blk, false)?;
    }
    Ok(())
}

fn rewrite_node_rec<H: OwnerRewriteHost, S: OwnerSpillHost>(
    host: &H,
    cur: &mut RewriteCursor<'_, S>,
    old: OwnerRef,
    level: u8,
    stats: &mut OwnerPassStats,
) -> Result<OwnerRef, SiftError> {
    stats.visit_rewrite_node += 1;
    let first_blk = cur
        .peek()
        .ok_or_else(|| SiftError::Invariant {
            msg: "rewrite_node_rec called with empty edit stream".to_owned(),
        })?
        .blk
        .as_u32();
    let prefix = owner_prefix_of(first_blk, level);

    let mut node = if old.blk != 0 && old.blk != INVALID_BLK {
        let bytes = read_owner_node_bytes(host, old, level, prefix)?;
        stats.reads += 1;
        host.retire_block(old.blk, true)?;
        bytes
    } else {
        let mut bytes = vec![0u8; owner_node_size(level)];
        le::put_u32_at(&mut bytes, 0, OWNER_MAGIC);
        le::put_u16_at(&mut bytes, 4, SIFT_OWNER_LAYOUT);
        bytes[6] = level;
        le::put_u32_at(&mut bytes, 12, prefix);
        bytes
    };

    loop {
        if level > 0 {
            let blk = cur.peek().map_or(INVALID_BLK, |e| e.blk.as_u32());
            let idx = ((blk >> (5 + 8 * u32::from(level - 1))) & 255) as usize;
            let off = OWNER_NODE_HDR_SIZE + idx * OWNER_REF_SIZE;
            let child_old = OwnerRef {
                blk: le::u32_at(&node, off),
                reserved: le::u32_at(&node, off + 4),
                generation: le::u64_at(&node, off + 8),
            };
            let child_new = rewrite_node_rec(host, cur, child_old, level - 1, stats)?;
            le::put_u32_at(&mut node, off, child_new.blk);
            le::put_u32_at(&mut node, off + 4, child_new.reserved);
            le::put_u64_at(&mut node, off + 8, child_new.generation);
        } else if cur.rehome {
            cur.advance(stats)?;
        } else {
            let blk = cur.peek().map_or(INVALID_BLK, |e| e.blk.as_u32());
            let slot_idx = (blk as usize) % OWNER_LEAVES;
            let off = OWNER_NODE_HDR_SIZE + slot_idx * (SIFT_PACKED_MAX_SLOTS * 8);
            let mut gens = [0u64; SIFT_PACKED_MAX_SLOTS];
            for (i, g) in gens.iter_mut().enumerate() {
                *g = le::u64_at(&node, off + i * 8);
            }
            apply_packed_page(host, cur, &mut gens, stats)?;
            for (i, &g) in gens.iter().enumerate() {
                le::put_u64_at(&mut node, off + i * 8, g);
            }
        }
        match cur.peek() {
            Some(next) if owner_prefix_of(next.blk.as_u32(), level) == prefix => continue,
            _ => break,
        }
    }

    let used = trimmed_owner_node_used(&node, level);
    if used == OWNER_NODE_HDR_SIZE {
        return Ok(OwnerRef {
            blk: 0,
            reserved: 0,
            generation: 0,
        });
    }

    let generation = host.new_gen()?;
    let mut img = [0u8; BLCKSZ];
    let mut pw = PageWriter::init(&mut img, SiftPageType::PackOwners, generation, 0);
    pw.set_used(used)?;
    pw.payload_area_mut()[..used].copy_from_slice(&node[..used]);
    pw.seal()?;
    let blk = host.alloc_and_write_owner_node(&img, generation)?;
    stats.writes += 1;
    Ok(OwnerRef {
        blk,
        reserved: 0,
        generation,
    })
}

/// Executes the full CoW `PackOwners` rewrite (`prepare_owners` in `owners.c`),
/// spilling sorted runs of `run_size` edits through `spill` when exceeded.
pub fn rewrite_owner_tree_spilled<H: OwnerRewriteHost, S: OwnerSpillHost>(
    host: &H,
    spill: &mut S,
    old_root: SiftOwnerRoot,
    edits: &mut OwnerEditSet,
    run_size: usize,
) -> Result<(SiftOwnerRoot, OwnerPassStats), SiftError> {
    let mut stats = OwnerPassStats {
        peak: OWNER_SCRATCH_BYTES,
        ..OwnerPassStats::default()
    };
    if edits.edits.is_empty() {
        return Ok((old_root, stats));
    }
    let total = edits.edits.len();
    let spilled_run = sort_or_spill_edits(spill, &mut edits.edits, run_size, &mut stats)?;
    let mut cur = match spilled_run {
        Some(run) => RewriteCursor::from_spilled(spill, run, total, edits.rehome, &mut stats)?,
        None => RewriteCursor::from_mem(&edits.edits, edits.rehome),
    };
    let old_ref = OwnerRef {
        blk: if old_root.blk == INVALID_BLK {
            0
        } else {
            old_root.blk
        },
        reserved: 0,
        generation: old_root.generation,
    };
    let res = rewrite_node_rec(host, &mut cur, old_ref, SIFT_OWNER_HEIGHT, &mut stats);
    cur.close();
    let new_ref = res?;
    let mut new_root = old_root;
    new_root.blk = if new_ref.blk != 0 {
        new_ref.blk
    } else {
        INVALID_BLK
    };
    new_root.generation = new_ref.generation;
    Ok((new_root, stats))
}

/// Executes the full CoW `PackOwners` rewrite (`prepare_owners` in `owners.c`).
pub fn rewrite_owner_tree<H: OwnerRewriteHost>(
    host: &H,
    old_root: SiftOwnerRoot,
    edits: &mut OwnerEditSet,
) -> Result<(SiftOwnerRoot, OwnerPassStats), SiftError> {
    let mut mem = MemOwnerSpill;
    rewrite_owner_tree_spilled(host, &mut mem, old_root, edits, OWNER_RUN)
}

/// Result of seeking the first `PackOwners` leaf at or past `seek` for rehoming.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct OwnerRehomeTarget {
    pub found: bool,
    pub leaf_prefix: u32,
    pub moved_nodes: i32,
    pub nodes_visited: u64,
}

/// Walks the `PackOwners` radix tree either collecting every node block (`visit_all = true`)
/// or finding the first leaf covering blocks `>= seek` and counting path nodes `>= cut`
/// (`walk_node` + `walk_root` in `owners.c`).
pub fn walk_owner_tree_ops(
    root: SiftOwnerRoot,
    seek: u64,
    cut: u32,
    visit_all: bool,
    mut read_page: impl FnMut(u32, u64) -> Result<[u8; BLCKSZ], SiftError>,
    mut check_interrupts: impl FnMut() -> Result<(), SiftError>,
    mut on_block: impl FnMut(u32),
) -> Result<OwnerRehomeTarget, SiftError> {
    if root.blk == INVALID_BLK || root.blk == 0 {
        return Ok(OwnerRehomeTarget::default());
    }
    let mut out = OwnerRehomeTarget::default();
    let rref = OwnerRef {
        blk: root.blk,
        reserved: 0,
        generation: root.generation,
    };

    #[allow(clippy::too_many_arguments)]
    fn walk_rec(
        oref: OwnerRef,
        level: u8,
        prefix: u32,
        seek: u64,
        cut: u32,
        visit_all: bool,
        read_page: &mut impl FnMut(u32, u64) -> Result<[u8; BLCKSZ], SiftError>,
        check_interrupts: &mut impl FnMut() -> Result<(), SiftError>,
        on_block: &mut impl FnMut(u32),
        out: &mut OwnerRehomeTarget,
    ) -> Result<bool, SiftError> {
        check_interrupts()?;
        out.nodes_visited += 1;
        let page = read_page(oref.blk, oref.generation)?;
        let node = decode_owner_node_bytes(&page, oref, level, prefix)?;

        if visit_all {
            on_block(oref.blk);
        }
        if level == 0 {
            out.leaf_prefix = prefix;
            out.moved_nodes = i32::from(oref.blk >= cut);
            return Ok(!visit_all);
        }

        let shift = 5 + 8 * u32::from(level - 1);
        let n = if level >= SIFT_OWNER_HEIGHT {
            OWNER_ROOT_FANOUT
        } else {
            OWNER_FANOUT
        };
        for i in 0..n {
            let off = OWNER_NODE_HDR_SIZE + i * OWNER_REF_SIZE;
            let cblk = le::u32_at(&node, off);
            if cblk == 0 {
                continue;
            }
            let key = prefix | ((i as u32) << shift);
            if u64::from(key) + (1u64 << shift) <= seek {
                continue;
            }
            let cref = OwnerRef {
                blk: cblk,
                reserved: le::u32_at(&node, off + 4),
                generation: le::u64_at(&node, off + 8),
            };
            if walk_rec(
                cref,
                level - 1,
                key,
                seek,
                cut,
                visit_all,
                read_page,
                check_interrupts,
                on_block,
                out,
            )? {
                out.moved_nodes += i32::from(oref.blk >= cut);
                return Ok(true);
            }
        }
        Ok(false)
    }

    out.found = walk_rec(
        rref,
        SIFT_OWNER_HEIGHT,
        0,
        seek,
        cut,
        visit_all,
        &mut read_page,
        &mut check_interrupts,
        &mut on_block,
        &mut out,
    )?;
    Ok(out)
}
