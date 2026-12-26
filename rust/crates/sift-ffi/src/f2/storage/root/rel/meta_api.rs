//! Direct Rust C-ABI exports for Block 0 metapage operations
//! (replaces most of `src/host_pg/f2_root_pg_meta.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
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

use crate::abi::SIFT_PAGE_DATA_OFFSET;

use crate::f2_fsm_manifest_ffi::core_io_ops::sift_rs_f2_meta_seal;
use crate::f2d_storage_ffi::abi::CRelFileLocator;
use crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry;
use crate::f2d_storage_ffi::f2_cache_ffi::CShmIndexMeta;
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::r3_f2_pc_ffi::{pg_alloc_cur, sift_pg_raise_status};
use sift_host::SiftError;

#[allow(unused_imports)]
use crate::f2::consts::SIFT_AM_COL;
use crate::f2::storage::abi::consts::SIFT_MAGIC;
const SIFT_AM_TABLE: i32 = 3;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_AM_SCOPE;
use crate::f2::storage::abi::consts::SIFT_META_FLAG_DELETES_HEARD;
use crate::f2::storage::abi::consts::SIFT_META_FLAG_L0_COUNT;
use crate::f2::storage::abi::consts::SIFT_META_FLAG_QUARANTINED;
const SIFT_META_FLAG_QUARANTINE_INFO: u32 = 1 << 6;
use crate::f2::storage::abi::consts::SIFT_META_FLAG_TRACK_PROBED;
const SIFT_SHM_SLOT_PRIVATE: u32 = 1 << 3;

