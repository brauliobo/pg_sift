use crate::abi::SIFT_PAGE_DATA_OFFSET;
use crate::f2::consts::SIFT_AM_COL;
use crate::f2::manifest::core_io::sift_rs_f2_meta_seal;
use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::abi::consts::SIFT_MAGIC;
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::root::cache::CShmIndexMeta;
use crate::f2::storage::root::leaf;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::handles::SMgrRelationData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_manifest::wire::{
    SIFT_COL_MAINT_ERR_LEN, SIFT_FIRST_SLAB_BLKNO, SIFT_FIRST_SLAB_BLOCKS, SIFT_META_INLINE_MAGIC,
    SIFT_META_INLINE_MAX_PARTS, SIFT_META_INLINE_PARTDIR, SIFT_META_INLINE_VERSION,
    SIFT_OWNER_HEIGHT, SIFT_OWNER_LAYOUT, SiftColMetaPageData, SiftMetaInlineHeader, SiftOwnerRoot,
};
use sift_f2_wire::caps::{
    SIFT_COMPAT_FSM_STRUCT_Q, SIFT_COMPAT_PACK_OWNERS, SIFT_COMPAT_PART_L1_COUNT,
    SIFT_COMPAT_PART_TAIL, SIFT_COMPAT_PARTITIONED, SIFT_COMPAT_TIME_BOUNDS, SIFT_F2_FMT_2_1,
    SIFT_F2_FMT_2_3, SIFT_F2_FMT_2_4, SIFT_F23_PTAL_V2, SIFT_F23_SCOPE_NATIVE,
    SIFT_F24_LOGICAL_LINEAGE, SIFT_F25_COL_SYNOPSIS, SIFT_FORMAT2_MAJOR,
    SIFT_META_TAIL_SYNOPSIS_MASK, SIFT_ROCOMPAT_FSM_ROOT_V2, SIFT_ROCOMPAT_META_INLINE,
    SIFT_ROCOMPAT_PREAGG_EXTREMA, SiftMetaCommon,
};
use sift_f2_wire::page::SIFT_FSM_BLKNO;
use sift_host::SiftError;
const SIFT_AM_TABLE: i32 = 3;
use crate::f2::consts::SIFT_AM_SCOPE;
use crate::f2::storage::abi::consts::{
    SIFT_META_FLAG_DELETES_HEARD, SIFT_META_FLAG_L0_COUNT, SIFT_META_FLAG_QUARANTINED,
};
const SIFT_META_FLAG_QUARANTINE_INFO: u32 = 1 << 6;
use crate::f2::storage::abi::consts::SIFT_META_FLAG_TRACK_PROBED;
const SIFT_SHM_SLOT_PRIVATE: u32 = 1 << 3;
use crate::f2::storage::root::api::check_pg_st as check_pg;
#[inline]
const fn col_meta_size(m: &SiftColMetaPageData) -> usize {
    size_of::<SiftColMetaPageData>()
        + if (m.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0 {
            size_of::<SiftOwnerRoot>()
        } else {
            0
        }
}
#[inline]
const fn col_meta_base_size(m: &SiftColMetaPageData) -> usize {
    col_meta_size(m) + (m.inline_len as usize)
}
#[inline]
unsafe fn page_meta<'a>(page: *mut u8) -> &'a mut SiftColMetaPageData {
    unsafe {
        &mut *page
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>()
    }
}
#[inline]
unsafe fn inline_hdr(page: *const u8) -> *const SiftMetaInlineHeader {
    unsafe {
        let data = page.add(SIFT_PAGE_DATA_OFFSET);
        let m = &*data.cast::<SiftColMetaPageData>();
        data.add(m.inline_off as usize).cast()
    }
}
pub unsafe extern "C" fn sift_col_meta_shm(
    rel: *mut HostRel,
    m: *const SiftColMetaPageData,
) -> CShmIndexMeta {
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
            locator: CRelFileLocator {
                spc_oid: c.spc_oid,
                db_oid: c.db_oid,
                rel_number: c.rel_number,
            },
            state_flags: if c.temporary {
                SIFT_SHM_SLOT_PRIVATE
            } else {
                0
            },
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
            oldest_active_xid: mr.oldest_active_xid as u32,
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
pub unsafe extern "C" fn sift_col_meta_recheck_version(rel: *mut sift_abi::HostRel) -> u64 {
    let mut c = 0;
    let mut eb = SiftErrBuf::default();
    let st = unsafe { leaf::f2r_manifest_version(rel, &mut c, &mut eb) };
    check_pg(st, &eb);
    c
}
struct HeardArg {
    heard: bool,
    probed_only: bool,
    try_only: bool,
    witness: u32,
    xid: u32,
}
unsafe extern "C" fn edit_heard_cb(
    m: *mut SiftColMetaPageData,
    arg: *const c_void,
    check_only: bool,
) -> bool {
    let (m, a) = unsafe { (&mut *m, &*arg.cast::<HeardArg>()) };
    if check_only {
        if a.try_only {
            return (m.state_flags & (SIFT_META_FLAG_TRACK_PROBED | SIFT_META_FLAG_QUARANTINED))
                == SIFT_META_FLAG_TRACK_PROBED
                && m.track_witness == a.witness
                && m.track_xid == a.xid;
        }
        if a.probed_only {
            return !((m.state_flags & SIFT_META_FLAG_TRACK_PROBED) != 0
                && m.track_witness == a.witness
                && m.track_xid == a.xid
                && (m.state_flags & SIFT_META_FLAG_DELETES_HEARD) == 0);
        }
        return true;
    }
    if a.probed_only {
        m.state_flags =
            (m.state_flags | SIFT_META_FLAG_TRACK_PROBED) & !SIFT_META_FLAG_DELETES_HEARD;
        m.track_witness = a.witness;
        m.track_xid = a.xid;
    } else if a.heard {
        m.state_flags |= SIFT_META_FLAG_DELETES_HEARD | SIFT_META_FLAG_TRACK_PROBED;
        m.track_witness = a.witness;
        m.track_xid = a.xid;
    } else {
        m.state_flags &= !(SIFT_META_FLAG_DELETES_HEARD | SIFT_META_FLAG_TRACK_PROBED);
        m.track_witness = 0;
        m.track_xid = 0;
    }
    true
}
fn run_meta_edit(
    rel: *mut HostRel,
    cb: unsafe extern "C" fn(*mut SiftColMetaPageData, *const c_void, bool) -> bool,
    arg: *const c_void,
    skip_rec: bool,
    try_lock: bool,
) -> bool {
    crate::f2::manifest::pg_io::pg_call_res(rel, || {
        crate::f2::storage::root::rel::meta_ops::meta_edit_inner(rel, cb, arg, skip_rec, try_lock)
    })
}
pub(crate) fn set_heard_inner(
    rel: *mut HostRel,
    heard: bool,
    witness: u32,
    xid: u32,
) -> Result<(), SiftError> {
    let a = HeardArg {
        heard,
        probed_only: false,
        try_only: false,
        witness,
        xid,
    };
    crate::f2::storage::root::rel::meta_ops::meta_edit_inner(
        rel,
        edit_heard_cb,
        (&raw const a).cast(),
        false,
        false,
    )
    .map(|_| ())
}
pub(crate) fn try_heard_inner(
    rel: *mut HostRel,
    witness: u32,
    xid: u32,
) -> Result<bool, SiftError> {
    let a = HeardArg {
        heard: true,
        probed_only: false,
        try_only: true,
        witness,
        xid,
    };
    crate::f2::storage::root::rel::meta_ops::meta_edit_inner(
        rel,
        edit_heard_cb,
        (&raw const a).cast(),
        false,
        true,
    )
}
pub(crate) fn set_copy_trigger_inner(rel: *mut HostRel, trigger: u32) -> Result<(), SiftError> {
    crate::f2::storage::root::rel::meta_ops::meta_edit_inner(
        rel,
        edit_copy_trig_cb,
        (&raw const trigger).cast(),
        true,
        false,
    )
    .map(|_| ())
}
pub(crate) fn set_probed_inner(rel: *mut HostRel, witness: u32, xid: u32) -> Result<(), SiftError> {
    let a = HeardArg {
        heard: false,
        probed_only: true,
        try_only: false,
        witness,
        xid,
    };
    crate::f2::storage::root::rel::meta_ops::meta_edit_inner(
        rel,
        edit_heard_cb,
        (&raw const a).cast(),
        false,
        false,
    )
    .map(|_| ())
}
pub unsafe extern "C" fn sift_col_meta_set_probed(rel: *mut HostRel, witness: u32, xid: u32) {
    crate::f2::manifest::pg_io::pg_call_res(rel, || set_probed_inner(rel, witness, xid));
}
unsafe extern "C" fn edit_copy_trig_cb(
    m: *mut SiftColMetaPageData,
    arg: *const c_void,
    check_only: bool,
) -> bool {
    if !check_only {
        unsafe { (*m).next_vblock = u64::from(arg.cast::<u32>().read_unaligned()) };
    }
    true
}
struct FailNote {
    errcode: u32,
    now_ts: i64,
    msg: [u8; SIFT_COL_MAINT_ERR_LEN],
}
unsafe extern "C" fn edit_fail_cb(
    m: *mut SiftColMetaPageData,
    arg: *const c_void,
    check_only: bool,
) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
        if check_only {
            return true;
        }
        let (m, n) = unsafe { (&mut *m, &*arg.cast::<FailNote>()) };
        let keep_first =
            m.failures_consec > 0 && m.maint_errcode == n.errcode && m.maint_errmsg[0] != 0;
        m.failures_consec = m.failures_consec.saturating_add(1).min(u32::MAX - 1);
        m.failures_total = m.failures_total.saturating_add(1).min(u32::MAX - 1);
        m.maint_failed_at = n.now_ts;
        if (m.state_flags & SIFT_META_FLAG_QUARANTINE_INFO) != 0 || keep_first {
            return true;
        }
        m.maint_errcode = n.errcode;
        m.maint_errmsg = n.msg;
        true
    })
}
pub unsafe extern "C" fn sift_col_meta_note_failure(
    rel: *mut HostRel,
    err: *const sift_abi::PgErrorData,
) {
    let mut note = FailNote {
        errcode: 0,
        now_ts: 0,
        msg: [0u8; SIFT_COL_MAINT_ERR_LEN],
    };
    let mut c = leaf::RootErrorNote::default();
    unsafe {
        leaf::f2r_error_note(
            err.cast(),
            note.msg.as_mut_ptr(),
            SIFT_COL_MAINT_ERR_LEN,
            &mut c,
        )
    };
    note.errcode = c.sqlstate;
    note.now_ts = c.ts;
    run_meta_edit(rel, edit_fail_cb, (&raw const note).cast(), true, false);
}
pub unsafe fn sift_col_meta_inline(page: *const u8) -> *const CSiftPartitionEntry {
    unsafe {
        let h = inline_hdr(page);
        h.byte_add((*h).parts_off as usize).cast()
    }
}
pub(crate) unsafe fn copy_inline_inner(
    page: *const u8,
    inline_entries: *mut *mut CSiftPartitionEntry,
    n: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        *inline_entries = ptr::null_mut();
        *n = 0;
        let m = &*page
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>();
        if m.inline_len != 0 {
            let cnt = c_int::from((*inline_hdr(page)).n_inline_parts);
            *n = cnt;
            let bytes = (cnt.max(1) as usize) * size_of::<CSiftPartitionEntry>();
            let dst = pg_alloc_cur(bytes, false)?.cast::<CSiftPartitionEntry>();
            sift_pg_base::guard::copy_opt(sift_col_meta_inline(page), dst, cnt.max(0) as usize);
            *inline_entries = dst;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_col_meta_copy_inline(
    page: *const u8,
    inline_entries: *mut *mut CSiftPartitionEntry,
    n: *mut c_int,
) {
    crate::f2::manifest::pg_io::pg_call_res(ptr::null_mut(), || unsafe {
        copy_inline_inner(page, inline_entries, n)
    });
}
pub unsafe fn sift_col_meta_set_inline(p0: *mut u8, ents: *const CSiftPartitionEntry, n: c_int) {
    unsafe {
        let m = page_meta(p0);
        let msz = col_meta_size(m);
        let h = p0
            .add(SIFT_PAGE_DATA_OFFSET + msz)
            .cast::<SiftMetaInlineHeader>();
        let mut saved_tail = [0u8; SIFT_PAGE_PAYLOAD];
        let mut saved_len = 0usize;
        let old_base_end = col_meta_base_size(m);
        let keep_col_syn = (m.common.compat_flags & SIFT_F25_COL_SYNOPSIS) != 0
            && (m.common.struct_size as usize) > old_base_end
            && (m.common.struct_size as usize) - old_base_end <= SIFT_PAGE_PAYLOAD;
        if keep_col_syn {
            saved_len = (m.common.struct_size as usize) - old_base_end;
            sift_pg_base::guard::copy_opt(
                p0.add(SIFT_PAGE_DATA_OFFSET + old_base_end),
                saved_tail.as_mut_ptr(),
                saved_len,
            );
        }
        m.common.compat_flags &= !SIFT_META_TAIL_SYNOPSIS_MASK;
        let new_base_end = if n < 0 {
            m.inline_off = 0;
            m.inline_len = 0;
            sift_pg_base::guard::opt_slice_mut(
                h.cast::<u8>(),
                size_of::<SiftMetaInlineHeader>()
                    + SIFT_META_INLINE_MAX_PARTS * size_of::<CSiftPartitionEntry>(),
            )
            .fill(0);
            msz
        } else {
            let nu = n as usize;
            *h = SiftMetaInlineHeader {
                magic: SIFT_META_INLINE_MAGIC,
                version: SIFT_META_INLINE_VERSION,
                flags: SIFT_META_INLINE_PARTDIR,
                time_leaf: [-1, -1],
                n_inline_scopes: 0,
                n_inline_cols: 0,
                n_inline_parts: n as u16,
                pad: 0,
                scopes_off: 0,
                colstats_off: 0,
                parts_off: size_of::<SiftMetaInlineHeader>() as u32,
            };
            let dst_ents = h.cast::<u8>().add(size_of::<SiftMetaInlineHeader>());
            if nu > 0 {
                sift_pg_base::guard::copy_opt(
                    ents.cast::<u8>(),
                    dst_ents,
                    nu * size_of::<CSiftPartitionEntry>(),
                );
            }
            if nu < SIFT_META_INLINE_MAX_PARTS {
                sift_pg_base::guard::opt_slice_mut(
                    dst_ents.add(nu * size_of::<CSiftPartitionEntry>()),
                    (SIFT_META_INLINE_MAX_PARTS - nu) * size_of::<CSiftPartitionEntry>(),
                )
                .fill(sift_pg_base::zero::FromZeros::new_zeroed());
            }
            m.inline_off = msz as u16;
            m.inline_len =
                (size_of::<SiftMetaInlineHeader>() + nu * size_of::<CSiftPartitionEntry>()) as u16;
            m.common.ro_compat_flags |= SIFT_ROCOMPAT_META_INLINE;
            (m.inline_off as usize) + (m.inline_len as usize)
        };
        if keep_col_syn && new_base_end + saved_len <= SIFT_PAGE_PAYLOAD {
            sift_pg_base::guard::copy_opt(
                saved_tail.as_ptr(),
                p0.add(SIFT_PAGE_DATA_OFFSET + new_base_end),
                saved_len,
            );
            m.common.compat_flags |= SIFT_F25_COL_SYNOPSIS;
            sift_rs_f2_meta_seal(p0, new_base_end + saved_len);
        } else {
            sift_rs_f2_meta_seal(p0, new_base_end);
        }
    }
}
struct BuildPagesArg {
    am: i32,
    compat_flags: u64,
    schema_hash: u32,
    state_flags: u32,
    minor: u16,
    tail_backed: bool,
}
unsafe extern "C" fn build_pages_cb(p0: *mut u8, p1: *mut u8, p2: *mut u8, arg: *const c_void) {
    unsafe {
        let a = &*arg.cast::<BuildPagesArg>();
        crate::f2::storage::root::rel::meta_ops::meta_init_three_pages(p0, p1, p2, a.tail_backed);
        let hw = SIFT_FIRST_SLAB_BLKNO + SIFT_FIRST_SLAB_BLOCKS;
        let m = page_meta(p0);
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
            let oroot = p0
                .add(SIFT_PAGE_DATA_OFFSET + size_of::<SiftColMetaPageData>())
                .cast::<SiftOwnerRoot>();
            *oroot = SiftOwnerRoot {
                blk: INVALID_BLOCK_NUMBER,
                layout: SIFT_OWNER_LAYOUT,
                height: SIFT_OWNER_HEIGHT,
                reserved: 0,
                generation: 0,
            };
        }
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
        m.oldest_active_xid = 0;
        m.scope_dir_blk = INVALID_BLOCK_NUMBER;
        m.derived_link_blk = INVALID_BLOCK_NUMBER;
        m.tier_dir_blk = INVALID_BLOCK_NUMBER;
        m.jrnl_blk = INVALID_BLOCK_NUMBER;
        let p1_ent = p1
            .add(SIFT_PAGE_DATA_OFFSET + 24)
            .cast::<CSiftPartitionEntry>();
        sift_col_meta_set_inline(p0, p1_ent, 1);
    }
}
fn prepare_build_arg(
    am: i32,
    compat_flags: u64,
    schema_hash: u32,
    state_flags: u32,
) -> BuildPagesArg {
    let mut c = leaf::RootNewFormat::default();
    let mut eb = SiftErrBuf::default();
    let st = unsafe { leaf::f2r_new_format(am, &mut c, &mut eb) };
    check_pg(st, &eb);
    let blcksz = c.block_size as i32;
    if (am == SIFT_AM_COL || am == SIFT_AM_TABLE) && blcksz != 8192 {
        crate::f2::manifest::pg_io::pg_call_res(ptr::null_mut(), || -> Result<(), SiftError> {
            Err(SiftError::new(sift_host::SiftErrorKind::HostSqlState {
                sqlstate: sift_col_am::am_orch::make_sqlstate(b'0', b'A', b'0', b'0', b'0') as u32,
                msg: "sift: packed ownership requires 8 KiB database pages".to_owned(),
                detail: format!("This server uses {blcksz}-byte pages."),
                hint: String::new(),
            }))
        });
    }
    BuildPagesArg {
        am,
        compat_flags,
        schema_hash,
        state_flags,
        minor: c.minor,
        tail_backed: c.modern,
    }
}
pub unsafe extern "C" fn sift_col_meta_init(
    rel: *mut HostRel,
    am: i32,
    compat_flags: u64,
    schema_hash: u32,
    state_flags: u32,
) {
    let a = prepare_build_arg(am, compat_flags, schema_hash, state_flags);
    crate::f2::manifest::pg_io::pg_call_res(rel, || {
        crate::f2::storage::root::rel::meta_ops::meta_init_inner(
            rel,
            build_pages_cb,
            (&raw const a).cast(),
        )
    });
}
pub unsafe extern "C" fn sift_col_meta_init_fork(
    rel: *mut HostRel,
    am: i32,
    compat_flags: u64,
    schema_hash: u32,
    state_flags: u32,
) {
    let a = prepare_build_arg(am, compat_flags, schema_hash, state_flags);
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        leaf::f2r_write_pages(
            rel,
            core::ptr::null_mut(),
            0,
            true,
            build_pages_cb,
            (&raw const a).cast(),
            &mut eb,
        )
    };
    check_pg(st, &eb);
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
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        leaf::f2r_write_pages(
            core::ptr::null_mut(),
            srel.cast(),
            fork,
            use_wal,
            build_pages_cb,
            (&raw const a).cast(),
            &mut eb,
        )
    };
    check_pg(st, &eb);
}
