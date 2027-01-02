use crate::abi::SIFT_PAGE_DATA_OFFSET;
use crate::f2::consts::SIFT_AM_COL;
use crate::f2::manifest::fsm::core::sift_fsm_build_root;
use crate::f2::manifest::page::Page;
use crate::f2::manifest::pg_io::pg_call_res;
use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::abi::consts::SIFT_MAGIC;
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::root::cache::CShmIndexMeta;
use crate::f2::storage::root::leaf;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_manifest::meta::meta_seal_buf;
use sift_f2_manifest::partdir::build_initial_partdir_root;
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_f2_manifest::wire::{
    SIFT_COL_MAINT_ERR_LEN, SIFT_FIRST_SLAB_BLKNO, SIFT_FIRST_SLAB_BLOCKS, SIFT_META_INLINE_MAGIC,
    SIFT_META_INLINE_MAX_PARTS, SIFT_META_INLINE_PARTDIR, SIFT_META_INLINE_VERSION, SIFT_OWNER_HEIGHT,
    SIFT_OWNER_LAYOUT, SiftColMetaPageData, SiftMetaInlineHeader, SiftOwnerRoot,
};
use sift_f2_wire::caps::{
    SIFT_COMPAT_FSM_STRUCT_Q, SIFT_COMPAT_PACK_OWNERS, SIFT_COMPAT_PART_L1_COUNT, SIFT_COMPAT_PART_TAIL,
    SIFT_COMPAT_PARTITIONED, SIFT_COMPAT_TIME_BOUNDS, SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_3, SIFT_F2_FMT_2_4,
    SIFT_F23_PTAL_V2, SIFT_F23_SCOPE_NATIVE, SIFT_F24_LOGICAL_LINEAGE, SIFT_F25_COL_SYNOPSIS, SIFT_FORMAT2_MAJOR,
    SIFT_META_TAIL_SYNOPSIS_MASK, SIFT_ROCOMPAT_FSM_ROOT_V2, SIFT_ROCOMPAT_META_INLINE, SIFT_ROCOMPAT_PREAGG_EXTREMA,
    SiftMetaCommon,
};
use sift_f2_wire::page::{PageWriter, SIFT_FSM_BLKNO, SiftPageType};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice};
use sift_pg_sys::pg::SMgrRelationData;
const SIFT_AM_TABLE: i32 = 3;
use super::meta_ops::meta_edit_inner;
use crate::f2::consts::SIFT_AM_SCOPE;
use crate::f2::storage::abi::consts::SIFT_META_FLAG_L0_COUNT;
use sift_f2_manifest::meta::edit::MetaEdit;
const SIFT_SHM_SLOT_PRIVATE: u32 = 1 << 3;
use crate::f2::storage::root::api::check_pg_st as check_pg;
#[inline]
pub(super) const fn col_meta_size(m: &SiftColMetaPageData) -> usize {
    size_of::<SiftColMetaPageData>()
        + if (m.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0 { size_of::<SiftOwnerRoot>() } else { 0 }
}
#[inline]
const fn col_meta_base_size(m: &SiftColMetaPageData) -> usize {
    col_meta_size(m) + (m.inline_len as usize)
}
pub unsafe extern "C" fn sift_col_meta_shm(rel: *mut HostRel, m: *const SiftColMetaPageData) -> CShmIndexMeta {
    unsafe {
        let mut c = leaf::RootRelLocator::default();
        leaf::f2r_rel_locator(rel, &mut c);
        let mr = &*m;
        let l0_plus_one = if (mr.state_flags & SIFT_META_FLAG_L0_COUNT) != 0 {
            mr.total_l0 + 1
        } else if mr.manifest_version == 1 {
            1
        } else {
            0
        };
        CShmIndexMeta {
            locator: CRelFileLocator { spc_oid: c.spc_oid, db_oid: c.db_oid, rel_number: c.rel_number },
            state_flags: if c.temporary { SIFT_SHM_SLOT_PRIVATE } else { 0 },
            manifest_version: mr.manifest_version,
            scope_dir_gen: mr.scope_dir_gen,
            partdir_root_blk: mr.partdir_root_blk,
            scope_dir_blk: mr.scope_dir_blk,
            partdir_level: mr.partdir_level as u16,
            nscopes: mr.nscopes as u16,
            npartitions: mr.npartitions,
            total_rows: mr.total_rows,
            total_dead: mr.total_dead,
            total_bytes: mr.total_bytes,
            meta_flags: mr.state_flags,
            compat_flags: mr.common.compat_flags,
            ro_compat_flags: mr.common.ro_compat_flags,
            vm_all_visible_vblocks: mr.vm_all_visible_vblocks,
            vm_all_frozen_vblocks: mr.vm_all_frozen_vblocks,
            l0_count_plus_one: l0_plus_one,
            vm_total_vblocks: mr.vm_total_vblocks,
        }
    }
}
pub fn sift_col_meta_recheck_version(rel: &sift_abi::HostRel) -> u64 {
    let mut c = 0;
    let mut eb = SiftErrBuf::default();
    let st = unsafe { leaf::f2r_manifest_version(rel.as_ptr(), &mut c, &mut eb) };
    check_pg(st, &eb);
    c
}
pub fn sift_col_meta_set_probed(rel: &HostRel, witness: u32, xid: u32) {
    pg_call_res(Some(rel), || meta_edit_inner(rel, MetaEdit::Probed { witness, xid }));
}
pub fn sift_col_meta_note_failure(rel: &HostRel, err: &sift_abi::PgErrorData) {
    let mut msg = [0u8; SIFT_COL_MAINT_ERR_LEN];
    let mut c = leaf::RootErrorNote::default();
    unsafe {
        leaf::f2r_error_note(err, msg.as_mut_ptr(), msg.len(), &mut c);
        pg_call_res(Some(rel), || {
            meta_edit_inner(rel, MetaEdit::Failure { errcode: c.sqlstate, now_ts: c.ts, msg: &msg })
        });
    }
}
pub(crate) fn copy_inline_inner<'a>(
    page: &Page,
    cx: McxtRef<'a>,
) -> Result<Option<PgSlice<'a, CSiftPartitionEntry>>, SiftError> {
    let meta = page.index_meta();
    if meta.inline_len == 0 {
        return Ok(None);
    }
    let start = SIFT_PAGE_DATA_OFFSET + usize::from(meta.inline_off);
    let inline = page
        .get(start..start + usize::from(meta.inline_len))
        .filter(|bytes| bytes.len() >= size_of::<SiftMetaInlineHeader>())
        .ok_or_else(|| SiftError::invariant("invalid inline partition header"))?;
    let header = SiftMetaInlineHeader::decode(&inline[..SiftMetaInlineHeader::WIRE_SIZE])?;
    let count = usize::from(header.n_inline_parts);
    let at = header.parts_off as usize;
    let bytes = inline
        .get(at..)
        .and_then(|rest| rest.get(..count * size_of::<CSiftPartitionEntry>()))
        .ok_or_else(|| SiftError::invariant("inline partitions exceed the metadata page"))?;
    let mut entries = cx.zeroed_slice::<CSiftPartitionEntry>(count)?;
    unsafe { sift_pg_base::guard::write_slice(entries.as_mut_ptr().cast::<u8>(), bytes) };
    Ok(Some(entries))
}
pub unsafe extern "C" fn sift_col_meta_copy_inline(
    page: *const u8,
    inline_entries: *mut *mut CSiftPartitionEntry,
    n: *mut c_int,
) {
    pg_call_res(None, || unsafe {
        let entries = copy_inline_inner(&*page.cast(), &*sift_pg_base::pg::mcxt_current())?;
        *n = entries.as_ref().map_or(0, |v| v.len() as c_int);
        *inline_entries = entries.map_or(ptr::null_mut(), |v| v.into_raw().cast());
        Ok(())
    });
}
pub(crate) fn sift_col_meta_set_inline(
    page: &mut Page,
    entries: Option<&[SiftPartitionEntry]>,
) -> Result<(), SiftError> {
    const INLINE_HEADER_BYTES: usize = SiftMetaInlineHeader::WIRE_SIZE;
    const ENTRY: usize = SiftPartitionEntry::WIRE_SIZE;
    const CAPACITY: usize = INLINE_HEADER_BYTES + SIFT_META_INLINE_MAX_PARTS * ENTRY;
    let m = page.index_meta();
    let base = col_meta_size(m);
    let old_end = col_meta_base_size(m);
    let payload = &page[SIFT_PAGE_DATA_OFFSET..][..SIFT_PAGE_PAYLOAD];
    let mut saved = [0u8; SIFT_PAGE_PAYLOAD];
    let mut len = 0;
    if m.common.compat_flags & SIFT_F25_COL_SYNOPSIS != 0 && m.common.struct_size as usize > old_end {
        let tail = payload
            .get(old_end..m.common.struct_size as usize)
            .ok_or_else(|| SiftError::corrupt_index("Column synopsis exceeds the metadata page."))?;
        len = tail.len();
        saved[..len].copy_from_slice(tail);
    }
    let start = SIFT_PAGE_DATA_OFFSET + base;
    let dst = &mut page[start..start + CAPACITY];
    let used = if let Some(entries) = entries.filter(|e| e.len() <= SIFT_META_INLINE_MAX_PARTS) {
        SiftMetaInlineHeader {
            magic: SIFT_META_INLINE_MAGIC,
            version: SIFT_META_INLINE_VERSION,
            flags: SIFT_META_INLINE_PARTDIR,
            time_leaf: [-1, -1],
            n_inline_scopes: 0,
            n_inline_cols: 0,
            n_inline_parts: entries.len() as u16,
            pad: 0,
            scopes_off: 0,
            colstats_off: 0,
            parts_off: INLINE_HEADER_BYTES as u32,
        }
        .encode(&mut dst[..INLINE_HEADER_BYTES])?;
        for (entry, bytes) in entries.iter().zip(dst[INLINE_HEADER_BYTES..].chunks_exact_mut(ENTRY)) {
            entry.encode(bytes)?;
        }
        INLINE_HEADER_BYTES + entries.len() * ENTRY
    } else {
        0
    };
    dst[used..].fill(0);
    let end = base + used;
    let m = page.index_meta_mut();
    m.common.compat_flags &= !SIFT_META_TAIL_SYNOPSIS_MASK;
    m.inline_off = if used == 0 { 0 } else { base as u16 };
    m.inline_len = used as u16;
    if used > 0 {
        m.common.ro_compat_flags |= SIFT_ROCOMPAT_META_INLINE;
    }
    if len > 0 && end + len <= SIFT_PAGE_PAYLOAD {
        m.common.compat_flags |= SIFT_F25_COL_SYNOPSIS;
        page[start + used..start + used + len].copy_from_slice(&saved[..len]);
        meta_seal_buf(page, end + len);
    } else {
        meta_seal_buf(page, end);
    }
    Ok(())
}
pub(crate) struct BuildPagesArg {
    am: i32,
    compat_flags: u64,
    schema_hash: u32,
    state_flags: u32,
    minor: u16,
    tail_backed: bool,
}
/// The metapage, the root of the partition directory and the root of the space map of a new index.
pub(super) fn build_pages([p0, p1, p2]: [&mut Page; 3], a: &BuildPagesArg) -> Result<(), SiftError> {
    let _ = PageWriter::init(p0, SiftPageType::Meta, 0, 0);
    let entry = build_initial_partdir_root(p1, a.tail_backed)?;
    sift_fsm_build_root(p2, SIFT_FIRST_SLAB_BLKNO)?;
    let hw = SIFT_FIRST_SLAB_BLKNO + SIFT_FIRST_SLAB_BLOCKS;
    let mut compat = a.compat_flags
        | SIFT_COMPAT_PARTITIONED
        | SIFT_COMPAT_TIME_BOUNDS
        | SIFT_COMPAT_FSM_STRUCT_Q
        | SIFT_COMPAT_PART_L1_COUNT;
    if a.tail_backed {
        compat |= SIFT_COMPAT_PART_TAIL;
        if a.minor >= SIFT_F2_FMT_2_3 {
            compat |= SIFT_F23_PTAL_V2;
        }
    }
    if a.am == SIFT_AM_SCOPE {
        compat |= SIFT_F23_SCOPE_NATIVE;
    }
    if a.minor >= SIFT_F2_FMT_2_4 {
        compat |= SIFT_F24_LOGICAL_LINEAGE;
    }
    let mut ro_compat = SIFT_ROCOMPAT_FSM_ROOT_V2;
    if a.minor >= SIFT_F2_FMT_2_1 {
        ro_compat |= SIFT_ROCOMPAT_PREAGG_EXTREMA;
    }
    let m = p0.index_meta_mut();
    m.common = SiftMetaCommon {
        magic: SIFT_MAGIC,
        format_major: SIFT_FORMAT2_MAJOR,
        format_minor: a.minor,
        am_kind: a.am as u16,
        struct_size: 0,
        crc32c: 0,
        compat_flags: compat,
        ro_compat_flags: ro_compat,
    };
    if a.am == SIFT_AM_COL || a.am == SIFT_AM_TABLE {
        m.common.compat_flags |= SIFT_COMPAT_PACK_OWNERS;
        *p0.owner_root_mut() = SiftOwnerRoot {
            blk: INVALID_BLOCK_NUMBER,
            layout: SIFT_OWNER_LAYOUT,
            height: SIFT_OWNER_HEIGHT,
            reserved: 0,
            generation: 0,
        };
    }
    let m = p0.index_meta_mut();
    m.schema_hash = a.schema_hash;
    m.state_flags = a.state_flags | SIFT_META_FLAG_L0_COUNT;
    m.next_gen = 1;
    m.next_part_id = 2;
    m.manifest_version = 1;
    m.partdir_root_blk = SIFT_FIRST_SLAB_BLKNO;
    m.fsm_meta_blk = SIFT_FSM_BLKNO;
    m.high_water = hw;
    m.meta_slab_end = hw;
    m.npartitions = 1;
    m.scope_dir_blk = INVALID_BLOCK_NUMBER;
    m.derived_link_blk = INVALID_BLOCK_NUMBER;
    m.tier_dir_blk = INVALID_BLOCK_NUMBER;
    m.jrnl_blk = INVALID_BLOCK_NUMBER;
    sift_col_meta_set_inline(p0, Some(core::slice::from_ref(&entry)))
}
unsafe extern "C" fn build_pages_cb(p0: *mut u8, p1: *mut u8, p2: *mut u8, arg: *const c_void) {
    // SAFETY: PostgreSQL passes three pages of a new index and the argument of `f2r_write_pages`.
    let (pages, arg) = unsafe { ([p0, p1, p2].map(|page| &mut *page.cast::<Page>()), &*arg.cast::<BuildPagesArg>()) };
    pg_call_res(None, || build_pages(pages, arg));
}
fn prepare_build_arg(am: i32, compat_flags: u64, schema_hash: u32, state_flags: u32) -> BuildPagesArg {
    let mut c = leaf::RootNewFormat::default();
    let mut eb = SiftErrBuf::default();
    let st = unsafe { leaf::f2r_new_format(am, &mut c, &mut eb) };
    check_pg(st, &eb);
    let blcksz = c.block_size as i32;
    if (am == SIFT_AM_COL || am == SIFT_AM_TABLE) && blcksz != 8192 {
        pg_call_res(None, || -> Result<(), SiftError> {
            Err(SiftError::host_sqlstate(
                sift_col_am::am_orch::make_sqlstate(b'0', b'A', b'0', b'0', b'0') as u32,
                "sift: packed ownership requires 8 KiB database pages",
            )
            .with_detail(format!("This server uses {blcksz}-byte pages.")))
        });
    }
    BuildPagesArg { am, compat_flags, schema_hash, state_flags, minor: c.minor, tail_backed: c.modern }
}
pub unsafe extern "C" fn sift_col_meta_init(
    rel: *mut HostRel,
    am: i32,
    compat_flags: u64,
    schema_hash: u32,
    state_flags: u32,
) {
    let a = prepare_build_arg(am, compat_flags, schema_hash, state_flags);
    pg_call_res(unsafe { rel.as_ref() }, || {
        crate::f2::storage::root::rel::meta_ops::meta_init_inner(unsafe { &*rel }, &a)
    });
}
fn write_meta_pages(
    rel: Option<&HostRel>,
    srel: Option<&mut SMgrRelationData>,
    fork: c_int,
    use_wal: bool,
    a: &BuildPagesArg,
) {
    let mut eb = SiftErrBuf::default();
    let rel_p = rel.map_or(core::ptr::null_mut(), HostRel::as_ptr);
    let srel_p = srel.map_or(core::ptr::null_mut(), |s| core::ptr::from_mut(s).cast());
    let st = unsafe {
        leaf::f2r_write_pages(rel_p, srel_p, fork, use_wal, build_pages_cb, core::ptr::from_ref(a).cast(), &mut eb)
    };
    check_pg(st, &eb);
}
pub unsafe extern "C" fn sift_col_meta_init_fork(
    rel: *mut HostRel,
    am: i32,
    compat_flags: u64,
    schema_hash: u32,
    state_flags: u32,
) {
    let a = prepare_build_arg(am, compat_flags, schema_hash, state_flags);
    write_meta_pages(unsafe { rel.as_ref() }, None, 0, true, &a);
}
pub unsafe extern "C" fn sift_col_meta_init_smgr(
    srel: *mut SMgrRelationData,
    fork: c_int,
    use_wal: bool,
    am: i32,
    compat_flags: u64,
    schema_hash: u32,
    state_flags: u32,
) {
    let a = prepare_build_arg(am, compat_flags, schema_hash, state_flags);
    write_meta_pages(None, unsafe { srel.as_mut() }, fork, use_wal, &a);
}
