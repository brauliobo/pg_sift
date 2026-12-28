//! Safe Rust Format 2 reachable-block walker helpers (`src/core/f2/block_walk.c`),
//! metapage open/validation helpers (`src/core/f2/meta.c`), and WAL/VM helpers
//! (`src/core/f2/vm_xlog.c`).

use sift_f2_wire::caps::{
    SIFT_FORMAT2_MAJOR, SIFT_FORMAT2_MINOR, SIFT_KNOWN_COMPAT_MASK, SIFT_KNOWN_ROCOMPAT_MASK,
    SIFT_MAGIC, SiftMetaCommon,
};
use sift_f2_wire::page::{BLCKSZ, PageReader, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::{BlockNo, SiftError};

use crate::block_walk::validate_walk_dir_page;
use crate::journal::{SIFT_KJ_MAGIC, SIFT_KJ_SLOTS};
use crate::le;
use crate::part_tail::{PartTailView, decode_part_tail_page, validate_part_tail_payload};
use crate::wire::{
    SIFT_PART_TAIL_MAGIC, SIFT_PARTDIR_HDR_SIZE, SIFT_PARTDIR_KEY_SIZE, SIFT_PARTDIR_MAGIC,
    SIFT_PARTDIR_MAX_LEVEL, SIFT_PARTENTRY_SIZE, SIFT_PARTLIST_FLAG_DELTA, SIFT_PARTLIST_MAGIC,
    SiftPartDirKey, SiftPartitionEntry,
};

const INVALID_BLK: u32 = BlockNo::INVALID.as_u32();

/// Chain descriptor for [`walk_linked_chain`] (`ChainSpec` in `block_walk.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WalkChainSpec {
    pub page_type: u16,
    pub magic: u32,
    pub verify_sum: bool,
    pub link_off: usize,
    pub flags_off: Option<usize>,
    pub unsupported_flags: u16,
}

/// Validates a single raw page buffer for `block_walk.c:read_page`.
pub(crate) fn check_walk_page(
    page: &[u8; BLCKSZ],
    expect_type: u16,
    expect_magic: u32,
    verify_sum: bool,
) -> bool {
    let Ok(reader) = PageReader::open(page) else {
        return false;
    };
    if reader.opaque().page_type != expect_type {
        return false;
    }
    let payload = reader.payload();
    if payload.len() < 4 || le::u32_at(payload, 0) != expect_magic {
        return false;
    }
    !(verify_sum && reader.verify_sum().is_err())
}

/// Walks a linked page chain (`SCOPE_DIR`, `L0_SLAB`, `PEND_DEL`) with cycle detection
/// (`walk_chain` in `block_walk.c`). `blks` holds the pages walked, also those before an `Err(why_str)`.
fn read_checked_step(
    blk: u32,
    steps: &mut u64,
    nblocks: u32,
    page_type: u16,
    magic: u32,
    verify_sum: bool,
    loop_msg: &'static str,
    read_raw: &mut impl FnMut(u32) -> Result<[u8; BLCKSZ], SiftError>,
    check_interrupts: &mut impl FnMut() -> Result<(), SiftError>,
) -> Result<Result<[u8; BLCKSZ], &'static str>, SiftError> {
    check_interrupts()?;
    *steps += 1;
    if *steps > u64::from(nblocks) {
        return Ok(Err(loop_msg));
    }
    if blk >= nblocks {
        return Ok(Err("a page reference lies past the end of the file"));
    }
    let page = read_raw(blk)?;
    if !check_walk_page(&page, page_type, magic, verify_sum) {
        return Ok(Err("a page is not what its reference says"));
    }
    Ok(Ok(page))
}