#[inline]
unsafe fn check_pg(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        unsafe { sift_pg_raise_status(ptr::null_mut(), st, eb) };
    }
}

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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_shm(
    rel: *mut c_void,
    m: *const SiftColMetaPageData,
) -> CShmIndexMeta {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    unsafe { c.r_void(26) };
    let mr = unsafe { &*m };
    let l0_plus_one = if (mr.state_flags & SIFT_META_FLAG_L0_COUNT) != 0 {
        mr.total_l0 + 1
    } else if mr.manifest_version == 1 {
        1
    } else {
        0
    };
    CShmIndexMeta {
        locator: CRelFileLocator {
            spc_oid: c.u[0] as u32,
            db_oid: c.u[1] as u32,
            rel_number: c.u[2] as u32,
        },
        state_flags: if c.b[0] { SIFT_SHM_SLOT_PRIVATE } else { 0 },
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_recheck_version(rel: *mut c_void) -> u64 {
    let mut c = F2rCall::new();
    c.i[0] = 0;
    c.p[0] = rel;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { c.r(27, &mut eb) };
    unsafe { check_pg(st, &eb) };
    c.u[0]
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
    let m = unsafe { &mut *m };
    let a = unsafe { &*arg.cast::<HeardArg>() };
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

unsafe fn run_meta_edit(
    rel: *mut c_void,
    cb: unsafe extern "C" fn(*mut SiftColMetaPageData, *const c_void, bool) -> bool,
    arg: *const c_void,
    skip_rec: bool,
    try_lock: bool,
) -> bool {
    crate::f2_fsm_manifest_ffi::pg_io::pg_call_res(rel, || {
        crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::meta_edit_inner(
            rel, cb, arg, skip_rec, try_lock,
        )
    })
}

pub(crate) fn set_heard_inner(
    rel: *mut c_void,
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
    crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::meta_edit_inner(
        rel,
        edit_heard_cb,
        (&raw const a).cast(),
        false,
        false,
    )
    .map(|_| ())
}

pub(crate) fn try_heard_inner(rel: *mut c_void, witness: u32, xid: u32) -> Result<bool, SiftError> {
    let a = HeardArg {
        heard: true,
        probed_only: false,
        try_only: true,
        witness,
        xid,
    };
    crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::meta_edit_inner(
        rel,
        edit_heard_cb,
        (&raw const a).cast(),
        false,
        true,
    )
}

pub(crate) fn set_copy_trigger_inner(rel: *mut c_void, trigger: u32) -> Result<(), SiftError> {
    crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::meta_edit_inner(
        rel,
        edit_copy_trig_cb,
        (&raw const trigger).cast(),
        true,
        false,
    )
    .map(|_| ())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_set_heard(
    rel: *mut c_void,
    heard: bool,
    witness: u32,
    xid: u32,
) {
    crate::f2_fsm_manifest_ffi::pg_io::pg_call_res(rel, || {
        set_heard_inner(rel, heard, witness, xid)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_try_heard(rel: *mut c_void, witness: u32, xid: u32) -> bool {
    let a = HeardArg {
        heard: true,
        probed_only: false,
        try_only: true,
        witness,
        xid,
    };
    unsafe { run_meta_edit(rel, edit_heard_cb, (&raw const a).cast(), false, true) }
}

pub(crate) fn set_probed_inner(rel: *mut c_void, witness: u32, xid: u32) -> Result<(), SiftError> {
    let a = HeardArg {
        heard: false,
        probed_only: true,
        try_only: false,
        witness,
        xid,
    };
    crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::meta_edit_inner(
        rel,
        edit_heard_cb,
        (&raw const a).cast(),
        false,
        false,
    )
    .map(|_| ())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_set_probed(rel: *mut c_void, witness: u32, xid: u32) {
    crate::f2_fsm_manifest_ffi::pg_io::pg_call_res(rel, || set_probed_inner(rel, witness, xid));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_copies_trigger(rel: *mut c_void, trigger: u32) -> bool {
    crate::f2_fsm_manifest_ffi::pg_io::pg_call_res(rel, || {
        crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::meta_copies_trigger_inner(rel, trigger)
    })
}

unsafe extern "C" fn edit_copy_trig_cb(
    m: *mut SiftColMetaPageData,
    arg: *const c_void,
    check_only: bool,
) -> bool {
    if !check_only {
        unsafe { (*m).next_vblock = u64::from(*arg.cast::<u32>()) };
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_set_copy_trigger(rel: *mut c_void, trigger: u32) {
    unsafe {
        run_meta_edit(
            rel,
            edit_copy_trig_cb,
            (&raw const trigger).cast(),
            true,
            false,
        )
    };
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
    if check_only {
        return true;
    }
    let m = unsafe { &mut *m };
    let n = unsafe { &*arg.cast::<FailNote>() };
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
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_note_failure(rel: *mut c_void, err: *const c_void) {
    let mut note = FailNote {
        errcode: 0,
        now_ts: 0,
        msg: [0u8; SIFT_COL_MAINT_ERR_LEN],
    };
    let mut c = F2rCall::new();
    c.i[0] = 8;
    c.p[0] = err.cast_mut();
    c.p[1] = note.msg.as_mut_ptr().cast();
    c.u[0] = SIFT_COL_MAINT_ERR_LEN as u64;
    unsafe { c.r_void(27) };
    note.errcode = c.u[1] as u32;
    note.now_ts = c.i[1];
    unsafe { run_meta_edit(rel, edit_fail_cb, (&raw const note).cast(), true, false) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_inline(page: *const u8) -> *const CSiftPartitionEntry {
    unsafe {
        let h = inline_hdr(page);
        h.cast::<u8>().add((*h).parts_off as usize).cast()
    }
}

pub(crate) unsafe fn copy_inline_inner(
    page: *const u8,
    inline_entries: *mut *mut CSiftPartitionEntry,
    n: *mut c_int,
) -> Result<(), sift_host::SiftError> {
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
            ptr::copy_nonoverlapping(sift_col_meta_inline(page), dst, cnt as usize);
            *inline_entries = dst;
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_copy_inline(
    page: *const u8,
    inline_entries: *mut *mut CSiftPartitionEntry,
    n: *mut c_int,
) {
    crate::f2_fsm_manifest_ffi::pg_io::pg_call_res(ptr::null_mut(), || unsafe {
        copy_inline_inner(page, inline_entries, n)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_set_inline(
    p0: *mut u8,
    ents: *const CSiftPartitionEntry,
    n: c_int,
) {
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
            ptr::copy_nonoverlapping(
                p0.add(SIFT_PAGE_DATA_OFFSET + old_base_end),
                saved_tail.as_mut_ptr(),
                saved_len,
            );
        }
        m.common.compat_flags &= !SIFT_META_TAIL_SYNOPSIS_MASK;
        let new_base_end = if n < 0 {
            m.inline_off = 0;
            m.inline_len = 0;
            ptr::write_bytes(
                h.cast::<u8>(),
                0,
                size_of::<SiftMetaInlineHeader>()
                    + SIFT_META_INLINE_MAX_PARTS * size_of::<CSiftPartitionEntry>(),
            );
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
                ptr::copy_nonoverlapping(
                    ents.cast::<u8>(),
                    dst_ents,
                    nu * size_of::<CSiftPartitionEntry>(),
                );
            }
            if nu < SIFT_META_INLINE_MAX_PARTS {
                ptr::write_bytes(
                    dst_ents.add(nu * size_of::<CSiftPartitionEntry>()),
                    0,
                    (SIFT_META_INLINE_MAX_PARTS - nu) * size_of::<CSiftPartitionEntry>(),
                );
            }
            m.inline_off = msz as u16;
            m.inline_len =
                (size_of::<SiftMetaInlineHeader>() + nu * size_of::<CSiftPartitionEntry>()) as u16;
            m.common.ro_compat_flags |= SIFT_ROCOMPAT_META_INLINE;
            (m.inline_off as usize) + (m.inline_len as usize)
        };
        if keep_col_syn && new_base_end + saved_len <= SIFT_PAGE_PAYLOAD {
            ptr::copy_nonoverlapping(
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
        crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::meta_init_three_pages(
            p0,
            p1,
            p2,
            a.tail_backed,
        );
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

unsafe fn prepare_build_arg(
    am: i32,
    compat_flags: u64,
    schema_hash: u32,
    state_flags: u32,
) -> BuildPagesArg {
    let mut c = F2rCall::new();
    c.i[0] = 6;
    c.i[1] = i64::from(am);
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { c.r(27, &mut eb) };
    unsafe { check_pg(st, &eb) };
    let blcksz = c.u[1] as i32;
    if (am == SIFT_AM_COL || am == SIFT_AM_TABLE) && blcksz != 8192 {
        crate::f2_fsm_manifest_ffi::pg_io::pg_call_res(
            ptr::null_mut(),
            || -> Result<(), SiftError> {
                Err(SiftError::HostSqlState {
                    sqlstate: sift_col_am::am_orch::make_sqlstate(b'0', b'A', b'0', b'0', b'0')
                        as u32,
                    msg: "sift: packed ownership requires 8 KiB database pages".to_owned(),
                    detail: format!("This server uses {blcksz}-byte pages."),
                    hint: String::new(),
                })
            },
        );
    }
    BuildPagesArg {
        am,
        compat_flags,
        schema_hash,
        state_flags,
        minor: c.u[0] as u16,
        tail_backed: c.b[0],
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_init(
    rel: *mut c_void,
    am: i32,
    compat_flags: u64,
    schema_hash: u32,
    state_flags: u32,
) {
    let a = unsafe { prepare_build_arg(am, compat_flags, schema_hash, state_flags) };
    crate::f2_fsm_manifest_ffi::pg_io::pg_call_res(rel, || {
        crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::meta_init_inner(
            rel,
            build_pages_cb,
            (&raw const a).cast(),
        )
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_init_fork(
    rel: *mut c_void,
    am: i32,
    compat_flags: u64,
    schema_hash: u32,
    state_flags: u32,
) {
    let a = unsafe { prepare_build_arg(am, compat_flags, schema_hash, state_flags) };
    let mut c = F2rCall::new();
    c.i[0] = 5;
    c.p[0] = rel;
    c.p[1] = build_pages_cb as *mut c_void;
    c.p[2] = (&raw const a).cast_mut().cast();
    c.b[0] = true;
    c.b[1] = true;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { c.r(27, &mut eb) };
    unsafe { check_pg(st, &eb) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_init_smgr(
    srel: *mut c_void,
    fork: c_int,
    use_wal: bool,
    am: i32,
    compat_flags: u64,
    schema_hash: u32,
    state_flags: u32,
) {
    let a = unsafe { prepare_build_arg(am, compat_flags, schema_hash, state_flags) };
    let mut c = F2rCall::new();
    c.i[0] = 5;
    c.p[0] = srel;
    c.i[1] = i64::from(fork);
    c.b[0] = use_wal;
    c.b[1] = false;
    c.p[1] = build_pages_cb as *mut c_void;
    c.p[2] = (&raw const a).cast_mut().cast();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { c.r(27, &mut eb) };
    unsafe { check_pg(st, &eb) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_set_schema_hash(rel: *mut c_void, schema_hash: u32) {
    crate::f2_fsm_manifest_ffi::pg_io::pg_call_res(rel, || {
        crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::meta_set_schema_hash_inner(
            rel,
            schema_hash,
        )
    });
}