pub fn walk_linked_chain(
    head: u32,
    nblocks: u32,
    spec: WalkChainSpec,
    mut read_raw: impl FnMut(u32) -> Result<[u8; BLCKSZ], SiftError>,
    mut check_interrupts: impl FnMut() -> Result<(), SiftError>,
    blks: &mut Vec<u32>,
) -> Result<Result<(), &'static str>, SiftError> {
    let mut steps = 0u64;
    let mut blk = head;
    while blk != INVALID_BLK {
        let page = match read_checked_step(
            blk,
            &mut steps,
            nblocks,
            spec.page_type,
            spec.magic,
            spec.verify_sum,
            "a chain page is not what its link says, or the chain loops",
            &mut read_raw,
            &mut check_interrupts,
        )? {
            Ok(p) => p,
            Err(why) => return Ok(Err(why)),
        };
        let payload = &page[SIFT_PAGE_DATA_OFFSET..];
        if let Some(foff) = spec.flags_off
            && (le::u16_at(payload, foff) & spec.unsupported_flags) != 0
        {
            return Ok(Err("a chain is a shard directory"));
        }
        blks.push(blk);
        blk = le::u32_at(payload, spec.link_off);
    }
    Ok(Ok(()))
}

/// Result of walking the `PartDir` tree (`walk_tree` in `block_walk.c`).
#[derive(Clone, Debug)]
pub struct PartDirWalkResult {
    pub dir_blks: Vec<u32>,
    pub entries: Vec<SiftPartitionEntry>,
}

/// Walks the `PartDir` tree collecting `(dir_blocks, entries)` (`walk_tree` in `block_walk.c`).
pub fn walk_partdir_all(
    root_blk: u32,
    root_level: u32,
    nblocks: u32,
    mut read_raw: impl FnMut(u32) -> Result<[u8; BLCKSZ], SiftError>,
) -> Result<Result<PartDirWalkResult, &'static str>, SiftError> {
    let mut dir_blks = Vec::new();
    let mut entries = Vec::new();

    fn rec(
        blk: u32,
        level: u32,
        nblocks: u32,
        read_raw: &mut impl FnMut(u32) -> Result<[u8; BLCKSZ], SiftError>,
        dir_blks: &mut Vec<u32>,
        entries: &mut Vec<SiftPartitionEntry>,
    ) -> Result<Result<(), &'static str>, SiftError> {
        if level > SIFT_PARTDIR_MAX_LEVEL {
            return Ok(Err(
                "the directory of the partitions has more levels than the format",
            ));
        }
        if blk >= nblocks {
            return Ok(Err("a page reference lies past the end of the file"));
        }
        let page = read_raw(blk)?;
        if !check_walk_page(
            &page,
            SiftPageType::PartDir as u16,
            SIFT_PARTDIR_MAGIC,
            true,
        ) {
            return Ok(Err("a page is not what its reference says"));
        }
        if let Err(why) = validate_walk_dir_page(&page, level) {
            return Ok(Err(why));
        }
        dir_blks.push(blk);
        let payload = &page[SIFT_PAGE_DATA_OFFSET..];
        let n = usize::from(le::u16_at(payload, 6));
        if level > 0 {
            for i in 0..n {
                let off = SIFT_PARTDIR_HDR_SIZE + i * SIFT_PARTDIR_KEY_SIZE;
                let k = SiftPartDirKey::decode(&payload[off..off + SIFT_PARTDIR_KEY_SIZE])?;
                if let Err(why) = rec(k.child_blk, level - 1, nblocks, read_raw, dir_blks, entries)?
                {
                    return Ok(Err(why));
                }
            }
        } else {
            for i in 0..n {
                let off = SIFT_PARTDIR_HDR_SIZE + i * SIFT_PARTENTRY_SIZE;
                entries.push(SiftPartitionEntry::decode(
                    &payload[off..off + SIFT_PARTENTRY_SIZE],
                )?);
            }
        }
        Ok(Ok(()))
    }

    match rec(
        root_blk,
        root_level,
        nblocks,
        &mut read_raw,
        &mut dir_blks,
        &mut entries,
    )? {
        Ok(()) => Ok(Ok(PartDirWalkResult { dir_blks, entries })),
        Err(why) => Ok(Err(why)),
    }
}

/// Walks a partition's `PartList` chain (`walk_partition` partlist loop in `block_walk.c`).
pub fn walk_partlist_chain_blks(
    manifest_blk: u32,
    part_id: u64,
    entry_nparts: u32,
    nblocks: u32,
    mut read_raw: impl FnMut(u32) -> Result<[u8; BLCKSZ], SiftError>,
    mut check_interrupts: impl FnMut() -> Result<(), SiftError>,
    blks: &mut Vec<u32>,
) -> Result<Result<(), &'static str>, SiftError> {
    let mut steps = 0u64;
    let mut listed = 0u32;
    let mut has_delta = false;
    let mut blk = manifest_blk;

    while blk != INVALID_BLK {
        let page = match read_checked_step(
            blk,
            &mut steps,
            nblocks,
            SiftPageType::PartList as u16,
            SIFT_PARTLIST_MAGIC,
            true,
            "a part list chain loops",
            &mut read_raw,
            &mut check_interrupts,
        )? {
            Ok(p) => p,
            Err(why) => return Ok(Err(why)),
        };
        let payload = &page[SIFT_PAGE_DATA_OFFSET..];
        let Ok(hdr) = crate::wire::SiftPartListPageData::decode(payload) else {
            return Ok(Err("a part list page is not the partition's"));
        };
        let delta = (hdr.flags & SIFT_PARTLIST_FLAG_DELTA) != 0;
        has_delta |= delta;
        let p_nparts = u32::from(hdr.nparts);
        if hdr.part_id != part_id
            || (!delta && p_nparts == 0)
            || (!has_delta && p_nparts > entry_nparts.saturating_sub(listed))
        {
            return Ok(Err("a part list page is not the partition's"));
        }
        if !has_delta {
            listed += p_nparts;
        }
        blks.push(blk);
        blk = hdr.next_blk;
    }
    if !has_delta && listed != entry_nparts {
        return Ok(Err("a partition lists other parts than its entry counts"));
    }
    Ok(Ok(()))
}

/// Validates and decodes a `PartTail` page during block walk (`walk_partition` tail check).
pub fn walk_check_and_decode_tail(
    page: &[u8; BLCKSZ],
    blk: u32,
    part_id: u32,
) -> Result<PartTailView, &'static str> {
    if !check_walk_page(
        page,
        SiftPageType::PartTail as u16,
        SIFT_PART_TAIL_MAGIC,
        true,
    ) {
        return Err("a page is not what its reference says");
    }
    let Ok(reader) = PageReader::open(page) else {
        return Err("a partition tail page is damaged");
    };
    if reader.opaque().part_id != part_id
        || reader.opaque().generation == 0
        || reader.opaque().flags != 0
    {
        return Err("a partition tail page is damaged");
    }
    if validate_part_tail_payload(page).is_err() {
        return Err("a partition tail page is damaged");
    }
    decode_part_tail_page(page, BlockNo::new(blk), part_id)
        .map_err(|_| "a partition tail page is damaged")
}

/// Validates and extracts all block numbers of a KeyJournal header (`walk_journal`).
pub fn walk_journal_blocks(page: &[u8; BLCKSZ], jrnl_blk: u32) -> Result<Vec<u32>, &'static str> {
    if !check_walk_page(page, SiftPageType::KeyJrnl as u16, SIFT_KJ_MAGIC, true) {
        return Err("a page is not what its reference says");
    }
    let payload = &page[SIFT_PAGE_DATA_OFFSET..];
    // `SiftKeyJrnlHeader`: magic(0), version(4), nslots(6), crc32c(8), flags(12),
    // trim(16), witness[2](20), baseline_xid(28), lineage(32), slot_blk[SIFT_KJ_SLOTS](40).
    let nslots = le::u16_at(payload, 6) as usize;
    if nslots != SIFT_KJ_SLOTS {
        return Err("the key journal header is not what the metapage says");
    }
    let mut blks = Vec::with_capacity(1 + nslots);
    blks.push(jrnl_blk);
    for i in 0..nslots {
        blks.push(le::u32_at(payload, 40 + i * 4));
    }
    Ok(blks)
}

/* ---- Metapage open & page_expect validation (`meta.c`) ---- */

/// Returns `true` for page types that must always carry a non-zero generation (`page_is_recycled_by_gen`).
#[inline]
pub const fn page_is_recycled_by_gen(page_type: u16) -> bool {
    matches!(
        page_type,
        x if x == SiftPageType::PartDir as u16
            || x == SiftPageType::L0Slab as u16
            || x == SiftPageType::PendDel as u16
            || x == SiftPageType::ColDelta as u16
            || x == SiftPageType::ColDeltaDir as u16
            || x == SiftPageType::PartTail as u16
    )
}

/// Checks `sift_page_expect_snap` invariants on a raw page buffer.
/// Returns `Ok(())` if valid, `Err(true)` if invalid layout, `Err(false)` if opaque mismatch.
pub fn check_page_expect(
    page: &[u8; BLCKSZ],
    expect_type: u16,
    expect_gen: u64,
    expect_part_id: u32,
    part_id_any: u32,
) -> Result<(), bool> {
    let Ok(reader) = PageReader::open(page) else {
        return Err(true);
    };
    let o = reader.opaque();
    if o.page_type != expect_type
        || (expect_part_id != part_id_any && o.part_id != expect_part_id)
        || (expect_gen != 0 && o.generation != expect_gen)
        || (expect_gen == 0 && o.generation == 0 && page_is_recycled_by_gen(expect_type))
        || o.flags != 0
    {
        return Err(false);
    }
    Ok(())
}

#[derive(Debug)]
pub struct ValidateStoreOpenMetaArgs<'a0, 'a1, 'a2> {
    pub page: &'a0 [u8; BLCKSZ],
    pub am_kind: u16,
    pub min_size: usize,
    pub known_compat: u64,
    pub for_write: bool,
    pub rel_name: &'a1 str,
    pub is_table: bool,
    pub index_ident: &'a2 str,
}
/// Validates Block 0 metapage headers, version, AM kind, CRC32C, struct size, and compat flags
/// (`sift_store_open_meta` + `sift_meta_check_compat` in `meta.c`).
pub fn validate_store_open_meta(
    ValidateStoreOpenMetaArgs {
        page,
        am_kind,
        min_size,
        known_compat,
        for_write,
        rel_name,
        is_table,
        index_ident,
    }: ValidateStoreOpenMetaArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    let kind_label = if is_table { "sift_table" } else { "sift index" };
    let rebuild_hint = || {
        if is_table {
            "Rebuild the table with VACUUM FULL or dump and reload it before upgrading.".to_owned()
        } else {
            format!(
                "Run REINDEX INDEX {index_ident} to rebuild it in format major {SIFT_FORMAT2_MAJOR}."
            )
        }
    };

    let corrupt = |msg: String| SiftError::corrupt_index(msg);
    let reader =
        PageReader::open(page).map_err(|_| corrupt("Block 0 is not a metapage.".to_owned()))?;
    let payload = reader.payload();
    if reader.opaque().page_type != SiftPageType::Meta as u16 || payload.len() < 10 {
        return Err(corrupt("Block 0 is not a metapage.".to_owned()));
    }
    let magic = le::u32_at(payload, 0);
    if magic != SIFT_MAGIC {
        return Err(corrupt(format!(
            "The metapage magic 0x{magic:08x} does not match 0x{SIFT_MAGIC:08x}."
        )));
    }
    let fmt_major = le::u16_at(payload, 4);
    let fmt_minor = le::u16_at(payload, 6);
    if fmt_major != SIFT_FORMAT2_MAJOR {
        return Err(SiftError::prereq(
            format!(
                "{kind_label} \"{rel_name}\" uses on-disk format major {fmt_major}.{fmt_minor}, but this pg_sift requires format major {SIFT_FORMAT2_MAJOR}"
            ),
            rebuild_hint(),
        ));
    }
    if fmt_minor > SIFT_FORMAT2_MINOR {
        return Err(SiftError::unsupported(
            format!(
                "{kind_label} \"{rel_name}\" uses on-disk format {fmt_major}.{fmt_minor}, but this pg_sift reads up to {SIFT_FORMAT2_MAJOR}.{SIFT_FORMAT2_MINOR}"
            ),
            "Install the pg_sift release that wrote the relation.",
        ));
    }
    let hdr_am = le::u16_at(payload, 8);
    if hdr_am != am_kind {
        return Err(corrupt(format!(
            "The metapage is of access method {hdr_am}, not {am_kind}."
        )));
    }
    let struct_size = usize::from(le::u16_at(payload, 10));
    if payload.len() != struct_size || struct_size < SiftMetaCommon::WIRE_SIZE {
        return Err(corrupt(format!(
            "The metapage holds {} bytes in a struct of {struct_size} bytes.",
            payload.len()
        )));
    }
    let stored_crc = le::u32_at(payload, 12);
    let calc_crc = sift_f2_wire::page::crc32c(&payload[16..struct_size]);
    if stored_crc != calc_crc {
        return Err(corrupt(
            "The metapage checksum does not match its bytes.".to_owned(),
        ));
    }
    if struct_size < min_size {
        return Err(SiftError::prereq(
            format!(
                "{kind_label} \"{rel_name}\" has a metapage of {struct_size} bytes, written by a pre-release layout of format major {SIFT_FORMAT2_MAJOR}; this pg_sift needs {min_size} bytes"
            ),
            rebuild_hint(),
        ));
    }
    let compat_flags = le::u64_at(payload, 16);
    let ro_compat_flags = le::u64_at(payload, 24);
    validate_meta_compat(
        rel_name,
        compat_flags,
        ro_compat_flags,
        known_compat,
        for_write,
    )
}

/// Validates compat and ro_compat bitmasks (`sift_meta_check_compat` in `meta.c`).
pub fn validate_meta_compat(
    rel_name: &str,
    compat_flags: u64,
    ro_compat_flags: u64,
    known_compat: u64,
    for_write: bool,
) -> Result<(), SiftError> {
    let unknown_compat = compat_flags & !known_compat;
    if unknown_compat != 0 {
        return Err(SiftError::unsupported(
            format!("sift index \"{rel_name}\" needs features this pg_sift does not have"),
            "Install the pg_sift release that wrote the index.",
        )
        .with_detail(format!(
            "Required feature bits 0x{unknown_compat:x} are unknown."
        )));
    }
    let unknown_ro = ro_compat_flags & !SIFT_KNOWN_ROCOMPAT_MASK;
    if for_write && unknown_ro != 0 {
        return Err(SiftError::unsupported(
            format!("sift index \"{rel_name}\" can be read but not written by this pg_sift"),
            "Install the pg_sift release that wrote the index.",
        )
        .with_detail(format!(
            "Write-protected feature bits 0x{unknown_ro:x} are unknown."
        )));
    }
    Ok(())
}

/// Convenience helper using `SIFT_KNOWN_COMPAT_MASK`.
pub const fn default_known_compat() -> u64 {
    SIFT_KNOWN_COMPAT_MASK
}

/// Complete allocator walk output (`walk_allocator` in `block_walk.c`).
#[derive(Clone, Debug)]
pub struct AllocatorWalkOutput {
    pub pool_lo: u32,
    pub pool_mask: u32,
    pub struct_extents: Vec<(u32, u32)>,
    pub list_pages: Vec<u32>,
    pub free_extents: Vec<(u32, u32)>,
    pub slab_free_runs: Vec<(u32, u32)>,
}

/// Walks the FSM root, slab directory chain, all 11 free-class lists, MVCC quarantine list,
/// structural queue, and slab free runs using `sift-f2-fsm` (`walk_allocator` in `block_walk.c`).
pub fn walk_allocator_blocks(
    root_buf: &[u8; BLCKSZ],
    nblocks: u32,
    walk_free: bool,
    mut read_chain_page: impl FnMut(u32) -> Result<[u8; BLCKSZ], SiftError>,
    mut read_list_page: impl FnMut(u32, u16) -> Result<[u8; BLCKSZ], SiftError>,
    mut check_interrupts: impl FnMut() -> Result<(), SiftError>,
) -> Result<AllocatorWalkOutput, SiftError> {
    use sift_f2_fsm::ops::slab_free_runs;
    use sift_f2_fsm::pages::{FsmChainPage, FsmRootPage};
    use sift_f2_fsm::repack::walk_list_pages;
    use sift_f2_fsm::struct_queue::validate_struct_queue_entries;
    use sift_f2_fsm::wire::{SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_NCLASSES};

    let root = FsmRootPage::decode(root_buf)?;
    let max_steps = nblocks as usize;
    let mut chain_pages = Vec::new();
    let mut chain_blks = Vec::new();
    let mut cur = root.chain;
    while cur != 0 {
        if chain_blks.len() > max_steps {
            return Err(SiftError::corrupt_index(
                "The chain of metadata slabs loops.",
            ));
        }
        let buf = read_chain_page(cur)?;
        let cp = FsmChainPage::decode(BlockNo::new(cur), &buf)?;
        chain_blks.push(cur);
        cur = cp.chain;
        chain_pages.push(cp);
    }

    let mut list_pages = Vec::new();
    let mut free_extents = Vec::new();
    for k in 0..SIFT_FSM_NCLASSES {
        let (_, exts, pgs) = walk_list_pages(
            root.meta.class_head[k],
            k as u16,
            max_steps,
            |blk| read_list_page(blk, k as u16),
            &mut check_interrupts,
        )?;
        list_pages.extend(pgs);
        if walk_free {
            free_extents.extend(exts.into_iter().map(|e| (e.start, e.nblocks)));
        }
    }
    let (_, q_exts, q_pgs) = walk_list_pages(
        root.meta.quarantine_head,
        SIFT_FSM_CLASS_QUEUE,
        max_steps,
        |blk| read_list_page(blk, SIFT_FSM_CLASS_QUEUE),
        &mut check_interrupts,
    )?;
    list_pages.extend(q_pgs);
    if walk_free {
        free_extents.extend(q_exts.into_iter().map(|e| (e.start, e.nblocks)));
    }

    let (st_tail, st_exts, st_pgs) = walk_list_pages(
        root.struct_queue.head,
        SIFT_FSM_CLASS_STRUCT_Q,
        max_steps,
        |blk| read_list_page(blk, SIFT_FSM_CLASS_STRUCT_Q),
        &mut check_interrupts,
    )?;
    if st_tail != root.struct_queue.tail
        || st_exts.len() as u32 != root.struct_queue.extents
        || u64::from(root.struct_queue.extents) != root.struct_queue.blocks
        || root.struct_queue.reserved != 0
        || (root.has_replay_fence && root.fence.epoch > root.struct_queue.struct_epoch)
    {
        return Err(SiftError::corrupt_index(
            "The structural queue disagrees with the allocator root.",
        ));
    }
    validate_struct_queue_entries(&st_exts, root.struct_queue.struct_epoch)?;
    list_pages.extend(st_pgs);
    list_pages.extend(chain_blks);

    let struct_extents: Vec<(u32, u32)> =
        st_exts.into_iter().map(|e| (e.start, e.nblocks)).collect();

    let mut all_slabs = root.slabs.clone();
    for cp in &chain_pages {
        all_slabs.extend_from_slice(&cp.slabs);
    }
    sift_host::sort::sort_by_key(&mut all_slabs[..], |s| s.start);

    let mut free_runs = Vec::new();
    for s in &all_slabs {
        free_runs.extend(slab_free_runs(s));
    }

    Ok(AllocatorWalkOutput {
        pool_lo: root.meta.pool_lo,
        pool_mask: root.meta.pool_mask,
        struct_extents,
        list_pages,
        free_extents,
        slab_free_runs: free_runs,
    })
}
